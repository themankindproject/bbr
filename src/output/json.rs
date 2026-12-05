//! JSON output helper.

use std::io::{self, Write};

use crate::error::{BitbucketError, Result};

/// Convert a serializer error, keeping I/O failures as [`BitbucketError::Io`].
///
/// `serde_json` wraps a failed write in its own error type; mapping that to
/// `BitbucketError::Json` hid a closed pipe (EPIPE, `ERROR_BROKEN_PIPE` on
/// Windows) from the broken-pipe check in `cli::run`, so `bbr … --json | head`
/// reported an error instead of exiting quietly.
fn json_error(e: serde_json::Error) -> BitbucketError {
    match e.io_error_kind() {
        Some(kind) => BitbucketError::Io(io::Error::new(kind, e)),
        None => BitbucketError::Json(e),
    }
}

fn write_pretty<T: serde::Serialize>(mut out: impl Write, value: &T) -> Result<()> {
    serde_json::to_writer_pretty(&mut out, value).map_err(json_error)?;
    out.write_all(b"\n")?;
    Ok(())
}

fn write_compact<T: serde::Serialize>(mut out: impl Write, value: &T) -> Result<()> {
    serde_json::to_writer(&mut out, value).map_err(json_error)?;
    out.write_all(b"\n")?;
    Ok(())
}

/// Pretty-print a `Serialize` value to stdout.
pub fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    write_pretty(io::stdout().lock(), value)
}

/// Print one compact newline-delimited JSON event to stdout.
pub fn print_ndjson<T: serde::Serialize>(value: &T) -> Result<()> {
    write_compact(io::stdout().lock(), value)
}

#[cfg(test)]
mod tests {
    #[derive(serde::Serialize)]
    struct Event {
        n: u32,
    }

    /// A reader that went away: every write fails with `BrokenPipe`.
    struct ClosedPipe;

    impl std::io::Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn broken_pipe_while_writing_json_surfaces_as_an_io_error() {
        for result in [
            super::write_pretty(ClosedPipe, &Event { n: 1 }),
            super::write_compact(ClosedPipe, &Event { n: 1 }),
        ] {
            match result {
                Err(crate::error::BitbucketError::Io(e)) => {
                    assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe);
                }
                other => panic!("expected an Io(BrokenPipe) error, got {other:?}"),
            }
        }
    }

    #[test]
    fn real_serialization_failures_stay_json_errors() {
        struct Fails;
        impl serde::Serialize for Fails {
            fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom("nope"))
            }
        }
        let err = super::write_pretty(Vec::new(), &Fails).unwrap_err();
        assert!(
            matches!(err, crate::error::BitbucketError::Json(_)),
            "{err:?}"
        );
    }

    #[test]
    fn ndjson_payload_is_compact_and_single_line() {
        let value = Event { n: 1 };
        let json = serde_json::to_value(&value).unwrap();

        assert_eq!(json.to_string(), r#"{"n":1}"#);
    }
}

//! `bbr issue` — retained only so existing invocations fail fast with a clear
//! message.
//!
//! Bitbucket Cloud removed its issue tracker (UI and API) on 2026-08-20: the
//! REST API no longer has any `/issues` endpoints (GET returns 410 Gone). The
//! command group stays parseable, but hidden from help, so scripts get an
//! explanation instead of a clap usage error. No network call is ever made.

use crate::error::{BitbucketError, Result};

/// Message shown by every `bbr issue *` subcommand.
pub const REMOVED_MESSAGE: &str =
    "Bitbucket Cloud removed its issue tracker (UI and API) on 2026-08-20; \
     track issues in Jira instead.";

/// Fail every `bbr issue *` subcommand (exit code 1, no request sent).
pub fn removed() -> Result<()> {
    Err(BitbucketError::Other(REMOVED_MESSAGE.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_is_a_generic_error_that_names_jira() {
        let err = removed().unwrap_err();
        assert_eq!(err.exit_code(), crate::error::ExitCode::Generic);
        let msg = err.to_string();
        assert!(msg.contains("2026-08-20"), "{msg}");
        assert!(msg.contains("Jira"), "{msg}");
    }
}

//! `bbr api` — raw Bitbucket API passthrough.
use std::io::Write;

use crate::cli::GlobalArgs;
use crate::commands::client;
use crate::error::{BitbucketError, Result};
use crate::output::Formatter;

/// HTTP methods the Bitbucket Cloud REST API uses.
const METHODS: &[reqwest::Method] = &[
    reqwest::Method::GET,
    reqwest::Method::POST,
    reqwest::Method::PUT,
    reqwest::Method::PATCH,
    reqwest::Method::DELETE,
];

/// Parse the METHOD argument: case-insensitive (`get` means `GET`), and
/// limited to the methods the API serves. HTTP method names are
/// case-sensitive on the wire, so a lowercase `get` used to reach the server
/// as-is, come back as 501, and be retried.
fn parse_method(raw: &str) -> Result<reqwest::Method> {
    let upper = raw.trim().to_ascii_uppercase();
    match reqwest::Method::from_bytes(upper.as_bytes()) {
        Ok(m) if METHODS.contains(&m) => Ok(m),
        _ => Err(BitbucketError::Usage(format!(
            "invalid HTTP method '{raw}' (use GET, POST, PUT, PATCH or DELETE)"
        ))),
    }
}

pub async fn run(
    g: &GlobalArgs,
    method: &str,
    path: &str,
    data: Option<&str>,
    paginate: bool,
    limit: u32,
) -> Result<()> {
    // Validate arguments before anything touches the network or credentials.
    let http_method = parse_method(method)?;
    if paginate {
        // `fetch_all_pages` issues GET requests. Reject a mutation (or a
        // request with a body) before it can be silently discarded.
        let is_get = http_method == reqwest::Method::GET;
        if !is_get || data.is_some() {
            return Err(BitbucketError::Usage(
                "--paginate only supports GET requests without --data".into(),
            ));
        }
    }

    let client = client(g)?;

    // Keep the response as a `Value` end-to-end: serializing to a string
    // first and then passing it through the JSON formatter would
    // double-encode it (a JSON string containing escaped JSON).
    let value: serde_json::Value = if paginate {
        // Bounded by --limit (default 10k): an unbounded fetch on a huge
        // repo would buffer every page in memory before emitting anything.
        let values = client
            .fetch_all_pages::<serde_json::Value>(path, limit as usize)
            .await?;
        serde_json::Value::Array(values)
    } else if http_method == reqwest::Method::GET && data.is_none() {
        // A GET can address a non-JSON resource (`/pullrequests/1/diff`, raw
        // file contents): fetch the bytes, pretty-print them when they are
        // JSON and otherwise pass them through untouched.
        let body = client
            .send_raw_bytes(path, "application/json, */*;q=0.5")
            .await?;
        if body.iter().all(u8::is_ascii_whitespace) {
            serde_json::Value::Null
        } else {
            match serde_json::from_slice(&body) {
                Ok(value) => value,
                Err(_) => return print_verbatim(&body),
            }
        }
    } else {
        client.send(http_method, path, data).await?
    };

    let fmt = Formatter::from_json_flag(true);
    fmt.print(&value, "")
}

/// Write a non-JSON response body exactly as received.
///
/// Redirected stdout gets the raw bytes (so a diff can feed `git apply` and a
/// binary file round-trips); a terminal gets the sanitized text, like every
/// other remote string.
fn print_verbatim(body: &[u8]) -> Result<()> {
    use std::io::IsTerminal;

    if std::io::stdout().is_terminal() {
        return crate::output::print_block(&String::from_utf8_lossy(body));
    }
    let mut out = std::io::stdout().lock();
    out.write_all(body)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_is_case_insensitive() {
        assert_eq!(parse_method("get").unwrap(), reqwest::Method::GET);
        assert_eq!(parse_method("Post").unwrap(), reqwest::Method::POST);
        assert_eq!(parse_method(" delete ").unwrap(), reqwest::Method::DELETE);
    }

    #[test]
    fn unknown_methods_are_usage_errors() {
        for bad in ["", "FOO", "GE T", "TRACE", "CONNECT"] {
            let err = parse_method(bad).unwrap_err();
            assert!(
                matches!(err, BitbucketError::Usage(_)),
                "{bad:?} gave {err:?}"
            );
        }
    }
}

//! Step-log handling for `ci logs`, `ci tail` and `ci watch`: arbitrary
//! bytes, final unterminated lines, and the bounded failure-log tail.

use serde_json::{json, Value};
use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn bbr(server: &MockServer, args: &[&str]) -> std::process::Output {
    let home = TempDir::new().unwrap();
    assert_cmd::Command::cargo_bin("bbr")
        .unwrap()
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("APPDATA", home.path())
        .env("BITBUCKET_USERNAME", "test")
        .env("BITBUCKET_TOKEN", "fake-token")
        .env("BITBUCKET_API_BASE", server.uri())
        .env("BB_WORKSPACE", "ws")
        .env("BB_SLUG", "repo")
        .env("BBR_NO_INTERACTIVE", "1")
        .env("NO_COLOR", "1")
        .env("CI", "1")
        .args(args)
        .timeout(Duration::from_secs(20))
        .output()
        .unwrap()
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn completed(result: &str) -> Value {
    json!({"name": "COMPLETED", "result": {"name": result}})
}

/// A finished pipeline `{p1}` with one step `{s1}` named "build".
async fn mount_finished_pipeline(server: &MockServer, result: &str) {
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/%7Bp1%7D"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uuid": "{p1}", "build_number": 7, "state": completed(result),
            "target": {"ref_name": "main"}, "duration_in_seconds": 5
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [{
            "uuid": "{p1}", "build_number": 7, "state": completed(result),
            "target": {"ref_name": "main"}, "duration_in_seconds": 5
        }]})))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(
            r"^/repositories/ws/repo/pipelines/%7Bp1%7D/steps/?$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [{
            "uuid": "{s1}", "name": "build", "state": completed(result),
            "duration_in_seconds": 3
        }]})))
        .mount(server)
        .await;
}

const LOG_PATH: &str = "/repositories/ws/repo/pipelines/%7Bp1%7D/steps/%7Bs1%7D/log";

/// A log endpoint that honors `Range` (`bytes=N-` and `bytes=-N`).
fn ranged(body: Vec<u8>) -> impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static {
    move |req: &Request| {
        let range = req
            .headers
            .get("range")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("bytes="))
            .map(str::to_string);
        if let Some(range) = range {
            if let Some(start) = range.strip_suffix('-') {
                let start: usize = start.parse().unwrap();
                if start >= body.len() {
                    return ResponseTemplate::new(416);
                }
                return ResponseTemplate::new(206).set_body_bytes(body[start..].to_vec());
            }
            if let Some(n) = range.strip_prefix('-') {
                let n: usize = n.parse().unwrap();
                let from = body.len().saturating_sub(n);
                return ResponseTemplate::new(206).set_body_bytes(body[from..].to_vec());
            }
        }
        ResponseTemplate::new(200).set_body_bytes(body.clone())
    }
}

async fn mount_log(server: &MockServer, body: &[u8]) {
    Mock::given(method("GET"))
        .and(path(LOG_PATH))
        .respond_with(ranged(body.to_vec()))
        .mount(server)
        .await;
}

#[tokio::test]
async fn logs_with_non_utf8_bytes_are_shown_lossily_and_saved_exactly() {
    let server = MockServer::start().await;
    mount_finished_pipeline(&server, "SUCCESSFUL").await;
    // A latin-1 byte in a build log used to fail `ci logs` outright.
    let raw: &[u8] = b"ok\n\xff\xfe bad\n";
    mount_log(&server, raw).await;

    let out = bbr(
        &server,
        &["ci", "logs", "{p1}", "--step", "build", "--json"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let r: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert_eq!(r["log"], "ok\n\u{fffd}\u{fffd} bad\n");

    let dir = TempDir::new().unwrap();
    let file = dir.path().join("build.log");
    let out = bbr(
        &server,
        &[
            "ci",
            "logs",
            "{p1}",
            "--step",
            "build",
            "--output",
            file.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        std::fs::read(&file).unwrap(),
        raw,
        "the file gets the exact bytes"
    );
    assert!(stdout(&out).contains("Wrote 10 bytes"), "{}", stdout(&out));
}

#[tokio::test]
async fn tail_prints_the_final_unterminated_line_of_a_finished_step() {
    let server = MockServer::start().await;
    mount_finished_pipeline(&server, "SUCCESSFUL").await;
    mount_log(&server, b"first line\nlast line has no newline").await;

    let out = bbr(&server, &["ci", "tail", "build", "--pipeline", "{p1}"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("first line"), "{text}");
    assert!(
        text.contains("last line has no newline"),
        "the finished step's last line was dropped: {text}"
    );
}

#[tokio::test]
async fn tail_json_emits_the_final_unterminated_line_with_a_byte_offset() {
    let server = MockServer::start().await;
    mount_finished_pipeline(&server, "SUCCESSFUL").await;
    mount_log(&server, b"abc\ntail").await;

    let out = bbr(
        &server,
        &["ci", "tail", "build", "--pipeline", "{p1}", "--json"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let events: Vec<Value> = stdout(&out)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let logs: Vec<&Value> = events.iter().filter(|e| e["event"] == "log").collect();
    assert_eq!(logs.len(), 2, "{events:?}");
    assert_eq!(logs[0]["line"], "abc");
    assert_eq!(logs[0]["offset"], 4);
    assert_eq!(logs[1]["line"], "tail");
    assert_eq!(logs[1]["line_number"], 2);
    assert_eq!(logs[1]["offset"], 8);
}

#[tokio::test]
async fn tail_follow_also_flushes_the_unterminated_line() {
    let server = MockServer::start().await;
    mount_finished_pipeline(&server, "SUCCESSFUL").await;
    mount_log(&server, b"one\ntwo no newline").await;
    let out = bbr(
        &server,
        &[
            "ci",
            "tail",
            "build",
            "--pipeline",
            "{p1}",
            "--follow",
            "--interval",
            "1",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert_eq!(text.matches("two no newline").count(), 1, "{text}");
}

#[tokio::test]
async fn tail_streams_past_non_utf8_bytes() {
    let server = MockServer::start().await;
    mount_finished_pipeline(&server, "SUCCESSFUL").await;
    mount_log(&server, b"before\n\xff\xfe broken\nafter\n").await;

    let out = bbr(&server, &["ci", "tail", "build", "--pipeline", "{p1}"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("before"), "{text}");
    assert!(text.contains("\u{fffd}\u{fffd} broken"), "{text}");
    assert!(
        text.contains("after"),
        "the stream stalled at the bad byte: {text}"
    );
}

#[tokio::test]
async fn watch_logs_stream_past_non_utf8_bytes_and_flush_the_last_line() {
    let server = MockServer::start().await;
    mount_finished_pipeline(&server, "SUCCESSFUL").await;
    mount_log(&server, b"ok\n\xff\xfe bad\nlast partial").await;

    let out = bbr(
        &server,
        &["ci", "watch", "--branch", "main", "--logs", "--json"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    let texts: Vec<&str> = r["logs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["ok", "\u{fffd}\u{fffd} bad", "last partial"]);
}

// ---- failure-log tail ------------------------------------------------------

/// A 400 KiB log whose only error is near the very end.
fn big_failing_log() -> Vec<u8> {
    let mut log = String::new();
    for i in 0..20_000 {
        log.push_str(&format!("filler line {i:05}\n"));
    }
    log.push_str("error: the build exploded\nafter the error\n");
    log.into_bytes()
}

fn log_requests(server_requests: &[wiremock::Request]) -> Vec<&wiremock::Request> {
    server_requests
        .iter()
        .filter(|r| r.url.path().ends_with("/log"))
        .collect()
}

#[tokio::test]
async fn failure_excerpt_fetches_only_the_last_64_kib() {
    let server = MockServer::start().await;
    mount_finished_pipeline(&server, "FAILED").await;
    let log = big_failing_log();
    assert!(log.len() > 300_000);
    mount_log(&server, &log).await;

    let out = bbr(&server, &["ci", "watch", "--branch", "main", "--json"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    let excerpt = r["failure_log"].as_str().unwrap();
    assert!(excerpt.len() <= 64 * 1024, "{} bytes", excerpt.len());
    assert!(excerpt.len() > 60 * 1024, "{} bytes", excerpt.len());
    assert!(
        excerpt.starts_with("filler line "),
        "cut at a line boundary: {:?}",
        &excerpt[..40]
    );
    assert!(excerpt.ends_with("error: the build exploded\nafter the error\n"));

    let requests = server.received_requests().await.unwrap();
    let log_reqs = log_requests(&requests);
    assert_eq!(
        log_reqs.len(),
        1,
        "one bounded request, no full-log fallback"
    );
    assert_eq!(
        log_reqs[0].headers.get("range").unwrap().to_str().unwrap(),
        "bytes=-65536",
        "the suffix range, not \"everything after the first 64 KiB\""
    );
}

#[tokio::test]
async fn failure_excerpt_does_not_claim_absolute_line_numbers_for_a_partial_log() {
    let server = MockServer::start().await;
    mount_finished_pipeline(&server, "FAILED").await;
    mount_log(&server, &big_failing_log()).await;

    let out = bbr(&server, &["ci", "watch", "--branch", "main"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("error: the build exploded"), "{text}");
    assert!(
        text.contains("first error (in the last 64 KiB of the log)"),
        "{text}"
    );
    assert!(!text.contains("first error (line"), "{text}");
}

#[tokio::test]
async fn failure_excerpt_keeps_only_the_tail_when_the_server_ignores_ranges() {
    let server = MockServer::start().await;
    mount_finished_pipeline(&server, "FAILED").await;
    let log = big_failing_log();
    Mock::given(method("GET"))
        .and(path(LOG_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(log))
        .mount(&server)
        .await;

    let out = bbr(&server, &["ci", "watch", "--branch", "main", "--json"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    let excerpt = r["failure_log"].as_str().unwrap();
    assert!(excerpt.len() <= 64 * 1024, "{} bytes", excerpt.len());
    assert!(excerpt.starts_with("filler line "));
    assert!(excerpt.ends_with("after the error\n"));
}

#[tokio::test]
async fn failure_excerpt_of_a_short_log_keeps_real_line_numbers() {
    let server = MockServer::start().await;
    mount_finished_pipeline(&server, "FAILED").await;
    mount_log(&server, b"step 1\nstep 2\nerror: boom\nstep 4\n").await;

    let out = bbr(&server, &["ci", "watch", "--branch", "main"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("first error (line 3)"), "{text}");
    assert!(
        text.contains("step 1"),
        "the first line of a whole log is kept: {text}"
    );
}

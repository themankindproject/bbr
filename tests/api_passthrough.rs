//! `bbr api`: method parsing, argument validation and non-JSON bodies.

use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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
        .env("NO_COLOR", "1")
        .env("CI", "1")
        .args(args)
        .timeout(Duration::from_secs(20))
        .output()
        .unwrap()
}

#[tokio::test]
async fn method_is_case_insensitive() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"nickname": "a"})),
        )
        .expect(2)
        .mount(&server)
        .await;
    for spelling in ["get", "Get"] {
        let out = bbr(&server, &["api", spelling, "/user"]);
        assert!(
            out.status.success(),
            "{spelling}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["nickname"], "a");
    }
    // (expect(2): both spellings reached the GET mock.)
}

#[tokio::test]
async fn lowercase_post_reaches_the_server_as_post() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repositories/ws/repo/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({"id": 1})))
        .expect(1)
        .mount(&server)
        .await;
    let out = bbr(
        &server,
        &[
            "api",
            "post",
            "/repositories/ws/repo/issues",
            "--data",
            "{}",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn invalid_method_and_bad_paginate_combinations_are_usage_errors() {
    let server = MockServer::start().await;
    // No mock is mounted: any request would be a 404, and none may be sent.
    for args in [
        vec!["api", "FETCH", "/user"],
        vec!["api", "GE T", "/user"],
        vec!["api", "post", "/user", "--paginate"],
        vec!["api", "get", "/user", "--paginate", "--data", "{}"],
        vec!["api", "DELETE", "/user", "--paginate"],
    ] {
        let out = bbr(&server, &args);
        assert_eq!(
            out.status.code(),
            Some(64),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "validation must happen before any request"
    );
}

#[tokio::test]
async fn non_json_bodies_are_printed_verbatim() {
    let server = MockServer::start().await;
    let diff = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n";
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pullrequests/1/diff"))
        .respond_with(ResponseTemplate::new(200).set_body_string(diff))
        .mount(&server)
        .await;
    let out = bbr(
        &server,
        &["api", "GET", "/repositories/ws/repo/pullrequests/1/diff"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        out.stdout,
        diff.as_bytes(),
        "bytes must pass through untouched"
    );

    // Binary content round-trips too.
    let blob: Vec<u8> = vec![0, 159, 146, 150, 255, b'\n', 1];
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/src/main/blob.bin"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(blob.clone()))
        .mount(&server)
        .await;
    let out = bbr(
        &server,
        &["api", "GET", "/repositories/ws/repo/src/main/blob.bin"],
    );
    assert!(out.status.success());
    assert_eq!(out.stdout, blob);
}

#[tokio::test]
async fn json_bodies_are_still_pretty_printed_and_empty_bodies_are_null() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/json"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{\"a\":[1,2]}"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/empty"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let out = bbr(&server, &["api", "GET", "/json"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"a\": ["), "pretty-printed: {text}");
    let out = bbr(&server, &["api", "GET", "/empty"]);
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), "null");
}

#[tokio::test]
async fn gone_endpoints_explain_that_the_api_was_removed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/issues"))
        .respond_with(ResponseTemplate::new(410).set_body_json(
            serde_json::json!({"type": "error", "error": {"message": "Resource removed"}}),
        ))
        .mount(&server)
        .await;
    let out = bbr(&server, &["api", "GET", "/repositories/ws/repo/issues"]);
    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("HTTP 410"), "{stderr}");
    assert!(stderr.contains("has been removed"), "{stderr}");
    assert!(stderr.contains("no longer exists"), "{stderr}");
}

#[tokio::test]
async fn server_errors_show_the_servers_message_in_human_and_json_output() {
    let server = MockServer::start().await;
    // POST is not retried on 5xx, so this stays fast.
    Mock::given(method("POST"))
        .and(path("/boom"))
        .respond_with(
            ResponseTemplate::new(502)
                .set_body_json(serde_json::json!({"error": {"message": "upstream exploded"}})),
        )
        .mount(&server)
        .await;
    let out = bbr(&server, &["api", "POST", "/boom", "--data", "{}"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("upstream exploded"), "{stderr}");
    assert!(stderr.contains("/boom"), "{stderr}");

    let out = bbr(&server, &["--json", "api", "POST", "/boom", "--data", "{}"]);
    assert_eq!(out.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "server");
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("upstream exploded"), "{message}");
    assert!(message.contains("/boom"), "{message}");
}

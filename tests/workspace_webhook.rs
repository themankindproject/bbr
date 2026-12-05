//! `bbr workspace list` and `bbr webhook update` against a mock Bitbucket server.

use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn command(server: &MockServer, home: &TempDir) -> assert_cmd::Command {
    let mut cmd = assert_cmd::Command::cargo_bin("bbr").unwrap();
    cmd.current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("APPDATA", home.path())
        .env("BITBUCKET_USERNAME", "test")
        .env("BITBUCKET_TOKEN", "fake-token")
        .env("BITBUCKET_API_BASE", server.uri())
        .env("BB_WORKSPACE", "ws")
        .env("BB_SLUG", "repo")
        .env("NO_COLOR", "1")
        .env("BBR_NO_INTERACTIVE", "1")
        .timeout(Duration::from_secs(10));
    cmd
}

fn has_query(r: &Request, key: &str) -> bool {
    r.url.query_pairs().any(|(k, _)| k == key)
}

// ---- workspace list -------------------------------------------------------

fn membership(slug: &str, administrator: bool) -> Value {
    json!({
        "type": "workspace_access",
        "administrator": administrator,
        "workspace": {"slug": slug, "uuid": format!("{{{slug}-uuid}}"), "type": "workspace_base"}
    })
}

#[tokio::test]
async fn role_admin_uses_the_administrator_filter_not_a_q_query() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/user/workspaces"))
        .and(query_param("administrator", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [membership("mine", true)]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = command(&server, &home)
        .args(["workspace", "list", "--role", "admin", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let shown: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shown["workspaces"][0]["slug"], "mine");
    assert_eq!(shown["workspaces"][0]["administrator"], true);
    let requests = server.received_requests().await.unwrap();
    assert!(!has_query(&requests[0], "q"), "unsupported q filter sent");
    server.verify().await;
}

#[tokio::test]
async fn unfiltered_list_exposes_the_flag_and_does_not_repeat_the_slug() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/user/workspaces"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [membership("alpha", true), membership("beta", false)]
        })))
        .mount(&server)
        .await;
    let out = command(&server, &home)
        .args(["workspace", "list"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let alpha = text.lines().find(|l| l.contains("alpha")).unwrap();
    let beta = text.lines().find(|l| l.contains("beta")).unwrap();
    assert!(alpha.contains("[admin]"), "{text}");
    assert!(!beta.contains("[admin]"), "{text}");
    assert_eq!(
        beta.matches("beta").count(),
        1,
        "slug repeated as name: {beta}"
    );

    let out = command(&server, &home)
        .args(["workspace", "list", "--json"])
        .output()
        .unwrap();
    let shown: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shown["workspaces"][1]["administrator"], false);
    assert!(has_query(
        &server.received_requests().await.unwrap()[0],
        "pagelen"
    ));
}

#[tokio::test]
async fn roles_the_api_cannot_filter_are_usage_errors() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for role in ["member", "contributor"] {
        let out = command(&server, &home)
            .args(["workspace", "list", "--role", role])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(64), "{role}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

// ---- webhook update -------------------------------------------------------

const HOOK: &str = "%7Bhook-1%7D";

fn hook() -> Value {
    json!({
        "uuid": "{hook-1}", "url": "https://example.com/h", "active": true,
        "events": ["repo:push"], "description": "d"
    })
}

#[tokio::test]
async fn update_with_an_empty_event_list_is_rejected_before_any_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for events in [",", "", " , ,"] {
        let out = command(&server, &home)
            .args(["webhook", "update", "{hook-1}", "--events", events])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{events:?}: {stderr}");
        assert!(stderr.contains("--events must be a non-empty"), "{stderr}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn update_trims_and_sends_the_requested_events() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/repositories/ws/repo/hooks/{HOOK}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(hook()))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("/repositories/ws/repo/hooks/{HOOK}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(hook()))
        .expect(1)
        .mount(&server)
        .await;
    let out = command(&server, &home)
        .args([
            "webhook",
            "update",
            "{hook-1}",
            "--events",
            " repo:push, pullrequest:created,",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let put = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.method.as_str() == "PUT")
        .unwrap();
    let body: Value = serde_json::from_slice(&put.body).unwrap();
    assert_eq!(body["events"], json!(["repo:push", "pullrequest:created"]));
}

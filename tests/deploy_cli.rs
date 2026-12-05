//! `bbr deploy` against a mock Bitbucket: the documented deployment state
//! shape, `--wait` outcomes and exit codes, and the commands that cannot work.

use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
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
        .timeout(Duration::from_secs(30))
        .output()
        .unwrap()
}

fn completed(status: &str) -> Value {
    json!({
        "type": "deployment_state_completed",
        "name": "COMPLETED",
        "status": {"name": status},
        "start_date": "2026-08-30T10:00:00.000Z",
        "completion_date": "2026-08-30T10:05:00.000Z"
    })
}

fn deployment(state: Value) -> Value {
    json!({
        "uuid": "{d1}",
        "state": state,
        "environment": {"uuid": "{e1}", "name": "production"},
        "release": {"commit": {"hash": "cafe1234abcd"}},
        "last_update_time": "2026-08-30T10:05:00.123456+00:00"
    })
}

/// `GET .../deployments/{d1}` answered by `state_at(poll_number)`.
async fn mount_deployment<F>(server: &MockServer, response_at: F)
where
    F: Fn(usize) -> ResponseTemplate + Send + Sync + 'static,
{
    let polls = Arc::new(AtomicUsize::new(0));
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/deployments/%7Bd1%7D"))
        .respond_with(move |_: &Request| response_at(polls.fetch_add(1, Ordering::SeqCst)))
        .mount(server)
        .await;
}

fn ok(state: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(deployment(state))
}

fn receipt(out: &std::process::Output) -> Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[tokio::test]
async fn wait_ends_on_a_successful_completed_deployment() {
    let server = MockServer::start().await;
    // IN_PROGRESS first, then the documented COMPLETED + status shape. Only
    // reading `state.name` never saw anything but COMPLETED and "worked" by
    // accident of the first poll; here it must keep waiting for the status.
    mount_deployment(&server, |n| {
        if n < 2 {
            ok(json!({"name": "IN_PROGRESS"}))
        } else {
            ok(completed("SUCCESSFUL"))
        }
    })
    .await;
    let out = bbr(
        &server,
        &[
            "deploy",
            "view",
            "d1",
            "--wait",
            "--interval",
            "1",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let r = receipt(&out);
    assert_eq!(r["deployment"]["state"], "SUCCESSFUL");
    // JSON keeps the full timestamp.
    assert_eq!(
        r["deployment"]["last_update"],
        "2026-08-30T10:05:00.123456+00:00"
    );
}

#[tokio::test]
async fn wait_exits_5_on_a_failed_completed_deployment_and_the_receipt_says_failed() {
    let server = MockServer::start().await;
    mount_deployment(&server, |_| ok(completed("FAILED"))).await;
    let out = bbr(&server, &["deploy", "view", "d1", "--wait", "--json"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(receipt(&out)["deployment"]["state"], "FAILED");
    assert!(stderr(&out).contains("FAILED"), "{}", stderr(&out));
}

#[tokio::test]
async fn stopped_deployment_also_exits_5() {
    let server = MockServer::start().await;
    mount_deployment(&server, |_| ok(completed("STOPPED"))).await;
    let out = bbr(&server, &["deploy", "view", "d1", "--wait", "--json"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(receipt(&out)["deployment"]["state"], "STOPPED");
}

#[tokio::test]
async fn view_without_wait_reports_the_effective_state_in_json_and_text() {
    let server = MockServer::start().await;
    mount_deployment(&server, |_| ok(completed("FAILED"))).await;
    // Not waiting never fails the command, but it must not call a failed
    // deployment "COMPLETED".
    let out = bbr(&server, &["deploy", "view", "d1", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(receipt(&out)["deployment"]["state"], "FAILED");
    let out = bbr(&server, &["deploy", "view", "d1"]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("FAILED") && !text.contains("COMPLETED"),
        "{text}"
    );
    // Human output shortens the timestamp to a date.
    assert!(
        text.contains("updated 2026-08-30") && !text.contains("T10:05"),
        "{text}"
    );
}

#[tokio::test]
async fn wait_timeout_exits_1_with_the_in_progress_receipt() {
    let server = MockServer::start().await;
    mount_deployment(&server, |_| ok(json!({"name": "IN_PROGRESS"}))).await;
    let started = Instant::now();
    let out = bbr(
        &server,
        &[
            "deploy",
            "view",
            "d1",
            "--wait",
            "--interval",
            "1",
            "--wait-timeout",
            "2",
            "--json",
        ],
    );
    assert!(started.elapsed() < Duration::from_secs(12));
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(receipt(&out)["deployment"]["state"], "IN_PROGRESS");
    assert!(
        stderr(&out).contains("still IN_PROGRESS after --wait-timeout 2s"),
        "{}",
        stderr(&out)
    );
}

#[tokio::test]
async fn zero_wait_timeout_waits_without_a_deadline() {
    let server = MockServer::start().await;
    // Three polls in progress: a deadline of "now" would have given up.
    mount_deployment(&server, |n| {
        if n < 3 {
            ok(json!({"name": "IN_PROGRESS"}))
        } else {
            ok(completed("SUCCESSFUL"))
        }
    })
    .await;
    let out = bbr(
        &server,
        &[
            "deploy",
            "view",
            "d1",
            "--wait",
            "--interval",
            "1",
            "--wait-timeout",
            "0",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(receipt(&out)["deployment"]["state"], "SUCCESSFUL");
}

#[tokio::test]
async fn an_overflowing_wait_timeout_does_not_panic() {
    let server = MockServer::start().await;
    mount_deployment(&server, |_| ok(completed("SUCCESSFUL"))).await;
    let out = bbr(
        &server,
        &[
            "deploy",
            "view",
            "d1",
            "--wait",
            "--wait-timeout",
            "18446744073709551615",
            "--json",
        ],
    );
    assert!(!stderr(&out).contains("overflow"), "{}", stderr(&out));
    assert!(out.status.success(), "{}", stderr(&out));
}

#[tokio::test]
async fn a_transient_poll_failure_does_not_abort_the_wait() {
    let server = MockServer::start().await;
    mount_deployment(&server, |n| match n {
        0 => ok(json!({"name": "IN_PROGRESS"})),
        1 => ResponseTemplate::new(400).set_body_json(json!({"error": {"message": "hiccup"}})),
        _ => ok(completed("SUCCESSFUL")),
    })
    .await;
    let out = bbr(
        &server,
        &[
            "deploy",
            "view",
            "d1",
            "--wait",
            "--interval",
            "1",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(receipt(&out)["deployment"]["state"], "SUCCESSFUL");
}

#[tokio::test]
async fn a_deployment_that_disappears_aborts_the_wait() {
    let server = MockServer::start().await;
    mount_deployment(&server, |n| {
        if n == 0 {
            ok(json!({"name": "IN_PROGRESS"}))
        } else {
            ResponseTemplate::new(404).set_body_json(json!({"error": {"message": "gone"}}))
        }
    })
    .await;
    let out = bbr(
        &server,
        &[
            "deploy",
            "view",
            "d1",
            "--wait",
            "--interval",
            "1",
            "--json",
        ],
    );
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
}

#[tokio::test]
async fn list_reports_effective_states_and_full_timestamps() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/deployments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [
                deployment(completed("FAILED")),
                {"uuid": "{d2}", "state": {"name": "SUCCESSFUL"}}
            ]
        })))
        .mount(&server)
        .await;
    let out = bbr(&server, &["deploy", "list", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let r = receipt(&out);
    assert_eq!(r[0]["state"], "FAILED");
    assert_eq!(r[0]["last_update"], "2026-08-30T10:05:00.123456+00:00");
    assert_eq!(r[1]["state"], "SUCCESSFUL");
    let out = bbr(&server, &["deploy", "list"]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("2026-08-30") && !text.contains("T10:05"),
        "{text}"
    );
}

/// `deploy trigger` / `deploy rollback` used to POST to an endpoint that
/// does not exist. They now refuse up front: no request, exit 1, and the
/// message names the working alternative precisely.
#[tokio::test]
async fn trigger_and_rollback_fail_fast_without_any_request() {
    let server = MockServer::start().await;
    Mock::given(path_regex(".*"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    for args in [
        &["deploy", "trigger", "{env}", "--commit", "abc123", "--wait"][..],
        &["deploy", "rollback", "{env}", "--yes"][..],
        &["deploy", "rollback", "{env}", "{dep}", "--wait", "--json"][..],
    ] {
        let out = bbr(&server, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", stderr(&out));
        let err = stderr(&out);
        assert!(err.contains("cannot start a deployment"), "{args:?}: {err}");
        assert!(
            err.contains("bbr ci trigger --branch <branch>"),
            "{args:?}: {err}"
        );
        assert!(err.contains("--var KEY=VALUE"), "{args:?}: {err}");
    }
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "deploy trigger/rollback must not touch the network"
    );
}

#[tokio::test]
async fn trigger_and_rollback_are_hidden_from_help_but_still_parse() {
    let server = MockServer::start().await;
    let out = bbr(&server, &["deploy", "--help"]);
    let help = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(help.contains("view") && help.contains("list"), "{help}");
    assert!(
        !help.contains("trigger") && !help.contains("rollback"),
        "{help}"
    );
}

#[tokio::test]
async fn env_var_delete_of_an_unknown_key_is_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"/deployments_config/environments/.+/variables"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": []})))
        .mount(&server)
        .await;
    let out = bbr(
        &server,
        &["deploy", "env", "vars", "delete", "{env}", "NOPE", "--yes"],
    );
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
}

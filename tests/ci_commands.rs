//! CLI-level regression tests for `ci` commands against a mock Bitbucket:
//! branch filtering, re-runs, comparisons, schedules, triggers, exit codes.

use serde_json::{json, Value};
use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{
    body_json, method, path, path_regex, query_param, query_param_is_missing,
};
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
        .env("BBR_NO_INTERACTIVE", "1")
        .env("NO_COLOR", "1")
        .env("CI", "1")
        .args(args)
        .timeout(Duration::from_secs(20))
        .output()
        .unwrap()
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn json_out(out: &std::process::Output) -> Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
}

fn done(result: &str) -> Value {
    json!({"name": "COMPLETED", "result": {"name": result}})
}

async fn no_requests(server: &MockServer) -> bool {
    server.received_requests().await.unwrap().is_empty()
}

// ---- branch filtering ------------------------------------------------------

#[tokio::test]
async fn ci_status_filters_by_branch_with_the_plain_parameter() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .and(query_param("target.ref_name", "feat/x"))
        .and(query_param_is_missing("q"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [{
            "uuid": "{p1}", "build_number": 12, "state": done("SUCCESSFUL"),
            "target": {"ref_name": "feat/x"}
        }]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(
            r"^/repositories/ws/repo/pipelines/%7Bp1%7D/steps/?$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": []})))
        .mount(&server)
        .await;
    let out = bbr(&server, &["ci", "status", "--branch", "feat/x", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(json_out(&out)["pipeline"]["build_number"], 12);
}

// ---- rerun -----------------------------------------------------------------

async fn mount_failed_main_pipeline(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .and(query_param("target.ref_name", "main"))
        .and(query_param_is_missing("q"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [{
            "uuid": "{orig}", "build_number": 41, "state": done("FAILED"),
            "target": {"ref_name": "main", "commit": {"hash": "abc123"}}
        }]})))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/%7Borig%7D"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "build_number": 41,
            "target": {
                "ref_type": "branch", "ref_name": "main",
                "commit": {"hash": "abc123"},
                "selector": {"type": "branches", "pattern": "main"}
            }
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .and(body_json(json!({"target": {
            "type": "pipeline_ref_target",
            "ref_type": "branch",
            "ref_name": "main",
            "commit": {"type": "commit", "hash": "abc123"},
            "selector": {"type": "branches", "pattern": "main"}
        }})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "uuid": "{new}", "build_number": 42, "state": {"name": "PENDING"},
            "target": {"ref_name": "main"}
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn ci_rerun_creates_a_new_pipeline_on_the_same_target() {
    let server = MockServer::start().await;
    mount_failed_main_pipeline(&server).await;
    let out = bbr(
        &server,
        &["ci", "rerun", "--branch", "main", "--yes", "--json"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let r = json_out(&out);
    assert_eq!(r["branch"], "main");
    assert_eq!(r["pipeline"]["build_number"], 42);
    assert_eq!(r["pipeline"]["uuid"], "{new}");
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests.iter().all(|r| !r.url.path().ends_with("/rerun")),
        "the nonexistent .../rerun endpoint must not be called"
    );
}

#[tokio::test]
async fn batch_rerun_failed_creates_new_pipelines_too() {
    let server = MockServer::start().await;
    mount_failed_main_pipeline(&server).await;
    let out = bbr(
        &server,
        &[
            "batch",
            "rerun-failed",
            "--branch",
            "main",
            "--yes",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let r = json_out(&out);
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(0), "{r}");
    let done = r["succeeded"].as_array().unwrap();
    assert_eq!(done.len(), 1, "{r}");
    assert!(
        done[0]["description"]
            .as_str()
            .unwrap()
            .contains("New build is #42"),
        "{r}"
    );
}

// ---- compare ---------------------------------------------------------------

async fn mount_two_builds(server: &MockServer) {
    for (num, uuid) in [(1u64, "pa"), (2, "pb")] {
        Mock::given(method("GET"))
            .and(path(format!("/repositories/ws/repo/pipelines/{num}")))
            .and(query_param_is_missing("q"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "uuid": format!("{{{uuid}}}"), "build_number": num,
                "state": done("SUCCESSFUL"), "target": {"ref_name": "main"},
                "duration_in_seconds": 10
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(format!(
                r"^/repositories/ws/repo/pipelines/%7B{uuid}%7D/steps/?$"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [{
                "uuid": "{s1}", "name": "test", "state": done("SUCCESSFUL"),
                "duration_in_seconds": 5
            }]})))
            .mount(server)
            .await;
    }
}

fn step_path(uuid: &str, tail: &str) -> String {
    format!("/repositories/ws/repo/pipelines/%7B{uuid}%7D/steps/%7Bs1%7D/{tail}")
}

#[tokio::test]
async fn compare_resolves_build_numbers_and_diffs_failures_by_key() {
    let server = MockServer::start().await;
    mount_two_builds(&server).await;
    for (uuid, report, cases) in [
        (
            "pa",
            json!({"total": 2, "successful": 1, "failed": 1}),
            json!([{"status": "failed", "test_key": "suite.a"}]),
        ),
        (
            "pb",
            json!({"total": 3, "successful": 1, "failed": 2}),
            json!([
                {"status": "FAILED", "test_key": "suite.a"},
                {"status": "Error", "test_key": "suite.b"}
            ]),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(step_path(uuid, "test_reports")))
            .respond_with(ResponseTemplate::new(200).set_body_json(report))
            .mount(&server)
            .await;
        // The cases live under test_reports/test_cases.
        Mock::given(method("GET"))
            .and(path(step_path(uuid, "test_reports/test_cases")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": cases})))
            .mount(&server)
            .await;
    }
    let out = bbr(&server, &["ci", "compare", "1", "2", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let r = json_out(&out);
    assert_eq!(r["a"]["build_number"], 1);
    assert_eq!(r["b"]["build_number"], 2);
    assert_eq!(r["test_deltas"]["new_failures"], json!(["suite.b"]));
    assert_eq!(r["test_deltas"]["fixed"], json!([]));
}

#[tokio::test]
async fn compare_without_any_test_reports_has_no_test_section() {
    let server = MockServer::start().await;
    mount_two_builds(&server).await;
    for uuid in ["pa", "pb"] {
        Mock::given(method("GET"))
            .and(path(step_path(uuid, "test_reports")))
            .respond_with(
                ResponseTemplate::new(404).set_body_json(json!({"error": {"message": "none"}})),
            )
            .mount(&server)
            .await;
    }
    let out = bbr(&server, &["ci", "compare", "1", "2", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(json_out(&out)["test_deltas"].is_null());
}

/// Any failure other than "no report" (here a 400; a throttle or a 5xx is the
/// same) used to be swallowed by `.flatten()`, reporting "no new failures".
#[tokio::test]
async fn compare_surfaces_report_fetch_failures() {
    let server = MockServer::start().await;
    mount_two_builds(&server).await;
    Mock::given(method("GET"))
        .and(path(step_path("pa", "test_reports")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"total": 1, "failed": 0})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(step_path("pb", "test_reports")))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(json!({"error": {"message": "report boom"}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"/test_cases$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": []})))
        .mount(&server)
        .await;
    let out = bbr(&server, &["ci", "compare", "1", "2", "--json"]);
    assert!(
        !out.status.success(),
        "a failed fetch was reported as success"
    );
    assert!(stderr(&out).contains("report boom"), "{}", stderr(&out));
}

// ---- schedules -------------------------------------------------------------

#[tokio::test]
async fn schedule_create_rejects_a_five_field_cron_before_any_request() {
    let server = MockServer::start().await;
    let out = bbr(
        &server,
        &[
            "ci",
            "schedules",
            "create",
            "--cron",
            "0 2 * * *",
            "--branch",
            "main",
        ],
    );
    assert_eq!(out.status.code(), Some(64), "{}", stderr(&out));
    assert!(stderr(&out).contains("7 fields"), "{}", stderr(&out));
    assert!(no_requests(&server).await);
}

#[tokio::test]
async fn schedule_create_posts_a_quartz_cron_and_the_branch_selector() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repositories/ws/repo/pipelines_config/schedules/"))
        .and(body_json(json!({
            "target": {
                "ref_name": "main", "ref_type": "branch",
                "selector": {"type": "branches", "pattern": "main"}
            },
            "enabled": true,
            "cron_pattern": "0 0 12 * * ? *"
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "uuid": "{s}", "enabled": true, "cron_pattern": "0 0 12 * * ? *",
            "target": {"ref_name": "main"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = bbr(
        &server,
        &[
            "ci",
            "schedules",
            "create",
            "--cron",
            "0 0 12 * * ? *",
            "--branch",
            "main",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
}

#[tokio::test]
async fn schedule_update_cannot_change_the_cron_and_needs_something_to_change() {
    let server = MockServer::start().await;
    let out = bbr(
        &server,
        &[
            "ci",
            "schedules",
            "update",
            "{u}",
            "--cron",
            "0 0 12 * * ? *",
            "--enabled",
            "true",
        ],
    );
    assert_eq!(out.status.code(), Some(64), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("delete it and create"),
        "{}",
        stderr(&out)
    );
    let out = bbr(&server, &["ci", "schedules", "update", "{u}"]);
    assert_eq!(out.status.code(), Some(64), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("nothing to update"),
        "{}",
        stderr(&out)
    );
    assert!(no_requests(&server).await);
}

#[tokio::test]
async fn schedule_update_sends_only_enabled() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path(
            "/repositories/ws/repo/pipelines_config/schedules/%7Bu%7D",
        ))
        .and(body_json(json!({"enabled": false})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uuid": "{u}", "enabled": false, "cron_pattern": "0 0 12 * * ? *"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = bbr(
        &server,
        &[
            "ci",
            "schedules",
            "update",
            "{u}",
            "--enabled",
            "false",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
}

#[tokio::test]
async fn schedule_help_shows_a_quartz_example_not_a_crontab_line() {
    let server = MockServer::start().await;
    let out = bbr(&server, &["ci", "schedules", "create", "--help"]);
    let help = String::from_utf8_lossy(&out.stdout).into_owned();
    // (Help text wraps, so check a word rather than the whole example.)
    assert!(help.contains("Quartz"), "{help}");
    assert!(!help.contains("0 2 * * *"), "{help}");
    let out = bbr(&server, &["ci", "schedules", "update", "--help"]);
    let help = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(!help.contains("--cron"), "{help}");
}

// ---- trigger ---------------------------------------------------------------

#[tokio::test]
async fn trigger_rejects_a_secured_key_that_matches_no_var() {
    let server = MockServer::start().await;
    let out = bbr(
        &server,
        &[
            "ci",
            "trigger",
            "--branch",
            "main",
            "--var",
            "TOKEN=hunter2",
            "--secured",
            "TOKN",
        ],
    );
    assert_eq!(out.status.code(), Some(64), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("--secured \"TOKN\""),
        "{}",
        stderr(&out)
    );
    assert!(no_requests(&server).await, "nothing may be triggered");
}

#[tokio::test]
async fn trigger_marks_the_named_variable_secured() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .and(body_json(json!({
            "target": {"ref_type": "branch", "type": "pipeline_ref_target", "ref_name": "main"},
            "variables": [
                {"key": "TOKEN", "value": "x", "secured": true},
                {"key": "ENV", "value": "prod", "secured": false}
            ]
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "uuid": "{n}", "build_number": 3, "state": {"name": "PENDING"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = bbr(
        &server,
        &[
            "ci",
            "trigger",
            "--branch",
            "main",
            "--var",
            "TOKEN=x",
            "--var",
            "ENV=prod",
            "--secured",
            "TOKEN",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
}

// ---- exit codes ------------------------------------------------------------

#[tokio::test]
async fn variable_set_without_a_value_is_a_usage_error() {
    let server = MockServer::start().await;
    let out = bbr(&server, &["variable", "set", "KEY"]);
    assert_eq!(out.status.code(), Some(64), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("no value provided"),
        "{}",
        stderr(&out)
    );
    assert!(no_requests(&server).await);
}

#[tokio::test]
async fn deploy_key_add_without_a_key_is_a_usage_error() {
    let server = MockServer::start().await;
    let out = bbr(&server, &["deploy-keys", "add", "--label", "ci"]);
    assert_eq!(out.status.code(), Some(64), "{}", stderr(&out));
    assert!(stderr(&out).contains("no key provided"), "{}", stderr(&out));
    assert!(no_requests(&server).await);
}

#[tokio::test]
async fn deleting_an_unknown_pipeline_variable_is_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines_config/variables/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": []})))
        .mount(&server)
        .await;
    let out = bbr(&server, &["variable", "delete", "NOPE", "--yes"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
}

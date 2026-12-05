//! `bbr repo audit`: workspace-wide scope, full pagination, unknown-vs-empty
//! reporting and branching-model restrictions. Mock HTTP only.

use serde_json::{json, Value};
use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn bbr(
    server: &MockServer,
    home: &TempDir,
    envs: &[(&str, &str)],
    args: &[&str],
) -> std::process::Output {
    let mut cmd = assert_cmd::Command::cargo_bin("bbr").unwrap();
    cmd.current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("APPDATA", home.path())
        .env("GIT_CEILING_DIRECTORIES", home.path())
        .env("BITBUCKET_USERNAME", "test")
        .env("BITBUCKET_TOKEN", "fake-token")
        .env("BITBUCKET_API_BASE", server.uri())
        .env("NO_COLOR", "1")
        .env("CI", "1")
        .env_remove("BB_WORKSPACE")
        .env_remove("BB_SLUG");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.args(args)
        .timeout(Duration::from_secs(20))
        .output()
        .unwrap()
}

fn repo(slug: &str) -> Value {
    json!({"slug": slug, "full_name": format!("ws/{slug}"), "name": slug})
}

async fn mount_protection(server: &MockServer, slug: &str, restrictions: Value, reviewers: Value) {
    Mock::given(method("GET"))
        .and(path(format!("/repositories/ws/{slug}/branch-restrictions")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "values": restrictions })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/repositories/ws/{slug}/default-reviewers")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "values": reviewers })))
        .mount(server)
        .await;
}

fn audit_json(out: &std::process::Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[tokio::test]
async fn audits_the_workspace_without_needing_a_repo_slug_or_git_checkout() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/repositories/ws"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [repo("one")]})))
        .mount(&server)
        .await;
    mount_protection(&server, "one", json!([]), json!([])).await;

    // Only the workspace is known: no BB_SLUG, and the working directory is
    // not a git repository. (It used to fail resolving a repo slug.)
    let out = bbr(
        &server,
        &home,
        &[("BB_WORKSPACE", "ws")],
        &["repo", "audit", "--json"],
    );
    let report = audit_json(&out);
    assert_eq!(report["workspace"], "ws");
    assert_eq!(report["total_repos"], 1);

    // A stray BB_SLUG does not narrow a workspace-wide audit.
    let out = bbr(
        &server,
        &home,
        &[("BB_WORKSPACE", "ws"), ("BB_SLUG", "other")],
        &["repo", "audit", "--json"],
    );
    assert_eq!(audit_json(&out)["total_repos"], 1);
}

#[tokio::test]
async fn audits_every_page_of_repositories() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let first: Vec<Value> = (0..100).map(|i| repo(&format!("r{i:03}"))).collect();
    let next = format!("{}/repositories/ws?pagelen=100&page=2", server.uri());
    Mock::given(method("GET"))
        .and(path("/repositories/ws"))
        .and(query_param_is_missing("page"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"values": first, "next": next})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws"))
        .and(query_param("page", "2"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"values": [repo("r100"), repo("r101"), repo("r102")]})),
        )
        .mount(&server)
        .await;
    // Every repo shares the same (empty) protection endpoints.
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(
            r"^/repositories/ws/[^/]+/branch-restrictions$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(
            r"^/repositories/ws/[^/]+/default-reviewers$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": []})))
        .mount(&server)
        .await;

    let out = bbr(
        &server,
        &home,
        &[("BB_WORKSPACE", "ws")],
        &["repo", "audit", "--json"],
    );
    let report = audit_json(&out);
    assert_eq!(report["total_repos"], 103, "must not stop at the first 100");
    assert_eq!(report["repos"].as_array().unwrap().len(), 103);
}

#[tokio::test]
async fn failed_fetches_are_unknown_not_empty() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/repositories/ws"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [repo("broken")]})))
        .mount(&server)
        .await;
    // 403 is not retried; both calls fail.
    Mock::given(method("GET"))
        .and(path("/repositories/ws/broken/branch-restrictions"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/broken/default-reviewers"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;

    let out = bbr(
        &server,
        &home,
        &[("BB_WORKSPACE", "ws")],
        &["repo", "audit", "--json"],
    );
    let report = audit_json(&out);
    let entry = &report["repos"][0];
    assert!(entry["branch_restrictions_count"].is_null(), "{entry}");
    assert!(entry["has_approval_requirement"].is_null(), "{entry}");
    assert!(entry["has_default_reviewers"].is_null(), "{entry}");
    assert!(entry["default_reviewer_count"].is_null(), "{entry}");
    let messages: Vec<&str> = entry["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["message"].as_str().unwrap())
        .collect();
    assert!(
        messages
            .iter()
            .any(|m| m.starts_with("could not fetch branch restrictions")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.starts_with("could not fetch default reviewers")),
        "{messages:?}"
    );
    assert!(
        !messages
            .iter()
            .any(|m| m.contains("No branch restrictions") || m.contains("No default reviewers")),
        "unknown must not be reported as empty: {messages:?}"
    );

    let human = bbr(
        &server,
        &home,
        &[("BB_WORKSPACE", "ws")],
        &["repo", "audit"],
    );
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(
        text.contains("could not fetch branch restrictions"),
        "{text}"
    );
    assert!(
        !text.contains("No branch restrictions configured"),
        "{text}"
    );
}

#[tokio::test]
async fn branching_model_protection_is_recognized_as_protecting_main() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/repositories/ws/modeled"))
        .respond_with(ResponseTemplate::new(200).set_body_json(repo("modeled")))
        .mount(&server)
        .await;
    // The API sends an empty pattern and names the branch by `branch_type`.
    let rule = |kind: &str, value: Value| {
        json!({"id": 1, "kind": kind, "branch_match_kind": "branching_model",
               "branch_type": "production", "pattern": "", "value": value})
    };
    mount_protection(
        &server,
        "modeled",
        json!([
            rule("push", Value::Null),
            rule("force", Value::Null),
            rule("delete", Value::Null),
            rule("require_approvals_to_merge", json!(2)),
        ]),
        json!([{"id": 1}]),
    )
    .await;

    let out = bbr(
        &server,
        &home,
        &[("BB_WORKSPACE", "ws")],
        &["repo", "audit", "modeled", "--json"],
    );
    let report = audit_json(&out);
    assert_eq!(
        report["repos"][0]["issues"].as_array().unwrap().len(),
        0,
        "{report}"
    );
    assert_eq!(report["repos"][0]["branch_restrictions_count"], 4);
    assert_eq!(report["repos"][0]["has_default_reviewers"], true);
}

#[tokio::test]
async fn workspace_comes_from_the_saved_default_when_nothing_else_names_one() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/repositories/saved-ws"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": []})))
        .mount(&server)
        .await;
    let set = bbr(
        &server,
        &home,
        &[],
        &["config", "set", "workspace", "saved-ws"],
    );
    assert!(set.status.success());
    let out = bbr(&server, &home, &[], &["repo", "audit", "--json"]);
    assert_eq!(audit_json(&out)["workspace"], "saved-ws");
}

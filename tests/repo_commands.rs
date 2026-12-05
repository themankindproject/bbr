//! `bbr repo` behavior against a mock Bitbucket server.

use std::process::Command as StdCommand;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_partial_json, method, path, query_param};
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

fn repo_json(slug: &str, private: bool) -> Value {
    json!({
        "slug": slug,
        "full_name": format!("ws/{slug}"),
        "scm": "git",
        "is_private": private,
        "language": "",
        "links": {"html": {"href": format!("https://bitbucket.org/ws/{slug}")}}
    })
}

async fn request_bodies(server: &MockServer, verb: &str) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == verb)
        .map(|r| serde_json::from_slice(&r.body).unwrap_or(Value::Null))
        .collect()
}

// ---- repo create ----------------------------------------------------------

#[tokio::test]
async fn create_is_private_by_default_and_never_sends_has_issues() {
    for args in [
        vec!["repo", "create", "demo", "--json"],
        vec!["repo", "create", "demo", "--private", "--json"],
    ] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        Mock::given(method("POST"))
            .and(path("/repositories/ws/demo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(repo_json("demo", true)))
            .expect(1)
            .mount(&server)
            .await;
        let out = command(&server, &home)
            // Only the workspace is known: no slug, and not inside a git repo.
            .env_remove("BB_SLUG")
            .args(&args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let body = &request_bodies(&server, "POST").await[0];
        assert_eq!(body["is_private"], json!(true), "{args:?}");
        assert!(body.get("has_issues").is_none(), "{body}");
        let shown: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(shown["private"], json!(true));
    }
}

#[tokio::test]
async fn create_public_requires_the_explicit_flag() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/repositories/ws/demo"))
        .and(body_partial_json(json!({"is_private": false})))
        .respond_with(ResponseTemplate::new(200).set_body_json(repo_json("demo", false)))
        .expect(1)
        .mount(&server)
        .await;
    let out = command(&server, &home)
        .args(["repo", "create", "demo", "--public", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    server.verify().await;
}

#[tokio::test]
async fn create_rejects_private_together_with_public() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let out = command(&server, &home)
        .args(["repo", "create", "demo", "--private", "--public"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn delete_needs_only_a_workspace() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("DELETE"))
        .and(path("/repositories/ws/old"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let out = command(&server, &home)
        .env_remove("BB_SLUG")
        .args(["repo", "delete", "old", "--yes", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    server.verify().await;
}

// ---- branches / commits ---------------------------------------------------

#[tokio::test]
async fn branches_are_listed_newest_commit_first() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/refs/branches"))
        .and(query_param("sort", "-target.date"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [{"name": "newest"}, {"name": "older"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = command(&server, &home)
        .args(["repo", "branches", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(names[0]["name"], "newest");
    server.verify().await;
}

fn query_of(r: &Request) -> Vec<(String, String)> {
    r.url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

async fn mount_commits(server: &MockServer) {
    for slug in ["repo", "other"] {
        Mock::given(method("GET"))
            .and(path(format!("/repositories/ws/{slug}/commits")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{"hash": "abc1234567890", "message": "fix", "date": "2026-01-01T00:00:00Z"}]
            })))
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn commits_without_a_checkout_list_all_branches_and_branch_flag_filters() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_commits(&server).await;

    // Not a git checkout and no --branch: nothing to default to.
    let out = command(&server, &home)
        .args(["repo", "commits", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Explicit --branch is sent as include=.
    let out = command(&server, &home)
        .args(["repo", "commits", "--branch", "release/1.0", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        !query_of(&requests[0]).iter().any(|(k, _)| k == "include"),
        "{:?}",
        query_of(&requests[0])
    );
    assert!(query_of(&requests[1]).contains(&("include".into(), "release/1.0".into())));
}

fn git(dir: &std::path::Path, home: &std::path::Path, args: &[&str]) {
    let status = StdCommand::new("git")
        .current_dir(dir)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[tokio::test]
async fn commits_default_to_the_checked_out_branch_of_the_same_repo() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_commits(&server).await;
    git(home.path(), home.path(), &["init", "--quiet"]);
    git(
        home.path(),
        home.path(),
        &["checkout", "--quiet", "-b", "feat/x"],
    );
    git(
        home.path(),
        home.path(),
        &["remote", "add", "origin", "git@bitbucket.org:ws/repo.git"],
    );
    git(
        home.path(),
        home.path(),
        &["commit", "--quiet", "--allow-empty", "-m", "init"],
    );

    // Target repo == local checkout: its branch is the default.
    let out = command(&server, &home)
        .env_remove("BB_WORKSPACE")
        .env_remove("BB_SLUG")
        .args(["repo", "commits", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // A different repo via --slug: the local branch must not leak into it.
    let out = command(&server, &home)
        .env_remove("BB_WORKSPACE")
        .env_remove("BB_SLUG")
        .args([
            "repo",
            "commits",
            "--workspace",
            "ws",
            "--slug",
            "other",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let requests = server.received_requests().await.unwrap();
    assert!(query_of(&requests[0]).contains(&("include".into(), "feat/x".into())));
    assert_eq!(requests[1].url.path(), "/repositories/ws/other/commits");
    assert!(!query_of(&requests[1]).iter().any(|(k, _)| k == "include"));
}

// ---- permissions ----------------------------------------------------------

#[tokio::test]
async fn group_permissions_show_the_group_name_not_unknown() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/permissions-config/users"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [{"type": "repository_user_permission", "permission": "admin",
                        "user": {"display_name": "Alice A", "uuid": "{u}"}}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/permissions-config/groups"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [
                {"type": "repository_group_permission", "permission": "write",
                 "group": {"name": "Developers", "slug": "developers", "full_slug": "ws:developers"}},
                {"type": "repository_group_permission", "permission": "read",
                 "group": {"slug": "readers"}}
            ]
        })))
        .mount(&server)
        .await;
    let out = command(&server, &home)
        .args(["repo", "permissions"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Alice A"), "{text}");
    assert!(text.contains("Developers"), "{text}");
    assert!(text.contains("readers"), "falls back to the slug: {text}");
    assert!(!text.contains("unknown"), "{text}");
}

// ---- default reviewers ----------------------------------------------------

const UUID: &str = "{11111111-2222-3333-4444-555555555555}";
const UUID_PATH: &str = "%7B11111111-2222-3333-4444-555555555555%7D";

#[tokio::test]
async fn default_reviewer_uuid_is_used_without_a_lookup() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("PUT"))
        .and(path(format!(
            "/repositories/ws/repo/default-reviewers/{UUID_PATH}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(2)
        .mount(&server)
        .await;
    for user in [UUID, "11111111-2222-3333-4444-555555555555"] {
        let out = command(&server, &home)
            .args(["repo", "default-reviewers", "add", user, "--json"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{user}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // No GET /users/... for something that is already a UUID.
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method.as_str() == "PUT"));
    server.verify().await;
}

#[tokio::test]
async fn default_reviewer_account_id_is_looked_up_unbraced() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/users/557058%3Af58131cb-b67d-43c7-b30d-6b58d40bd077"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "display_name": "Alice", "uuid": UUID
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!(
            "/repositories/ws/repo/default-reviewers/{UUID_PATH}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    let out = command(&server, &home)
        .args([
            "repo",
            "default-reviewers",
            "add",
            "557058:f58131cb-b67d-43c7-b30d-6b58d40bd077",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    server.verify().await;
}

#[tokio::test]
async fn default_reviewer_username_is_rejected_with_guidance_and_no_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec!["repo", "default-reviewers", "add", "alice"],
        vec!["repo", "default-reviewers", "remove", "alice", "--yes"],
    ] {
        let out = command(&server, &home).args(&args).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(64), "{args:?}: {stderr}");
        assert!(stderr.contains("no longer resolves usernames"), "{stderr}");
        assert!(stderr.contains("account UUID"), "{stderr}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

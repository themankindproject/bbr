//! The Bitbucket issue tracker was removed (UI and API) on 2026-08-20: every
//! `bbr issue *` subcommand must fail fast, with no network call.

use std::time::Duration;

use tempfile::TempDir;
use wiremock::MockServer;

fn bbr(
    server: &MockServer,
    home: &TempDir,
    with_creds: bool,
    args: &[&str],
) -> std::process::Output {
    let mut cmd = assert_cmd::Command::cargo_bin("bbr").unwrap();
    cmd.current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("APPDATA", home.path())
        .env("BITBUCKET_API_BASE", server.uri())
        .env("BB_WORKSPACE", "ws")
        .env("BB_SLUG", "repo")
        .env("NO_COLOR", "1")
        .env("BBR_NO_INTERACTIVE", "1")
        .timeout(Duration::from_secs(10));
    if with_creds {
        cmd.env("BITBUCKET_USERNAME", "test")
            .env("BITBUCKET_TOKEN", "fake-token");
    } else {
        cmd.env_remove("BITBUCKET_USERNAME")
            .env_remove("BITBUCKET_TOKEN");
    }
    cmd.args(args).output().unwrap()
}

const ISSUE_COMMANDS: &[&[&str]] = &[
    &["issue", "list"],
    &["issue", "list", "--status", "open", "--kind", "bug"],
    &["issue", "view", "1", "--comments"],
    &["issue", "create", "--title", "t", "--body", "b"],
    &["issue", "update", "1", "--status", "resolved"],
    &["issue", "comment", "1", "--body", "hi"],
    &["issue", "comments", "1"],
];

#[tokio::test]
async fn every_issue_subcommand_fails_fast_without_touching_the_network() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in ISSUE_COMMANDS {
        // With credentials and without: the explanation must win either way.
        for with_creds in [true, false] {
            let out = bbr(&server, &home, with_creds, args);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(1), "{args:?}: {stderr}");
            assert!(
                stderr.contains("removed its issue tracker"),
                "{args:?}: {stderr}"
            );
            assert!(stderr.contains("2026-08-20"), "{args:?}: {stderr}");
            assert!(stderr.contains("Jira"), "{args:?}: {stderr}");
            assert!(out.stdout.is_empty(), "{args:?}");
        }
    }
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "no request may be sent"
    );
}

#[tokio::test]
async fn json_mode_reports_a_structured_generic_error() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let out = bbr(&server, &home, true, &["issue", "list", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let err: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["kind"], "generic");
    assert_eq!(err["error"]["exit_code"], 1);
    assert!(err["error"]["message"].as_str().unwrap().contains("Jira"));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn issue_group_is_hidden_from_help_but_still_parses() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let help = bbr(&server, &home, true, &["--help"]);
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(
        !help.lines().any(|l| l.trim_start().starts_with("issue ")),
        "issue must not be listed in help:\n{help}"
    );
    // Parseable (not a usage error): the failure is the explanation, exit 1.
    let out = bbr(&server, &home, true, &["issue", "list"]);
    assert_eq!(out.status.code(), Some(1));
}

#[tokio::test]
async fn repo_create_enable_issues_is_refused_before_any_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let out = bbr(
        &server,
        &home,
        true,
        &["repo", "create", "demo", "--enable-issues"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(64), "{stderr}");
    assert!(stderr.contains("--enable-issues"), "{stderr}");
    assert!(stderr.contains("Jira"), "{stderr}");
    assert!(server.received_requests().await.unwrap().is_empty());

    // The flag is hidden from the command's help.
    let help = bbr(&server, &home, true, &["repo", "create", "--help"]);
    assert!(!String::from_utf8_lossy(&help.stdout).contains("enable-issues"));
}

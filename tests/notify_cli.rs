//! `--notify` on `ci watch` / `ci tail`: argument parsing, the bare-flag
//! default, and the `command=` backend end to end.

use bbr::cli::{CiAction, Cli, Command};
use clap::Parser;
use serde_json::json;
use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn parse(args: &[&str]) -> CiAction {
    let mut argv = vec!["bbr"];
    argv.extend_from_slice(args);
    match Cli::try_parse_from(argv).expect("parses").command {
        Some(Command::Ci { action }) => action,
        other => panic!("not a ci command: {other:?}"),
    }
}

/// Bare `--notify` is documented to ring the bell, but it used to parse as
/// "no backend" and silently do nothing.
#[test]
fn bare_notify_means_bell_on_watch_and_tail() {
    match parse(&["ci", "watch", "--notify"]) {
        CiAction::Watch { notify, .. } => assert_eq!(notify.as_deref(), Some("bell")),
        other => panic!("{other:?}"),
    }
    match parse(&["ci", "tail", "--notify"]) {
        CiAction::Tail { notify, .. } => assert_eq!(notify.as_deref(), Some("bell")),
        other => panic!("{other:?}"),
    }
    // A bare flag followed by another flag, and the explicit forms.
    match parse(&["ci", "watch", "--notify", "--logs"]) {
        CiAction::Watch { notify, logs, .. } => {
            assert_eq!(notify.as_deref(), Some("bell"));
            assert!(logs);
        }
        other => panic!("{other:?}"),
    }
    for (arg, want) in [
        (vec!["--notify", "desktop"], "desktop"),
        (vec!["--notify=desktop"], "desktop"),
        (vec!["--notify", "bell"], "bell"),
        (vec!["--notify=command=echo %m"], "command=echo %m"),
    ] {
        let mut args = vec!["ci", "tail"];
        args.extend(arg);
        match parse(&args) {
            CiAction::Tail { notify, .. } => assert_eq!(notify.as_deref(), Some(want)),
            other => panic!("{other:?}"),
        }
    }
    match parse(&["ci", "watch"]) {
        CiAction::Watch { notify, .. } => assert_eq!(notify, None),
        other => panic!("{other:?}"),
    }
}

/// `--notify <backend>` is kept (non-breaking), so `--notify build` hands the
/// positional step name to the flag.
#[test]
fn a_positional_after_bare_notify_is_taken_as_the_backend() {
    match parse(&["ci", "tail", "--notify", "build"]) {
        CiAction::Tail { notify, step, .. } => {
            assert_eq!(notify.as_deref(), Some("build"));
            assert_eq!(step, None);
        }
        other => panic!("{other:?}"),
    }
    // Putting the flag after the positional works as expected.
    match parse(&["ci", "tail", "build", "--notify"]) {
        CiAction::Tail { notify, step, .. } => {
            assert_eq!(notify.as_deref(), Some("bell"));
            assert_eq!(step.as_deref(), Some("build"));
        }
        other => panic!("{other:?}"),
    }
}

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

#[tokio::test]
async fn tail_notify_with_a_step_name_explains_the_pitfall_before_any_request() {
    let server = MockServer::start().await;
    let out = bbr(&server, &["ci", "tail", "--notify", "build"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("invalid --notify value 'build'"), "{err}");
    assert!(err.contains("--notify=<backend>"), "{err}");
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "must fail before touching the API"
    );
}

/// A finished pipeline `{p1}` whose single step has the given (hostile) name.
async fn mount_pipeline_with_step(server: &MockServer, step_name: &str) {
    let done = json!({"name": "COMPLETED", "result": {"name": "SUCCESSFUL"}});
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/%7Bp1%7D"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uuid": "{p1}", "build_number": 7, "state": done, "target": {"ref_name": "main"}
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [{
            "uuid": "{p1}", "build_number": 7, "state": done, "target": {"ref_name": "main"}
        }]})))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(
            r"^/repositories/ws/repo/pipelines/%7Bp1%7D/steps/?$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [{
            "uuid": "{s1}", "name": step_name, "state": done, "duration_in_seconds": 1
        }]})))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"/log$"))
        .respond_with(ResponseTemplate::new(200).set_body_string("hello\n"))
        .mount(server)
        .await;
}

#[tokio::test]
async fn bare_notify_rings_the_bell_on_stderr() {
    let server = MockServer::start().await;
    mount_pipeline_with_step(&server, "build").await;
    let out = bbr(&server, &["ci", "watch", "--branch", "main", "--notify"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.contains(&0x07),
        "no bell on stderr: {:?}",
        out.stderr
    );
    assert!(!out.stdout.contains(&0x07), "the bell must stay off stdout");
}

/// The step name comes from the API, so it is attacker-influenced. In every
/// quoting context of the user's command it must reach the command as plain
/// data and nothing in it may execute.
#[cfg(unix)]
#[tokio::test]
async fn a_hostile_step_name_cannot_inject_into_a_notify_command() {
    let dir = TempDir::new().unwrap();
    let canary = dir.path().join("pwned");
    let hostile = format!(
        "$(touch {c}) `touch {c}` ; touch {c}; \"'",
        c = canary.display()
    );
    let server = MockServer::start().await;
    mount_pipeline_with_step(&server, &hostile).await;
    let expected = format!("step '{hostile}' reached SUCCESSFUL");

    for (label, template) in [
        ("unquoted", "printf '%s' %m > OUT"),
        ("double-quoted", "printf '%s' \"%m\" > OUT"),
        ("single-quoted", "printf '%s' '%m' > OUT"),
    ] {
        let out_file = dir.path().join(format!("{label}.txt"));
        let command = format!(
            "command={}",
            template.replace("OUT", out_file.to_str().unwrap())
        );
        let out = bbr(
            &server,
            &["ci", "tail", "--pipeline", "{p1}", "--notify", &command],
        );
        assert!(
            out.status.success(),
            "{label}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!canary.exists(), "{label}: the step name executed");
        assert_eq!(
            std::fs::read_to_string(&out_file).unwrap(),
            expected,
            "{label}: the message must arrive intact as one argument"
        );
    }
}

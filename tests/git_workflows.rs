//! Git-backed workflows against real repositories (local bare "origin") and a
//! mock Bitbucket API.

use serde_json::json;
use std::{fs, path::Path, path::PathBuf, time::Duration};
use tempfile::{tempdir, TempDir};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct Env {
    home: TempDir,
}

impl Env {
    fn new() -> Self {
        let home = tempdir().unwrap();
        fs::write(home.path().join("gitconfig"), "").unwrap();
        Self { home }
    }
    fn dir(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }
    fn isolate(&self, c: &mut assert_cmd::Command, cwd: &Path) {
        c.current_dir(cwd)
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path())
            .env("APPDATA", self.home.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.home.path().join("gitconfig"))
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_CONFIG_COUNT")
            .timeout(Duration::from_secs(30));
    }
    fn git(&self, cwd: &Path, args: &[&str]) -> String {
        let mut cmd = assert_cmd::Command::new("git");
        self.isolate(&mut cmd, cwd);
        let out = cmd.args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
    fn commit(&self, cwd: &Path, file: &str, text: &str) {
        fs::write(cwd.join(file), text).unwrap();
        self.git(cwd, &["add", file]);
        self.git(cwd, &["commit", "--quiet", "-m", text]);
    }
    fn bbr(&self, cwd: &Path, server: Option<&MockServer>, args: &[&str]) -> std::process::Output {
        let mut cmd = assert_cmd::Command::cargo_bin("bbr").unwrap();
        self.isolate(&mut cmd, cwd);
        cmd.env("BITBUCKET_USERNAME", "test")
            .env("BITBUCKET_TOKEN", "fake-token")
            .env("BB_WORKSPACE", "ws")
            .env("BB_SLUG", "repo")
            .env("BBR_NO_INTERACTIVE", "1")
            .env("NO_COLOR", "1");
        if let Some(server) = server {
            cmd.env("BITBUCKET_API_BASE", server.uri());
        }
        cmd.args(args).output().unwrap()
    }
}

async fn mock_pr(server: &MockServer, branch: &str, source_repo: &str) {
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pullrequests/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 5,
            "state": "OPEN",
            "title": "PR",
            "source": {"branch": {"name": branch},
                       "repository": {"full_name": source_repo, "name": "repo", "type": "repository"}},
            "destination": {"branch": {"name": "main"}}
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn pr_checkout_creates_then_fast_forwards_the_local_branch() {
    let env = Env::new();
    let origin = env.dir("origin.git");
    let seed = env.dir("seed");
    let work = env.dir("work");
    fs::create_dir_all(&seed).unwrap();
    env.git(&seed, &["init", "--quiet", "-b", "main"]);
    env.commit(&seed, "a.txt", "base");
    env.git(
        env.home.path(),
        &[
            "clone",
            "--quiet",
            "--bare",
            seed.to_str().unwrap(),
            origin.to_str().unwrap(),
        ],
    );
    env.git(
        env.home.path(),
        &[
            "clone",
            "--quiet",
            origin.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    // The PR branch is created on the remote after the clone.
    env.git(
        &seed,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    env.git(&seed, &["switch", "--quiet", "-c", "feat"]);
    env.commit(&seed, "b.txt", "pr-1");
    env.git(&seed, &["push", "--quiet", "origin", "feat"]);

    let server = MockServer::start().await;
    mock_pr(&server, "feat", "ws/repo").await;

    let out = env.bbr(&work, Some(&server), &["pr", "checkout", "5", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        env.git(&work, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "feat"
    );
    assert_eq!(
        env.git(&work, &["rev-parse", "HEAD"]),
        env.git(&seed, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        env.git(&work, &["rev-parse", "--abbrev-ref", "feat@{upstream}"]),
        "origin/feat"
    );

    // A second checkout after new PR commits must update the existing branch
    // (it used to fail with "a branch named 'feat' already exists").
    env.commit(&seed, "c.txt", "pr-2");
    env.git(&seed, &["push", "--quiet", "origin", "feat"]);
    env.git(&work, &["switch", "--quiet", "main"]);
    let out = env.bbr(&work, Some(&server), &["pr", "checkout", "5", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        env.git(&work, &["rev-parse", "HEAD"]),
        env.git(&seed, &["rev-parse", "HEAD"])
    );
}

#[tokio::test]
async fn fork_pr_checkout_never_touches_a_same_named_local_branch() {
    let env = Env::new();
    let fork = env.dir("fork");
    let work = env.dir("work");
    fs::create_dir_all(&fork).unwrap();
    fs::create_dir_all(&work).unwrap();
    env.git(&work, &["init", "--quiet", "-b", "main"]);
    env.commit(&work, "a.txt", "base");
    let local_main = env.git(&work, &["rev-parse", "HEAD"]);
    env.git(
        env.home.path(),
        &[
            "clone",
            "--quiet",
            work.to_str().unwrap(),
            fork.to_str().unwrap(),
        ],
    );
    env.commit(&fork, "evil.txt", "fork-main");

    let server = MockServer::start().await;
    mock_pr(&server, "main", "someone/fork").await;
    // The fork URL is derived from the API (https://bitbucket.org/...); point
    // git at the local fork instead.
    env.git(
        &work,
        &[
            "config",
            &format!("url.{}.insteadOf", fork.to_str().unwrap()),
            "https://bitbucket.org/someone/fork.git",
        ],
    );
    let out = env.bbr(&work, Some(&server), &["pr", "checkout", "5", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["branch"], "pr-5");
    assert_eq!(json["source_branch"], "main");
    assert_eq!(
        env.git(&work, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "pr-5"
    );
    assert_eq!(
        env.git(&work, &["rev-parse", "main"]),
        local_main,
        "the user's own main must not move"
    );
}

#[tokio::test]
async fn pr_from_a_deleted_fork_is_not_checked_out_from_origin() {
    let env = Env::new();
    let work = env.dir("work");
    fs::create_dir_all(&work).unwrap();
    env.git(&work, &["init", "--quiet", "-b", "main"]);
    env.commit(&work, "a.txt", "base");
    let server = MockServer::start().await;
    // A deleted fork: the API reports no source repository.
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pullrequests/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 5,
            "state": "OPEN",
            "title": "PR",
            "source": {"branch": {"name": "main"}, "repository": null},
            "destination": {"branch": {"name": "main"}}
        })))
        .mount(&server)
        .await;
    let before = env.git(&work, &["rev-parse", "HEAD"]);
    let out = env.bbr(&work, Some(&server), &["pr", "checkout", "5"]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("fork"));
    assert_eq!(env.git(&work, &["rev-parse", "HEAD"]), before);
}

#[test]
fn stack_rebase_after_amending_the_parent_with_untracked_stack_file() {
    let env = Env::new();
    let repo = env.dir("repo");
    fs::create_dir_all(&repo).unwrap();
    env.git(&repo, &["init", "--quiet", "-b", "main"]);
    env.commit(&repo, "a.txt", "base");
    env.git(&repo, &["switch", "--quiet", "-c", "b1"]);
    env.commit(&repo, "b1.txt", "one");
    env.git(&repo, &["switch", "--quiet", "-c", "b2"]);
    env.commit(&repo, "b2.txt", "two");
    // Address review feedback low in the stack: amend the parent.
    env.git(&repo, &["switch", "--quiet", "b1"]);
    fs::write(repo.join("b1.txt"), "one, amended").unwrap();
    env.git(
        &repo,
        &["commit", "--quiet", "-a", "--amend", "-m", "one (amended)"],
    );
    // .bbr/ is NOT ignored: an untracked stack file must not count as dirty.
    fs::create_dir_all(repo.join(".bbr")).unwrap();
    fs::write(
        repo.join(".bbr/stack.toml"),
        r#"active = "s"

[[stacks]]
name = "s"
base_branch = "main"

[[stacks.prs]]
branch = "b1"
pr_id = 1
parent_branch = "main"

[[stacks.prs]]
branch = "b2"
pr_id = 2
parent_branch = "b1"
"#,
    )
    .unwrap();

    let out = env.bbr(&repo, None, &["pr", "stack", "rebase", "--json"]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // b2 now sits on the amended b1 and still has exactly its own commit.
    env.git(&repo, &["merge-base", "--is-ancestor", "b1", "b2"]);
    assert_eq!(env.git(&repo, &["rev-list", "--count", "b1..b2"]), "1");
    assert_eq!(env.git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "b1");
}

#[test]
fn refspec_shaped_branch_names_are_refused_before_any_push() {
    // `+main` passes git check-ref-format but would force-push main.
    for bad in ["+main", "feat:main", "-x", "a..b"] {
        assert!(bbr::git::validate_branch_name(bad).is_err(), "{bad}");
    }
    assert!(bbr::git::validate_branch_name("feat/ok-1").is_ok());
}

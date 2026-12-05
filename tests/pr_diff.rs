//! `bbr pr diff` file selection, pathspec filtering and verbatim output,
//! exercised end to end against a mock Bitbucket.

use serde_json::{json, Value};
use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Header lines end in LF and content lines in CRLF, exactly as git prints a
/// CRLF file.
const CRLF_FILE: &str = "diff --git a/crlf.txt b/crlf.txt
index 1111111..2222222 100644
--- a/crlf.txt
+++ b/crlf.txt
@@ -1,2 +1,2 @@
 keep\r
-old\r
+new\r
";
const EMPTY_EXEC_FILE: &str = "diff --git a/empty.sh b/empty.sh
new file mode 100755
index 0000000..e69de29
";
const MODE_ONLY_FILE: &str = "diff --git a/run.sh b/run.sh
old mode 100644
new mode 100755
";
const DELETED_FILE: &str = "diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index abc1234..0000000
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
";
const RENAMED_FILE: &str = "diff --git a/old name.txt b/new name.txt
similarity index 100%
rename from old name.txt
rename to new name.txt
";
const DOC_FILE: &str = "diff --git a/docs/guide.md b/docs/guide.md
--- a/docs/guide.md
+++ b/docs/guide.md
@@ -1 +1 @@
-a
+b
";
const NESTED_FILE: &str = "diff --git a/src/x.rs b/src/x.rs
--- a/src/x.rs
+++ b/src/x.rs
@@ -1 +1 @@
-a
+b
";

fn all_files() -> String {
    [
        CRLF_FILE,
        EMPTY_EXEC_FILE,
        MODE_ONLY_FILE,
        DELETED_FILE,
        RENAMED_FILE,
        DOC_FILE,
        NESTED_FILE,
    ]
    .concat()
}

async fn serve(diff: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pullrequests/7/diff"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(diff.as_bytes().to_vec()))
        .mount(&server)
        .await;
    server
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
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .env("COLUMNS", "80")
        .args(args)
        .timeout(Duration::from_secs(30))
        .output()
        .unwrap()
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn files_json(out: &std::process::Output) -> Vec<Value> {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    v["files"].as_array().unwrap().clone()
}

// ---- finding: --raw -- PATH must be byte exact ----

#[tokio::test]
async fn raw_with_pathspec_keeps_crlf_bytes() {
    let server = serve(&[CRLF_FILE, DOC_FILE].concat()).await;
    let out = bbr(&server, &["pr", "diff", "7", "--raw", "--", "crlf.txt"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, CRLF_FILE.as_bytes());
    assert!(out.stdout.windows(5).any(|w| w == b"old\r\n"));
}

// ---- finding: --file must slice the original text ----

#[tokio::test]
async fn file_selection_raw_is_verbatim_for_every_kind_of_file() {
    let server = serve(&all_files()).await;
    for (index, expected) in [
        ("1", CRLF_FILE),
        ("2", EMPTY_EXEC_FILE),
        ("3", MODE_ONLY_FILE),
        ("4", DELETED_FILE),
        ("5", RENAMED_FILE),
    ] {
        let out = bbr(&server, &["pr", "diff", "7", "--raw", "--file", index]);
        assert!(
            out.status.success(),
            "{index}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            out.stdout,
            expected.as_bytes(),
            "--file {index} must emit the original text"
        );
    }
    // The executable mode survives in --raw.
    let out = bbr(&server, &["pr", "diff", "7", "--raw", "--file", "2"]);
    assert!(stdout(&out).contains("new file mode 100755"));
    assert!(stdout(&out).contains("index 0000000..e69de29"));
}

#[tokio::test]
async fn file_selection_keeps_empty_added_and_mode_only_files_text() {
    let server = serve(&all_files()).await;
    let files = files_json(&bbr(&server, &["pr", "diff", "7", "--file", "2", "--json"]));
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["status"], "added");
    assert_eq!(files[0]["old_path"], "");
    assert_eq!(files[0]["new_path"], "empty.sh");
    assert!(
        files[0].get("binary").is_none(),
        "empty added file is not binary: {}",
        files[0]
    );

    let files = files_json(&bbr(&server, &["pr", "diff", "7", "--file", "3", "--json"]));
    assert_eq!(files[0]["status"], "modified");
    assert_eq!(files[0]["new_path"], "run.sh");
    assert!(
        files[0].get("binary").is_none(),
        "mode-only change is not binary: {}",
        files[0]
    );

    let human = stdout(&bbr(&server, &["pr", "diff", "7", "--file", "2"]));
    assert!(human.contains("empty.sh"), "{human}");
    assert!(!human.contains("binary file changed"), "{human}");
}

#[tokio::test]
async fn file_selection_with_crlf_content_still_parses() {
    let server = serve(&all_files()).await;
    let files = files_json(&bbr(&server, &["pr", "diff", "7", "--file", "1", "--json"]));
    assert_eq!(files[0]["additions"], 1);
    assert_eq!(files[0]["deletions"], 1);
}

#[tokio::test]
async fn file_selection_composes_with_a_pathspec() {
    let server = serve(&all_files()).await;
    let out = bbr(
        &server,
        &["pr", "diff", "7", "--raw", "--file", "1-3", "--", "run.sh"],
    );
    assert_eq!(out.stdout, MODE_ONLY_FILE.as_bytes());
    let out = bbr(
        &server,
        &["pr", "diff", "7", "--file", "*.sh", "--name-only"],
    );
    assert_eq!(stdout(&out), "empty.sh\nrun.sh\n");
    let out = bbr(&server, &["pr", "diff", "7", "--file", "99"]);
    assert_eq!(out.status.code(), Some(3), "no match is not-found");
}

// ---- finding: added / deleted path contract ----

#[tokio::test]
async fn json_reports_empty_old_path_for_added_and_empty_new_path_for_deleted() {
    let server = serve(&all_files()).await;
    let files = files_json(&bbr(&server, &["pr", "diff", "7", "--json"]));
    assert_eq!(files.len(), 7);
    let by_new = |name: &str| files.iter().find(|f| f["new_path"] == name).cloned();
    let added = by_new("empty.sh").unwrap();
    assert_eq!(
        (added["status"].as_str(), added["old_path"].as_str()),
        (Some("added"), Some(""))
    );
    let deleted = files.iter().find(|f| f["status"] == "deleted").unwrap();
    assert_eq!(deleted["old_path"], "gone.txt");
    assert_eq!(deleted["new_path"], "");
    let renamed = files.iter().find(|f| f["status"] == "renamed").unwrap();
    assert_eq!(renamed["old_path"], "old name.txt");
    assert_eq!(renamed["new_path"], "new name.txt");
}

// ---- finding: --name-status format ----

#[tokio::test]
async fn name_status_is_tab_separated_with_rename_old_and_new() {
    let server = serve(&all_files()).await;
    let out = bbr(&server, &["pr", "diff", "7", "--name-status"]);
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("R\told name.txt\tnew name.txt\n"), "{text:?}");
    assert!(text.contains("A\tempty.sh\n"), "{text:?}");
    assert!(text.contains("D\tgone.txt\n"), "{text:?}");
    assert!(text.contains("M\tcrlf.txt\n"), "{text:?}");
    assert!(
        !text.contains("->") && !text.contains('\u{2192}'),
        "{text:?}"
    );
}

// ---- finding: pathspecs ----

#[tokio::test]
async fn pathspec_dot_and_double_star_and_exclude() {
    let server = serve(&all_files()).await;
    let names = |args: &[&str]| -> Vec<String> {
        let mut full = vec!["pr", "diff", "7", "--name-only", "--"];
        full.extend_from_slice(args);
        stdout(&bbr(&server, &full))
            .lines()
            .map(String::from)
            .collect()
    };
    assert_eq!(names(&["."]).len(), 7, "'.' matches everything");
    assert_eq!(names(&[""]).len(), 7, "empty pathspec matches everything");
    assert_eq!(
        names(&["src/**/x.rs"]),
        vec!["src/x.rs"],
        "**/ matches zero directories"
    );
    assert_eq!(names(&["docs/**/guide.md"]), vec!["docs/guide.md"]);
    let without_md = names(&[".", ":!*.md"]);
    assert_eq!(without_md.len(), 6);
    assert!(!without_md.iter().any(|n| n.ends_with(".md")));
    assert_eq!(
        names(&[":(exclude)docs"]).len(),
        6,
        "exclude-only keeps everything else"
    );
    assert_eq!(names(&[":^src", ":!docs"]).len(), 5);
}

#[tokio::test]
async fn unsupported_pathspec_magic_is_a_usage_error() {
    let server = serve(&all_files()).await;
    for bad in [":(top)src", ":/src", ":(glob)*.rs"] {
        let out = bbr(&server, &["pr", "diff", "7", "--name-only", "--", bad]);
        assert_eq!(out.status.code(), Some(64), "{bad}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("pathspec magic"),
            "{bad}"
        );
    }
    let out = bbr(&server, &["pr", "diff", "7", "--file", ":!src"]);
    assert_eq!(out.status.code(), Some(64), "magic is not valid in --file");
}

#[tokio::test]
async fn exclude_pathspec_filters_raw_text_verbatim() {
    let server = serve(&all_files()).await;
    let out = bbr(
        &server,
        &[
            "pr",
            "diff",
            "7",
            "--raw",
            "--",
            ".",
            ":!*.sh",
            ":!*.md",
            ":!src",
            ":!gone.txt",
            ":!old*",
        ],
    );
    assert_eq!(out.stdout, CRLF_FILE.as_bytes());
}

// ---- finding: side-by-side honours --wrap ----

#[tokio::test]
async fn side_by_side_wrap_shows_the_whole_line() {
    let long_left = "Q".repeat(300);
    let long_right = "Z".repeat(250);
    let diff = format!(
        "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1 +1 @@\n-{long_left}\n+{long_right}\n"
    );
    let server = serve(&diff).await;

    let wrapped = bbr(&server, &["pr", "diff", "7", "--side-by-side", "--wrap"]);
    assert!(
        wrapped.status.success(),
        "{}",
        String::from_utf8_lossy(&wrapped.stderr)
    );
    let text = stdout(&wrapped);
    assert_eq!(text.matches('Q').count(), 300, "{text}");
    assert_eq!(text.matches('Z').count(), 250, "{text}");
    assert!(text.lines().all(|l| l.chars().count() <= 80), "{text}");

    let clipped = stdout(&bbr(&server, &["pr", "diff", "7", "--side-by-side"]));
    assert!(clipped.matches('Q').count() < 300);
}

// ---- finding: documented flag interplay ----

#[tokio::test]
async fn raw_with_json_is_a_usage_error() {
    let server = serve(DOC_FILE).await;
    let out = bbr(&server, &["pr", "diff", "7", "--raw", "--json"]);
    assert_eq!(out.status.code(), Some(64));
}

#[tokio::test]
async fn blank_context_line_in_a_relayed_diff_keeps_line_numbers() {
    let diff =
        "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,4 +1,4 @@\n one\n\n-three\n+THREE\n four\n";
    let server = serve(diff).await;
    let files = files_json(&bbr(&server, &["pr", "diff", "7", "--json"]));
    let lines = files[0]["hunks"][0]["lines"].as_array().unwrap();
    let numbers: Vec<(Value, Value)> = lines
        .iter()
        .map(|l| (l["old_lineno"].clone(), l["new_lineno"].clone()))
        .collect();
    assert_eq!(
        numbers,
        vec![
            (json!(1), json!(1)),
            (json!(2), json!(2)),
            (json!(3), Value::Null),
            (Value::Null, json!(3)),
            (json!(4), json!(4)),
        ]
    );
}

// ---- non-UTF-8 file contents ----

/// A Latin-1 file: `caf\xe9` is not valid UTF-8.
const LATIN1_FILE: &[u8] = b"diff --git a/latin.txt b/latin.txt
--- a/latin.txt
+++ b/latin.txt
@@ -1 +1 @@
-caf\xe9
+caf\xe9s
";

async fn serve_bytes(route: &str, body: Vec<u8>) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn raw_diff_of_a_non_utf8_file_is_byte_exact_with_and_without_a_pathspec() {
    let body = [LATIN1_FILE, DOC_FILE.as_bytes()].concat();
    let server = serve_bytes("/repositories/ws/repo/pullrequests/7/diff", body.clone()).await;
    let out = bbr(&server, &["pr", "diff", "7", "--raw"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, body);
    let out = bbr(&server, &["pr", "diff", "7", "--raw", "--", "latin.txt"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, LATIN1_FILE);
}

#[tokio::test]
async fn non_utf8_diffs_still_render_and_report_json() {
    let server = serve_bytes(
        "/repositories/ws/repo/pullrequests/7/diff",
        LATIN1_FILE.to_vec(),
    )
    .await;
    let files = files_json(&bbr(&server, &["pr", "diff", "7", "--json"]));
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["new_path"], "latin.txt");
    let out = bbr(&server, &["pr", "diff", "7", "--no-pager"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout(&out).contains("latin.txt"));
}

#[tokio::test]
async fn piped_patch_is_byte_exact() {
    let patch: Vec<u8> = [
        b"From abc Mon Sep 17 00:00:00 2001\nSubject: [PATCH] x\n\n".as_slice(),
        LATIN1_FILE,
        b"line\r\n",
    ]
    .concat();
    let server = serve_bytes("/repositories/ws/repo/pullrequests/7/patch", patch.clone()).await;
    let out = bbr(&server, &["pr", "patch", "7"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, patch);
}

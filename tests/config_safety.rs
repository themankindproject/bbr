//! Configuration safety checks using throwaway homes and fake credentials.

use assert_cmd::Command;
use std::fs;
use tempfile::{tempdir, TempDir};

fn bbr(home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("bbr").unwrap();
    cmd.current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("APPDATA", home.path())
        .env("BITBUCKET_API_BASE", "http://127.0.0.1:9")
        .env("NO_COLOR", "1")
        .env_remove("BITBUCKET_USERNAME")
        .env_remove("BITBUCKET_TOKEN")
        .env_remove("BB_WORKSPACE")
        .env_remove("BB_SLUG");
    cmd
}

#[test]
fn credential_parse_errors_never_echo_file_contents() {
    let secret = "FAKE_SECRET_MUST_NOT_APPEAR";
    let cases = [
        // Syntax error: the parser's display includes the offending source line.
        format!("[default]\nusername = \"test\"\ntoken = \"{secret}\n"),
        // A semantic error on an inline table can echo the whole credential.
        format!("default = {{ username = 123, token = \"{secret}\" }}\n"),
        // Even Error::message() can contain input, e.g. duplicate key names.
        format!("[default]\nusername = \"test\"\n{secret} = 1\n{secret} = 2\n"),
    ];
    for raw in cases {
        let home = tempdir().unwrap();
        let dir = home.path().join("bbr");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("credentials.toml"), raw).unwrap();
        for json in [false, true] {
            let mut cmd = bbr(&home);
            cmd.args(["config", "show"]);
            if json {
                cmd.arg("--json");
            }
            let output = cmd.output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(
                !stderr.contains(secret),
                "credential content leaked to stderr"
            );
            assert!(stderr.contains("credentials.toml"));
            assert!(stderr.contains("line"), "retain a safe error location");
            if json {
                let error: serde_json::Value = serde_json::from_str(&stderr).unwrap();
                assert_eq!(error["error"]["kind"], "config");
                assert_eq!(error["error"]["exit_code"], 1);
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn config_save_replaces_file_without_truncating_existing_readers() {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    let home = tempdir().unwrap();
    let dir = home.path().join("bbr");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    let original =
        "[ui]\ntheme = \"dark\"\n\n[contexts.work]\nworkspace = \"team\"\nslug = \"repo\"\n";
    fs::write(&path, original).unwrap();
    let mut existing_reader = fs::File::open(&path).unwrap();

    bbr(&home)
        .args(["config", "set", "ui.theme", "light", "--json"])
        .assert()
        .success();

    let mut old_contents = String::new();
    existing_reader.read_to_string(&mut old_contents).unwrap();
    assert_eq!(
        old_contents, original,
        "saving must replace, not truncate, the live file"
    );
    let saved: toml::Value = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["ui"]["theme"].as_str(), Some("light"));
    assert_eq!(
        saved["contexts"]["work"]["workspace"].as_str(),
        Some("team")
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::read_dir(dir).unwrap().count(),
        1,
        "no temporary file remains"
    );
}

#[test]
fn config_save_failure_leaves_existing_directory_intact() {
    let home = tempdir().unwrap();
    let path = home.path().join("bbr/config.toml");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("keep"), "unchanged").unwrap();

    bbr(&home)
        .args(["config", "set", "ui.theme", "light", "--json"])
        .assert()
        .code(1);

    assert_eq!(fs::read_to_string(path.join("keep")).unwrap(), "unchanged");
}

#[test]
fn config_set_ui_theme_empty_resets_the_preference() {
    let home = tempdir().unwrap();
    bbr(&home)
        .args(["config", "set", "ui.theme", "dark"])
        .assert()
        .success();
    let path = home.path().join("bbr/config.toml");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("theme = \"dark\""), "{text}");

    bbr(&home)
        .args(["config", "set", "ui.theme", "", "--json"])
        .assert()
        .success();
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("theme ="), "theme must be cleared: {text}");
}

#[test]
fn config_set_preserves_unknown_keys() {
    let home = tempdir().unwrap();
    let dir = home.path().join("bbr");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    fs::write(
        &path,
        "[future]\nflag = true\n\n[contexts.work]\nworkspace = \"w\"\nretention_days = 30\n",
    )
    .unwrap();

    bbr(&home)
        .args(["config", "set", "ui.theme", "light"])
        .assert()
        .success();

    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("flag = true"), "unknown section lost: {text}");
    assert!(
        text.contains("retention_days = 30"),
        "unknown context key lost: {text}"
    );
    assert!(text.contains("theme = \"light\""), "{text}");
}

#[cfg(unix)]
#[test]
fn config_save_keeps_a_symlinked_config_file_a_symlink() {
    use std::os::unix::fs::symlink;

    let home = tempdir().unwrap();
    // A dotfiles checkout holds the real file; ~/.config/bbr/config.toml links to it.
    let dotfiles = home.path().join("dotfiles");
    fs::create_dir(&dotfiles).unwrap();
    let real = dotfiles.join("config.toml");
    fs::write(&real, "[ui]\ntheme = \"dark\"\n").unwrap();
    let dir = home.path().join("bbr");
    fs::create_dir(&dir).unwrap();
    let link = dir.join("config.toml");
    symlink(&real, &link).unwrap();

    bbr(&home)
        .args(["config", "set", "ui.theme", "light"])
        .assert()
        .success();

    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "config.toml must still be a symlink"
    );
    let saved: toml::Value = toml::from_str(&fs::read_to_string(&real).unwrap()).unwrap();
    assert_eq!(saved["ui"]["theme"].as_str(), Some("light"));
    assert_eq!(
        fs::read_dir(&dotfiles).unwrap().count(),
        1,
        "no temp file left"
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temp file left");
}

#[cfg(unix)]
#[test]
fn auth_setup_keeps_a_symlinked_credentials_file_a_symlink_and_private() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let home = tempdir().unwrap();
    let dotfiles = home.path().join("dotfiles");
    fs::create_dir(&dotfiles).unwrap();
    let real = dotfiles.join("credentials.toml");
    fs::write(
        &real,
        "[default]\nusername = \"old\"\ntoken = \"old-token\"\n",
    )
    .unwrap();
    let dir = home.path().join("bbr");
    fs::create_dir(&dir).unwrap();
    let link = dir.join("credentials.toml");
    symlink(&real, &link).unwrap();

    bbr(&home)
        .args(["auth", "setup", "--username", "new-user", "--token-stdin"])
        .write_stdin("new-token\n")
        .assert()
        .success();

    assert!(fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    let saved: toml::Value = toml::from_str(&fs::read_to_string(&real).unwrap()).unwrap();
    assert_eq!(saved["default"]["username"].as_str(), Some("new-user"));
    assert_eq!(saved["default"]["token"].as_str(), Some("new-token"));
    assert_eq!(
        fs::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn contexts_are_written_in_sorted_order() {
    let home = tempdir().unwrap();
    for name in ["zulu", "alpha", "mike"] {
        bbr(&home)
            .args(["context", "create", name, "--set-workspace", "ws"])
            .assert()
            .success();
    }
    let text = fs::read_to_string(home.path().join("bbr/config.toml")).unwrap();
    let alpha = text.find("[contexts.alpha]").unwrap();
    let mike = text.find("[contexts.mike]").unwrap();
    let zulu = text.find("[contexts.zulu]").unwrap();
    assert!(alpha < mike && mike < zulu, "{text}");
}

#[test]
fn config_set_workspace_stores_no_empty_username_and_show_reports_it_unset() {
    let home = tempdir().unwrap();
    bbr(&home)
        .args(["config", "set", "workspace", "my-ws"])
        .assert()
        .success();

    let creds = fs::read_to_string(home.path().join("bbr/credentials.toml")).unwrap();
    assert!(
        !creds.contains("username"),
        "no fabricated username: {creds}"
    );
    assert!(creds.contains("workspace = \"my-ws\""), "{creds}");

    let out = bbr(&home)
        .args(["config", "show", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let shown: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shown["workspace"], "my-ws");
    assert!(shown["username"].is_null(), "{shown}");
    assert_eq!(shown["has_token"], false);

    let human = bbr(&home).args(["config", "show"]).output().unwrap();
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("username:         (not set)"), "{text}");

    // The file written without a username is still a loadable credentials
    // file, and storing a login later keeps the workspace.
    bbr(&home)
        .args(["auth", "setup", "--username", "u", "--token-stdin"])
        .write_stdin("t\n")
        .assert()
        .success();
    let shown = bbr(&home)
        .args(["config", "show", "--json"])
        .output()
        .unwrap();
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["workspace"], "my-ws");
    assert_eq!(shown["username"], "u");
}

#[test]
fn config_path_json_reports_only_the_two_paths() {
    let home = tempdir().unwrap();
    let out = bbr(&home)
        .args(["config", "path", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let object = value.as_object().unwrap();
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["config_path", "credentials_path"], "{value}");
    assert!(value["config_path"]
        .as_str()
        .unwrap()
        .ends_with("config.toml"));
    assert!(value["credentials_path"]
        .as_str()
        .unwrap()
        .ends_with("credentials.toml"));
}

#[test]
fn invalid_config_input_is_a_usage_error() {
    let home = tempdir().unwrap();
    // Unknown key and bad theme are typos, not operational failures.
    bbr(&home)
        .args(["config", "set", "no.such.key", "x"])
        .assert()
        .code(64);
    bbr(&home)
        .args(["config", "set", "ui.theme", "neon"])
        .assert()
        .code(64);
    bbr(&home)
        .args(["config", "set", "workspace", "bad/slug"])
        .assert()
        .code(64);
    bbr(&home)
        .args(["schema", "no-such-model"])
        .assert()
        .code(64);
}

#[test]
fn context_name_and_lookup_errors_have_distinct_exit_codes() {
    let home = tempdir().unwrap();
    // An empty name would be saved as `active_context = ""` and break every command.
    bbr(&home)
        .args([
            "context",
            "create",
            "",
            "--set-workspace",
            "ws",
            "--set-active",
        ])
        .assert()
        .code(64);
    assert!(
        !home.path().join("bbr/config.toml").exists(),
        "nothing may be written for a rejected name"
    );
    bbr(&home)
        .args(["context", "create", "   ", "--set-workspace", "ws"])
        .assert()
        .code(64);

    bbr(&home)
        .args(["context", "use", "missing"])
        .assert()
        .code(3);
    bbr(&home)
        .args(["context", "delete", "missing", "--yes"])
        .assert()
        .code(3);

    bbr(&home)
        .args(["context", "create", "dup", "--set-workspace", "ws"])
        .assert()
        .success();
    bbr(&home)
        .args(["context", "create", "dup", "--set-workspace", "ws"])
        .assert()
        .code(64);
}

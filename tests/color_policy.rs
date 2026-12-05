//! `--color` / `--no-color` / `NO_COLOR` / `CLICOLOR_FORCE` precedence, checked on
//! piped output (the case a terminal-detecting library would get wrong).

use assert_cmd::Command;
use tempfile::{tempdir, TempDir};

fn bbr(home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("bbr").unwrap();
    cmd.current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("APPDATA", home.path())
        .env("BITBUCKET_API_BASE", "http://127.0.0.1:9")
        .env("GIT_CEILING_DIRECTORIES", home.path())
        .env_remove("BITBUCKET_USERNAME")
        .env_remove("BITBUCKET_TOKEN")
        .env_remove("BB_WORKSPACE")
        .env_remove("BB_SLUG")
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR")
        .env_remove("CLICOLOR_FORCE");
    cmd
}

fn has_escape(bytes: &[u8]) -> bool {
    bytes.contains(&0x1b)
}

/// `doctor` colors its heading, glyphs and status labels, and runs offline
/// when there are no credentials.
fn doctor_stdout(home: &TempDir, args: &[&str], envs: &[(&str, &str)]) -> Vec<u8> {
    let mut cmd = bbr(home);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.args(args).arg("doctor").output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[test]
fn color_always_colors_piped_output() {
    let home = tempdir().unwrap();
    let out = doctor_stdout(&home, &["--color", "always"], &[]);
    assert!(
        has_escape(&out),
        "no ESC in: {}",
        String::from_utf8_lossy(&out)
    );
}

#[test]
fn color_always_beats_no_color_env() {
    let home = tempdir().unwrap();
    let out = doctor_stdout(&home, &["--color", "always"], &[("NO_COLOR", "1")]);
    assert!(has_escape(&out), "the flag must win over NO_COLOR");
}

#[test]
fn color_always_colors_error_messages_too() {
    let home = tempdir().unwrap();
    let out = bbr(&home)
        .args(["--color", "always", "config", "set", "nope", "x"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert!(
        has_escape(&out.stderr),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn no_color_env_still_applies_without_a_flag() {
    let home = tempdir().unwrap();
    let out = doctor_stdout(&home, &[], &[("NO_COLOR", "1")]);
    assert!(!has_escape(&out));
    let out = doctor_stdout(&home, &[], &[]);
    assert!(!has_escape(&out), "piped output is plain by default");
}

#[test]
fn never_and_no_color_flags_beat_forcing_variables() {
    let home = tempdir().unwrap();
    let out = doctor_stdout(&home, &["--color", "never"], &[("CLICOLOR_FORCE", "1")]);
    assert!(!has_escape(&out), "--color never must beat CLICOLOR_FORCE");
    let out = doctor_stdout(&home, &["--no-color", "--color", "always"], &[]);
    assert!(!has_escape(&out), "--no-color wins over --color");
}

/// Remove SGR sequences, leaving what a person sees.
fn visible(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for n in chars.by_ref() {
                if n == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[test]
fn doctor_rows_line_up_the_same_with_and_without_color() {
    let home = tempdir().unwrap();
    let plain = doctor_stdout(&home, &["--color", "never"], &[]);
    let colored = doctor_stdout(&home, &["--color", "always"], &[]);
    assert_eq!(
        visible(&colored),
        String::from_utf8_lossy(&plain),
        "padding must be computed before coloring"
    );
}

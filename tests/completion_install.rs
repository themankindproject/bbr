//! `bbr completion --install` must only ever append to the user's shell rc
//! file: it may hold bytes that are not UTF-8, and a read error must never be
//! mistaken for an empty file.
//!
//! Unix-only: the scenarios install into POSIX shell rc files.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use tempfile::{tempdir, TempDir};

fn bbr(home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("bbr").unwrap();
    cmd.current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env("APPDATA", home.path())
        .env_remove("BITBUCKET_USERNAME")
        .env_remove("BITBUCKET_TOKEN");
    cmd
}

#[test]
fn install_appends_to_an_rc_file_that_is_not_utf8() {
    let home = tempdir().unwrap();
    let rc = home.path().join(".bashrc");
    let original: &[u8] = b"export PATH=$PATH:/opt/bin\n# caf\xe9 (latin-1)\nalias ll='ls -l'\n";
    fs::write(&rc, original).unwrap();

    bbr(&home)
        .args(["completion", "bash", "--install"])
        .assert()
        .success();

    let after = fs::read(&rc).unwrap();
    assert!(
        after.starts_with(original),
        "the rc file must keep its original bytes: {:?}",
        String::from_utf8_lossy(&after)
    );
    let tail = String::from_utf8_lossy(&after[original.len()..]).into_owned();
    assert!(tail.contains("bash-completion/completions/bbr"), "{tail}");
    assert!(home
        .path()
        .join(".local/share/bash-completion/completions/bbr")
        .is_file());

    // A second run changes nothing.
    bbr(&home)
        .args(["completion", "bash", "--install"])
        .assert()
        .success();
    assert_eq!(fs::read(&rc).unwrap(), after);
}

#[test]
fn install_refuses_to_touch_an_unreadable_rc_file() {
    let home = tempdir().unwrap();
    // A directory in place of .bashrc: reading fails with something other
    // than NotFound, so the command must fail and leave it alone.
    let rc = home.path().join(".bashrc");
    fs::create_dir(&rc).unwrap();

    bbr(&home)
        .args(["completion", "bash", "--install"])
        .assert()
        .code(1);
    assert!(rc.is_dir());
}

#[test]
fn zsh_install_reruns_compinit_after_extending_fpath() {
    let home = tempdir().unwrap();
    let rc = home.path().join(".zshrc");
    fs::write(&rc, "autoload -Uz compinit\ncompinit\n# end of user rc\n").unwrap();

    bbr(&home)
        .args(["completion", "zsh", "--install"])
        .assert()
        .success();

    let text = fs::read_to_string(&rc).unwrap();
    let appended = text.split_once("# end of user rc\n").unwrap().1;
    let fpath = appended.find("fpath=(").expect("fpath line appended");
    let compinit = appended.find("compinit").expect("compinit re-run appended");
    assert!(fpath < compinit, "{appended}");
    assert!(home.path().join(".zsh/completions/_bbr").is_file());
}

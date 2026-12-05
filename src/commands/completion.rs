//! `bbr completion [--install]` — emit or auto-wire shell completions.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use clap::CommandFactory;
use clap_complete::{generate, Shell};

use crate::cli::Cli;
use crate::error::{BitbucketError, Result};

pub fn install(shell: Option<Shell>) -> Result<()> {
    let shell = shell.unwrap_or_else(detect_shell);

    let (dir, filename, rc_block) = shell_paths(&shell)?;

    // Generate into memory first: `clap_complete::generate` panics on a write
    // error (and the release profile aborts on panic), so it must never be
    // handed a real file.
    let mut script: Vec<u8> = Vec::new();
    generate(shell, &mut Cli::command(), "bbr", &mut script);

    fs::create_dir_all(&dir)
        .map_err(|e| BitbucketError::Other(format!("creating {dir:?}: {e}")))?;

    let comp_path = dir.join(&filename);
    fs::write(&comp_path, &script)
        .map_err(|e| BitbucketError::Other(format!("writing {comp_path:?}: {e}")))?;

    println!("Wrote completion script to: {}", comp_path.display());

    if let Some((rc_rel, block)) = rc_block {
        let rc_path = dirs::home_dir()
            .ok_or_else(|| BitbucketError::Other("cannot determine $HOME".into()))?
            .join(rc_rel);
        if append_block_once(&rc_path, &block)? {
            println!("Added source line to: {}", rc_path.display());
        }
        println!("\nRestart your shell or run: source {}", rc_path.display());
    }

    Ok(())
}

/// Append `block` to the shell rc file at `path` unless it is already there.
///
/// The rc file belongs to the user and may hold anything (including bytes that
/// are not valid UTF-8), so it is never read as text and never rewritten: an
/// unreadable file aborts the install instead of being treated as empty (which
/// used to replace the whole file with the single source line), and the block
/// is appended in place. Returns `true` when the file was changed.
fn append_block_once(path: &Path, block: &str) -> Result<bool> {
    let existing = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            return Err(BitbucketError::Other(format!(
                "reading {}: {e}; leaving it unchanged",
                path.display()
            )))
        }
    };
    if contains_subslice(&existing, block.as_bytes()) {
        return Ok(false);
    }

    let mut addition: Vec<u8> = Vec::new();
    if !existing.is_empty() && !existing.ends_with(b"\n") {
        addition.push(b'\n');
    }
    addition.push(b'\n');
    addition.extend_from_slice(block.as_bytes());
    addition.push(b'\n');

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| BitbucketError::Other(format!("creating {}: {e}", parent.display())))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| BitbucketError::Other(format!("opening {}: {e}", path.display())))?;
    file.write_all(&addition)
        .map_err(|e| BitbucketError::Other(format!("writing {}: {e}", path.display())))?;
    Ok(true)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || haystack.windows(needle.len()).any(|w| w == needle)
}

pub fn detect_shell() -> Shell {
    let shell = std::env::var("SHELL").unwrap_or_default();
    if shell.ends_with("zsh") {
        Shell::Zsh
    } else if shell.ends_with("fish") {
        Shell::Fish
    } else if shell.ends_with("powershell") || shell.ends_with("pwsh") {
        Shell::PowerShell
    } else {
        Shell::Bash
    }
}

/// The rc file (relative to `$HOME`) and the text appended to it.
type RcLine = Option<(&'static str, String)>;

fn shell_paths(shell: &Shell) -> Result<(PathBuf, String, RcLine)> {
    let home =
        dirs::home_dir().ok_or_else(|| BitbucketError::Other("cannot determine $HOME".into()))?;

    match shell {
        Shell::Bash => {
            let dir = home.join(".local/share/bash-completion/completions");
            let filename = "bbr".to_string();
            let line = (
                ".bashrc",
                format!(r#"source "{}/{}""#, dir.display(), filename),
            );
            Ok((dir, filename, Some(line)))
        }
        Shell::Zsh => {
            let dir = home.join(".zsh/completions");
            let filename = "_bbr".to_string();
            // `fpath` is only scanned when `compinit` runs, so a lone `fpath=(…)`
            // appended after an existing `compinit` call does nothing. Run
            // `compinit` again after extending `fpath`: it notices the new
            // completion file and rebuilds its dump.
            let line = (
                ".zshrc",
                format!(
                    "fpath=({} $fpath)\nautoload -Uz compinit && compinit",
                    dir.display()
                ),
            );
            Ok((dir, filename, Some(line)))
        }
        Shell::Fish => {
            let dir = home.join(".config/fish/completions");
            let filename = "bbr.fish".to_string();
            let line = (
                ".config/fish/config.fish",
                format!("source {}/bbr.fish", dir.display()),
            );
            Ok((dir, filename, Some(line)))
        }
        Shell::PowerShell => {
            let (dir, rc_path) = if cfg!(windows) {
                (
                    home.join("Documents").join("PowerShell"),
                    "Documents/PowerShell/Microsoft.PowerShell_profile.ps1",
                )
            } else {
                (
                    home.join(".config/powershell"),
                    ".config/powershell/Microsoft.PowerShell_profile.ps1",
                )
            };
            let filename = "bbr.ps1".to_string();
            let line = Some((rc_path, format!(". \"{}/bbr.ps1\"", dir.display())));
            Ok((dir, filename, line))
        }
        _ => Err(BitbucketError::Other(format!("unsupported shell: {shell}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn append_keeps_existing_bytes_that_are_not_utf8() {
        let dir = tempdir().unwrap();
        let rc = dir.path().join(".bashrc");
        let original: &[u8] = b"export X=1\n# caf\xe9 latin-1 comment\n";
        fs::write(&rc, original).unwrap();

        assert!(append_block_once(&rc, "source \"/x/bbr\"").unwrap());

        let after = fs::read(&rc).unwrap();
        assert!(after.starts_with(original), "existing content must survive");
        assert!(after.ends_with(b"source \"/x/bbr\"\n"));
    }

    #[test]
    fn append_is_idempotent() {
        let dir = tempdir().unwrap();
        let rc = dir.path().join(".bashrc");
        assert!(append_block_once(&rc, "line one\nline two").unwrap());
        let once = fs::read(&rc).unwrap();
        assert!(!append_block_once(&rc, "line one\nline two").unwrap());
        assert_eq!(fs::read(&rc).unwrap(), once);
    }

    #[test]
    fn append_separates_from_a_final_line_without_newline() {
        let dir = tempdir().unwrap();
        let rc = dir.path().join(".zshrc");
        fs::write(&rc, "alias a=b").unwrap();
        append_block_once(&rc, "new").unwrap();
        assert_eq!(fs::read_to_string(&rc).unwrap(), "alias a=b\n\nnew\n");
    }

    #[test]
    fn append_aborts_on_read_errors_other_than_not_found() {
        let dir = tempdir().unwrap();
        // A directory cannot be read as a file: not NotFound, so nothing may
        // be created or replaced.
        let rc = dir.path().join("rc-is-a-directory");
        fs::create_dir(&rc).unwrap();
        assert!(append_block_once(&rc, "x").is_err());
        assert!(rc.is_dir());
    }

    #[test]
    fn zsh_block_reruns_compinit_after_extending_fpath() {
        let _guard = crate::test_support::env_lock();
        let (_, filename, rc) = shell_paths(&Shell::Zsh).unwrap();
        assert_eq!(filename, "_bbr");
        let (rc_file, block) = rc.unwrap();
        assert_eq!(rc_file, ".zshrc");
        let fpath = block.find("fpath=(").unwrap();
        let compinit = block.find("compinit").unwrap();
        assert!(fpath < compinit, "fpath must be set before compinit runs");
    }
}

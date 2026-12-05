//! `bbr commit` — commit metadata and build-status operations.

use serde::Serialize;

use crate::api::status::{BuildStatus, BuildStatusRequest};
use crate::cli::GlobalArgs;
use crate::commands::{client, make_formatter, make_spinner, resolve_repo, SpinnerGuard};
use crate::error::{BitbucketError, Result};

#[derive(Debug, Serialize)]
pub struct CommitStatusOut {
    pub commit: String,
    pub key: String,
    pub state: String,
    pub name: String,
    pub url: String,
    pub description: Option<String>,
    pub refname: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub async fn set_status(
    g: &GlobalArgs,
    commit: Option<&str>,
    key: &str,
    state: &str,
    name: Option<&str>,
    url: Option<&str>,
    description: Option<&str>,
    refname: Option<&str>,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let commit = match commit {
        Some(commit) if !commit.trim().is_empty() => commit.trim().to_string(),
        Some(_) => return Err(BitbucketError::Usage("commit must not be empty".into())),
        // The full SHA, and no branch required: CI checkouts are usually a
        // detached HEAD.
        None => crate::git::head_commit_full()?,
    };
    let req = BuildStatusRequest {
        key: key.to_string(),
        state: normalize_state(state)?,
        name: name.map(str::to_string),
        url: url.map(str::to_string),
        description: description.map(str::to_string),
        refname: refname.map(str::to_string),
    };
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Setting commit status...");
    let status = client
        .create_commit_status(&repo.workspace, &repo.slug, &commit, &req)
        .await?;
    spinner.finish();

    let out = status_out(&commit, &status);
    let human = format!(
        "Set status '{}' on {} to {}",
        out.key,
        short_commit(&out.commit),
        out.state
    );
    make_formatter(g).print(&out, &human)
}

fn normalize_state(state: &str) -> Result<String> {
    let normalized = state.trim().replace(['-', '_'], "").to_ascii_uppercase();
    match normalized.as_str() {
        "SUCCESSFUL" | "SUCCESS" | "PASSED" => Ok("SUCCESSFUL".into()),
        "FAILED" | "FAILURE" | "ERROR" => Ok("FAILED".into()),
        "INPROGRESS" | "RUNNING" | "PENDING" => Ok("INPROGRESS".into()),
        "STOPPED" | "CANCELLED" | "CANCELED" => Ok("STOPPED".into()),
        _ => Err(BitbucketError::Usage(
            "invalid --state (expected successful|failed|inprogress|stopped)".into(),
        )),
    }
}

fn status_out(commit: &str, status: &BuildStatus) -> CommitStatusOut {
    CommitStatusOut {
        commit: commit.to_string(),
        key: status.key.clone(),
        state: status.state.clone(),
        name: status.name.clone(),
        url: status.url.clone(),
        description: status.description.clone(),
        refname: status.refname.clone(),
    }
}

fn short_commit(commit: &str) -> &str {
    commit.get(..commit.len().min(12)).unwrap_or(commit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_status_state() {
        assert_eq!(normalize_state("successful").unwrap(), "SUCCESSFUL");
        assert_eq!(normalize_state("in-progress").unwrap(), "INPROGRESS");
        assert_eq!(normalize_state("cancelled").unwrap(), "STOPPED");
        assert!(normalize_state("unknown").is_err());
    }

    #[test]
    fn normalizes_status_state_aliases() {
        assert_eq!(normalize_state("success").unwrap(), "SUCCESSFUL");
        assert_eq!(normalize_state("passed").unwrap(), "SUCCESSFUL");
        assert_eq!(normalize_state("failure").unwrap(), "FAILED");
        assert_eq!(normalize_state("error").unwrap(), "FAILED");
        assert_eq!(normalize_state("running").unwrap(), "INPROGRESS");
        assert_eq!(normalize_state("pending").unwrap(), "INPROGRESS");
        assert_eq!(normalize_state("canceled").unwrap(), "STOPPED");
    }

    #[test]
    fn normalize_state_handles_whitespace_and_dashes() {
        assert_eq!(normalize_state(" in-progress ").unwrap(), "INPROGRESS");
        assert_eq!(normalize_state("in_progress").unwrap(), "INPROGRESS");
    }

    #[test]
    fn short_commit_truncates_to_twelve_chars() {
        assert_eq!(short_commit("abc123def456ghi"), "abc123def456");
    }

    #[test]
    fn short_commit_returns_unchanged_when_shorter() {
        assert_eq!(short_commit("abc"), "abc");
    }

    #[test]
    fn short_commit_handles_empty() {
        assert_eq!(short_commit(""), "");
    }

    #[test]
    fn status_out_serializes_correctly() {
        let status = BuildStatus {
            state: "SUCCESSFUL".into(),
            key: "ci/test".into(),
            name: "Test Suite".into(),
            url: "https://ci.example.com".into(),
            description: Some("All tests passed".into()),
            refname: Some("refs/heads/main".into()),
            created_on: None,
            updated_on: None,
        };
        let out = status_out("abc123", &status);
        let json = serde_json::to_value(&out).unwrap();
        assert_eq!(json["commit"], "abc123");
        assert_eq!(json["key"], "ci/test");
        assert_eq!(json["state"], "SUCCESSFUL");
        assert_eq!(json["name"], "Test Suite");
        assert_eq!(json["description"], "All tests passed");
        assert_eq!(json["refname"], "refs/heads/main");
    }

    #[test]
    fn commit_status_out_serializes_json() {
        let out = CommitStatusOut {
            commit: "abc".into(),
            key: "k".into(),
            state: "SUCCESSFUL".into(),
            name: "n".into(),
            url: "u".into(),
            description: None,
            refname: None,
        };
        let json = serde_json::to_value(&out).unwrap();
        assert_eq!(json["commit"], "abc");
        assert_eq!(json["key"], "k");
        assert!(json.get("description").unwrap().is_null());
    }
}

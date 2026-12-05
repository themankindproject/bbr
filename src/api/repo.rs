//! Repository metadata endpoints.

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::BitbucketClient;
use crate::error::Result;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repository {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub full_name: String,
    #[serde(default)]
    pub name: String,
    pub slug: String,
    #[serde(default)]
    pub scm: String,
    #[serde(default)]
    pub is_private: bool,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub created_on: Option<String>,
    #[serde(default)]
    pub updated_on: Option<String>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub links: super::pr::Links,
    #[serde(default)]
    pub owner: Option<super::pr::User>,
    #[serde(default)]
    pub mainbranch: Option<super::pr::Named>,
    /// Workspace the repository belongs to (present on repo objects).
    #[serde(default)]
    pub workspace: Option<WorkspaceRef>,
}

/// Minimal workspace reference embedded in repository objects.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceRef {
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Branch {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub target: Option<super::pr::CommitRef>,
    #[serde(default)]
    pub links: super::pr::Links,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tag {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub target: Option<super::pr::CommitRef>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub tagger: Option<CommitAuthor>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub links: super::pr::Links,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Commit {
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub links: super::pr::Links,
    #[serde(default)]
    pub author: Option<CommitAuthor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitAuthor {
    #[serde(default)]
    pub raw: String,
    #[serde(default)]
    pub user: Option<super::pr::User>,
}

impl BitbucketClient {
    /// `GET /repositories/{ws}/{slug}`
    pub async fn get_repo(&self, workspace: &str, slug: &str) -> Result<Repository> {
        let path = format!("/repositories/{workspace}/{slug}");
        self.send(reqwest::Method::GET, &path, None).await
    }

    /// `GET /repositories/{ws}/{slug}/refs/branches`, newest commit first.
    pub async fn list_branches(
        &self,
        workspace: &str,
        slug: &str,
        limit: u32,
    ) -> Result<Vec<Branch>> {
        let pagelen = limit.min(100);
        let path = format!(
            "/repositories/{workspace}/{slug}/refs/branches?pagelen={pagelen}&sort=-target.date"
        );
        self.fetch_paginated(&path, limit as usize).await
    }

    /// `GET /repositories/{ws}/{slug}/refs/tags`
    pub async fn list_tags(&self, workspace: &str, slug: &str, limit: u32) -> Result<Vec<Tag>> {
        let pagelen = limit.min(100);
        let path = format!(
            "/repositories/{workspace}/{slug}/refs/tags?pagelen={pagelen}&sort=-target.date"
        );
        self.fetch_paginated(&path, limit as usize).await
    }

    /// `GET /repositories/{ws}/{slug}/commits?pagelen=N[&include=branch]`
    ///
    /// With `branch`, only commits reachable from it are returned. Without it
    /// the API returns commits from all branches.
    pub async fn list_commits(
        &self,
        workspace: &str,
        slug: &str,
        branch: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Commit>> {
        let pagelen = limit.min(100);
        let mut path = format!("/repositories/{workspace}/{slug}/commits?pagelen={pagelen}");
        if let Some(b) = branch {
            path.push_str(&format!("&include={}", super::url_encode(b)));
        }
        self.fetch_paginated(&path, limit as usize).await
    }

    /// `GET /user` — verifies auth and returns the current user.
    pub async fn current_user(&self) -> Result<super::pr::User> {
        self.send(reqwest::Method::GET, "/user", None).await
    }

    /// `POST /repositories/{workspace}/{slug}` — create a new repository.
    ///
    /// `is_private` is always sent explicitly: the API default for an omitted
    /// value is a public repository.
    pub async fn create_repo(
        &self,
        workspace: &str,
        slug: &str,
        is_private: bool,
        description: Option<&str>,
        language: Option<&str>,
    ) -> Result<Repository> {
        let path = format!("/repositories/{workspace}/{slug}");
        let mut body = json!({
            "scm": "git",
            "is_private": is_private,
        });
        if let Some(d) = description {
            body["description"] = json!(d);
        }
        if let Some(l) = language {
            body["language"] = json!(l);
        }
        let raw = serde_json::to_string(&body)?;
        self.send(reqwest::Method::POST, &path, Some(&raw)).await
    }

    /// `DELETE /repositories/{ws}/{slug}/refs/branches/{name}` — delete a remote branch.
    pub async fn delete_branch(&self, workspace: &str, slug: &str, name: &str) -> Result<()> {
        let encoded = super::url_encode(name);
        let path = format!("/repositories/{workspace}/{slug}/refs/branches/{encoded}");
        let _: serde_json::Value = self.send(reqwest::Method::DELETE, &path, None).await?;
        Ok(())
    }

    /// `DELETE /repositories/{workspace}/{slug}` — delete a repository.
    pub async fn delete_repo(&self, workspace: &str, slug: &str) -> Result<()> {
        let path = format!("/repositories/{workspace}/{slug}");
        self.send_empty(reqwest::Method::DELETE, &path, None).await
    }

    /// `POST /repositories/{workspace}/{slug}/forks` — fork a repository.
    pub async fn fork_repo(
        &self,
        workspace: &str,
        slug: &str,
        name: Option<&str>,
        target_workspace: Option<&str>,
    ) -> Result<Repository> {
        let path = format!("/repositories/{workspace}/{slug}/forks");
        let mut body = json!({});
        if let Some(n) = name {
            body["name"] = json!(n);
        }
        if let Some(tw) = target_workspace {
            body["workspace"] = json!({"slug": tw});
        }
        let raw = serde_json::to_string(&body)?;
        self.send(reqwest::Method::POST, &path, Some(&raw)).await
    }

    /// `POST /repositories/{ws}/{slug}/refs/branches` — create a branch.
    pub async fn create_branch(
        &self,
        workspace: &str,
        slug: &str,
        name: &str,
        target_hash: &str,
    ) -> Result<Branch> {
        let path = format!("/repositories/{workspace}/{slug}/refs/branches");
        let body = json!({"name": name, "target": {"hash": target_hash}});
        let raw = serde_json::to_string(&body)?;
        self.send(reqwest::Method::POST, &path, Some(&raw)).await
    }

    /// `POST /repositories/{ws}/{slug}/refs/tags` — create a tag.
    pub async fn create_tag(
        &self,
        workspace: &str,
        slug: &str,
        name: &str,
        target_hash: &str,
        message: Option<&str>,
    ) -> Result<Tag> {
        let path = format!("/repositories/{workspace}/{slug}/refs/tags");
        let mut body = json!({"name": name, "target": {"hash": target_hash}});
        if let Some(m) = message {
            body["message"] = json!(m);
        }
        let raw = serde_json::to_string(&body)?;
        self.send(reqwest::Method::POST, &path, Some(&raw)).await
    }

    /// `GET /repositories/{workspace}` — list repositories in a workspace.
    pub async fn list_repos(&self, workspace: &str, limit: u32) -> Result<Vec<Repository>> {
        let pagelen = limit.min(100);
        let path = format!("/repositories/{workspace}?pagelen={pagelen}&sort=-updated_on");
        self.fetch_paginated(&path, limit as usize).await
    }

    /// `GET /repositories/{ws}/{slug}/branch-restrictions` — list branch restrictions.
    pub async fn list_branch_restrictions(
        &self,
        workspace: &str,
        slug: &str,
    ) -> Result<Vec<BranchRestriction>> {
        let path = format!("/repositories/{workspace}/{slug}/branch-restrictions?pagelen=100");
        self.fetch_all_pages(&path, usize::MAX).await
    }

    /// `GET /repositories/{ws}/{slug}/default-reviewers` — list default reviewers.
    pub async fn list_default_reviewers(
        &self,
        workspace: &str,
        slug: &str,
    ) -> Result<Vec<DefaultReviewer>> {
        let path = format!("/repositories/{workspace}/{slug}/default-reviewers?pagelen=100");
        self.fetch_all_pages(&path, usize::MAX).await
    }

    /// `PUT /repositories/{ws}/{slug}/default-reviewers/{user}` — add a default reviewer.
    ///
    /// `user` is a braced account UUID (see [`Self::resolve_user_uuid`]).
    pub async fn add_default_reviewer(
        &self,
        workspace: &str,
        slug: &str,
        user: &str,
    ) -> Result<()> {
        let target = super::url_encode(user.trim());
        let path = format!("/repositories/{workspace}/{slug}/default-reviewers/{target}");
        self.send_empty(reqwest::Method::PUT, &path, None).await
    }

    /// `DELETE /repositories/{ws}/{slug}/default-reviewers/{user}` — remove a default reviewer.
    pub async fn remove_default_reviewer(
        &self,
        workspace: &str,
        slug: &str,
        user: &str,
    ) -> Result<()> {
        let target = super::url_encode(user.trim());
        let path = format!("/repositories/{workspace}/{slug}/default-reviewers/{target}");
        self.send_empty(reqwest::Method::DELETE, &path, None).await
    }

    /// `GET /users/{selected_user}` — look up a user by braced UUID or Atlassian
    /// account id (Bitbucket no longer accepts usernames here).
    pub async fn get_user(&self, selected_user: &str) -> Result<super::pr::User> {
        let encoded = super::url_encode(selected_user.trim());
        self.send(reqwest::Method::GET, &format!("/users/{encoded}"), None)
            .await
    }

    /// Resolve an account identifier to a braced Bitbucket account UUID.
    ///
    /// Accepts a UUID (8-4-4-4-12 hex, with or without braces; no request is
    /// made) or an Atlassian account id such as `557058:f58131cb-...`, which
    /// is looked up via `GET /users/{account_id}`. Bitbucket no longer resolves
    /// plain usernames, so those are rejected before any request is sent.
    pub async fn resolve_user_uuid(&self, user: &str) -> Result<String> {
        let trimmed = user.trim();
        if trimmed.is_empty() {
            return Err(crate::error::BitbucketError::Usage(
                "user identifier must not be empty".into(),
            ));
        }
        if is_uuid(trimmed) {
            return Ok(super::pipeline::ensure_uuid_braces(trimmed));
        }
        if !looks_like_account_id(trimmed) {
            return Err(crate::error::BitbucketError::Usage(format!(
                "'{trimmed}' is not an account UUID or Atlassian account id. {USER_ID_HELP}"
            )));
        }
        // Account ids are passed as-is; only UUIDs are wrapped in braces.
        let resolved = self.get_user(trimmed).await.map_err(|e| match e {
            crate::error::BitbucketError::NotFound(msg) => crate::error::BitbucketError::NotFound(
                format!("{msg}\n  no Bitbucket account matches '{trimmed}'. {USER_ID_HELP}"),
            ),
            other => other,
        })?;
        resolved.uuid.ok_or_else(|| {
            crate::error::BitbucketError::Other(format!(
                "user '{trimmed}' has no UUID in the Bitbucket response"
            ))
        })
    }

    /// `GET /repositories/{ws}/{slug}/permissions-config/users` — list user permissions.
    pub async fn list_user_permissions(
        &self,
        workspace: &str,
        slug: &str,
    ) -> Result<Vec<PermissionEntry>> {
        let path = format!("/repositories/{workspace}/{slug}/permissions-config/users?pagelen=100");
        self.fetch_all_pages(&path, usize::MAX).await
    }

    /// `GET /repositories/{ws}/{slug}/permissions-config/groups` — list group permissions.
    pub async fn list_group_permissions(
        &self,
        workspace: &str,
        slug: &str,
    ) -> Result<Vec<PermissionEntry>> {
        let path =
            format!("/repositories/{workspace}/{slug}/permissions-config/groups?pagelen=100");
        self.fetch_all_pages(&path, usize::MAX).await
    }
}

/// Whether `s` is a UUID: 8-4-4-4-12 hex digits, optionally wrapped in braces.
pub(crate) fn is_uuid(s: &str) -> bool {
    let inner = match (s.strip_prefix('{'), s.ends_with('}')) {
        (Some(rest), true) => &rest[..rest.len() - 1],
        (None, false) => s,
        _ => return false,
    };
    let groups: Vec<&str> = inner.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8usize, 4, 4, 4, 12])
            .all(|(g, len)| g.len() == len && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether `s` plausibly is an Atlassian account id: the `<prefix>:<id>` form
/// (anything with an inner colon), or a long opaque id such as
/// `5b10ac8d82e05b22cc7d4ef5` (20+ alphanumerics starting with a digit).
/// Plain usernames never match; the API still has the final say.
fn looks_like_account_id(s: &str) -> bool {
    if s.contains(':') {
        return !s.starts_with(':') && !s.ends_with(':');
    }
    s.len() >= 20
        && s.starts_with(|c: char| c.is_ascii_digit())
        && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Guidance shared by every "this is not a usable user identifier" error.
const USER_ID_HELP: &str = "Bitbucket no longer resolves usernames; pass the account UUID \
     ({xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}) or the Atlassian account id \
     (e.g. 557058:f58131cb-b67d-43c7-b30d-6b58d40bd077)";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchRestriction {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub value: Option<serde_json::Value>,
    #[serde(default)]
    pub branch_match_kind: String,
    #[serde(default)]
    pub pattern: Option<String>,
    /// Branching-model branch type (`production`, `development`, `feature`, …).
    /// Only meaningful when `branch_match_kind` is `branching_model`, where
    /// `pattern` is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefaultReviewer {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub user: Option<super::pr::User>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionEntry {
    #[serde(default)]
    pub r#type: String,
    #[serde(default)]
    pub permission: String,
    #[serde(default)]
    pub user: Option<super::pr::User>,
    #[serde(default)]
    pub group: Option<GroupInfo>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// A permission group (`name`, `slug` and `full_slug` per the Bitbucket spec).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GroupInfo {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub full_slug: Option<String>,
}

impl GroupInfo {
    /// Human-readable label: the group name, falling back to its slug.
    pub fn label(&self) -> Option<&str> {
        [
            self.name.as_deref(),
            Some(self.slug.as_str()),
            self.full_slug.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_deserializes_minimal() {
        let json = serde_json::json!({ "slug": "my-repo" });
        let repo: Repository = serde_json::from_value(json).unwrap();
        assert_eq!(repo.slug, "my-repo");
        assert_eq!(repo.name, "");
        assert!(repo.links.html.href.is_none());
    }

    #[test]
    fn repository_deserializes_full() {
        let json = serde_json::json!({
            "slug": "bvrm",
            "full_name": "ws/bvrm",
            "name": "bvrm",
            "scm": "git",
            "is_private": true,
            "language": "Rust",
            "description": "A repo",
            "mainbranch": { "name": "main" }
        });
        let repo: Repository = serde_json::from_value(json).unwrap();
        assert_eq!(repo.slug, "bvrm");
        assert_eq!(
            repo.mainbranch.as_ref().map(|b| &b.name),
            Some(&"main".into())
        );
    }

    #[test]
    fn branch_deserializes() {
        let json = serde_json::json!({
            "name": "feature-x",
            "target": { "hash": "abc123" }
        });
        let branch: Branch = serde_json::from_value(json).unwrap();
        assert_eq!(branch.name, "feature-x");
        assert_eq!(
            branch.target.as_ref().map(|t| &t.hash),
            Some(&"abc123".into())
        );
    }

    #[test]
    fn uuids_are_detected_precisely() {
        for good in [
            "{11111111-2222-3333-4444-555555555555}",
            "11111111-2222-3333-4444-555555555555",
            "{AAAAAAAA-bbbb-CCCC-dddd-EEEEEEEEEEEE}",
        ] {
            assert!(is_uuid(good), "{good}");
        }
        for bad in [
            "557058:f58131cb-b67d-43c7-b30d-6b58d40bd077",
            "{11111111-2222-3333-4444-555555555555",
            "11111111-2222-3333-4444-555555555555}",
            "{11111111-2222-3333-4444-55555555555}",
            "{11111111-2222-3333-4444-55555555555g}",
            "this-is-a-long-name-with-dashes-in-it-x",
            "alice",
            "",
        ] {
            assert!(!is_uuid(bad), "{bad}");
        }
    }

    #[test]
    fn account_ids_are_told_apart_from_usernames() {
        for id in [
            "557058:f58131cb-b67d-43c7-b30d-6b58d40bd077",
            "5b10ac8d82e05b22cc7d4ef5",
            "712020:abc",
        ] {
            assert!(looks_like_account_id(id), "{id}");
        }
        for name in [
            "alice",
            "bravo1goingdark",
            "john.smith",
            "a-long-user-name-with-dashes-in-it-0123456789",
            "alexandriaworthington",
            ":",
            "a:",
            ":b",
            "",
        ] {
            assert!(!looks_like_account_id(name), "{name}");
        }
    }

    #[test]
    fn group_label_prefers_name_then_slug() {
        let group = |name: Option<&str>, slug: &str, full: Option<&str>| GroupInfo {
            name: name.map(Into::into),
            slug: slug.into(),
            full_slug: full.map(Into::into),
        };
        assert_eq!(
            group(Some("Developers"), "developers", None).label(),
            Some("Developers")
        );
        assert_eq!(group(None, "developers", None).label(), Some("developers"));
        assert_eq!(
            group(Some(" "), "", Some("ws:devs")).label(),
            Some("ws:devs")
        );
        assert_eq!(group(None, "", None).label(), None);
    }

    #[test]
    fn group_permission_deserializes_spec_fields() {
        let entry: PermissionEntry = serde_json::from_value(serde_json::json!({
            "type": "repository_group_permission",
            "permission": "write",
            "group": {"name": "Developers", "slug": "developers", "full_slug": "ws:developers"}
        }))
        .unwrap();
        let group = entry.group.unwrap();
        assert_eq!(group.label(), Some("Developers"));
        assert_eq!(group.full_slug.as_deref(), Some("ws:developers"));
    }

    #[test]
    fn tag_deserializes() {
        let json = serde_json::json!({
            "name": "v1.0.0",
            "target": { "hash": "def456" },
            "message": "Release"
        });
        let tag: Tag = serde_json::from_value(json).unwrap();
        assert_eq!(tag.name, "v1.0.0");
        assert_eq!(tag.target.as_ref().map(|t| t.hash.as_str()), Some("def456"));
    }
}

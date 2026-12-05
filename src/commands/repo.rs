//! `bbr repo` — info, branches, commits.

use serde::Serialize;

use crate::cli::GlobalArgs;
use crate::commands::{
    aborted, client, confirm_destructive, current_head, current_repo, make_formatter, make_spinner,
    resolve_repo, resolve_workspace, table_or_empty, truncate, SpinnerGuard,
};
use crate::error::{BitbucketError, Result};
use crate::output::table::Table;

#[derive(Debug, Serialize)]
pub struct RepoInfoOut {
    pub workspace: String,
    pub slug: String,
    pub full_name: String,
    pub scm: String,
    pub private: bool,
    pub language: String,
    pub description: Option<String>,
    pub web_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct BranchOut {
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct TagOut {
    pub name: String,
    pub target: Option<String>,
    pub date: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CommitOut {
    pub hash: String,
    pub message: String,
    pub author: Option<String>,
    pub date: Option<String>,
}

pub async fn info(g: &GlobalArgs) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let info = client.get_repo(&repo.workspace, &repo.slug).await?;

    let out = RepoInfoOut {
        workspace: repo.workspace.clone(),
        slug: repo.slug.clone(),
        full_name: info.full_name.clone(),
        scm: info.scm.clone(),
        private: info.is_private,
        language: info.language.clone(),
        description: info.description.clone(),
        web_url: info.links.html.href.clone(),
    };

    let fmt = make_formatter(g);
    let theme = crate::output::theme::Theme::current();
    let mut human = format!(
        "{}{}\n{}{}\n{}{}\n{}{}\n{}{}\n{}{}\n{}{}",
        theme.label("workspace:"),
        out.workspace,
        theme.label("slug:     "),
        out.slug,
        theme.label("full name:"),
        out.full_name,
        theme.label("scm:      "),
        out.scm,
        theme.label("private:  "),
        out.private,
        theme.label("language: "),
        out.language,
        theme.label("url:      "),
        out.web_url.as_deref().unwrap_or("-"),
    );
    if let Some(desc) = &out.description {
        human.push_str(&format!("\n{}{desc}", theme.label("desc:     ")));
    }
    fmt.print(&out, &human)
}

pub async fn list_branches(g: &GlobalArgs, limit: u32) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching branches...");
    let values = client
        .list_branches(&repo.workspace, &repo.slug, limit)
        .await?;
    spinner.finish();

    let branches: Vec<BranchOut> = values
        .iter()
        .map(|b| BranchOut {
            name: b.name.clone(),
        })
        .collect();

    let fmt = make_formatter(g);
    let mut table = Table::new().headers(["Branch"]);
    for b in &branches {
        table = table.add_row([b.name.clone()]);
    }
    let human = table_or_empty(branches.len(), "No branches found.", table.render());
    fmt.print(&branches, &human)
}

pub async fn list_tags(g: &GlobalArgs, limit: u32) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching tags...");
    let values = client.list_tags(&repo.workspace, &repo.slug, limit).await?;
    spinner.finish();

    let tags: Vec<TagOut> = values
        .iter()
        .map(|t| TagOut {
            name: t.name.clone(),
            target: t.target.as_ref().map(|c| c.hash.clone()),
            date: t.date.clone(),
        })
        .collect();

    let fmt = make_formatter(g);
    let mut table = Table::new().headers(["Tag", "Target", "Date"]);
    for t in &tags {
        table = table.add_row([
            t.name.clone(),
            t.target
                .as_deref()
                .map(|hash| truncate(hash, 12))
                .unwrap_or_else(|| "-".into()),
            t.date.clone().unwrap_or_else(|| "-".into()),
        ]);
    }
    let human = table_or_empty(tags.len(), "No tags found.", table.render());
    fmt.print(&tags, &human)
}

/// Branch whose commits `repo commits` lists.
///
/// An explicit `--branch` always wins. Otherwise the checked-out git branch is
/// used, but only when the target repository *is* the local checkout (a
/// `--workspace`/`--slug` override pointing elsewhere has unrelated branches).
/// With no usable branch (detached HEAD, not in a checkout, other repo) this is
/// `None` and the API returns commits from all branches.
fn commits_branch(
    explicit: Option<&str>,
    target: &crate::git::RepoIdentity,
    local_repo: Option<crate::git::RepoIdentity>,
    local_branch: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if let Some(branch) = explicit {
        return Some(branch.to_string());
    }
    if local_repo.as_ref() == Some(target) {
        return local_branch();
    }
    None
}

pub async fn list_commits(g: &GlobalArgs, explicit_branch: Option<&str>, limit: u32) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let branch = commits_branch(explicit_branch, &repo, current_repo().ok(), || {
        current_head().ok().map(|h| h.branch)
    });
    // The branch came from the local checkout, not from `--branch`.
    let defaulted = explicit_branch.is_none() && branch.is_some();

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching commits...");
    let commits: Vec<CommitOut> = client
        .list_commits(&repo.workspace, &repo.slug, branch.as_deref(), limit)
        .await
        .map_err(|e| match (e, branch.as_deref()) {
            (BitbucketError::NotFound(msg), Some(b)) if defaulted => {
                BitbucketError::NotFound(format!(
                    "{msg}\n  the current git branch '{b}' may not exist on the remote; \
                     pass --branch <name>"
                ))
            }
            (e, _) => e,
        })?
        .into_iter()
        .map(|c| CommitOut {
            hash: c.hash,
            message: first_line(&c.message),
            author: c.author.map(|a| a.raw),
            date: c.date,
        })
        .collect();
    spinner.finish();

    let fmt = make_formatter(g);
    let mut table = Table::new().headers(["Hash", "Date", "Author", "Message"]);
    for c in &commits {
        table = table.add_row([
            truncate(&c.hash, 10),
            c.date.as_deref().unwrap_or("-").to_string(),
            c.author.as_deref().unwrap_or("-").to_string(),
            c.message.clone(),
        ]);
    }
    let human = table_or_empty(commits.len(), "No commits found.", table.render());
    fmt.print(&commits, &human)
}

/// Message for the removed `--enable-issues` flag of `repo create`.
const ENABLE_ISSUES_REMOVED: &str = "--enable-issues is no longer supported: Bitbucket Cloud \
     removed its issue tracker (UI and API) on 2026-08-20; track issues in Jira instead. \
     Re-run without the flag.";

pub async fn create(
    g: &GlobalArgs,
    slug: &str,
    is_private: bool,
    description: Option<&str>,
    language: Option<&str>,
    enable_issues: bool,
) -> Result<()> {
    crate::git::validate_repo_segment("repository slug", slug)?;
    // The tracker no longer exists, so the request cannot be honored: refuse
    // before creating anything rather than silently dropping it.
    if enable_issues {
        return Err(BitbucketError::Usage(ENABLE_ISSUES_REMOVED.into()));
    }
    // Only the workspace is needed; the target repository does not exist yet.
    let ws = resolve_workspace(g)?;
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Creating repository...");
    let repo = client
        .create_repo(&ws, slug, is_private, description, language)
        .await?;
    spinner.finish();

    let out = RepoInfoOut {
        workspace: ws,
        slug: slug.to_string(),
        full_name: repo.full_name,
        scm: repo.scm,
        private: repo.is_private,
        language: repo.language,
        description: repo.description,
        web_url: repo.links.html.href,
    };

    let fmt = make_formatter(g);
    let human = format!(
        "Created repository {}/{} ({})\nprivate: {}\nlanguage: {}\nurl:       {}",
        out.workspace,
        out.slug,
        out.scm,
        out.private,
        out.language,
        out.web_url.as_deref().unwrap_or("-"),
    );
    fmt.print(&out, &human)
}

pub async fn delete(g: &GlobalArgs, slug: &str, yes: bool) -> Result<()> {
    crate::git::validate_repo_segment("repository slug", slug)?;
    let ws = resolve_workspace(g)?;
    let client = client(g)?;

    if !confirm_destructive(
        g,
        yes,
        &format!("Delete {ws}/{slug} — this is permanent and cannot be undone"),
    )
    .await?
    {
        return aborted();
    }

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message(format!("Deleting {ws}/{slug}..."));
    client.delete_repo(&ws, slug).await?;
    spinner.finish();

    let out = serde_json::json!({"deleted": true, "workspace": ws, "slug": slug});
    let human = format!("Deleted {ws}/{slug}");
    make_formatter(g).print(&out, &human)
}

pub async fn fork(
    g: &GlobalArgs,
    slug: Option<&str>,
    name: Option<&str>,
    workspace: Option<&str>,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let slug = slug.unwrap_or(&repo.slug);
    crate::git::validate_repo_segment("repository slug", slug)?;
    if let Some(target) = workspace {
        crate::git::validate_repo_segment("target workspace", target)?;
    }
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message(format!("Forking {slug}..."));
    let forked = client
        .fork_repo(&repo.workspace, slug, name, workspace)
        .await?;
    spinner.finish();

    // Prefer the API's workspace field; fall back to parsing full_name.
    let fork_workspace = forked
        .workspace
        .as_ref()
        .map(|w| w.slug.clone())
        .unwrap_or_else(|| forked.full_name.split('/').next().unwrap_or("").to_string());
    let out = serde_json::json!({
        "workspace": fork_workspace,
        "slug": forked.slug,
        "full_name": forked.full_name,
        "url": forked.links.html.href,
    });
    let human = format!(
        "Forked to {} ({})",
        forked.full_name,
        forked.links.html.href.as_deref().unwrap_or("-")
    );
    make_formatter(g).print(&out, &human)
}

pub async fn create_branch(g: &GlobalArgs, name: &str, from: Option<&str>) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;

    let target_hash = match from {
        Some(h) => h.to_string(),
        None => crate::git::current_commit()?,
    };

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message(format!("Creating branch {name}..."));
    let branch = client
        .create_branch(&repo.workspace, &repo.slug, name, &target_hash)
        .await?;
    spinner.finish();

    let out = serde_json::json!({
        "name": branch.name,
        "target": branch.target.as_ref().map(|t| &t.hash),
    });
    let human = format!(
        "Created branch {} at {}",
        branch.name,
        branch
            .target
            .as_ref()
            .map(|t| t.hash.as_str())
            .unwrap_or("?")
    );
    make_formatter(g).print(&out, &human)
}

pub async fn create_tag(
    g: &GlobalArgs,
    name: &str,
    target: Option<&str>,
    message: Option<&str>,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;

    let target_hash = match target {
        Some(h) => h.to_string(),
        None => crate::git::current_commit()?,
    };

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message(format!("Creating tag {name}..."));
    let tag = client
        .create_tag(&repo.workspace, &repo.slug, name, &target_hash, message)
        .await?;
    spinner.finish();

    let out = serde_json::json!({
        "name": tag.name,
        "target": tag.target.as_ref().map(|t| &t.hash),
        "message": tag.message,
    });
    let human = format!(
        "Created tag {} at {}",
        tag.name,
        tag.target.as_ref().map(|t| t.hash.as_str()).unwrap_or("?")
    );
    make_formatter(g).print(&out, &human)
}

pub async fn permissions(g: &GlobalArgs) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching permissions...");
    let (users, groups) = tokio::join!(
        client.list_user_permissions(&repo.workspace, &repo.slug),
        client.list_group_permissions(&repo.workspace, &repo.slug),
    );
    // Propagate failures: an empty permission table is indistinguishable
    // from "nobody has access" and is a dangerous false negative.
    let users = users?;
    let groups = groups?;
    spinner.finish();

    let out = serde_json::json!({
        "workspace": repo.workspace,
        "slug": repo.slug,
        "users": users,
        "groups": groups,
    });

    let theme = crate::output::theme::Theme::current();
    let mut human = String::new();
    human.push_str(&format!(
        "{} {}/{}\n",
        theme.bullet(),
        repo.workspace,
        repo.slug
    ));
    human.push_str(&format!("{}\n", theme.separator()));

    let mut table = Table::new().headers(["Type", "Name", "Permission"]);
    for u in &users {
        let name = u
            .display_name
            .as_deref()
            .or_else(|| u.user.as_ref().map(|u| u.display_name.as_str()))
            .unwrap_or("unknown");
        table = table.add_row(["User".into(), name.to_string(), u.permission.clone()]);
    }
    for g in &groups {
        // Groups carry `name`, `slug` and `full_slug` (no `display_name`).
        let name = g
            .group
            .as_ref()
            .and_then(|grp| grp.label())
            .or(g.slug.as_deref().filter(|s| !s.trim().is_empty()))
            .unwrap_or("unknown");
        table = table.add_row(["Group".into(), name.to_string(), g.permission.clone()]);
    }
    human.push_str(&table.render());

    make_formatter(g).print(&out, &human)
}

pub async fn list_default_reviewers(g: &GlobalArgs) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching default reviewers...");
    let reviewers = client
        .list_default_reviewers(&repo.workspace, &repo.slug)
        .await?;
    spinner.finish();

    let out: Vec<serde_json::Value> = reviewers
        .iter()
        .map(|r| {
            serde_json::json!({
                "display_name": r.user.as_ref().map(|u| &u.display_name),
                "uuid": r.user.as_ref().and_then(|u| u.uuid.as_ref()),
                "nickname": r.user.as_ref().and_then(|u| u.nickname.as_ref()),
            })
        })
        .collect();

    let mut table = Table::new().headers(["Name", "Nickname", "UUID"]);
    for r in &reviewers {
        let u = r.user.as_ref();
        table = table.add_row([
            u.map(|u| u.display_name.as_str())
                .unwrap_or("-")
                .to_string(),
            u.and_then(|u| u.nickname.as_deref())
                .unwrap_or("-")
                .to_string(),
            u.and_then(|u| u.uuid.as_deref())
                .map(|id| truncate(id, 40))
                .unwrap_or_else(|| "-".into()),
        ]);
    }
    let human = table_or_empty(
        out.len(),
        "No default reviewers configured.",
        table.render(),
    );
    make_formatter(g).print(&out, &human)
}

pub async fn add_default_reviewer(g: &GlobalArgs, user: &str) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Resolving user...");
    let uuid = client.resolve_user_uuid(user).await?;
    spinner.set_message("Adding default reviewer...");
    client
        .add_default_reviewer(&repo.workspace, &repo.slug, &uuid)
        .await?;
    spinner.finish();
    let out = serde_json::json!({
        "action": "added",
        "user": user,
        "uuid": uuid,
    });
    make_formatter(g).print(&out, &format!("Added {user} as a default reviewer"))
}

pub async fn remove_default_reviewer(g: &GlobalArgs, user: &str, yes: bool) -> Result<()> {
    if !confirm_destructive(g, yes, &format!("Remove {user} from default reviewers?")).await? {
        return aborted();
    }
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Resolving user...");
    let uuid = client.resolve_user_uuid(user).await?;
    spinner.set_message("Removing default reviewer...");
    client
        .remove_default_reviewer(&repo.workspace, &repo.slug, &uuid)
        .await?;
    spinner.finish();
    let out = serde_json::json!({
        "action": "removed",
        "user": user,
        "uuid": uuid,
    });
    make_formatter(g).print(&out, &format!("Removed {user} from default reviewers"))
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_uses_scm_field_not_scim() {
        let out = RepoInfoOut {
            workspace: "w".into(),
            slug: "s".into(),
            full_name: "w/s".into(),
            scm: "git".into(),
            private: true,
            language: "rust".into(),
            description: None,
            web_url: None,
        };
        let json = serde_json::to_value(out).unwrap();
        assert_eq!(json.get("scm").and_then(|v| v.as_str()), Some("git"));
        assert!(json.get("scim").is_none());
    }

    #[test]
    fn branch_out_serializes() {
        let out = BranchOut {
            name: "feature".into(),
        };
        let json = serde_json::to_value(out).unwrap();
        assert_eq!(json["name"], "feature");
    }

    #[test]
    fn tag_out_serializes() {
        let out = TagOut {
            name: "v1.0".into(),
            target: Some("abc123".into()),
            date: Some("2024-01-01".into()),
        };
        let json = serde_json::to_value(out).unwrap();
        assert_eq!(json["name"], "v1.0");
        assert_eq!(json["target"], "abc123");
    }

    #[test]
    fn tag_out_serializes_with_null_optionals() {
        let out = TagOut {
            name: "v1.0".into(),
            target: None,
            date: None,
        };
        let json = serde_json::to_value(out).unwrap();
        assert!(json.get("target").unwrap().is_null());
        assert!(json.get("date").unwrap().is_null());
    }

    #[test]
    fn commit_out_serializes() {
        let out = CommitOut {
            hash: "abc123".into(),
            message: "fix bug".into(),
            author: Some("Alice".into()),
            date: Some("2024-01-01".into()),
        };
        let json = serde_json::to_value(out).unwrap();
        assert_eq!(json["hash"], "abc123");
        assert_eq!(json["message"], "fix bug");
    }

    fn id(workspace: &str, slug: &str) -> crate::git::RepoIdentity {
        crate::git::RepoIdentity {
            workspace: workspace.into(),
            slug: slug.into(),
        }
    }

    #[test]
    fn commits_default_to_the_checked_out_branch_of_the_target_repo() {
        let target = id("ws", "repo");
        // Explicit --branch always wins, without consulting git.
        assert_eq!(
            commits_branch(Some("main"), &target, None, || unreachable!()),
            Some("main".into())
        );
        // Target is the local checkout: use its current branch.
        assert_eq!(
            commits_branch(None, &target, Some(id("ws", "repo")), || Some(
                "feat/x".into()
            )),
            Some("feat/x".into())
        );
        // Detached HEAD: nothing to default to (all branches).
        assert_eq!(
            commits_branch(None, &target, Some(id("ws", "repo")), || None),
            None
        );
        // Target is another repo, or there is no checkout: all branches.
        assert_eq!(
            commits_branch(None, &target, Some(id("ws", "other")), || unreachable!()),
            None
        );
        assert_eq!(commits_branch(None, &target, None, || unreachable!()), None);
    }

    #[test]
    fn first_line_extracts_first_line() {
        assert_eq!(first_line("hello\nworld"), "hello");
    }

    #[test]
    fn first_line_handles_empty() {
        assert_eq!(first_line(""), "");
    }

    #[test]
    fn first_line_returns_full_if_single_line() {
        assert_eq!(first_line("hello world"), "hello world");
    }
}

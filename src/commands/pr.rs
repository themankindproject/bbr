//! `bbr pr` — list / view / create / comment.

use std::io::{self, BufRead, IsTerminal};

use serde::Serialize;

use crate::api::pr::{
    CreateBranchRef, CreateNamed, CreatePrRequest, MergePrRequest, PrState, PullRequest,
    PullRequestComment, PullRequestConflict, PullRequestTask, ReviewerRef, UpdatePrRequest,
};
use crate::api::repo::Commit;
use crate::api::status::BuildStatus;
use crate::api::BitbucketClient;
use crate::cli::GlobalArgs;
use crate::commands::{
    aborted, client, confirm_destructive, current_head, ensure_confirmable, make_formatter,
    make_spinner, resolve_body, resolve_repo, truncate, SpinnerGuard,
};
use crate::error::{BitbucketError, Result};
use crate::git;
use crate::output::table::Table;
use crate::output::theme::Theme;
use crate::output::{print_block, print_paginated, Formatter};

// ---- JSON output shapes ---------------------------------------------------

#[derive(Debug, Serialize)]
pub struct PrListOut {
    pub workspace: String,
    pub slug: String,
    pub state: String,
    pub pull_requests: Vec<PrSummary>,
}

#[derive(Debug, Serialize)]
pub struct PrSummary {
    pub id: u64,
    pub state: String,
    pub title: String,
    pub source: String,
    pub destination: String,
    pub author: Option<String>,
    pub url: Option<String>,
    pub updated_on: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PrViewOut {
    pub id: u64,
    pub state: String,
    pub title: String,
    pub description: Option<String>,
    pub source: String,
    pub destination: String,
    pub author: Option<String>,
    pub url: Option<String>,
    pub comment_count: u64,
    pub task_count: u64,
    pub close_source_branch: bool,
}

impl From<&PullRequest> for PrViewOut {
    fn from(pr: &PullRequest) -> Self {
        Self {
            id: pr.id,
            state: pr.state.clone(),
            title: pr.title.clone(),
            description: pr.description.clone(),
            source: pr.source_branch().to_string(),
            destination: pr.destination_branch().to_string(),
            author: pr.author.as_ref().map(|a| a.display_name.clone()),
            url: pr.links.html.href.clone(),
            comment_count: pr.comment_count,
            task_count: pr.task_count,
            close_source_branch: pr.close_source_branch,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct PrCreateOut {
    pub id: u64,
    pub url: Option<String>,
    pub state: String,
}

#[derive(Debug, Serialize)]
pub struct PrCommentOut {
    pub pr_id: u64,
    pub posted: bool,
}

#[derive(Debug, Serialize)]
pub struct PrCommentDeleteOut {
    pub pr_id: u64,
    pub comment_id: u64,
    pub deleted: bool,
}

#[derive(Debug, Serialize)]
pub struct PrCommentsOut {
    pub pr_id: u64,
    pub comments: Vec<PrCommentSummary>,
}

#[derive(Debug, Serialize)]
pub struct PrCommentSummary {
    pub id: u64,
    pub body: String,
    pub author: Option<String>,
    pub parent_id: Option<u64>,
    pub deleted: bool,
    pub created_on: Option<String>,
    pub updated_on: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PrTasksOut {
    pub pr_id: u64,
    pub tasks: Vec<PrTaskSummary>,
}

#[derive(Debug, Serialize)]
pub struct PrTaskSummary {
    pub id: u64,
    pub state: String,
    pub body: String,
    pub creator: Option<String>,
    pub assignee: Option<String>,
    pub created_on: Option<String>,
    pub updated_on: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PrCommitsOut {
    pub pr_id: u64,
    pub commits: Vec<PrCommitSummary>,
}

#[derive(Debug, Serialize)]
pub struct PrCommitSummary {
    pub hash: String,
    pub message: String,
    pub author: Option<String>,
    pub date: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PrStatusesOut {
    pub pr_id: u64,
    pub statuses: Vec<PrStatusSummary>,
}

#[derive(Debug, Serialize)]
pub struct PrStatusSummary {
    pub state: String,
    pub key: String,
    pub name: String,
    pub url: String,
    pub description: Option<String>,
    pub refname: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PrConflictsOut {
    pub pr_id: u64,
    pub conflicts: Vec<PrConflictSummary>,
}

#[derive(Debug, Serialize)]
pub struct PrConflictSummary {
    pub path: String,
    pub conflict_type: Option<String>,
    pub kind: Option<String>,
}

// ---- commands -------------------------------------------------------------

pub async fn list(
    g: &GlobalArgs,
    state: &str,
    limit: u32,
    author: Option<&str>,
    source_branch: Option<&str>,
    reviewer: Option<&str>,
    sort: &str,
    order: &str,
) -> Result<()> {
    let state = PrState::parse(state)?;
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching pull requests...");
    let values = client
        .list_prs(
            &repo.workspace,
            &repo.slug,
            state,
            limit,
            author,
            source_branch,
            reviewer,
            Some(sort),
            Some(order),
        )
        .await?;
    spinner.finish();

    let rows: Vec<PrSummary> = values.iter().map(summarize).collect();
    let out = PrListOut {
        workspace: repo.workspace.clone(),
        slug: repo.slug.clone(),
        state: state_label(state),
        pull_requests: rows,
    };

    let fmt = make_formatter(g);
    let human = render_list(&out);
    fmt.print(&out, &human)
}

#[allow(clippy::too_many_arguments)]
pub async fn view(
    g: &GlobalArgs,
    id: Option<u64>,
    show_diff: bool,
    side_by_side: bool,
    context: usize,
    word_diff: bool,
    syntax_highlight: bool,
    show_comments: bool,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    // `--side-by-side` implies showing the diff.
    let show_diff = show_diff || side_by_side;

    let pr = match id {
        Some(id) => client.get_pr(&repo.workspace, &repo.slug, id).await?,
        None => {
            let head = current_head()?;
            let candidates = client
                .prs_for_branch(&repo.workspace, &repo.slug, &head.branch)
                .await?;
            if candidates.is_empty() {
                return Err(BitbucketError::NotFound(format!(
                    "no open PR for branch '{}'",
                    head.branch
                )));
            }
            // When a branch has multiple open PRs and we're on a TTY, ask
            // which one; non-interactive contexts keep the first silently.
            let interactive = crate::commands::picker::can_interact(
                io::stdin().is_terminal(),
                io::stdout().is_terminal(),
            );
            crate::commands::picker::pick(&candidates, interactive, || {
                let mut line = String::new();
                std::io::stdin().lock().read_line(&mut line)?;
                Ok(line)
            })?
        }
    };

    let out = PrViewOut::from(&pr);

    if g.json {
        return Formatter::from_json_flag(true).print(&out, "");
    }

    // Prefetch optional sections before opening the pager so the spinner is not
    // hidden behind less, then stream the body (especially large diffs).
    let files = if show_diff {
        let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
        spinner.set_message("Fetching diff...");
        let diff_body = client.pr_diff(&repo.workspace, &repo.slug, pr.id).await?;
        spinner.finish();
        Some(crate::diff::parser::parse(&String::from_utf8_lossy(
            &diff_body,
        )))
    } else {
        None
    };

    let comments_human = if show_comments {
        let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
        spinner.set_message("Fetching comments...");
        let comments = client
            .pr_comments(&repo.workspace, &repo.slug, pr.id, 100)
            .await?;
        spinner.finish();
        let comments_out = PrCommentsOut {
            pr_id: pr.id,
            comments: comments
                .into_iter()
                .map(|c| PrCommentSummary {
                    id: c.id,
                    body: c.content.map(|m| m.raw).unwrap_or_default(),
                    author: c.user.map(|u| u.display_name),
                    parent_id: c.parent.as_ref().map(|p| p.id),
                    deleted: c.deleted,
                    created_on: c.created_on,
                    updated_on: c.updated_on,
                })
                .collect(),
        };
        Some(render_comments(&comments_out))
    } else {
        None
    };

    let theme = Theme::current();
    let options = crate::diff::DiffRenderOptions {
        context_lines: context,
        mode: if side_by_side {
            crate::diff::RenderMode::SideBySide
        } else {
            crate::diff::RenderMode::Unified
        },
        word_diff,
        syntax_highlight,
        wrap_long_lines: false,
    };
    let header = render_view(&out);

    let write_body = |w: &mut dyn std::io::Write| -> Result<()> {
        w.write_all(header.as_bytes())?;
        if let Some(ref files) = files {
            w.write_all(b"\n\n")?;
            crate::diff::renderer::render_to(files, &options, theme, w)?;
        }
        if let Some(ref comments) = comments_human {
            w.write_all(b"\n\n")?;
            w.write_all(comments.as_bytes())?;
            if !comments.ends_with('\n') {
                w.write_all(b"\n")?;
            }
        }
        Ok(())
    };

    // Sanitized streaming: titles, comments and diff hunk headers are remote text.
    crate::output::write_human(g.no_pager, write_body)
}

#[allow(clippy::too_many_arguments)]
pub async fn create(
    g: &GlobalArgs,
    title: &str,
    body: Option<&str>,
    body_file: Option<&str>,
    body_stdin: bool,
    src: Option<&str>,
    dst: Option<&str>,
    close_source_branch: bool,
    draft: bool,
    reviewers: &[String],
    push: bool,
    force: bool,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;

    let source_branch = match src {
        Some(s) => s.to_string(),
        None => current_head()?.branch,
    };
    let destination_branch = match dst {
        Some(d) => d.to_string(),
        None => infer_default_branch(&repo.workspace, &repo.slug, &client).await?,
    };

    // Ensure the source branch is on the remote before creating the PR:
    // Bitbucket will reject a PR whose source branch doesn't exist remotely.
    if push {
        ensure_source_pushed(&source_branch, force).await?;
    }

    let description = if body.is_some() || body_file.is_some() || body_stdin {
        Some(resolve_body(body, body_file, body_stdin).await?)
    } else {
        None
    };

    // Accept usernames like `pr add-reviewer` does; the API field needs UUIDs,
    // and a bare name there is rejected or silently dropped.
    let mut reviewer_refs: Vec<ReviewerRef> = Vec::with_capacity(reviewers.len());
    for user in reviewers {
        let uuid = client.resolve_user_uuid(user).await?;
        let key = crate::api::pipeline::normalize_uuid(&uuid);
        if !reviewer_refs
            .iter()
            .any(|r| crate::api::pipeline::normalize_uuid(&r.uuid) == key)
        {
            reviewer_refs.push(ReviewerRef { uuid });
        }
    }

    let req = CreatePrRequest {
        title: title.to_string(),
        description,
        source: CreateBranchRef {
            branch: CreateNamed {
                name: source_branch.clone(),
            },
        },
        destination: CreateBranchRef {
            branch: CreateNamed {
                name: destination_branch.clone(),
            },
        },
        close_source_branch: if close_source_branch {
            Some(true)
        } else {
            None
        },
        reviewers: reviewer_refs,
        draft: if draft { Some(true) } else { None },
    };

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Creating pull request...");
    let pr = client.create_pr(&repo.workspace, &repo.slug, &req).await?;
    spinner.finish();

    let out = PrCreateOut {
        id: pr.id,
        url: pr.links.html.href.clone(),
        state: pr.state.clone(),
    };

    let fmt = make_formatter(g);
    let human = format!(
        "Created PR #{}: {}",
        out.id,
        out.url.as_deref().unwrap_or("(no url)")
    );
    if !g.json {
        if out.url.is_some() {
            fmt.print(
                &out,
                &format!("{human}\nNext: bbr open pr {id}", id = out.id),
            )
        } else {
            fmt.print(&out, &human)
        }
    } else {
        fmt.print(&out, &human)
    }
}

/// Push the source branch to origin so a PR can be created against it.
///
/// Tries a plain `git push` first — git itself decides whether the branch is
/// new (created), up to date (no-op), or fast-forwardable. Only if the push is
/// rejected as non-fast-forward does it fall back to `--force-with-lease`
/// when `force` was requested; otherwise the error is surfaced so the user
/// re-runs with `--push --force` deliberately.
async fn ensure_source_pushed(branch: &str, force: bool) -> Result<()> {
    match git::push_branch_async(branch).await {
        Ok(()) => Ok(()),
        Err(e) if is_non_fast_forward(&e) => {
            if force {
                // --force-with-lease still refuses if the remote gained new
                // commits since we last observed it; it only overwrites the
                // divergence we already know about.
                git::push_force_with_lease_async(branch).await
            } else {
                Err(BitbucketError::Git(format!(
                    "push of '{branch}' was rejected (remote branch has diverged). \
                     Re-run with --push --force to overwrite via git push --force-with-lease."
                )))
            }
        }
        Err(e) => Err(e),
    }
}

/// Git rejects a non-fast-forward push with a message like
/// `! [rejected]        main -> main (non-fast-forward)`.
fn is_non_fast_forward(err: &BitbucketError) -> bool {
    match err {
        BitbucketError::Git(msg) => msg.contains("non-fast-forward") || msg.contains("[rejected]"),
        _ => false,
    }
}

pub async fn comment(
    g: &GlobalArgs,
    id: u64,
    body: Option<&str>,
    body_file: Option<&str>,
    body_stdin: bool,
    reply_to: Option<u64>,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let text = resolve_body(body, body_file, body_stdin).await?;
    client
        .comment_pr(&repo.workspace, &repo.slug, id, &text, reply_to)
        .await?;

    let out = PrCommentOut {
        pr_id: id,
        posted: true,
    };
    let fmt = make_formatter(g);
    let human = if reply_to.is_some() {
        format!("Replied to comment on PR #{}", id)
    } else {
        format!("Commented on PR #{}", id)
    };
    fmt.print(&out, &human)
}

pub async fn comment_delete(g: &GlobalArgs, id: u64, comment_id: u64, yes: bool) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;

    // Destructive: confirm unless --yes or JSON mode (mirrors `pr merge`).
    if !confirm_destructive(g, yes, &format!("Delete comment {comment_id} on PR #{id}")).await? {
        return aborted();
    }

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Deleting comment...");
    client
        .delete_pr_comment(&repo.workspace, &repo.slug, id, comment_id)
        .await?;
    spinner.finish();

    let out = PrCommentDeleteOut {
        pr_id: id,
        comment_id,
        deleted: true,
    };
    let fmt = make_formatter(g);
    fmt.print(&out, &format!("Deleted comment {comment_id} on PR #{id}"))
}

pub async fn comments(g: &GlobalArgs, id: Option<u64>, limit: u32) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let id = resolve_pr_id(&client, &repo.workspace, &repo.slug, id).await?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching comments...");
    let comments = client
        .pr_comments(&repo.workspace, &repo.slug, id, limit)
        .await?;
    spinner.finish();

    let out = PrCommentsOut {
        pr_id: id,
        comments: comments.iter().map(comment_summary).collect(),
    };
    let human = render_comments(&out);
    make_formatter(g).print_paginated(&out, &human)
}

pub async fn tasks(g: &GlobalArgs, id: Option<u64>, limit: u32) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let id = resolve_pr_id(&client, &repo.workspace, &repo.slug, id).await?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching tasks...");
    let tasks = client
        .pr_tasks(&repo.workspace, &repo.slug, id, limit)
        .await?;
    spinner.finish();

    let out = PrTasksOut {
        pr_id: id,
        tasks: tasks.iter().map(task_summary).collect(),
    };
    let human = render_tasks(&out);
    make_formatter(g).print(&out, &human)
}

pub async fn commits(g: &GlobalArgs, id: Option<u64>, limit: u32) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let id = resolve_pr_id(&client, &repo.workspace, &repo.slug, id).await?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching PR commits...");
    let commits = client
        .pr_commits(&repo.workspace, &repo.slug, id, limit)
        .await?;
    spinner.finish();

    let out = PrCommitsOut {
        pr_id: id,
        commits: commits.iter().map(commit_summary).collect(),
    };
    let human = render_commits(&out);
    make_formatter(g).print(&out, &human)
}

pub async fn statuses(g: &GlobalArgs, id: Option<u64>, limit: u32) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let id = resolve_pr_id(&client, &repo.workspace, &repo.slug, id).await?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching PR statuses...");
    let statuses = client
        .pr_statuses(&repo.workspace, &repo.slug, id, limit)
        .await?;
    spinner.finish();

    let out = PrStatusesOut {
        pr_id: id,
        statuses: statuses.iter().map(status_summary).collect(),
    };
    let human = render_statuses(&out);
    make_formatter(g).print(&out, &human)
}

pub async fn conflicts(g: &GlobalArgs, id: Option<u64>, limit: u32) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let id = resolve_pr_id(&client, &repo.workspace, &repo.slug, id).await?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching PR conflicts...");
    let conflicts = client
        .pr_conflicts(&repo.workspace, &repo.slug, id, limit)
        .await?;
    spinner.finish();

    let out = PrConflictsOut {
        pr_id: id,
        conflicts: conflicts.iter().map(conflict_summary).collect(),
    };
    let human = render_conflicts(&out);
    make_formatter(g).print(&out, &human)
}

pub async fn request_changes(g: &GlobalArgs, id: u64) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Requesting changes...");
    client
        .request_pr_changes(&repo.workspace, &repo.slug, id)
        .await?;
    spinner.finish();
    make_formatter(g).print(
        &serde_json::json!({ "id": id, "changes_requested": true }),
        &format!("Requested changes on PR #{}", id),
    )
}

pub async fn unrequest_changes(g: &GlobalArgs, id: u64) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Clearing change request...");
    client
        .unrequest_pr_changes(&repo.workspace, &repo.slug, id)
        .await?;
    spinner.finish();
    make_formatter(g).print(
        &serde_json::json!({ "id": id, "changes_requested": false }),
        &format!("Cleared change request on PR #{}", id),
    )
}

pub async fn merge_check(g: &GlobalArgs, id: Option<u64>) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let id = resolve_pr_id(&client, &repo.workspace, &repo.slug, id).await?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Checking mergeability...");
    let (pr, conflicts, statuses) = tokio::try_join!(
        client.get_pr(&repo.workspace, &repo.slug, id),
        client.pr_conflicts(&repo.workspace, &repo.slug, id, 100),
        client.pr_statuses(&repo.workspace, &repo.slug, id, 100),
    )?;
    spinner.finish();

    // Approval state lives on `participants`; `reviewers` is the requested
    // reviewer list. Merge them so a changes-requested participant blocks the
    // merge even though it is not a reviewer entry.
    let reviewer_states = pr.reviewer_summaries();
    let approvals: Vec<String> = reviewer_states
        .iter()
        .filter(|r| r.approved)
        .map(|r| r.display_name.clone())
        .collect();
    let pending_reviewers: Vec<String> = reviewer_states
        .iter()
        .filter(|r| r.pending)
        .map(|r| r.display_name.clone())
        .collect();
    let changes_requested: Vec<String> = reviewer_states
        .iter()
        .filter(|r| r.changes_requested)
        .map(|r| r.display_name.clone())
        .collect();

    let failing_statuses: Vec<String> = statuses
        .iter()
        .filter(|s| {
            let st = s.state.to_ascii_uppercase();
            st == "FAILED" || st == "STOPPED" || st == "ERROR"
        })
        .map(|s| {
            if s.name.is_empty() {
                s.key.clone()
            } else {
                s.name.clone()
            }
        })
        .collect();
    let pending_statuses: Vec<String> = statuses
        .iter()
        .filter(|s| {
            let st = s.state.to_ascii_uppercase();
            st == "INPROGRESS" || st == "PENDING"
        })
        .map(|s| {
            if s.name.is_empty() {
                s.key.clone()
            } else {
                s.name.clone()
            }
        })
        .collect();

    let conflict_paths: Vec<String> = conflicts.iter().map(|c| c.path.clone()).collect();

    let mut blockers = Vec::new();
    if !pr.state.eq_ignore_ascii_case("OPEN") {
        blockers.push(format!("PR state is {}", pr.state));
    }
    if pr.draft {
        blockers.push("PR is a draft".into());
    }
    if !conflict_paths.is_empty() {
        blockers.push(format!("{} merge conflict(s)", conflict_paths.len()));
    }
    if !changes_requested.is_empty() {
        blockers.push(format!(
            "changes requested by {}",
            changes_requested.join(", ")
        ));
    }
    if !failing_statuses.is_empty() {
        blockers.push(format!("failing status: {}", failing_statuses.join(", ")));
    }
    if !pending_statuses.is_empty() {
        blockers.push(format!("pending status: {}", pending_statuses.join(", ")));
    }

    let can_merge = blockers.is_empty();
    let out = serde_json::json!({
        "id": id,
        "title": pr.title,
        "state": pr.state,
        "draft": pr.draft,
        "can_merge": can_merge,
        "blockers": blockers,
        "conflicts": conflict_paths,
        "approvals": approvals,
        "pending_reviewers": pending_reviewers,
        "changes_requested": changes_requested,
        "failing_statuses": failing_statuses,
        "pending_statuses": pending_statuses,
        "url": pr.web_url(),
    });

    let theme = Theme::current();
    let mut human = String::new();
    human.push_str(&format!(
        "{} PR #{} — {}\n",
        theme.bullet(),
        id,
        theme.bold(&pr.title)
    ));
    human.push_str(&format!(
        "{}{}\n",
        theme.label("Can merge:"),
        if can_merge {
            theme.success("yes")
        } else {
            theme.error("no")
        }
    ));
    if !blockers.is_empty() {
        human.push_str(&format!(
            "{}{}\n",
            theme.label("Blockers:"),
            blockers.join("; ")
        ));
    }
    human.push_str(&format!(
        "{}{} approved, {} pending\n",
        theme.label("Reviewers:"),
        approvals.len(),
        pending_reviewers.len()
    ));
    if !conflict_paths.is_empty() {
        human.push_str(&format!(
            "{}{}\n",
            theme.label("Conflicts:"),
            conflict_paths.join(", ")
        ));
    }
    if let Some(url) = pr.web_url() {
        human.push_str(&format!("{}{url}\n", theme.label("URL:")));
    }

    make_formatter(g).print(&out, &human)
}

pub async fn add_reviewer(g: &GlobalArgs, id: u64, user: &str) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Resolving user...");
    let uuid = client.resolve_user_uuid(user).await?;
    spinner.set_message("Adding reviewer...");
    let pr = client
        .add_pr_reviewer(&repo.workspace, &repo.slug, id, &uuid)
        .await?;
    spinner.finish();

    let reviewers: Vec<String> = pr
        .reviewers
        .iter()
        .map(|r| r.display_name.clone())
        .collect();
    let out = serde_json::json!({
        "id": id,
        "added": uuid,
        "reviewers": reviewers,
    });
    make_formatter(g).print(&out, &format!("Added reviewer {user} to PR #{id}"))
}

pub async fn remove_reviewer(g: &GlobalArgs, id: u64, user: &str) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Resolving user...");
    let uuid = client.resolve_user_uuid(user).await?;
    spinner.set_message("Removing reviewer...");
    let pr = client
        .remove_pr_reviewer(&repo.workspace, &repo.slug, id, &uuid)
        .await?;
    spinner.finish();

    let reviewers: Vec<String> = pr
        .reviewers
        .iter()
        .map(|r| r.display_name.clone())
        .collect();
    let out = serde_json::json!({
        "id": id,
        "removed": uuid,
        "reviewers": reviewers,
    });
    make_formatter(g).print(&out, &format!("Removed reviewer {user} from PR #{id}"))
}

pub async fn approve(g: &GlobalArgs, id: u64, message: Option<&str>) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Approving...");
    if let Some(msg) = message {
        client
            .approve_pr_with_comment(&repo.workspace, &repo.slug, id, msg)
            .await?;
    } else {
        client.approve_pr(&repo.workspace, &repo.slug, id).await?;
    }
    spinner.finish();
    let fmt = make_formatter(g);
    fmt.print(
        &serde_json::json!({ "id": id, "approved": true }),
        &format!("Approved PR #{}", id),
    )
}

pub async fn unapprove(g: &GlobalArgs, id: u64) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Removing approval...");
    client.unapprove_pr(&repo.workspace, &repo.slug, id).await?;
    spinner.finish();
    let fmt = make_formatter(g);
    fmt.print(
        &serde_json::json!({ "id": id, "approved": false }),
        &format!("Removed approval from PR #{}", id),
    )
}

pub async fn decline(g: &GlobalArgs, id: u64, yes: bool) -> Result<()> {
    if !confirm_destructive(g, yes, &format!("Decline PR #{id} (cannot be undone)")).await? {
        return aborted();
    }
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Declining...");
    let pr = client.decline_pr(&repo.workspace, &repo.slug, id).await?;
    spinner.finish();
    let out = PrViewOut::from(&pr);
    let fmt = make_formatter(g);
    fmt.print(&out, &format!("Declined PR #{}", id))
}

pub async fn merge(
    g: &GlobalArgs,
    id: u64,
    close_source_branch: bool,
    strategy: Option<&str>,
    message: Option<&str>,
    yes: bool,
) -> Result<()> {
    // Refuse before the first network call: a caller that forgot `--yes` must
    // not have to wait for a round-trip to find out.
    ensure_confirmable(yes, &format!("Merge PR #{id}"))?;

    let repo = resolve_repo(g)?;
    let client = client(g)?;

    let merge_body = MergePrRequest {
        close_source_branch: if close_source_branch {
            Some(true)
        } else {
            None
        },
        merge_strategy: strategy.map(|s| s.to_string()),
        message: message.map(|m| m.to_string()),
    };

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching PR details...");
    let pr = client.get_pr(&repo.workspace, &repo.slug, id).await?;
    spinner.finish();

    if !confirm_destructive(
        g,
        yes,
        &format!(
            "Merge PR #{} ({}) from {} into {}",
            pr.id,
            pr.title,
            empty_as_unknown(pr.source_branch()),
            empty_as_unknown(pr.destination_branch()),
        ),
    )
    .await?
    {
        return aborted();
    }

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Merging...");
    let body = if close_source_branch || strategy.is_some() || message.is_some() {
        Some(&merge_body)
    } else {
        None
    };
    let pr = client
        .merge_pr(&repo.workspace, &repo.slug, id, body)
        .await?;
    spinner.finish();

    let out = PrViewOut::from(&pr);

    let fmt = make_formatter(g);
    if !pr.state.eq_ignore_ascii_case("MERGED") {
        // 202 Accepted: a merge queue (or a slow merge) owns it now.
        return fmt.print(
            &out,
            &format!(
                "Merge of PR #{id} was accepted but has not completed yet (state: {}); \
                 it may be queued. Check with: bbr pr view {id}",
                pr.state
            ),
        );
    }
    let human = format!("Merged PR #{}", id);
    if !g.json {
        fmt.print(&out, &format!("{human}\nNext: bbr status"))
    } else {
        fmt.print(&out, &human)
    }
}

pub async fn checkout(g: &GlobalArgs, id: u64) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching PR details...");
    let pr = client.get_pr(&repo.workspace, &repo.slug, id).await?;
    spinner.finish();

    let branch = pr
        .source
        .branch
        .as_ref()
        .map(|b| b.name.clone())
        .ok_or_else(|| BitbucketError::Other("PR has no source branch".into()))?;

    // Fork PRs must be fetched from the source repository; `origin` only has
    // a same-named branch by coincidence. A missing source repository (a
    // deleted fork) must not fall back to whatever `origin` has by that name.
    let source_repo = pr
        .source
        .repository
        .as_ref()
        .map(|r| r.full_name.trim())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            BitbucketError::NotFound(format!(
                "PR #{id}'s source repository is unavailable (was the fork deleted?); \
                 its branch cannot be fetched"
            ))
        })?;
    let current_repo = format!("{}/{}", repo.workspace, repo.slug);
    let fork = fork_remote_url(Some(source_repo), &current_repo);

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message(format!("Fetching '{branch}'..."));
    let local_branch = if let Some(remote) = fork {
        git::fetch_branch_from_async(remote, branch.clone()).await?;
        // A fork's branch name says nothing about the user's own branches: a
        // fork PR from `main` must never fast-forward the local `main`.
        let local = fork_local_branch(id);
        spinner.set_message(format!(
            "Checking out '{branch}' from the fork as '{local}'..."
        ));
        git::checkout_fetched_branch_async(local.clone(), None).await?;
        local
    } else {
        git::fetch_branch_async(&branch).await?;
        spinner.set_message(format!("Checking out '{branch}'..."));
        git::checkout_fetched_branch_async(branch.clone(), Some(format!("origin/{branch}")))
            .await?;
        branch.clone()
    };
    spinner.finish();

    let fmt = make_formatter(g);
    let human = if local_branch == branch {
        format!("Checked out PR #{id}: {branch}")
    } else {
        format!("Checked out PR #{id} (fork branch {branch}) as {local_branch}")
    };
    fmt.print(
        &serde_json::json!({ "id": id, "branch": local_branch, "source_branch": branch }),
        &human,
    )
}

/// Local branch name for a pull request from a fork.
fn fork_local_branch(id: u64) -> String {
    format!("pr-{id}")
}

pub async fn update(
    g: &GlobalArgs,
    id: u64,
    new_title: Option<&str>,
    new_description: Option<&str>,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;

    let req = match (new_title, new_description) {
        (Some(t), Some(d)) => UpdatePrRequest {
            title: t.to_string(),
            description: Some(d.to_string()),
            close_source_branch: None,
            reviewers: None,
            destination: None,
        },
        (title, desc) => {
            let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
            spinner.set_message("Fetching PR details...");
            let pr = client.get_pr(&repo.workspace, &repo.slug, id).await?;
            spinner.finish();

            UpdatePrRequest {
                title: title.unwrap_or(&pr.title).to_string(),
                description: desc
                    .map(|d| d.to_string())
                    .or_else(|| pr.description.clone()),
                close_source_branch: None,
                reviewers: None,
                destination: None,
            }
        }
    };

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Updating PR...");
    let pr = client
        .update_pr(&repo.workspace, &repo.slug, id, &req)
        .await?;
    spinner.finish();

    let out = PrViewOut::from(&pr);

    let fmt = make_formatter(g);
    let human = format!("Updated PR #{}", id);
    fmt.print(&out, &human)
}

#[allow(clippy::too_many_arguments)]
pub async fn diff(
    g: &GlobalArgs,
    id: Option<u64>,
    raw: bool,
    side_by_side: bool,
    context: usize,
    word_diff: bool,
    syntax_highlight: bool,
    name_only: bool,
    name_status: bool,
    wrap: bool,
    file_selectors: &[String],
    paths: &[String],
) -> Result<()> {
    // Handled at runtime (not as a clap conflict) so `--json` errors still
    // reach the structured JSON error reporter.
    if g.json && raw {
        return Err(BitbucketError::Usage(
            "--raw cannot be combined with --json; omit one".into(),
        ));
    }
    // Reject unsupported pathspec magic (e.g. `:(top)`) before any network call.
    crate::diff::pathspec::validate(paths)?;
    let selectors = crate::diff::parse_file_selectors(file_selectors)?;
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let id = resolve_pr_id(&client, &repo.workspace, &repo.slug, id).await?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching diff...");
    // `latin1`: the body was not UTF-8 and is held losslessly (see
    // `decode_raw`); `--raw` re-encodes it to the exact original bytes.
    let (body, latin1) =
        crate::diff::decode_raw(client.pr_diff(&repo.workspace, &repo.slug, id).await?);
    spinner.finish();

    // `--file` selectors resolve against the FULL file list first (so index
    // numbers match the file index shown by `pr view --diff`). The chosen
    // files are cut out of the original text verbatim, then `--` pathspecs
    // filter that text as before.
    let body = if selectors.is_empty() {
        body
    } else {
        match crate::diff::select_raw_files(&body, &selectors) {
            Some(picked) if picked.is_empty() => {
                return Err(BitbucketError::NotFound(
                    "no file matches --file selection".into(),
                ));
            }
            Some(picked) => picked,
            None => body,
        }
    };

    let body = if paths.is_empty() {
        body
    } else {
        crate::diff::filter_raw_diff(&body, paths)
    };
    if raw && !g.json && !name_only && !name_status {
        // Verbatim when piped (`bbr pr diff --raw | git apply` must keep CRLF
        // and every byte, in any file encoding); sanitized only when shown on
        // a terminal.
        return crate::commands::src_cmd::print_file_bytes(&crate::diff::encode_raw(&body, latin1));
    }
    let body = crate::diff::display_raw(body, latin1);

    // `--json` wins over every display mode: emit the structured shape.
    if g.json {
        let files = crate::diff::filter_files(crate::diff::parser::parse(&body), paths);
        let output = serde_json::json!({
            "id": id,
            "files": files,
            "summary": {
                "files_changed": files.len(),
                "additions": files.iter().map(|f| f.additions).sum::<u32>(),
                "deletions": files.iter().map(|f| f.deletions).sum::<u32>(),
            }
        });
        let fmt = Formatter::from_json_flag(true);
        fmt.print(&output, "")
    } else if name_only || name_status {
        let theme = Theme::current();
        let files = crate::diff::filter_files(crate::diff::parser::parse(&body), paths);
        let rendered = if name_only {
            crate::diff::renderer::render_name_only(&files)
        } else {
            crate::diff::renderer::render_name_status(&files, theme)
        };
        if g.no_pager || !std::io::stdout().is_terminal() {
            print_block(&rendered)
        } else {
            print_paginated(&rendered)
        }
    } else {
        let theme = Theme::current();
        let files = crate::diff::filter_files(crate::diff::parser::parse(&body), paths);
        if files.is_empty() && !selectors.is_empty() && !body.is_empty() {
            return Err(BitbucketError::NotFound(
                "no file matches --file selection".into(),
            ));
        }
        let options = crate::diff::DiffRenderOptions {
            context_lines: context,
            mode: if side_by_side {
                crate::diff::RenderMode::SideBySide
            } else {
                crate::diff::RenderMode::Unified
            },
            word_diff,
            syntax_highlight,
            wrap_long_lines: wrap,
        };

        crate::output::write_human(g.no_pager, |w| {
            crate::diff::renderer::render_to(&files, &options, theme, w)?;
            Ok(())
        })
    }
}

pub async fn diffstat(g: &GlobalArgs, id: Option<u64>) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let id = match id {
        Some(i) => i,
        None => resolve_pr_id(&client, &repo.workspace, &repo.slug, None).await?,
    };

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching diffstat...");
    let stat = client.pr_diffstat(&repo.workspace, &repo.slug, id).await?;
    spinner.finish();

    let fmt = make_formatter(g);
    let human = render_diffstat(id, &stat);
    fmt.print(&stat, &human)
}

pub async fn patch(g: &GlobalArgs, id: Option<u64>, output: Option<&str>) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let id = match id {
        Some(i) => i,
        None => resolve_pr_id(&client, &repo.workspace, &repo.slug, None).await?,
    };

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching patch...");
    let body = client.pr_patch(&repo.workspace, &repo.slug, id).await?;
    spinner.finish();

    if let Some(path) = output {
        std::fs::write(path, &body)
            .map_err(|e| crate::error::BitbucketError::Other(format!("writing {path}: {e}")))?;
        let out = serde_json::json!({ "id": id, "file": path, "bytes": body.len() });
        let human = format!("Wrote patch to {path}");
        make_formatter(g).print(&out, &human)
    } else if !g.json && !std::io::stdout().is_terminal() {
        // `bbr pr patch 5 | git am` needs the exact bytes (CRLF, any file
        // encoding); the human renderer sanitizes text for terminals.
        crate::commands::src_cmd::print_file_bytes(&body)
    } else {
        let text = String::from_utf8_lossy(&body);
        let out = serde_json::json!({ "id": id, "patch": text });
        make_formatter(g).print_diff(&out, &text)
    }
}

// ---- helpers --------------------------------------------------------------

/// Remote URL for a fork PR's source repository, or `None` when the PR comes
/// from the current repository.
fn fork_remote_url(source_full_name: Option<&str>, current_full_name: &str) -> Option<String> {
    let source = source_full_name?.trim();
    if source.is_empty() || source.eq_ignore_ascii_case(current_full_name) {
        return None;
    }
    Some(format!("https://bitbucket.org/{source}.git"))
}

fn summarize(pr: &PullRequest) -> PrSummary {
    PrSummary {
        id: pr.id,
        state: pr.state.clone(),
        title: pr.title.clone(),
        source: pr.source_branch().to_string(),
        destination: pr.destination_branch().to_string(),
        author: pr.author.as_ref().map(|a| a.display_name.clone()),
        url: pr.links.html.href.clone(),
        updated_on: pr.updated_on.clone(),
    }
}

async fn resolve_pr_id(
    client: &BitbucketClient,
    workspace: &str,
    slug: &str,
    id: Option<u64>,
) -> Result<u64> {
    if let Some(id) = id {
        return Ok(id);
    }
    let head = current_head()?;
    let mut prs = client.prs_for_branch(workspace, slug, &head.branch).await?;
    match prs.len() {
        0 => Err(BitbucketError::NotFound(format!(
            "no open PR for branch '{}'",
            head.branch
        ))),
        1 => Ok(prs.remove(0).id),
        _ => {
            let ids = prs
                .iter()
                .map(|p| format!("#{}", p.id))
                .collect::<Vec<_>>()
                .join(", ");
            Err(BitbucketError::Usage(format!(
                "multiple open PRs use branch '{}': {ids}; pass an explicit PR id",
                head.branch
            )))
        }
    }
}

fn comment_summary(comment: &PullRequestComment) -> PrCommentSummary {
    PrCommentSummary {
        id: comment.id,
        body: comment
            .content
            .as_ref()
            .map(|c| c.raw.clone())
            .unwrap_or_default(),
        author: comment.user.as_ref().map(|u| u.display_name.clone()),
        parent_id: comment.parent.as_ref().map(|p| p.id).filter(|id| *id != 0),
        deleted: comment.deleted,
        created_on: comment.created_on.clone(),
        updated_on: comment.updated_on.clone(),
    }
}

fn task_summary(task: &PullRequestTask) -> PrTaskSummary {
    PrTaskSummary {
        id: task.id,
        state: task.state.clone(),
        body: task
            .content
            .as_ref()
            .map(|c| c.raw.clone())
            .unwrap_or_default(),
        creator: task.creator.as_ref().map(|u| u.display_name.clone()),
        assignee: task.assignee.as_ref().map(|u| u.display_name.clone()),
        created_on: task.created_on.clone(),
        updated_on: task.updated_on.clone(),
    }
}

fn commit_summary(commit: &Commit) -> PrCommitSummary {
    PrCommitSummary {
        hash: commit.hash.clone(),
        message: commit.message.lines().next().unwrap_or("").to_string(),
        author: commit.author.as_ref().map(|a| a.raw.clone()),
        date: commit.date.clone(),
    }
}

fn status_summary(status: &BuildStatus) -> PrStatusSummary {
    PrStatusSummary {
        state: status.state.clone(),
        key: status.key.clone(),
        name: status.name.clone(),
        url: status.url.clone(),
        description: status.description.clone(),
        refname: status.refname.clone(),
    }
}

fn conflict_summary(conflict: &PullRequestConflict) -> PrConflictSummary {
    PrConflictSummary {
        path: conflict.path.clone(),
        conflict_type: conflict.conflict_type.clone(),
        kind: conflict.kind.clone(),
    }
}

fn empty_as_unknown(s: &str) -> &str {
    if s.is_empty() {
        "?"
    } else {
        s
    }
}

fn state_label(s: PrState) -> String {
    match s {
        PrState::Open => "open".into(),
        PrState::Merged => "merged".into(),
        PrState::Declined => "declined".into(),
        PrState::All => "all".into(),
    }
}

async fn infer_default_branch(
    workspace: &str,
    slug: &str,
    client: &crate::api::BitbucketClient,
) -> Result<String> {
    let repo = client.get_repo(workspace, slug).await?;
    Ok(repo
        .mainbranch
        .and_then(|b| {
            if b.name.is_empty() {
                None
            } else {
                Some(b.name)
            }
        })
        .unwrap_or_else(|| "main".to_string()))
}

fn render_list(out: &PrListOut) -> String {
    if out.pull_requests.is_empty() {
        return format!("No pull requests (state: {}).", out.state);
    }
    let theme = Theme::current();
    let mut table = Table::new().headers([
        "ID",
        "State",
        "Title",
        "Source",
        "Destination",
        "Author",
        "URL",
    ]);
    for pr in &out.pull_requests {
        let state = match pr.state.to_ascii_uppercase().as_str() {
            "OPEN" => theme.bold(&pr.state),
            "MERGED" => theme.success(&pr.state),
            "DECLINED" | "SUPERSEDED" => theme.error(&pr.state),
            _ => theme.bold(&pr.state),
        };
        table = table.add_row([
            pr.id.to_string(),
            state.into_owned(),
            truncate(&pr.title, 55),
            truncate(&pr.source, 30),
            truncate(&pr.destination, 30),
            pr.author.as_deref().unwrap_or("-").to_string(),
            pr.url.as_deref().unwrap_or("").to_string(),
        ]);
    }
    table.render()
}

/// Human table for Bitbucket PR diffstat payloads.
///
/// Expected shape:
/// ```json
/// { "values": [ { "status": "modified", "lines_added": 1, "lines_removed": 0,
///   "old": {"path": "..."}, "new": {"path": "..."} } ] }
/// ```
fn render_diffstat(pr_id: u64, stat: &serde_json::Value) -> String {
    let theme = Theme::current();
    let values = stat
        .get("values")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    if values.is_empty() {
        return format!("No file changes for PR #{pr_id}.");
    }

    let mut table = Table::new().headers(["Status", "Path", "+", "-"]);
    let mut total_added: u64 = 0;
    let mut total_removed: u64 = 0;

    for item in &values {
        let status = item
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_string();
        let added = item
            .get("lines_added")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let removed = item
            .get("lines_removed")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        total_added += added;
        total_removed += removed;

        let new_path = item
            .pointer("/new/path")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let old_path = item
            .pointer("/old/path")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let path = if !new_path.is_empty() && !old_path.is_empty() && new_path != old_path {
            if theme.unicode_enabled() {
                format!("{old_path} \u{2192} {new_path}")
            } else {
                format!("{old_path} -> {new_path}")
            }
        } else if !new_path.is_empty() {
            new_path.to_string()
        } else if !old_path.is_empty() {
            old_path.to_string()
        } else {
            "?".to_string()
        };

        let status_cell = match status.to_ascii_lowercase().as_str() {
            "added" => theme.success(&status).into_owned(),
            "removed" | "deleted" => theme.error(&status).into_owned(),
            "renamed" => theme.warn(&status).into_owned(),
            other => other.to_string(),
        };

        table = table.add_row([
            status_cell,
            truncate(&path, 72),
            format!("+{added}"),
            format!("-{removed}"),
        ]);
    }

    let mut out = format!("Diffstat for PR #{pr_id}\n");
    out.push_str(&table.render());
    out.push('\n');
    out.push_str(&format!(
        " {} file{}, {} {}, {} {}\n",
        values.len(),
        if values.len() == 1 { "" } else { "s" },
        total_added,
        if total_added == 1 {
            "insertion(+)"
        } else {
            "insertions(+)"
        },
        total_removed,
        if total_removed == 1 {
            "deletion(-)"
        } else {
            "deletions(-)"
        },
    ));
    out
}

fn render_comments(out: &PrCommentsOut) -> String {
    if out.comments.is_empty() {
        return format!("No comments on PR #{}.", out.pr_id);
    }
    let theme = Theme::current();
    let mut s = format!("Comments on PR #{}\n", out.pr_id);
    s.push_str(&format!("{}\n", theme.separator()));
    for comment in &out.comments {
        let author = comment.author.as_deref().unwrap_or("-");
        let deleted = if comment.deleted { " deleted" } else { "" };
        s.push_str(&format!(
            "#{} by {}{}\n",
            comment.id,
            theme.bold(author),
            deleted
        ));
        if let Some(parent_id) = comment.parent_id {
            s.push_str(&format!("  reply to #{parent_id}\n"));
        }
        for line in comment.body.lines().take(12) {
            s.push_str(&format!("  {line}\n"));
        }
        if comment.body.lines().count() > 12 {
            s.push_str("  ...\n");
        }
        s.push('\n');
    }
    s
}

fn render_tasks(out: &PrTasksOut) -> String {
    if out.tasks.is_empty() {
        return format!("No tasks on PR #{}.", out.pr_id);
    }
    let theme = Theme::current();
    let mut table = Table::new().headers(["ID", "State", "Task", "Assignee"]);
    for task in &out.tasks {
        let state = if task.state.eq_ignore_ascii_case("RESOLVED") {
            theme.success(&task.state)
        } else {
            theme.warn(&task.state)
        };
        table = table.add_row([
            task.id.to_string(),
            state.into_owned(),
            truncate(&task.body, 80),
            task.assignee.as_deref().unwrap_or("-").to_string(),
        ]);
    }
    table.render()
}

fn render_commits(out: &PrCommitsOut) -> String {
    if out.commits.is_empty() {
        return format!("No commits on PR #{}.", out.pr_id);
    }
    let theme = Theme::current();
    let mut table = Table::new().headers(["Hash", "Author", "Date", "Message"]);
    for commit in &out.commits {
        table = table.add_row([
            truncate(&commit.hash, 10),
            commit.author.as_deref().unwrap_or("-").to_string(),
            theme
                .dim(commit.date.as_deref().unwrap_or("-"))
                .into_owned(),
            truncate(&commit.message, 60),
        ]);
    }
    table.render()
}

fn render_statuses(out: &PrStatusesOut) -> String {
    if out.statuses.is_empty() {
        return format!("No commit statuses on PR #{}.", out.pr_id);
    }
    let theme = Theme::current();
    let mut table = Table::new().headers(["State", "Key", "Name", "URL"]);
    for status in &out.statuses {
        table = table.add_row([
            theme.status_glyph(&status.state),
            status.key.clone(),
            if status.name.is_empty() {
                "-".into()
            } else {
                status.name.clone()
            },
            if status.url.is_empty() {
                "-".into()
            } else {
                status.url.clone()
            },
        ]);
    }
    table.render()
}

fn render_conflicts(out: &PrConflictsOut) -> String {
    if out.conflicts.is_empty() {
        return format!("No conflicts on PR #{}.", out.pr_id);
    }
    let mut table = Table::new().headers(["Path", "Type", "Kind"]);
    for conflict in &out.conflicts {
        table = table.add_row([
            conflict.path.clone(),
            conflict.conflict_type.as_deref().unwrap_or("-").to_string(),
            conflict.kind.as_deref().unwrap_or("-").to_string(),
        ]);
    }
    table.render()
}

fn render_view(out: &PrViewOut) -> String {
    let theme = Theme::current();
    let mut s = String::new();
    s.push_str(&format!("PR #{} — {}\n", out.id, theme.bold(&out.state)));
    s.push_str(&format!("{}\n", theme.separator()));
    s.push_str(&format!("  {}{}\n", theme.label("Title:"), out.title));
    if let Some(d) = &out.description {
        s.push_str(&format!(
            "  {}{}\n",
            theme.label("Desc:"),
            truncate_desc(d, 200)
        ));
    }
    let arrow = if theme.unicode_enabled() { "→" } else { "->" };
    s.push_str(&format!(
        "  {} {} {arrow} {}\n",
        theme.label("Branches:"),
        out.source,
        out.destination
    ));
    s.push_str(&format!(
        "  {}{}\n",
        theme.label("Author:"),
        out.author.as_deref().unwrap_or("-")
    ));
    s.push_str(&format!(
        "  {} {}  |  {} {}\n",
        theme.label("Comments:"),
        out.comment_count,
        theme.label("Tasks:"),
        out.task_count
    ));
    s.push_str(&format!(
        "  {} {}",
        theme.label("Close src:"),
        if out.close_source_branch { "yes" } else { "no" }
    ));
    if let Some(u) = &out.url {
        s.push_str(&format!("\n  {}{u}", theme.label("URL:")));
    }
    s
}

fn truncate_desc(s: &str, n: usize) -> String {
    let first = s.lines().next().unwrap_or(s);
    if first.chars().count() <= n {
        if s.lines().count() > 1 {
            format!(
                "{first}\n  (... {}, use --json for full)",
                "multi-line body"
            )
        } else {
            first.to_string()
        }
    } else {
        let mut out: String = first.chars().take(n.saturating_sub(1)).collect();
        if crate::output::theme::Theme::current().unicode_enabled() {
            out.push('…');
        } else {
            out.push_str("...");
        }
        out.push_str(&format!("\n  (... {}, use --json for full)", "truncated"));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_diffstat_builds_table_with_totals() {
        let stat = serde_json::json!({
            "values": [
                {
                    "status": "modified",
                    "lines_added": 2,
                    "lines_removed": 1,
                    "old": { "path": "src/a.rs" },
                    "new": { "path": "src/a.rs" }
                },
                {
                    "status": "added",
                    "lines_added": 5,
                    "lines_removed": 0,
                    "old": null,
                    "new": { "path": "src/b.rs" }
                },
                {
                    "status": "renamed",
                    "lines_added": 0,
                    "lines_removed": 0,
                    "old": { "path": "old.rs" },
                    "new": { "path": "new.rs" }
                }
            ]
        });
        let out = render_diffstat(42, &stat);
        assert!(out.contains("Diffstat for PR #42"));
        assert!(out.contains("src/a.rs"));
        assert!(out.contains("src/b.rs"));
        assert!(out.contains("old.rs") && out.contains("new.rs"));
        assert!(out.contains("3 files"));
        assert!(out.contains("7 insertions(+)"));
        assert!(out.contains("1 deletion(-)"));
    }

    #[test]
    fn render_diffstat_empty_values() {
        let stat = serde_json::json!({ "values": [] });
        let out = render_diffstat(7, &stat);
        assert!(out.contains("No file changes for PR #7"));
    }

    #[test]
    fn is_non_fast_forward_detects_push_rejection() {
        // Real `git push` output for a rejected non-fast-forward update.
        let rejected = BitbucketError::Git(
            "To https://example.com/x/y.git\n ! [rejected]        main -> main (non-fast-forward)"
                .into(),
        );
        assert!(is_non_fast_forward(&rejected));

        // Any generic `[rejected]` line (e.g. pre-push hook) also counts.
        let hook =
            BitbucketError::Git("! [rejected] main -> main (pre-receive hook declined)".into());
        assert!(is_non_fast_forward(&hook));

        // Unrelated git errors are not treated as divergence.
        let timeout = BitbucketError::Git("git command timed out after 60s".into());
        assert!(!is_non_fast_forward(&timeout));

        // Non-Git errors never match.
        let other = BitbucketError::Other("boom".into());
        assert!(!is_non_fast_forward(&other));
    }

    #[test]
    fn fork_remote_url_selects_only_other_repositories() {
        assert_eq!(
            fork_remote_url(Some("alice/repo"), "ws/repo").as_deref(),
            Some("https://bitbucket.org/alice/repo.git")
        );
        assert_eq!(fork_remote_url(Some("WS/Repo"), "ws/repo"), None);
        assert_eq!(fork_remote_url(Some("  "), "ws/repo"), None);
        assert_eq!(fork_remote_url(None, "ws/repo"), None);
    }
}

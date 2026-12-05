//! Batch operations (`bbr batch`).

use crate::api::pr::{MergePrRequest, PrState};
use crate::api::BitbucketClient;
use crate::cli::GlobalArgs;
use crate::commands::{
    aborted, client, confirm_destructive, ensure_confirmable, make_formatter, make_spinner,
    resolve_repo, SpinnerGuard,
};
use crate::error::{BitbucketError, Result};
use crate::output::sanitize_human_output;
use crate::output::table::Table;
use crate::output::theme::Theme;
use serde::Serialize;

/// Delay between batch API calls to avoid burning the hourly rate limit.
const BATCH_CALL_DELAY: std::time::Duration = std::time::Duration::from_millis(200);

/// Pause between batch mutations; back off harder when quota is low.
async fn batch_pace(client: &BitbucketClient) {
    if let Some(remaining) = client.rate_limit_remaining() {
        if remaining < 50 {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            return;
        }
    }
    tokio::time::sleep(BATCH_CALL_DELAY).await;
}

#[derive(Debug, Serialize)]
pub struct BatchPlan<T: Serialize> {
    pub dry_run: bool,
    pub action_count: usize,
    pub actions: Vec<T>,
}

#[derive(Debug, Serialize, Clone)]
pub struct MergeAction {
    pub pr_id: u64,
    pub title: String,
    pub source: String,
    pub destination: String,
    pub approvals: usize,
}

#[derive(Debug, Serialize, Clone)]
pub struct RerunAction {
    pub pipeline_uuid: String,
    pub build_number: u64,
    pub branch: Option<String>,
    pub state: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct CleanupAction {
    pub branch_name: String,
    pub is_remote: bool,
}

#[derive(Debug, Serialize)]
pub struct BatchResult {
    pub succeeded: Vec<BatchActionOutcome>,
    pub failed: Vec<BatchActionOutcome>,
}

#[derive(Debug, Serialize)]
pub struct BatchActionOutcome {
    pub id: String,
    pub description: String,
    pub error: Option<String>,
}

/// Print the batch receipt, then fail when any action failed.
///
/// The receipt is always printed so scripts can see what did and did not
/// happen, but a run with failures must not exit 0: `bbr batch ... && next`
/// would otherwise continue after, say, every merge was rejected.
fn finish_batch(g: &GlobalArgs, result: BatchResult, noun: &str) -> Result<()> {
    let human = render_results(&result);
    make_formatter(g).print(&result, &human)?;
    if result.failed.is_empty() {
        return Ok(());
    }
    Err(BitbucketError::Other(format!(
        "{} of {} {noun} failed; see the failed entries in the result above",
        result.failed.len(),
        result.failed.len() + result.succeeded.len()
    )))
}

/// Count distinct approvals from the merged reviewer/participant view,
/// deduplicated per person. Bitbucket records web-UI approvals from
/// non-reviewers as role=PARTICIPANT, so counting reviewers only would miss
/// them and skip approved PRs. The author's own approval does not count.
fn approval_count(pr: &crate::api::pr::PullRequest) -> usize {
    let author = pr.author.as_ref();
    pr.reviewer_summaries()
        .iter()
        .filter(|r| r.approved)
        .filter(|r| {
            let Some(author) = author else { return true };
            let reviewer = crate::api::pr::Participant {
                display_name: r.display_name.clone(),
                uuid: r.uuid.clone(),
                ..Default::default()
            };
            !author.same_person(&reviewer)
        })
        .count()
}

/// Why an open PR is not (or no longer) eligible for an automatic merge.
/// Shared by planning and the pre-merge re-check so the plan never lists a
/// PR the re-check would reject.
fn merge_eligibility_failure(
    pr: &crate::api::pr::PullRequest,
    min_approvals: u32,
) -> Option<String> {
    if pr.draft {
        return Some("PR was marked as draft".into());
    }
    if pr.reviewer_summaries().iter().any(|r| r.changes_requested) {
        return Some("changes were requested".into());
    }
    let approvals = approval_count(pr);
    if approvals < min_approvals as usize {
        return Some(format!(
            "approvals dropped to {approvals} (need {min_approvals})"
        ));
    }
    None
}

/// Re-check a planned merge against the PR's current state.
///
/// The plan was built from an earlier listing; approvals can be withdrawn,
/// changes requested, the PR marked draft or retargeted, or closed while the
/// user read the prompt. Returns why the PR no longer qualifies.
fn merge_precondition_failure(
    act: &MergeAction,
    current: &crate::api::pr::PullRequest,
    min_approvals: u32,
) -> Option<String> {
    if !current.state.eq_ignore_ascii_case("OPEN") {
        return Some(format!("PR is now {}", current.state));
    }
    if let Some(reason) = merge_eligibility_failure(current, min_approvals) {
        return Some(reason);
    }
    if current.source_branch() != act.source || current.destination_branch() != act.destination {
        return Some(format!(
            "branches changed to {} -> {}",
            current.source_branch(),
            current.destination_branch()
        ));
    }
    None
}

pub async fn merge_approved(
    g: &GlobalArgs,
    repo_arg: Option<&str>,
    dry_run: bool,
    strategy: Option<&str>,
    close_source_branch: bool,
    yes: bool,
    max: Option<usize>,
    min_approvals: u32,
) -> Result<()> {
    // Refuse before the first network call: a caller that forgot `--yes` must
    // not have to wait for a round-trip to find out. `--dry-run` still lists a
    // plan first, so it does not need consent to proceed.
    if !dry_run {
        ensure_confirmable(yes, "Merge the approved pull requests")?;
    }

    let client = client(g)?;
    let repo = resolve_repo(g)?;
    let slug = repo_arg.unwrap_or(&repo.slug);
    crate::git::validate_repo_segment("repository slug", slug)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching open pull requests...");

    // --max caps the *actions*, not the candidate scan. Using it as the fetch
    // limit hid approved PRs beyond the newest `max` open PRs.
    let fetch_limit = max.map_or(1000, |m| m.max(1000)).min(10_000);
    let prs = client
        .list_prs(
            &repo.workspace,
            slug,
            PrState::Open,
            fetch_limit as u32,
            None,
            None,
            None,
            None,
            None,
        )
        .await?;

    let mut approved_actions = Vec::new();

    for pr in prs {
        // Never auto-merge drafts, PRs with changes requested, or PRs short
        // of the approval threshold.
        if merge_eligibility_failure(&pr, min_approvals).is_none() {
            let approval_count = approval_count(&pr);
            approved_actions.push(MergeAction {
                pr_id: pr.id,
                title: pr.title.clone(),
                source: pr.source_branch().to_string(),
                destination: pr.destination_branch().to_string(),
                approvals: approval_count,
            });
        }
    }

    spinner.finish();

    // Apply --max safety cap (already bounded above, but keep the guard for
    // parity with the other batch commands).
    if let Some(cap) = max {
        if approved_actions.len() > cap {
            let original = approved_actions.len();
            approved_actions.truncate(cap);
            if !g.json {
                eprintln!(
                    "  Note: {} approved PRs found, capped to --max {}",
                    original, cap
                );
            }
        }
    }

    let plan = BatchPlan {
        dry_run,
        action_count: approved_actions.len(),
        actions: approved_actions.clone(),
    };

    if approved_actions.is_empty() {
        if g.json {
            make_formatter(g).print(&plan, "")?;
        } else {
            eprintln!("No approved pull requests found to merge.");
        }
        return Ok(());
    }

    if !g.json {
        let theme = Theme::current();
        eprintln!("{}", theme.bold("Proposed Merge Plan:"));
        let mut table =
            Table::new().headers(["PR ID", "Title", "Source", "Destination", "Approvals"]);
        for act in &approved_actions {
            // Titles and branch names are remote-controlled text.
            table = table.add_row([
                act.pr_id.to_string(),
                sanitize_human_output(&act.title).into_owned(),
                sanitize_human_output(&act.source).into_owned(),
                sanitize_human_output(&act.destination).into_owned(),
                act.approvals.to_string(),
            ]);
        }
        eprintln!("{}", table.render());
    }

    if dry_run {
        if g.json {
            make_formatter(g).print(&plan, "")?;
        }
        return Ok(());
    }

    if !confirm_destructive(
        g,
        yes,
        &format!("Merge {} pull requests? (y/n): ", approved_actions.len()),
    )
    .await?
    {
        return aborted();
    }

    let mut succeeded = Vec::new();
    let mut failed = Vec::new();

    let run_spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    for (i, act) in approved_actions.into_iter().enumerate() {
        if i > 0 {
            batch_pace(&client).await;
        }
        run_spinner.set_message(format!("Re-checking PR #{}...", act.pr_id));
        let current = match client.get_pr(&repo.workspace, slug, act.pr_id).await {
            Ok(pr) => pr,
            Err(e) => {
                failed.push(BatchActionOutcome {
                    id: act.pr_id.to_string(),
                    description: format!(
                        "PR #{} could not be re-checked before merging",
                        act.pr_id
                    ),
                    error: Some(e.to_string()),
                });
                continue;
            }
        };
        if let Some(reason) = merge_precondition_failure(&act, &current, min_approvals) {
            failed.push(BatchActionOutcome {
                id: act.pr_id.to_string(),
                description: format!("PR #{} skipped: no longer qualifies", act.pr_id),
                error: Some(reason),
            });
            continue;
        }
        run_spinner.set_message(format!("Merging PR #{}...", act.pr_id));
        let merge_req = MergePrRequest {
            // Explicit `false`: an omitted field falls back to the value the
            // PR was created with, but source branches are documented to
            // survive unless --close-source-branch is given.
            close_source_branch: Some(close_source_branch),
            merge_strategy: strategy.map(|s| s.to_string()),
            message: None,
        };
        match client
            .merge_pr(&repo.workspace, slug, act.pr_id, Some(&merge_req))
            .await
        {
            Ok(pr) if !pr.state.eq_ignore_ascii_case("MERGED") => {
                succeeded.push(BatchActionOutcome {
                    id: act.pr_id.to_string(),
                    description: format!(
                        "PR #{} merge accepted but not completed yet (state {}; possibly queued)",
                        act.pr_id, pr.state
                    ),
                    error: None,
                })
            }
            Ok(_) => succeeded.push(BatchActionOutcome {
                id: act.pr_id.to_string(),
                description: format!("PR #{} merged successfully", act.pr_id),
                error: None,
            }),
            Err(e) => failed.push(BatchActionOutcome {
                id: act.pr_id.to_string(),
                description: format!("PR #{} merge failed", act.pr_id),
                error: Some(e.to_string()),
            }),
        }
    }
    run_spinner.finish();

    finish_batch(g, BatchResult { succeeded, failed }, "merges")
}

pub async fn rerun_failed(
    g: &GlobalArgs,
    branch_filter: Option<&str>,
    repo_arg: Option<&str>,
    dry_run: bool,
    yes: bool,
    max: Option<usize>,
) -> Result<()> {
    // Refuse before the first network call: a caller that forgot `--yes` must
    // not have to wait for a round-trip to find out. `--dry-run` still lists a
    // plan first, so it does not need consent to proceed.
    if !dry_run {
        ensure_confirmable(yes, "Rerun the failed pipelines")?;
    }

    let client = client(g)?;
    let repo = resolve_repo(g)?;
    let slug = repo_arg.unwrap_or(&repo.slug);
    crate::git::validate_repo_segment("repository slug", slug)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching recent pipelines...");

    let pipelines = client
        .list_pipelines(&repo.workspace, slug, branch_filter, 50)
        .await?;

    // Keep the latest pipeline per branch. The listing is newest first; keep
    // that order so the plan (and which entries --max keeps) is the same
    // between --dry-run and the real run.
    let mut seen_branches = std::collections::HashSet::new();
    let latest_by_branch: Vec<_> = pipelines
        .into_iter()
        .filter(|p| {
            p.target
                .ref_name
                .as_ref()
                .is_some_and(|branch| seen_branches.insert(branch.clone()))
        })
        .collect();

    let mut failed_actions = Vec::new();
    for p in latest_by_branch {
        if p.state_name().eq_ignore_ascii_case("FAILED")
            || p.state_name().eq_ignore_ascii_case("ERROR")
        {
            failed_actions.push(RerunAction {
                pipeline_uuid: p.uuid.clone(),
                build_number: p.build_number,
                branch: p.target.ref_name.clone(),
                state: p.state_name().to_string(),
            });
        }
    }

    spinner.finish();

    // Apply --max safety cap
    if let Some(cap) = max {
        if failed_actions.len() > cap {
            let original = failed_actions.len();
            failed_actions.truncate(cap);
            if !g.json {
                eprintln!(
                    "  Note: {} failed pipelines found, capped to --max {}",
                    original, cap
                );
            }
        }
    }

    let plan = BatchPlan {
        dry_run,
        action_count: failed_actions.len(),
        actions: failed_actions.clone(),
    };

    if failed_actions.is_empty() {
        if g.json {
            make_formatter(g).print(&plan, "")?;
        } else {
            eprintln!("No failed pipelines found to rerun.");
        }
        return Ok(());
    }

    if !g.json {
        let theme = Theme::current();
        eprintln!("{}", theme.bold("Proposed Rerun Plan:"));
        let mut table = Table::new().headers(["Build #", "Branch", "State", "Pipeline UUID"]);
        for act in &failed_actions {
            table = table.add_row([
                act.build_number.to_string(),
                act.branch.as_deref().map_or_else(
                    || "unknown".to_string(),
                    |b| sanitize_human_output(b).into_owned(),
                ),
                act.state.clone(),
                act.pipeline_uuid.clone(),
            ]);
        }
        eprintln!("{}", table.render());
    }

    if dry_run {
        if g.json {
            make_formatter(g).print(&plan, "")?;
        }
        return Ok(());
    }

    if !confirm_destructive(
        g,
        yes,
        &format!("Rerun {} pipelines? (y/n): ", failed_actions.len()),
    )
    .await?
    {
        return aborted();
    }

    let mut succeeded = Vec::new();
    let mut failed = Vec::new();

    let run_spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    for (i, act) in failed_actions.into_iter().enumerate() {
        if i > 0 {
            batch_pace(&client).await;
        }
        run_spinner.set_message(format!("Rerunning pipeline #{}...", act.build_number));
        match client
            .rerun_pipeline(&repo.workspace, slug, &act.pipeline_uuid)
            .await
        {
            Ok(new_p) => succeeded.push(BatchActionOutcome {
                id: act.build_number.to_string(),
                description: format!(
                    "Pipeline #{} rerun started. New build is #{}",
                    act.build_number, new_p.build_number
                ),
                error: None,
            }),
            Err(e) => failed.push(BatchActionOutcome {
                id: act.build_number.to_string(),
                description: format!("Pipeline #{} rerun failed", act.build_number),
                error: Some(e.to_string()),
            }),
        }
    }
    run_spinner.finish();

    finish_batch(g, BatchResult { succeeded, failed }, "pipeline reruns")
}

pub async fn cleanup_merged_branches(
    g: &GlobalArgs,
    repo_arg: Option<&str>,
    remote: bool,
    dry_run: bool,
    yes: bool,
    max: Option<usize>,
) -> Result<()> {
    // Refuse before the first network call: a caller that forgot `--yes` must
    // not have to wait for a round-trip to find out. `--dry-run` still lists a
    // plan first, so it does not need consent to proceed.
    if !dry_run {
        ensure_confirmable(yes, "Delete the merged branches")?;
    }

    let client = client(g)?;
    let repo = resolve_repo(g)?;
    let slug = repo_arg.unwrap_or(&repo.slug);
    crate::git::validate_repo_segment("repository slug", slug)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    // The API's branch object has no `merged` flag. A branch is considered
    // merged when a merged PR's source branch still points at the branch tip
    // (the hash check avoids deleting a branch that was merged and then
    // reused for new commits).
    spinner.set_message("Listing merged pull requests...");
    let merged_prs = client
        .list_prs(
            &repo.workspace,
            slug,
            PrState::Merged,
            1000,
            None,
            None,
            None,
            None,
            None,
        )
        .await?;
    // A branch name can be merged several times (reused branches): keep every
    // merged head, not just one of them.
    let mut merged_heads: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for pr in &merged_prs {
        let branch = pr.source_branch();
        if let Some(commit) = pr.source.commit.as_ref() {
            if !branch.is_empty() {
                merged_heads
                    .entry(branch.to_string())
                    .or_default()
                    .push(commit.hash.clone());
            }
        }
    }

    // Never delete the repository's main branch or a branch that open pull
    // requests merge into (e.g. a stacked PR's parent).
    spinner.set_message("Listing open pull requests and branches...");
    let (repo_info, open_prs, branches) = tokio::try_join!(
        client.get_repo(&repo.workspace, slug),
        client.list_prs(
            &repo.workspace,
            slug,
            PrState::Open,
            1000,
            None,
            None,
            None,
            None,
            None,
        ),
        client.list_branches(&repo.workspace, slug, 10_000),
    )?;
    let mut protected: std::collections::HashSet<String> =
        ["main", "master", "develop", "production"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    if let Some(main) = repo_info.mainbranch.as_ref() {
        protected.insert(main.name.clone());
    }
    protected.extend(
        open_prs
            .iter()
            .map(|pr| pr.destination_branch().to_string()),
    );

    let mut merged_branches: Vec<String> = Vec::new();
    for branch in branches {
        let is_protected = protected.contains(&branch.name)
            || branch.name.starts_with("release/")
            || branch.name.starts_with("hotfix/");
        let Some(merged) = merged_heads.get(&branch.name) else {
            continue;
        };
        if is_protected {
            continue;
        }
        // An unknown tip is not evidence of a merge.
        let head_matches = branch
            .target
            .as_ref()
            .is_some_and(|t| merged.iter().any(|h| same_commit(&t.hash, h)));
        if head_matches {
            merged_branches.push(branch.name);
        }
    }

    spinner.finish();

    // Local deletions act on the git repository in the working directory,
    // which is only meaningful when it is the repository being cleaned up.
    let local_is_target = crate::commands::current_repo()
        .is_ok_and(|local| local.workspace == repo.workspace && local.slug == slug);

    // Apply --max safety cap to branches, then expand each branch into its
    // local/remote actions together. Truncating the expanded list could delete
    // the remote branch but not its local counterpart.
    if let Some(cap) = max {
        if merged_branches.len() > cap {
            let original = merged_branches.len();
            merged_branches.truncate(cap);
            if !g.json {
                eprintln!(
                    "  Note: {} merged branches found, capped to --max {}",
                    original, cap
                );
            }
        }
    }

    let mut cleanup_actions = Vec::new();
    for branch_name in merged_branches {
        if local_is_target && crate::git::local_branch_exists(&branch_name) {
            cleanup_actions.push(CleanupAction {
                branch_name: branch_name.clone(),
                is_remote: false,
            });
        }
        if remote {
            cleanup_actions.push(CleanupAction {
                branch_name,
                is_remote: true,
            });
        }
    }

    let plan = BatchPlan {
        dry_run,
        action_count: cleanup_actions.len(),
        actions: cleanup_actions.clone(),
    };

    if cleanup_actions.is_empty() {
        if g.json {
            make_formatter(g).print(&plan, "")?;
        } else {
            eprintln!("No merged branches found to clean up.");
        }
        return Ok(());
    }

    if !g.json {
        let theme = Theme::current();
        eprintln!("{}", theme.bold("Proposed Cleanup Plan:"));
        let mut table = Table::new().headers(["Branch Name", "Scope"]);
        for act in &cleanup_actions {
            let scope = if act.is_remote { "Remote" } else { "Local" };
            table = table.add_row([
                sanitize_human_output(&act.branch_name).into_owned(),
                scope.to_string(),
            ]);
        }
        eprintln!("{}", table.render());
    }

    if dry_run {
        if g.json {
            make_formatter(g).print(&plan, "")?;
        }
        return Ok(());
    }

    if !confirm_destructive(
        g,
        yes,
        &format!(
            "Delete/cleanup {} branch targets? (y/n): ",
            cleanup_actions.len()
        ),
    )
    .await?
    {
        return aborted();
    }

    let mut succeeded = Vec::new();
    let mut failed = Vec::new();

    let run_spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    for (i, act) in cleanup_actions.into_iter().enumerate() {
        if i > 0 {
            batch_pace(&client).await;
        }
        if act.is_remote {
            run_spinner.set_message(format!("Deleting remote branch {}...", act.branch_name));
            match client
                .delete_branch(&repo.workspace, slug, &act.branch_name)
                .await
            {
                Ok(_) => succeeded.push(BatchActionOutcome {
                    id: format!("remote/{}", act.branch_name),
                    description: format!("Deleted remote branch {}", act.branch_name),
                    error: None,
                }),
                Err(e) => failed.push(BatchActionOutcome {
                    id: format!("remote/{}", act.branch_name),
                    description: format!("Failed to delete remote branch {}", act.branch_name),
                    error: Some(e.to_string()),
                }),
            }
        } else {
            run_spinner.set_message(format!("Deleting local branch {}...", act.branch_name));
            match crate::git::delete_local_branch_if_exists(&act.branch_name).await {
                Ok(_) => succeeded.push(BatchActionOutcome {
                    id: format!("local/{}", act.branch_name),
                    description: format!("Deleted local branch {}", act.branch_name),
                    error: None,
                }),
                Err(e) => failed.push(BatchActionOutcome {
                    id: format!("local/{}", act.branch_name),
                    description: format!(
                        "Failed to delete local branch {} (use -D manually or prune)",
                        act.branch_name
                    ),
                    error: Some(e.to_string()),
                }),
            }
        }
    }
    run_spinner.finish();

    finish_batch(g, BatchResult { succeeded, failed }, "branch deletions")
}

/// Whether two commit hashes name the same commit. Bitbucket abbreviates
/// pull-request commit hashes (12 hex digits) while branch tips are full
/// SHAs, so a hash matches when one is a prefix of the other (at least 7
/// digits, case-insensitive).
fn same_commit(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim().to_ascii_lowercase(), b.trim().to_ascii_lowercase());
    let (short, long) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    short.len() >= 7
        && short.bytes().all(|c| c.is_ascii_hexdigit())
        && long.starts_with(short.as_str())
}

fn render_results(res: &BatchResult) -> String {
    let theme = Theme::current();
    let mut s = String::new();
    s.push_str(&format!("{}\n", theme.bold("Batch Operation Results")));
    s.push_str(&format!("  Succeeded: {}\n", res.succeeded.len()));
    s.push_str(&format!("  Failed:    {}\n\n", res.failed.len()));

    if !res.succeeded.is_empty() {
        s.push_str(&format!("{}\n", theme.success("Succeeded Actions:")));
        for act in &res.succeeded {
            s.push_str(&format!("  [ok] {}\n", act.description));
        }
    }
    if !res.failed.is_empty() {
        s.push_str(&format!("\n{}\n", theme.error("Failed Actions:")));
        for act in &res.failed {
            let err_part = act.error.as_deref().unwrap_or("unknown error");
            s.push_str(&format!(
                "  [X] {} (Error: {})\n",
                act.description, err_part
            ));
        }
    }
    s
}

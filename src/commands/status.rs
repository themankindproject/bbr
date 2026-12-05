//! `bbr status` / `bbr` — PR + CI for the current branch, or repo overview.

use serde::Serialize;
use time::OffsetDateTime;

use crate::api::pipeline::{Pipeline, PipelineStep, StepSummary};
use crate::api::pr::{PrState, PullRequest};
use crate::cli::GlobalArgs;
use crate::commands::{
    client, current_head, human_duration, make_formatter, make_spinner, resolve_repo, truncate,
    SpinnerGuard,
};
use crate::error::{display_error, BitbucketError, Result};
use crate::git::Head;
use crate::output::table::Table;
use crate::output::theme::Theme;
use futures::StreamExt;

/// Cache type shared by `status --watch` ticks: PR id → (diffstat,
/// conflicts, fetched_at).
///
/// Diffstats and conflict sets are reused for [`PR_EXTRAS_TTL`]. Without a
/// TTL, a PR that started conflicting after the first tick kept displaying
/// "No conflicts" for the rest of the session. Failed fetches are not cached,
/// so a transient error is retried on the next tick.
const PR_EXTRAS_TTL: std::time::Duration = std::time::Duration::from_secs(60);
type PrExtrasCache = std::sync::Mutex<
    std::collections::HashMap<u64, (Option<serde_json::Value>, Option<bool>, std::time::Instant)>,
>;

#[derive(Debug, Serialize)]
pub struct BuildStatusSummary {
    pub state: String,
    pub key: String,
    pub url: String,
}

#[derive(Debug, Serialize)]
pub struct StatusOut {
    pub repo: RepoSummary,
    pub branch: String,
    pub commit: String,
    /// Documented as `null` when the branch has no open PR, so always present.
    pub pr: Option<BranchPrSummary>,
    /// All open PRs for the current branch (includes `pr` when present).
    pub open_prs: Vec<BranchPrSummary>,
    /// Documented as `null` when absent.
    pub pipeline: Option<PipelineSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commit_statuses: Vec<BuildStatusSummary>,
    pub suggested_commands: Vec<String>,
    /// Remaining API quota at fetch time (watch footer); None until a
    /// rate-limit header has been observed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limit_remaining: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepoSummary {
    pub workspace: String,
    pub slug: String,
    pub full_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BranchPrSummary {
    pub id: u64,
    pub state: String,
    pub title: String,
    pub source: String,
    pub destination: String,
    pub url: Option<String>,
    pub author: Option<String>,
    pub comment_count: u64,
    pub task_count: u64,
    pub reviewers: Vec<ReviewerSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines_added: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines_removed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReviewerSummary {
    pub display_name: String,
    pub approved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PipelineSummary {
    pub uuid: String,
    pub state: String,
    pub duration_seconds: u64,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub url: Option<String>,
    pub failing_steps: Vec<String>,
    pub steps: Vec<StepSummary>,
}

#[derive(Debug, Serialize)]
pub struct PrListEntry {
    pub id: u64,
    pub state: String,
    pub title: String,
    pub source: String,
    pub destination: String,
    pub author: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CiListEntry {
    pub build_number: u64,
    pub state: String,
    pub branch: Option<String>,
    pub duration_seconds: u64,
    pub commit: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OverviewOut {
    pub repo: RepoSummary,
    pub branch: String,
    pub commit: String,
    /// Documented as `null` when the branch has no open PR, so always present.
    pub pr: Option<BranchPrSummary>,
    /// All open PRs for the current branch (includes `pr` when present).
    pub open_prs: Vec<BranchPrSummary>,
    /// Documented as `null` when absent.
    pub pipeline: Option<PipelineSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_prs: Vec<PrListEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_ci: Vec<CiListEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commit_statuses: Vec<BuildStatusSummary>,
    pub suggested_commands: Vec<String>,
}

/// Common data fetched for the current branch: PR, pipeline, commit statuses.
/// Used by both `run_inner()` (status command) and `run_overview()` (bare `bbr`).
struct BranchStatus {
    repo: RepoSummary,
    head: Head,
    pr_summaries: Vec<BranchPrSummary>,
    pipeline_summary: Option<PipelineSummary>,
    commit_statuses: Vec<BuildStatusSummary>,
}

/// Fetch the PR(s), pipeline, and commit statuses for the current branch.
/// This is the shared core of `run_inner()` and `run_overview()`.
/// Returns both the status data and the API client for reuse.
///
/// `spinner` is optional so callers (overview) can own a longer-lived spinner.
///
/// `extras_cache` optionally maps PR id → (diffstat, conflicts). Watch mode
/// passes a process-local cache so each tick only pays for *new* PRs instead
/// of 2 extra requests per open PR per tick — at the default 5s interval that
/// would otherwise burn through Bitbucket's hourly quota on its own.
async fn fetch_branch_status(
    g: &GlobalArgs,
    spinner: Option<&SpinnerGuard>,
    extras_cache: Option<&PrExtrasCache>,
    shared_client: Option<crate::api::BitbucketClient>,
) -> Result<(BranchStatus, crate::api::BitbucketClient)> {
    let repo_id = resolve_repo(g)?;
    let head = current_head()?;
    // Clones share one connection pool and cache, so concurrent callers can
    // multiplex over a single HTTP/2 connection.
    let client = match shared_client {
        Some(c) => c,
        None => client(g)?,
    };

    if let Some(s) = spinner {
        s.set_message("Fetching branch status...");
    }

    let (prs, pipeline, commit_statuses) = tokio::try_join!(
        client.prs_for_branch(&repo_id.workspace, &repo_id.slug, &head.branch),
        client.latest_pipeline(&repo_id.workspace, &repo_id.slug, Some(&head.branch)),
        async {
            match client
                .commit_statuses(&repo_id.workspace, &repo_id.slug, &head.commit)
                .await
            {
                // Local HEAD may not exist on Bitbucket yet (unpushed / rewritten).
                Err(BitbucketError::NotFound(_)) => Ok(Vec::new()),
                other => other,
            }
        },
    )?;

    if let Some(s) = spinner {
        s.set_message("Fetching PR details & CI steps...");
    }

    // Steps are independent of diffstat/conflicts — fetch concurrently.
    let (raw_steps, pr_extras) = tokio::join!(
        async {
            match &pipeline {
                // A failed step listing must not look like "no steps".
                Some(p) => {
                    client
                        .list_all_steps(&repo_id.workspace, &repo_id.slug, &p.uuid)
                        .await
                }
                None => Ok(Vec::new()),
            }
        },
        async {
            // Only re-fetch diffstat/conflicts for PRs not already in the
            // extras cache; watch ticks reuse prior results. Fan-out is
            // bounded at 5 concurrent (mirrors the dashboard cap) instead of
            // an unbounded join_all.
            let now = std::time::Instant::now();
            let cached_ids: std::collections::HashSet<u64> = match extras_cache {
                Some(cache) => {
                    let mut guard = match cache.lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    guard.retain(|_, (_, _, at)| now.duration_since(*at) < PR_EXTRAS_TTL);
                    guard.keys().copied().collect()
                }
                None => Default::default(),
            };
            let uncached: Vec<&crate::api::pr::PullRequest> =
                prs.iter().filter(|p| !cached_ids.contains(&p.id)).collect();
            let fetched: Vec<(u64, Option<serde_json::Value>, Option<bool>)> =
                futures::stream::iter(uncached.iter().map(|p| {
                    let client = &client;
                    let workspace = &repo_id.workspace;
                    let slug = &repo_id.slug;
                    let id = p.id;
                    async move {
                        let (diffstat, conflicts) = tokio::join!(
                            client.pr_diffstat(workspace, slug, id),
                            client.pr_conflicts(workspace, slug, id, 10),
                        );
                        (id, diffstat.ok(), conflicts.ok().map(|c| !c.is_empty()))
                    }
                }))
                .buffer_unordered(5)
                .collect()
                .await;

            // Persist only complete, successful results. A failed fetch stays
            // uncached so the next tick retries it instead of showing a
            // fabricated "No conflicts".
            if let Some(cache) = extras_cache {
                let mut guard = match cache.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                for (id, stat, has_conflicts) in &fetched {
                    if stat.is_some() && has_conflicts.is_some() {
                        guard.insert(*id, (stat.clone(), *has_conflicts, now));
                    }
                }
            }
            let mut results: Vec<(u64, Option<serde_json::Value>, Option<bool>)> = Vec::new();
            for p in &prs {
                if let Some(cache) = extras_cache {
                    let guard = match cache.lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    if let Some((stat, has_conflicts, _)) = guard.get(&p.id) {
                        results.push((p.id, stat.clone(), *has_conflicts));
                        continue;
                    }
                }
                if let Some(row) = fetched.iter().find(|(id, _, _)| *id == p.id) {
                    results.push((row.0, row.1.clone(), row.2));
                }
            }
            results
        },
    );

    let raw_steps = raw_steps?;
    let mut pr_summaries: Vec<BranchPrSummary> = prs.iter().map(pr_summary).collect();
    for summary in &mut pr_summaries {
        if let Some((_, diffstat, has_conflicts)) =
            pr_extras.iter().find(|(id, _, _)| *id == summary.id)
        {
            if let Some(stat) = diffstat {
                let (added, removed) = parse_diffstat(stat);
                summary.lines_added = Some(added);
                summary.lines_removed = Some(removed);
            }
            summary.conflicts = *has_conflicts;
        }
    }

    let pipeline_summary = pipeline.as_ref().map(|p| pipeline_summary(p, &raw_steps));

    let commit_statuses: Vec<BuildStatusSummary> = commit_statuses
        .iter()
        .map(|s| BuildStatusSummary {
            state: s.state.clone(),
            key: s.key.clone(),
            url: s.url.clone(),
        })
        .collect();

    Ok((
        BranchStatus {
            repo: RepoSummary {
                workspace: repo_id.workspace.clone(),
                slug: repo_id.slug.clone(),
                full_name: format!("{}/{}", repo_id.workspace, repo_id.slug),
            },
            head,
            pr_summaries,
            pipeline_summary,
            commit_statuses,
        },
        client,
    ))
}

pub async fn run_watch(g: &GlobalArgs, interval_secs: u64) -> Result<()> {
    use std::io::{self, IsTerminal};
    let theme = Theme::current();
    // PR diffstat/conflict results are cached across ticks so the watch loop
    // doesn't burn 2 API calls per open PR every interval.
    let extras_cache: PrExtrasCache = std::sync::Mutex::new(std::collections::HashMap::new());
    // In-place redraw only for human output on a real TTY (not when piped,
    // even if CLICOLOR_FORCE enables colors); JSON frames are appended.
    let redraw = io::stdout().is_terminal() && !g.json;
    let mut first_frame = true;
    loop {
        // Re-read branch/commit from git each tick so new commits and
        // branch switches show up without restarting the watch loop. A git
        // failure (detached HEAD mid-rebase, a git timeout) is shown like any
        // other per-tick error instead of ending the watch.
        let result = match crate::commands::refresh_head() {
            Ok(_) => run_inner_with_cache(g, Some(&extras_cache)).await,
            Err(e) => Err(e),
        };
        match result {
            Ok(out) => {
                let human = render_human(&out);
                // now_local() can fail in multi-threaded processes (time crate
                // soundness rule) — fall back to UTC rather than an empty stamp.
                let stamp = time::OffsetDateTime::now_local()
                    .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
                    .format(&time::format_description::well_known::Rfc2822)
                    .unwrap_or_default();
                let header = format!(
                    "{} (refreshing every {interval_secs}s — Ctrl+C to stop)  {}",
                    theme.bold("bbr status --watch"),
                    theme.dim(&stamp)
                );
                if redraw {
                    // Stable footer under the content: refresh cadence + quota.
                    let footer_text = render_watch_footer(interval_secs, out.rate_limit_remaining);
                    let footer = theme.dim(&footer_text).to_string();
                    let body = crate::output::sanitize_human_output(&human);
                    print!("{}", watch_frame(first_frame, &header, &body, &footer));
                    io::Write::flush(&mut io::stdout()).ok();
                    first_frame = false;
                } else {
                    eprintln!("{}", theme.separator());
                    eprint!("{header}\n\n");
                    make_formatter(g).print(&out, &human)?;
                }
            }
            Err(e) => {
                if redraw {
                    eprint!("\x1B[2J\x1B[H");
                    first_frame = false;
                }
                eprintln!("{}", display_error(&e));
                if matches!(
                    e,
                    crate::error::BitbucketError::AuthFailed(_)
                        | crate::error::BitbucketError::RateLimit(_)
                ) {
                    return Err(e);
                }
            }
        }
        // Clamp to >=1s: `--interval 0` would otherwise busy-loop with no
        // sleep, hammering the API and burning the hourly quota. The ci
        // watch loops already clamp; keep the behavior consistent.
        tokio::time::sleep(std::time::Duration::from_secs(interval_secs.max(1))).await;
    }
}

/// One in-place `status --watch` frame. The first frame clears the screen;
/// later frames home the cursor and overwrite, erasing to end of line on
/// every line (`ESC[K`) and below the frame (`ESC[J`), so shorter lines or
/// a shorter frame leave no stale text behind.
fn watch_frame(first: bool, header: &str, body: &str, footer: &str) -> String {
    let mut frame = String::from(if first { "\x1B[2J\x1B[H" } else { "\x1B[H" });
    let lines = std::iter::once(header)
        .chain(std::iter::once(""))
        .chain(body.trim_end_matches('\n').lines())
        .chain(std::iter::once(""))
        .chain(std::iter::once(footer));
    for line in lines {
        frame.push_str(line);
        frame.push_str("\x1B[K\n");
    }
    frame.push_str("\x1B[J");
    frame
}

pub async fn run(g: &GlobalArgs) -> Result<()> {
    let out = run_inner(g).await?;
    let fmt = make_formatter(g);
    let human = render_human(&out);
    fmt.print(&out, &human)
}

pub async fn run_short(g: &GlobalArgs) -> Result<()> {
    let out = run_inner(g).await?;
    let fmt = make_formatter(g);
    let human = render_short(&out);
    fmt.print(&out, &human)
}

pub async fn run_overview(g: &GlobalArgs) -> Result<()> {
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching overview...");

    // The repo-wide recent lists do not depend on the branch status, so they
    // run alongside it instead of as a third sequential round trip.
    let recent_repo = resolve_repo(g)?;
    let recent_client = client(g)?;
    let (branch_status, recent_prs, recent_ci) = tokio::try_join!(
        fetch_branch_status(g, Some(&spinner), None, Some(recent_client.clone())),
        recent_client.list_prs(
            &recent_repo.workspace,
            &recent_repo.slug,
            PrState::Open,
            25,
            None,
            None,
            None,
            None,
            None
        ),
        recent_client.list_pipelines(&recent_repo.workspace, &recent_repo.slug, None, 10),
    )?;
    let (
        BranchStatus {
            repo,
            head,
            pr_summaries,
            pipeline_summary,
            commit_statuses,
        },
        _api_client,
    ) = branch_status;

    spinner.finish();

    let pr = pr_summaries.first().cloned();
    let suggested = suggested_commands(&pr, &pipeline_summary);

    let out = OverviewOut {
        repo,
        branch: head.branch.clone(),
        commit: head.commit.clone(),
        pr,
        open_prs: pr_summaries,
        pipeline: pipeline_summary,
        commit_statuses,
        recent_prs: recent_prs
            .into_iter()
            .map(|p| PrListEntry {
                id: p.id,
                state: p.state.clone(),
                title: p.title.clone(),
                source: p.source_branch().to_string(),
                destination: p.destination_branch().to_string(),
                author: p.author.map(|a| a.display_name),
            })
            .collect(),
        recent_ci: recent_ci
            .into_iter()
            .map(|c| CiListEntry {
                build_number: c.build_number,
                state: c.state_name().to_string(),
                branch: c.target.ref_name,
                duration_seconds: c.duration_in_seconds,
                commit: c.target.commit.as_ref().map(|cc| cc.hash.clone()),
            })
            .collect(),
        suggested_commands: suggested,
    };

    let fmt = make_formatter(g);
    let human = render_overview_human(&out);
    fmt.print(&out, &human)
}

pub async fn run_inner(g: &GlobalArgs) -> Result<StatusOut> {
    run_inner_with_cache(g, None).await
}

/// Core status fetch with an optional PR-extras cache (used by watch mode).
async fn run_inner_with_cache(
    g: &GlobalArgs,
    extras_cache: Option<&PrExtrasCache>,
) -> Result<StatusOut> {
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching status...");

    let (
        BranchStatus {
            repo,
            head,
            pr_summaries,
            pipeline_summary,
            commit_statuses,
        },
        client,
    ) = fetch_branch_status(g, Some(&spinner), extras_cache, None).await?;

    spinner.finish();

    let pr = pr_summaries.first().cloned();
    let suggested_commands = suggested_commands(&pr, &pipeline_summary);

    Ok(StatusOut {
        repo,
        branch: head.branch.clone(),
        commit: head.commit.clone(),
        pr,
        open_prs: pr_summaries,
        pipeline: pipeline_summary,
        commit_statuses,
        suggested_commands,
        rate_limit_remaining: client.rate_limit_remaining(),
    })
}

/// Stable footer line for `bbr status --watch` (TTY only).
pub(crate) fn render_watch_footer(interval_secs: u64, rate_limit_remaining: Option<u64>) -> String {
    let quota = match rate_limit_remaining {
        Some(n) => format!("quota {n}"),
        None => "quota —".to_string(),
    };
    format!("refreshing every {interval_secs}s · {quota} · Ctrl+C to stop")
}

fn parse_diffstat(val: &serde_json::Value) -> (u64, u64) {
    let mut added = 0;
    let mut removed = 0;
    if let Some(arr) = val.get("values").and_then(|v| v.as_array()) {
        for item in arr {
            added += item
                .get("lines_added")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            removed += item
                .get("lines_removed")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
        }
    }
    (added, removed)
}

fn parse_iso8601_to_seconds(s: &str) -> Option<u64> {
    OffsetDateTime::parse(s, &time::format_description::well_known::Iso8601::DEFAULT)
        .ok()
        .map(|dt| dt.unix_timestamp().max(0) as u64)
}

fn relative_time(iso_str: &str) -> String {
    let created_secs = match parse_iso8601_to_seconds(iso_str) {
        Some(s) => s,
        None => return String::new(),
    };
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(created_secs);

    if now_secs <= created_secs {
        return "opened just now".to_string();
    }
    let diff = now_secs - created_secs;
    if diff < 60 {
        "opened just now".to_string()
    } else if diff < 3600 {
        let mins = diff / 60;
        format!("opened {mins}m ago")
    } else if diff < 86400 {
        let hours = diff / 3600;
        format!("opened {hours}h ago")
    } else {
        let days = diff / 86400;
        if days == 1 {
            "opened 1 day ago".to_string()
        } else {
            format!("opened {days} days ago")
        }
    }
}

fn pr_summary(pr: &PullRequest) -> BranchPrSummary {
    BranchPrSummary {
        id: pr.id,
        state: pr.state.clone(),
        title: pr.title.clone(),
        source: pr.source_branch().to_string(),
        destination: pr.destination_branch().to_string(),
        url: pr.links.html.href.clone(),
        author: pr.author.as_ref().map(|a| a.display_name.clone()),
        comment_count: pr.comment_count,
        task_count: pr.task_count,
        reviewers: reviewers(pr),
        lines_added: None,
        lines_removed: None,
        created_on: pr.created_on.clone(),
        description: pr.description.clone(),
        conflicts: None,
    }
}

fn reviewers(pr: &PullRequest) -> Vec<ReviewerSummary> {
    pr.reviewer_summaries()
        .into_iter()
        .map(|r| ReviewerSummary {
            display_name: r.display_name,
            approved: r.approved,
            state: r.state,
        })
        .collect()
}

fn pipeline_summary(p: &Pipeline, raw_steps: &[PipelineStep]) -> PipelineSummary {
    PipelineSummary {
        uuid: p.uuid.clone(),
        state: p.state_name().to_string(),
        duration_seconds: p.duration_in_seconds,
        branch: p.target.ref_name.clone(),
        commit: p.target.commit.as_ref().map(|c| c.hash.clone()),
        url: p.links.html.href.clone(),
        failing_steps: raw_steps
            .iter()
            .filter(|s| s.is_failed())
            .map(|s| s.name.clone())
            .collect(),
        steps: raw_steps.iter().map(step_summary).collect(),
    }
}

fn step_summary(s: &PipelineStep) -> StepSummary {
    StepSummary {
        uuid: s.uuid.clone(),
        name: s.name.clone(),
        state: s.state_name().to_string(),
        duration_seconds: s.duration_in_seconds,
    }
}

fn suggested_commands(
    pr: &Option<BranchPrSummary>,
    pipeline: &Option<PipelineSummary>,
) -> Vec<String> {
    let mut commands = Vec::new();

    match pr {
        Some(p) => {
            let state = p.state.to_ascii_uppercase();
            if state == "MERGED" || state == "DECLINED" {
                commands.push(format!("bbr pr view {}", p.id));
            } else {
                let has_approvals =
                    !p.reviewers.is_empty() && p.reviewers.iter().any(|r| r.approved);
                let has_changes_requested = p.reviewers.iter().any(|r| {
                    r.state
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case("changes_requested"))
                });

                let ci_failed = match pipeline {
                    Some(pl) => {
                        pl.state.eq_ignore_ascii_case("FAILED") || !pl.failing_steps.is_empty()
                    }
                    None => false,
                };
                let ci_running = pipeline
                    .as_ref()
                    .is_some_and(|pl| is_running_state(&pl.state));
                let ci_passing = match pipeline {
                    Some(pl) => pl.state.eq_ignore_ascii_case("SUCCESSFUL"),
                    None => false,
                };

                if ci_failed {
                    commands.push("bbr ci logs --failed".to_string());
                    commands.push("bbr ci watch --logs".to_string());
                    commands.push(format!("bbr pr view {}", p.id));
                } else if p.conflicts == Some(true) {
                    commands.push(format!("bbr pr view {}", p.id));
                } else if has_approvals && !has_changes_requested {
                    if ci_passing || pipeline.is_none() {
                        commands.push(format!("bbr pr merge {}", p.id));
                        commands.push(format!("bbr pr view {}", p.id));
                    } else if ci_running {
                        commands.push("bbr ci watch --logs".to_string());
                        commands.push(format!("bbr pr merge {}", p.id));
                        commands.push(format!("bbr pr view {}", p.id));
                    }
                } else if has_changes_requested {
                    commands.push(format!("bbr pr view {}", p.id));
                } else {
                    commands.push(format!("bbr pr approve {}", p.id));
                    if ci_running {
                        commands.push("bbr ci watch --logs".to_string());
                    }
                    commands.push(format!("bbr pr view {}", p.id));
                }
            }
        }
        None => {
            commands.push("bbr pr create --title \"...\"".to_string());
            match pipeline {
                Some(pl)
                    if pl.state.eq_ignore_ascii_case("FAILED") || !pl.failing_steps.is_empty() =>
                {
                    commands.push("bbr ci logs --failed".to_string());
                    commands.push("bbr ci watch --logs".to_string());
                }
                Some(pl) if is_running_state(&pl.state) => {
                    commands.push("bbr ci watch --logs".to_string());
                    commands.push("bbr open ci".to_string());
                }
                Some(_) => {
                    commands.push("bbr open ci".to_string());
                }
                None => {
                    commands.push("bbr ci status".to_string());
                }
            }
        }
    }

    commands.truncate(3);
    commands
}

/// Whether a pipeline or commit-status state means work is still underway.
///
/// Pipelines report `IN_PROGRESS`/`PENDING`; commit statuses use `INPROGRESS`.
fn is_running_state(state: &str) -> bool {
    ["IN_PROGRESS", "INPROGRESS", "RUNNING", "PENDING"]
        .iter()
        .any(|s| state.eq_ignore_ascii_case(s))
}

fn render_short(out: &StatusOut) -> String {
    let theme = Theme::current();
    let pr = match &out.pr {
        Some(p) => {
            let state = match p.state.to_ascii_uppercase().as_str() {
                "OPEN" => theme.bold(&p.state),
                "MERGED" => theme.success(&p.state),
                _ => theme.error(&p.state),
            };
            format!("{} {}", theme.bold(&format!("#{}", p.id)), state,)
        }
        None => theme.dim("no PR").to_string(),
    };
    let ci = match &out.pipeline {
        Some(p) => {
            let state = match p.state.to_ascii_uppercase().as_str() {
                "SUCCESSFUL" => theme.success(&p.state),
                "FAILED" => theme.error(&p.state),
                _ => theme.warn(&p.state),
            };
            format!("{}  {}", state, human_duration(p.duration_seconds))
        }
        None => theme.dim("no CI").to_string(),
    };
    format!(
        "{}  {}  {}  {} | {}",
        theme.bold(&out.repo.full_name),
        theme.bold(&out.branch),
        truncate(&out.commit, 10),
        pr,
        ci,
    )
}

fn render_pr_section(
    s: &mut String,
    theme: &Theme,
    open_prs: &[BranchPrSummary],
    pipeline: &Option<PipelineSummary>,
) {
    if open_prs.is_empty() {
        s.push_str(&format!(
            "\n  {} PR: none\n",
            theme.dim("(no open PR for this branch)")
        ));
        return;
    }

    for pr in open_prs {
        let rel_time = pr
            .created_on
            .as_ref()
            .map(|t| relative_time(t))
            .unwrap_or_default();
        let rel_str = if rel_time.is_empty() {
            String::new()
        } else {
            format!(" ({})", rel_time)
        };
        let diffstat_str = match (pr.lines_added, pr.lines_removed) {
            (Some(a), Some(r)) => {
                let a_str = format!("+{a}");
                let r_str = format!("-{r}");
                let plus = theme.success(&a_str);
                let minus = theme.error(&r_str);
                format!(" ({plus}, {minus})")
            }
            _ => String::new(),
        };
        s.push_str(&format!(
            "\n{} PR #{} — {}{}{}\n",
            theme.bullet(),
            pr.id,
            pr.state.to_lowercase(),
            diffstat_str,
            rel_str
        ));
        s.push_str(&format!("{}\n", theme.separator()));
        let arrow = if theme.unicode_enabled() { "→" } else { "->" };
        s.push_str(&format!(
            "  {} {} {arrow} {}\n",
            theme.label("Branches:"),
            pr.source,
            pr.destination
        ));
        s.push_str(&format!("  {}{}\n", theme.label("Title:"), pr.title));
        if let Some(desc) = &pr.description {
            let first_line = desc.lines().next().unwrap_or("").trim();
            if !first_line.is_empty() {
                s.push_str(&format!(
                    "  {}{}\n",
                    theme.label("Description:"),
                    truncate(first_line, 80)
                ));
            }
        }
        if let Some(a) = &pr.author {
            s.push_str(&format!("  {}{a}\n", theme.label("Author:")));
        }
        // BranchPrSummary.reviewers is the roll-up from reviewers() (formal
        // reviewers + approving/requesting participants), so this covers
        // web-UI approvals too.
        let reviewer_summaries = &pr.reviewers;
        if !reviewer_summaries.is_empty() {
            let reviewers = reviewer_summaries
                .iter()
                .map(|r| {
                    let status = if r.approved {
                        if theme.unicode_enabled() {
                            " ✅"
                        } else {
                            " (approved)"
                        }
                    } else if r
                        .state
                        .as_deref()
                        .is_some_and(|st| st.eq_ignore_ascii_case("changes_requested"))
                    {
                        if theme.unicode_enabled() {
                            " ❌"
                        } else {
                            " (changes requested)"
                        }
                    } else if theme.unicode_enabled() {
                        " ⏳"
                    } else {
                        " (pending)"
                    };
                    format!("{}{}", r.display_name, status)
                })
                .collect::<Vec<_>>()
                .join(", ");
            s.push_str(&format!("  {}{reviewers}\n", theme.label("Reviewers:")));
        }
        s.push_str(&format!(
            "  {} {}  |  {} {}\n",
            theme.label("Comments:"),
            pr.comment_count,
            theme.label("Tasks:"),
            pr.task_count
        ));

        let approved = reviewer_summaries.iter().filter(|r| r.approved).count();
        let total = reviewer_summaries.len();
        let approvals_str = format!("{approved}/{total} approvals");
        let approvals_colored = if approved == total && total > 0 {
            theme.success(&approvals_str).into_owned()
        } else {
            approvals_str
        };

        let ci_colored = match pipeline {
            Some(p) => match p.state.to_ascii_uppercase().as_str() {
                "SUCCESSFUL" => theme.success("passing").into_owned(),
                "FAILED" | "ERROR" => theme.error("failed").into_owned(),
                "STOPPED" => theme.warn("stopped").into_owned(),
                "EXPIRED" => theme.warn("expired").into_owned(),
                "PAUSED" => theme.warn("paused").into_owned(),
                "PENDING" => theme.warn("pending").into_owned(),
                state if is_running_state(state) => theme.warn("running").into_owned(),
                _ => "unknown".to_string(),
            },
            None => "none".to_string(),
        };

        let conflict_colored = match pr.conflicts {
            Some(true) => theme.error("Conflicts detected").into_owned(),
            Some(false) => theme.success("No conflicts").into_owned(),
            None => theme.warn("Conflict status unknown").into_owned(),
        };

        s.push_str(&format!(
            "  {} {}  |  CI: {}  |  {}\n",
            theme.label("Merge:"),
            approvals_colored,
            ci_colored,
            conflict_colored
        ));

        if let Some(u) = &pr.url {
            s.push_str(&format!("  {}{u}\n", theme.label("URL:")));
        }
    }
}

fn render_pipeline_section(s: &mut String, theme: &Theme, pipeline: &Option<PipelineSummary>) {
    match pipeline {
        Some(p) => {
            let dur_str = human_duration(p.duration_seconds);
            s.push_str(&format!("\n{} Pipeline\n", theme.bullet(),));
            s.push_str(&format!("{}\n", theme.separator()));
            s.push_str(&format!(
                "  {}  {}  ({dur_str})\n",
                theme.status_glyph(&p.state),
                p.state,
            ));
            if let Some(b) = &p.branch {
                s.push_str(&format!("  {}{b}\n", theme.label("Branch:")));
            }
            s.push_str(&format!(
                "  {}{}\n",
                theme.label("Commit:"),
                p.commit.as_deref().unwrap_or("-")
            ));
            if !p.failing_steps.is_empty() {
                s.push_str(&format!(
                    "  {}{}\n",
                    theme.label("Failing:"),
                    p.failing_steps.join(", ")
                ));
            }
            if let Some(u) = &p.url {
                s.push_str(&format!("  {}{u}\n", theme.label("URL:")));
            }
            if !p.steps.is_empty() {
                let max_width = p
                    .steps
                    .iter()
                    .map(|s| s.name.chars().count())
                    .max()
                    .unwrap_or(0)
                    .max(18);
                for st in &p.steps {
                    s.push_str(&format!(
                        "  {} {:<width$}  {}\n",
                        theme.status_glyph(&st.state),
                        st.name,
                        human_duration(st.duration_seconds),
                        width = max_width
                    ));
                }
            }
        }
        None => s.push_str(&format!(
            "\n  {} CI: none\n",
            theme.dim("(no pipeline for this branch)")
        )),
    }
}

fn render_build_statuses(s: &mut String, theme: &Theme, statuses: &[BuildStatusSummary]) {
    if !statuses.is_empty() {
        s.push_str(&format!("\n{} Build Statuses\n", theme.bullet()));
        let mut table = Table::new().headers(["State", "Key"]);
        for cs in statuses {
            table = table.add_row([theme.status_glyph(&cs.state), cs.key.clone()]);
        }
        s.push_str(&table.render());
    }
}

fn render_suggested_commands(s: &mut String, theme: &Theme, cmds: &[String]) {
    if !cmds.is_empty() {
        s.push_str(&format!("\n{}\n", theme.label("Next:")));
        for cmd in cmds {
            s.push_str(&format!("  {cmd}\n"));
        }
    }
}

fn render_human(out: &StatusOut) -> String {
    let theme = Theme::current();
    let mut s = String::new();
    s.push_str(&format!("{}\n", theme.bold(&out.repo.full_name)));
    s.push_str(&format!("{}\n", theme.separator()));
    s.push_str(&format!(
        "{} {}\n",
        theme.label("Branch:"),
        theme.bold(&out.branch)
    ));
    s.push_str(&format!("{} {}\n", theme.label("Commit:"), out.commit));

    render_pr_section(&mut s, theme, &out.open_prs, &out.pipeline);
    render_pipeline_section(&mut s, theme, &out.pipeline);
    render_build_statuses(&mut s, theme, &out.commit_statuses);
    render_suggested_commands(&mut s, theme, &out.suggested_commands);

    s
}

fn render_overview_human(out: &OverviewOut) -> String {
    let theme = Theme::current();
    let mut s = String::new();
    s.push_str(&format!("{}\n", theme.bold(&out.repo.full_name)));
    s.push_str(&format!(
        "Branch: {}  Commit: {}\n",
        theme.bold(&out.branch),
        out.commit
    ));
    s.push_str(&format!("{}\n", theme.separator()));

    render_pr_section(&mut s, theme, &out.open_prs, &out.pipeline);
    render_pipeline_section(&mut s, theme, &out.pipeline);

    if !out.recent_prs.is_empty() {
        s.push_str(&format!("\n{} Recent PRs\n", theme.bullet()));
        let mut table =
            Table::new().headers(["ID", "State", "Title", "Source", "Destination", "Author"]);
        for pr in &out.recent_prs {
            let state = match pr.state.to_ascii_uppercase().as_str() {
                "OPEN" => theme.bold(&pr.state),
                "MERGED" => theme.success(&pr.state),
                _ => theme.dim(&pr.state),
            };
            table = table.add_row([
                pr.id.to_string(),
                state.into_owned(),
                truncate(&pr.title, 50),
                truncate(&pr.source, 25),
                truncate(&pr.destination, 25),
                pr.author.as_deref().unwrap_or("-").to_string(),
            ]);
        }
        s.push_str(&table.render());
    }

    if !out.recent_ci.is_empty() {
        s.push_str(&format!("\n{} Recent CI\n", theme.bullet()));
        let mut table = Table::new().headers(["#", "State", "Branch", "Duration"]);
        for ci in &out.recent_ci {
            let state = match ci.state.to_ascii_uppercase().as_str() {
                "SUCCESSFUL" => theme.success(&ci.state),
                "FAILED" | "ERROR" => theme.error(&ci.state),
                "PAUSED" | "STOPPED" | "EXPIRED" => theme.warn(&ci.state),
                state if is_running_state(state) => theme.warn(&ci.state),
                _ => theme.dim(&ci.state),
            };
            table = table.add_row([
                format!("#{}", ci.build_number),
                state.into_owned(),
                ci.branch.as_deref().unwrap_or("-").to_string(),
                human_duration(ci.duration_seconds),
            ]);
        }
        s.push_str(&table.render());
    }

    render_build_statuses(&mut s, theme, &out.commit_statuses);
    render_suggested_commands(&mut s, theme, &out.suggested_commands);

    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::pr::Participant;

    #[test]
    fn watch_frames_erase_stale_text() {
        let first = watch_frame(true, "head", "a\nbb\n", "foot");
        assert!(
            first.starts_with("\x1B[2J\x1B[H"),
            "first frame clears the screen"
        );
        let next = watch_frame(false, "head", "a\nbb\n", "foot");
        assert!(next.starts_with("\x1B[H") && !next.contains("\x1B[2J"));
        // Every line erases its tail and the frame erases everything below.
        assert_eq!(next.matches("\x1B[K\n").count(), 6);
        assert!(next.ends_with("\x1B[J"));
    }

    #[test]
    fn status_json_keeps_documented_null_fields() {
        let out = StatusOut {
            repo: RepoSummary {
                workspace: "ws".into(),
                slug: "repo".into(),
                full_name: "ws/repo".into(),
            },
            branch: "feat".into(),
            commit: "abc".into(),
            pr: None,
            open_prs: vec![],
            pipeline: None,
            commit_statuses: vec![],
            suggested_commands: vec![],
            rate_limit_remaining: None,
        };
        let json = serde_json::to_value(&out).unwrap();
        assert!(json["pr"].is_null() && json.get("pr").is_some());
        assert!(json["pipeline"].is_null() && json.get("pipeline").is_some());
        assert_eq!(json["open_prs"], serde_json::json!([]));
    }

    #[test]
    fn renders_sections_and_separators() {
        let out = StatusOut {
            repo: RepoSummary {
                workspace: "ws".into(),
                slug: "repo".into(),
                full_name: "ws/repo".into(),
            },
            branch: "feat".into(),
            commit: "abc123".into(),
            pr: Some(BranchPrSummary {
                id: 42,
                state: "OPEN".into(),
                title: "Add stuff".into(),
                source: "feat".into(),
                destination: "main".into(),
                url: Some("https://...".into()),
                author: Some("Alice".into()),
                comment_count: 3,
                task_count: 1,
                reviewers: vec![],
                lines_added: None,
                lines_removed: None,
                created_on: None,
                description: None,
                conflicts: None,
            }),
            open_prs: vec![BranchPrSummary {
                id: 42,
                state: "OPEN".into(),
                title: "Add stuff".into(),
                source: "feat".into(),
                destination: "main".into(),
                url: Some("https://...".into()),
                author: Some("Alice".into()),
                comment_count: 3,
                task_count: 1,
                reviewers: vec![],
                lines_added: None,
                lines_removed: None,
                created_on: None,
                description: None,
                conflicts: None,
            }],
            pipeline: Some(PipelineSummary {
                uuid: "p-1".into(),
                state: "SUCCESSFUL".into(),
                duration_seconds: 468,
                branch: Some("feat".into()),
                commit: Some("abc123".into()),
                url: Some("https://...".into()),
                failing_steps: vec![],
                steps: vec![StepSummary {
                    uuid: "s-1".into(),
                    name: "Build".into(),
                    state: "SUCCESSFUL".into(),
                    duration_seconds: 300,
                }],
            }),
            commit_statuses: vec![],
            suggested_commands: vec!["bbr open pr".into(), "bbr open ci".into()],
            rate_limit_remaining: None,
        };
        let out = render_human(&out);
        assert!(out.contains("ws/repo"), "header with bold repo name");
        assert!(out.contains("Branch:"), "label prefix");
        assert!(out.contains("PR #42"), "PR section");
        assert!(out.contains("●") || out.contains("*"), "bullet marker");
        assert!(out.contains("SUCCESSFUL"), "pipeline state");
        assert!(out.contains("7m 48s"), "human duration");
        assert!(out.contains("Next:"), "suggestions section");
    }

    #[test]
    fn renders_empty_state() {
        let out = StatusOut {
            repo: RepoSummary {
                workspace: "w".into(),
                slug: "r".into(),
                full_name: "w/r".into(),
            },
            branch: "main".into(),
            commit: "abc".into(),
            pr: None,
            open_prs: vec![],
            pipeline: None,
            commit_statuses: vec![],
            suggested_commands: vec![],
            rate_limit_remaining: None,
        };
        let out = render_human(&out);
        assert!(out.contains("no open PR"));
        assert!(out.contains("no pipeline"));
    }

    #[test]
    fn suggests_failed_log_command_for_failed_pipeline() {
        let pipeline = Some(PipelineSummary {
            uuid: "p".into(),
            state: "FAILED".into(),
            duration_seconds: 1,
            branch: Some("main".into()),
            commit: None,
            url: None,
            failing_steps: vec!["tests".into()],
            steps: Vec::new(),
        });
        let commands = suggested_commands(&None, &pipeline);
        assert!(commands.contains(&"bbr ci logs --failed".into()));
    }

    #[test]
    fn suggested_commands_with_pr_uses_open_pr() {
        let pr = Some(BranchPrSummary {
            id: 1,
            state: "OPEN".into(),
            title: "fix".into(),
            source: "f".into(),
            destination: "m".into(),
            url: None,
            author: None,
            comment_count: 0,
            task_count: 0,
            reviewers: vec![],
            lines_added: None,
            lines_removed: None,
            created_on: None,
            description: None,
            conflicts: None,
        });
        let commands = suggested_commands(&pr, &None);
        assert!(
            commands.contains(&"bbr pr approve 1".into())
                || commands.contains(&"bbr pr view 1".into())
        );
        assert!(!commands.contains(&"bbr pr create --title \"...\"".into()));
    }

    #[test]
    fn suggested_commands_with_pr_unapproved() {
        let pr = Some(BranchPrSummary {
            id: 42,
            state: "OPEN".into(),
            title: "fix".into(),
            source: "f".into(),
            destination: "m".into(),
            url: None,
            author: None,
            comment_count: 0,
            task_count: 0,
            reviewers: vec![ReviewerSummary {
                display_name: "Bob".into(),
                approved: false,
                state: None,
            }],
            lines_added: None,
            lines_removed: None,
            created_on: None,
            description: None,
            conflicts: None,
        });
        let commands = suggested_commands(&pr, &None);
        assert_eq!(commands[0], "bbr pr approve 42");
        assert_eq!(commands[1], "bbr pr view 42");
    }

    #[test]
    fn suggested_commands_with_pr_changes_requested() {
        let pr = Some(BranchPrSummary {
            id: 42,
            state: "OPEN".into(),
            title: "fix".into(),
            source: "f".into(),
            destination: "m".into(),
            url: None,
            author: None,
            comment_count: 0,
            task_count: 0,
            reviewers: vec![ReviewerSummary {
                display_name: "Bob".into(),
                approved: false,
                state: Some("changes_requested".into()),
            }],
            lines_added: None,
            lines_removed: None,
            created_on: None,
            description: None,
            conflicts: None,
        });
        let commands = suggested_commands(&pr, &None);
        assert_eq!(commands[0], "bbr pr view 42");
    }

    #[test]
    fn suggested_commands_with_pr_approved_clean() {
        let pr = Some(BranchPrSummary {
            id: 42,
            state: "OPEN".into(),
            title: "fix".into(),
            source: "f".into(),
            destination: "m".into(),
            url: None,
            author: None,
            comment_count: 0,
            task_count: 0,
            reviewers: vec![ReviewerSummary {
                display_name: "Bob".into(),
                approved: true,
                state: Some("approved".into()),
            }],
            lines_added: None,
            lines_removed: None,
            created_on: None,
            description: None,
            conflicts: Some(false),
        });
        let commands = suggested_commands(&pr, &None);
        assert_eq!(commands[0], "bbr pr merge 42");
        assert_eq!(commands[1], "bbr pr view 42");
    }

    #[test]
    fn suggested_commands_without_pr_suggests_create() {
        let commands = suggested_commands(&None, &None);
        assert!(commands.contains(&"bbr pr create --title \"...\"".into()));
    }

    #[test]
    fn suggested_commands_inprogress_pipeline_suggests_watch() {
        let pipeline = Some(PipelineSummary {
            uuid: "p".into(),
            state: "INPROGRESS".into(),
            duration_seconds: 10,
            branch: Some("main".into()),
            commit: None,
            url: None,
            failing_steps: vec![],
            steps: vec![],
        });
        let commands = suggested_commands(&None, &pipeline);
        assert!(commands.contains(&"bbr ci watch --logs".into()));
        assert!(commands.contains(&"bbr open ci".into()));
    }

    #[test]
    fn real_pipeline_in_progress_state_is_recognized_as_running() {
        // Bitbucket pipelines report `IN_PROGRESS` (with an underscore); only
        // commit statuses use `INPROGRESS`.
        for state in ["IN_PROGRESS", "PENDING"] {
            let pipeline = Some(PipelineSummary {
                uuid: "p".into(),
                state: state.into(),
                duration_seconds: 10,
                branch: Some("main".into()),
                commit: None,
                url: None,
                failing_steps: vec![],
                steps: vec![],
            });
            let commands = suggested_commands(&None, &pipeline);
            assert!(commands.contains(&"bbr ci watch --logs".into()), "{state}");
        }
        assert!(is_running_state("in_progress"));
        assert!(!is_running_state("PAUSED"));
        assert!(!is_running_state("SUCCESSFUL"));
    }

    #[test]
    fn suggested_commands_successful_pipeline_suggests_open_ci() {
        let pipeline = Some(PipelineSummary {
            uuid: "p".into(),
            state: "SUCCESSFUL".into(),
            duration_seconds: 10,
            branch: Some("main".into()),
            commit: None,
            url: None,
            failing_steps: vec![],
            steps: vec![],
        });
        let commands = suggested_commands(&None, &pipeline);
        assert!(commands.contains(&"bbr open ci".into()));
    }

    #[test]
    fn suggested_commands_no_pipeline_suggests_ci_status() {
        let commands = suggested_commands(&None, &None);
        assert!(commands.contains(&"bbr ci status".into()));
    }

    #[test]
    fn reviewer_rollup_uses_display_name() {
        let pr = PullRequest {
            id: 1,
            title: "PR".into(),
            state: "OPEN".into(),
            source: crate::api::pr::BranchRef::default(),
            destination: crate::api::pr::BranchRef::default(),
            participants: vec![Participant {
                display_name: "Bob".into(),
                approved: true,
                role: "PARTICIPANT".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let summary = reviewers(&pr);
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0].display_name, "Bob");
        assert!(summary[0].approved);
    }

    #[test]
    fn reviewer_rollup_falls_back_to_user_display_name() {
        let pr = PullRequest {
            id: 1,
            title: "PR".into(),
            state: "OPEN".into(),
            source: crate::api::pr::BranchRef::default(),
            destination: crate::api::pr::BranchRef::default(),
            reviewers: vec![Participant {
                display_name: String::new(),
                approved: false,
                user: Some(crate::api::pr::User {
                    display_name: "Alice".into(),
                    uuid: None,
                    nickname: None,
                    links: None,
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let summary = reviewers(&pr);
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0].display_name, "Alice");
    }

    #[test]
    fn reviewers_uses_reviewers_field_when_non_empty() {
        let pr = PullRequest {
            id: 1,
            title: "PR".into(),
            state: "OPEN".into(),
            source: crate::api::pr::BranchRef::default(),
            destination: crate::api::pr::BranchRef::default(),
            reviewers: vec![Participant {
                display_name: "Bob".into(),
                approved: false,
                ..Default::default()
            }],
            participants: vec![Participant {
                display_name: "Charlie".into(),
                approved: true,
                role: "REVIEWER".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let revs = reviewers(&pr);
        // Roll-up: requested reviewer Bob + approving participant Charlie
        // (distinct people, both kept).
        assert_eq!(revs.len(), 2);
        assert!(revs.iter().any(|r| r.display_name == "Bob"));
        assert!(revs.iter().any(|r| r.display_name == "Charlie"));
    }

    #[test]
    fn reviewers_include_approving_participants_with_participant_role() {
        // Regression: Bitbucket records web-UI approvals from non-reviewers
        // as role=PARTICIPANT. These must count as approvals.
        let pr = PullRequest {
            id: 1,
            title: "PR".into(),
            state: "OPEN".into(),
            source: crate::api::pr::BranchRef::default(),
            destination: crate::api::pr::BranchRef::default(),
            reviewers: vec![],
            participants: vec![Participant {
                display_name: "Web Approver".into(),
                approved: true,
                role: "PARTICIPANT".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let revs = reviewers(&pr);
        assert_eq!(revs.len(), 1);
        assert_eq!(revs[0].display_name, "Web Approver");
        assert!(revs[0].approved);
    }

    #[test]
    fn reviewers_deduplicate_same_person_across_lists() {
        let pr = PullRequest {
            id: 1,
            title: "PR".into(),
            state: "OPEN".into(),
            source: crate::api::pr::BranchRef::default(),
            destination: crate::api::pr::BranchRef::default(),
            reviewers: vec![Participant {
                display_name: "Bob".into(),
                uuid: Some("{bob-uuid}".into()),
                approved: false,
                ..Default::default()
            }],
            participants: vec![
                Participant {
                    display_name: "Bob".into(),
                    uuid: Some("{bob-uuid}".into()),
                    approved: true,
                    role: "PARTICIPANT".into(),
                    ..Default::default()
                },
                Participant {
                    display_name: "Carol".into(),
                    approved: false,
                    role: "PARTICIPANT".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let revs = reviewers(&pr);
        // Bob appears once (merged), pending Carol is excluded entirely.
        assert_eq!(revs.len(), 1);
        assert_eq!(revs[0].display_name, "Bob");
        assert!(
            revs[0].approved,
            "approval from the participants entry wins"
        );
    }

    #[test]
    fn reviewers_exclude_non_action_participants() {
        let pr = PullRequest {
            id: 1,
            title: "PR".into(),
            state: "OPEN".into(),
            source: crate::api::pr::BranchRef::default(),
            destination: crate::api::pr::BranchRef::default(),
            participants: vec![Participant {
                display_name: "DriveBy Commenter".into(),
                approved: false,
                role: "PARTICIPANT".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(reviewers(&pr).is_empty());
    }

    #[test]
    fn reviewers_falls_back_to_participants() {
        let pr = PullRequest {
            id: 1,
            title: "PR".into(),
            state: "OPEN".into(),
            source: crate::api::pr::BranchRef::default(),
            destination: crate::api::pr::BranchRef::default(),
            reviewers: vec![],
            participants: vec![Participant {
                display_name: "Dave".into(),
                approved: true,
                role: "REVIEWER".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let revs = reviewers(&pr);
        assert_eq!(revs.len(), 1);
        assert_eq!(revs[0].display_name, "Dave");
    }

    #[test]
    fn pipeline_summary_builds_from_pipeline() {
        let p = crate::api::pipeline::Pipeline {
            uuid: "{uuid}".into(),
            build_number: 42,
            state: crate::api::pipeline::PipelineState {
                name: "COMPLETED".into(),
                result: Some(crate::api::pipeline::PipelineResult {
                    name: "SUCCESSFUL".into(),
                }),
                stage: None,
            },
            duration_in_seconds: 120,
            target: crate::api::pipeline::PipelineTarget {
                ref_name: Some("main".into()),
                commit: Some(crate::api::pipeline::CommitRef { hash: "abc".into() }),
            },
            links: crate::api::pr::Links {
                html: crate::api::pr::Link {
                    href: Some("https://url".into()),
                },
                self_: None,
            },
            ..Default::default()
        };
        let step = crate::api::pipeline::PipelineStep {
            uuid: "{s}".into(),
            name: "Build".into(),
            state: crate::api::pipeline::PipelineState {
                name: "SUCCESSFUL".into(),
                result: None,
                stage: None,
            },
            duration_in_seconds: 60,
            ..Default::default()
        };
        let summary = pipeline_summary(&p, &[step]);
        assert_eq!(summary.state, "SUCCESSFUL");
        assert_eq!(summary.duration_seconds, 120);
        assert_eq!(summary.steps.len(), 1);
        assert!(summary.failing_steps.is_empty());
    }

    #[test]
    fn pipeline_summary_collects_failing_steps() {
        let p = crate::api::pipeline::Pipeline {
            uuid: "{uuid}".into(),
            build_number: 42,
            state: crate::api::pipeline::PipelineState {
                name: "COMPLETED".into(),
                result: Some(crate::api::pipeline::PipelineResult {
                    name: "FAILED".into(),
                }),
                stage: None,
            },
            duration_in_seconds: 60,
            ..Default::default()
        };
        let step1 = crate::api::pipeline::PipelineStep {
            uuid: "{s1}".into(),
            name: "Build".into(),
            state: crate::api::pipeline::PipelineState {
                name: "SUCCESSFUL".into(),
                result: None,
                stage: None,
            },
            ..Default::default()
        };
        let step2 = crate::api::pipeline::PipelineStep {
            uuid: "{s2}".into(),
            name: "Test".into(),
            state: crate::api::pipeline::PipelineState {
                name: "FAILED".into(),
                result: None,
                stage: None,
            },
            ..Default::default()
        };
        let summary = pipeline_summary(&p, &[step1, step2]);
        assert_eq!(summary.failing_steps, vec!["Test"]);
    }

    #[test]
    fn pr_summary_builds_from_pr() {
        let pr = PullRequest {
            id: 7,
            title: "My PR".into(),
            state: "OPEN".into(),
            comment_count: 3,
            task_count: 1,
            source: crate::api::pr::BranchRef {
                branch: Some(crate::api::pr::Named {
                    name: "feature".into(),
                }),
                ..Default::default()
            },
            destination: crate::api::pr::BranchRef {
                branch: Some(crate::api::pr::Named {
                    name: "main".into(),
                }),
                ..Default::default()
            },
            author: Some(crate::api::pr::Participant {
                display_name: "Alice".into(),
                ..Default::default()
            }),
            links: crate::api::pr::Links {
                html: crate::api::pr::Link {
                    href: Some("https://url".into()),
                },
                self_: None,
            },
            ..Default::default()
        };
        let summary = pr_summary(&pr);
        assert_eq!(summary.id, 7);
        assert_eq!(summary.title, "My PR");
        assert_eq!(summary.author, Some("Alice".into()));
        assert_eq!(summary.comment_count, 3);
        assert_eq!(summary.task_count, 1);
    }

    #[test]
    fn render_short_shows_pr_and_ci() {
        let out = StatusOut {
            repo: RepoSummary {
                workspace: "w".into(),
                slug: "r".into(),
                full_name: "w/r".into(),
            },
            branch: "main".into(),
            commit: "abc123def456".into(),
            pr: Some(BranchPrSummary {
                id: 1,
                state: "OPEN".into(),
                title: "fix".into(),
                source: "f".into(),
                destination: "m".into(),
                url: None,
                author: None,
                comment_count: 0,
                task_count: 0,
                reviewers: vec![],
                lines_added: None,
                lines_removed: None,
                created_on: None,
                description: None,
                conflicts: None,
            }),
            open_prs: vec![BranchPrSummary {
                id: 1,
                state: "OPEN".into(),
                title: "fix".into(),
                source: "f".into(),
                destination: "m".into(),
                url: None,
                author: None,
                comment_count: 0,
                task_count: 0,
                reviewers: vec![],
                lines_added: None,
                lines_removed: None,
                created_on: None,
                description: None,
                conflicts: None,
            }],
            pipeline: Some(PipelineSummary {
                uuid: "p".into(),
                state: "SUCCESSFUL".into(),
                duration_seconds: 42,
                branch: None,
                commit: None,
                url: None,
                failing_steps: vec![],
                steps: vec![],
            }),
            commit_statuses: vec![],
            suggested_commands: vec![],
            rate_limit_remaining: None,
        };
        let short = render_short(&out);
        assert!(short.contains("#1"));
        assert!(short.contains("SUCCESSFUL"));
    }

    #[test]
    fn unknown_conflict_state_is_not_rendered_as_clean() {
        let out = StatusOut {
            repo: RepoSummary {
                workspace: "w".into(),
                slug: "r".into(),
                full_name: "w/r".into(),
            },
            branch: "main".into(),
            commit: "abc".into(),
            pr: None,
            open_prs: vec![BranchPrSummary {
                id: 1,
                state: "OPEN".into(),
                title: "fix".into(),
                source: "f".into(),
                destination: "m".into(),
                url: None,
                author: None,
                comment_count: 0,
                task_count: 0,
                reviewers: vec![],
                lines_added: None,
                lines_removed: None,
                created_on: None,
                description: None,
                conflicts: None,
            }],
            pipeline: None,
            commit_statuses: vec![],
            suggested_commands: vec![],
            rate_limit_remaining: None,
        };
        let human = render_human(&out);
        assert!(human.contains("Conflict status unknown"), "{human}");
        assert!(!human.contains("No conflicts"), "{human}");
    }

    #[test]
    fn render_short_shows_dim_when_no_pr_or_ci() {
        let out = StatusOut {
            repo: RepoSummary {
                workspace: "w".into(),
                slug: "r".into(),
                full_name: "w/r".into(),
            },
            branch: "main".into(),
            commit: "abc".into(),
            pr: None,
            open_prs: vec![],
            pipeline: None,
            commit_statuses: vec![],
            suggested_commands: vec![],
            rate_limit_remaining: None,
        };
        let short = render_short(&out);
        assert!(short.contains("no PR"));
        assert!(short.contains("no CI"));
    }

    #[test]
    fn status_out_serializes_to_json() {
        let out = StatusOut {
            repo: RepoSummary {
                workspace: "w".into(),
                slug: "r".into(),
                full_name: "w/r".into(),
            },
            branch: "b".into(),
            commit: "c".into(),
            pr: None,
            open_prs: vec![],
            pipeline: None,
            commit_statuses: vec![BuildStatusSummary {
                state: "SUCCESSFUL".into(),
                key: "buildkite/test".into(),
                url: "https://url".into(),
            }],
            suggested_commands: vec!["bbr ci status".into()],
            rate_limit_remaining: None,
        };
        let json = serde_json::to_value(&out).unwrap();
        assert_eq!(json["repo"]["full_name"], "w/r");
        assert_eq!(json["commit_statuses"][0]["key"], "buildkite/test");
        assert!(!json["suggested_commands"].as_array().unwrap().is_empty());
    }
}

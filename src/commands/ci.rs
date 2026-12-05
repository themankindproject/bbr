//! `bbr ci` — status / watch / logs.

use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::time;

use crate::api::pipeline::{
    ensure_uuid_braces, normalize_uuid, PipelineStep, StepSummary, TestCase, TestReport,
};
use crate::api::BitbucketClient;
use crate::cli::GlobalArgs;
use crate::commands::notify as notify_backend;
use crate::commands::notify::{parse_notify, NotifyKind};
use crate::commands::{
    aborted, client, confirm_destructive, current_head, ensure_confirmable, human_duration,
    make_formatter, make_spinner, resolve_repo, SpinnerGuard,
};
use crate::error::{BitbucketError, Result};
use crate::output::table::Table;
use crate::output::theme::Theme;

/// Parse a `--notify` CLI value into the (backend, command) tuple.
/// A `None` input yields `None` (no notification); a malformed value is a
/// usage error. The returned option is `None` when no notification was
/// requested, otherwise `Some((kind, maybe_command))`.
fn parse_notify_arg(v: Option<&str>) -> Result<Option<(NotifyKind, Option<String>)>> {
    parse_notify(v).map_err(BitbucketError::Other)
}

/// The instant `secs` seconds after `start`, or `None` for "no deadline":
/// `0` means unlimited, and so does a value too large to represent (a plain
/// `Instant + Duration` panics on overflow, e.g. `--wait-timeout
/// 18446744073709551615`).
pub(crate) fn deadline_after(start: Instant, secs: u64) -> Option<Instant> {
    if secs == 0 {
        return None;
    }
    start.checked_add(Duration::from_secs(secs))
}

/// Consecutive failed polls after which a watch loop gives up. Each failed
/// poll has already been retried by the HTTP client, so this is a sustained
/// outage, not a blip.
pub(crate) const MAX_CONSECUTIVE_POLL_FAILURES: u32 = 10;

/// Triage a failed poll inside a watch loop. Auth and not-found failures
/// cannot heal by retrying and abort immediately; anything else is treated
/// as transient until [`MAX_CONSECUTIVE_POLL_FAILURES`] in a row. `Ok` carries
/// the reason to warn with before retrying on the next tick. Without the cap a
/// watch with no `--wait-timeout` would poll a dead endpoint forever.
pub(crate) fn poll_failed(e: BitbucketError, consecutive_failures: &mut u32) -> Result<String> {
    if matches!(
        e,
        BitbucketError::AuthFailed(_) | BitbucketError::NoCredentials | BitbucketError::NotFound(_)
    ) {
        return Err(e);
    }
    *consecutive_failures += 1;
    if *consecutive_failures >= MAX_CONSECUTIVE_POLL_FAILURES {
        return Err(BitbucketError::Other(format!(
            "giving up after {MAX_CONSECUTIVE_POLL_FAILURES} consecutive failed polls; last error: {e}"
        )));
    }
    Ok(e.to_string())
}

#[derive(Debug, Serialize)]
pub struct CiStatusOut {
    pub branch: String,
    pub pipeline: Option<PipelineOut>,
}

#[derive(Debug, Serialize)]
pub struct CiListOut {
    pub branch: String,
    pub pipelines: Vec<PipelineOut>,
}

#[derive(Debug, Serialize)]
pub struct PipelineOut {
    pub uuid: String,
    pub build_number: u64,
    pub state: String,
    pub duration_seconds: u64,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub steps: Vec<StepSummary>,
}

#[derive(Debug, Serialize)]
pub struct CiWatchOut {
    pub uuid: String,
    pub final_state: String,
    pub duration_seconds: u64,
    pub success: bool,
    /// Why watching stopped: `completed`, `paused` (manual step), or `timed_out`.
    pub outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failing_step: Option<StepSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_log: Option<String>,
    /// Streamed log lines when `--logs` is combined with `--json`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<CiWatchLogLine>,
    /// Set when the final step listing failed. The watch result is still
    /// reported, but the absence of steps is not silent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CiWatchLogLine {
    pub step: String,
    pub line_number: u64,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct CiLogsOut {
    pub pipeline_uuid: String,
    pub step: Option<String>,
    pub step_name: Option<String>,
    pub log: String,
}

/// One complete line emitted by `bbr ci tail --json`.
///
/// `offset` is the byte offset of the *end* of the complete line within the
/// step log. Consumers can persist it and resume with `--from-offset`.
#[derive(Debug, Serialize)]
pub struct CiTailLogEvent {
    pub event: &'static str,
    pub pipeline_uuid: String,
    pub step_uuid: String,
    pub step_name: String,
    pub line: String,
    pub line_number: u64,
    pub offset: u64,
}

/// Final event emitted by `bbr ci tail --json`.
#[derive(Debug, Serialize)]
pub struct CiTailSummaryEvent {
    pub event: &'static str,
    pub pipeline_uuid: String,
    pub step_uuid: String,
    pub step_name: String,
    pub state: String,
}

pub async fn list(g: &GlobalArgs, branch: Option<&str>, limit: u32, no_steps: bool) -> Result<()> {
    let repo = resolve_repo(g)?;
    let branch = match branch {
        Some(b) => b.to_string(),
        None => current_head()?.branch,
    };
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching pipelines...");
    let pipelines = client
        .list_pipelines(&repo.workspace, &repo.slug, Some(&branch), limit)
        .await?;
    spinner.finish();

    let fmt = make_formatter(g);
    if pipelines.is_empty() {
        let out = CiListOut {
            branch: branch.clone(),
            pipelines: Vec::new(),
        };
        let human = format!("No pipelines for branch '{branch}'.");
        return fmt.print(&out, &human);
    }

    let all_steps: Vec<Vec<PipelineStep>> = if no_steps {
        pipelines.iter().map(|_| Vec::new()).collect()
    } else {
        use futures::StreamExt;

        // Only fetch steps for non-terminal pipelines — terminal results are
        // stable and the pipeline-level state row is enough for listing.
        let step_futures = pipelines.iter().map(|p| {
            let client = &client;
            let workspace = &repo.workspace;
            let slug = &repo.slug;
            async move {
                if p.is_terminal() {
                    Ok(Vec::new())
                } else {
                    steps_for_pipeline(client, workspace, slug, &p.uuid).await
                }
            }
        });
        // `buffered` preserves input order. `buffer_unordered` returned
        // completion order, so the positional zip below attached one
        // pipeline's steps to another. Step-fetch failures are propagated
        // instead of being rendered as "no steps".
        futures::stream::iter(step_futures)
            .buffered(5)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()?
    };

    let pips: Vec<PipelineOut> = pipelines
        .iter()
        .zip(all_steps.iter())
        .map(|(p, raw_steps)| PipelineOut {
            uuid: p.uuid.clone(),
            build_number: p.build_number,
            state: p.state_name().to_string(),
            duration_seconds: p.duration_in_seconds,
            branch: p.target.ref_name.clone(),
            commit: p.target.commit.as_ref().map(|c| c.hash.clone()),
            steps: raw_steps.iter().map(step_out).collect(),
        })
        .collect();

    let theme = Theme::current();
    let mut human = format!("Branch: {}\n", theme.bold(&branch));
    human.push_str(&format!("{}\n", theme.separator()));
    let mut table = Table::new().headers(["#", "State", "Step", "Duration"]);
    for p in &pips {
        let state_label = theme.state_label(&p.state);
        if p.steps.is_empty() {
            table = table.add_row([
                format!("#{}", p.build_number),
                state_label.to_string(),
                theme.dim("-").into_owned(),
                human_duration(p.duration_seconds),
            ]);
        }
        for s in &p.steps {
            table = table.add_row([
                format!("#{}", p.build_number),
                state_label.to_string(),
                format!("{} {}", theme.status_glyph(&s.state), theme.bold(&s.name),),
                human_duration(s.duration_seconds),
            ]);
        }
    }
    human.push_str(&table.render());
    let out = CiListOut {
        branch,
        pipelines: pips,
    };
    fmt.print(&out, &human)
}

pub async fn status(g: &GlobalArgs, branch: Option<&str>) -> Result<()> {
    let repo = resolve_repo(g)?;
    let branch = match branch {
        Some(b) => b.to_string(),
        None => current_head()?.branch,
    };
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching pipeline...");
    let pipeline = client
        .latest_pipeline(&repo.workspace, &repo.slug, Some(&branch))
        .await?
        .ok_or_else(|| BitbucketError::NotFound(format!("no pipeline for branch '{branch}'")))?;
    spinner.set_message("Fetching steps...");
    let steps = steps_for_pipeline(&client, &repo.workspace, &repo.slug, &pipeline.uuid)
        .await?
        .iter()
        .map(step_out)
        .collect::<Vec<_>>();
    spinner.finish();

    let out = CiStatusOut {
        branch: branch.clone(),
        pipeline: Some(PipelineOut {
            uuid: pipeline.uuid.clone(),
            build_number: pipeline.build_number,
            state: pipeline.state_name().to_string(),
            duration_seconds: pipeline.duration_in_seconds,
            branch: pipeline.target.ref_name.clone(),
            commit: pipeline.target.commit.as_ref().map(|c| c.hash.clone()),
            steps,
        }),
    };

    let fmt = make_formatter(g);
    let human = render_status(&out);
    fmt.print(&out, &human)
}

/// Options for [`watch`].
#[derive(Debug, Clone, Default)]
pub struct WatchOptions {
    pub interval: u64,
    pub include_logs: bool,
    pub notify: Option<String>,
    pub line_numbers: bool,
    pub from_offset: u64,
    /// Give up after this many seconds; `0` waits indefinitely.
    pub timeout_secs: u64,
}

/// Why [`watch`] stopped polling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchOutcome {
    Completed,
    Paused,
    TimedOut,
}

impl WatchOutcome {
    fn as_str(self) -> &'static str {
        match self {
            WatchOutcome::Completed => "completed",
            WatchOutcome::Paused => "paused",
            WatchOutcome::TimedOut => "timed_out",
        }
    }
}

pub async fn watch(g: &GlobalArgs, branch: Option<&str>, opts: WatchOptions) -> Result<()> {
    let WatchOptions {
        interval,
        include_logs,
        notify,
        line_numbers,
        from_offset,
        timeout_secs,
    } = opts;
    let notify = parse_notify_arg(notify.as_deref())?;
    let repo = resolve_repo(g)?;
    let branch = match branch {
        Some(b) => b.to_string(),
        None => current_head()?.branch,
    };
    let client = client(g)?;

    let initial = client
        .latest_pipeline(&repo.workspace, &repo.slug, Some(&branch))
        .await?
        .ok_or_else(|| BitbucketError::NotFound(format!("no pipeline for branch '{branch}'")))?;

    let uuid = initial.uuid.clone();
    let theme = Theme::current();

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    // Requested output (log lines, transitions, warnings) must survive a
    // hidden spinner (`--quiet`, piped stderr); JSON mode keeps stderr quiet.
    let emit = |line: String| {
        if !g.json {
            spinner.println_visible(line);
        }
    };
    spinner.println(format!("Watching pipeline {uuid} on {branch}..."));

    // Track per-step byte offsets, last known state for transition detection,
    // whether we've printed the step header yet, and per-step line numbers.
    struct StepLogState {
        offset: u64,
        prev_state: String,
        header_printed: bool,
        line_no: u64,
        /// Log fetches made after the step reached a terminal state.
        terminal_polls: u8,
        /// Terminal and fully streamed: no further log requests needed.
        drained: bool,
        /// Bytes after the last newline, held until the line completes or the
        /// step finishes. Raw bytes: a log may not be valid UTF-8.
        pending: Vec<u8>,
    }

    // Always present: it stays empty unless `include_logs`, and an empty map
    // costs nothing. Keeping it unconditional removes the `Option` (and the
    // `unwrap()`s that paired with it) so the "some iff include_logs"
    // invariant cannot be broken by a later edit.
    let mut log_state: std::collections::HashMap<String, StepLogState> =
        std::collections::HashMap::new();
    // --from-offset resumes the first step that streams (the reconnect case);
    // subsequent steps start at byte 0.
    let mut resume_offset_remaining = from_offset;
    // Last successful step listing, reused when a refresh fails so a transient
    // error neither stalls streaming silently nor forgets known steps.
    let mut known_steps: Vec<PipelineStep> = Vec::new();

    // JSON output is a single document, so live log lines are collected here
    // and attached to the final object. Emitting them immediately would break
    // JSON consumers.
    let mut captured_logs: Vec<CiWatchLogLine> = Vec::new();

    let mut current = initial;
    let watch_started = Instant::now();
    let deadline = deadline_after(watch_started, timeout_secs);
    let mut poll_failures = 0u32;
    let mut current_step_name: Option<String> = None;
    let outcome = loop {
        let is_terminal = current.is_terminal();

        if include_logs {
            match client
                .list_all_steps(&repo.workspace, &repo.slug, &uuid)
                .await
            {
                Ok(steps) => known_steps = steps,
                Err(e) => {
                    if matches!(e, BitbucketError::AuthFailed(_)) {
                        return Err(e);
                    }
                    emit(format!(
                        "warning: failed to list pipeline steps ({e}), retrying next tick"
                    ));
                }
            }
            let steps = &known_steps;

            // When parallel steps stream at once, tag each line with its step
            // name so interleaved output stays readable. Sequential pipelines
            // (one active step) keep the clean unlabeled format.
            // Only steps actually running count: pending/ready ones have no
            // output yet, so a sequential pipeline never gets tags.
            let concurrent = steps.iter().filter(|s| is_in_progress(s)).count() >= 2;
            current_step_name = steps
                .iter()
                .find(|s| !s.is_terminal())
                .map(|s| s.name.clone());

            // --from-offset: seed the resume byte offset into the step that's
            // currently running (or the last step if the pipeline already
            // finished). Applied once, to the first poll that sees steps.
            if resume_offset_remaining > 0 {
                if let Some(target) = steps
                    .iter()
                    .find(|s| !s.is_terminal())
                    .or_else(|| steps.last())
                {
                    log_state.insert(
                        target.uuid.clone(),
                        StepLogState {
                            offset: resume_offset_remaining,
                            prev_state: String::new(),
                            header_printed: false,
                            line_no: 1,
                            terminal_polls: 0,
                            drained: false,
                            pending: Vec::new(),
                        },
                    );
                    resume_offset_remaining = 0;
                }
            }

            for step in steps {
                let state = log_state
                    .entry(step.uuid.clone())
                    .or_insert_with(|| StepLogState {
                        offset: 0,
                        prev_state: String::new(),
                        header_printed: false,
                        line_no: 1,
                        terminal_polls: 0,
                        drained: false,
                        pending: Vec::new(),
                    });
                if state.drained {
                    continue;
                }

                let step_state_name = step.state_name().to_string();

                // Print state transition
                if !state.prev_state.is_empty()
                    && state.prev_state != step_state_name
                    && state.header_printed
                {
                    let prefix = if theme.unicode_enabled() { "│" } else { "|" };
                    emit(render_step_transition(
                        theme,
                        Some(&step.name),
                        prefix,
                        &state.prev_state,
                        &step_state_name,
                    ));
                }
                state.prev_state = step_state_name;
                // A pending step has no log file at all: Bitbucket answers
                // 404 until the step starts producing output, so don't ask
                // for it on every tick.
                if step.state.name.eq_ignore_ascii_case("PENDING") {
                    continue;
                }
                // A finished step's log can still be flushing, so it is polled
                // until a fetch brings nothing new, then skipped instead of
                // re-requested on every remaining tick.
                let step_done = step.is_terminal();

                let (body, range_honored) = match client
                    .step_log_range_bytes(
                        &repo.workspace,
                        &repo.slug,
                        &uuid,
                        &step.uuid,
                        state.offset,
                    )
                    .await
                {
                    Ok(response) => response,
                    Err(error) => {
                        // Bitbucket 404s the step-log endpoint while the log
                        // file does not exist yet: the step is still pending,
                        // has not flushed its first bytes, or a finished
                        // step's log was moved to long-term storage. That is
                        // an expected state while watching — warning on every
                        // tick flooded the terminal with "HTTP 404" lines. A
                        // finished step whose log never materialises still
                        // counts toward the drain window below so it stops
                        // being re-requested on every remaining tick.
                        if matches!(error, BitbucketError::NotFound(_)) {
                            if step_done {
                                state.terminal_polls = state.terminal_polls.saturating_add(1);
                                state.drained = state.terminal_polls > 1;
                            }
                            crate::log_debug!("no step log yet for {} ({error})", step.name);
                            continue;
                        }
                        emit(format!(
                            "warning: failed to stream logs for {}: {error}",
                            step.name
                        ));
                        continue;
                    }
                };
                let (chunk, reset_offset) = unseen_log_chunk(&body, range_honored, state.offset);
                if reset_offset {
                    state.offset = 0;
                    // The server ignored the range and the old offset no
                    // longer exists: buffered partial bytes are stale.
                    state.pending.clear();
                }

                if !chunk.is_empty() {
                    if !state.header_printed {
                        emit(render_watch_step_header(
                            theme,
                            &step.name,
                            step.state_name(),
                        ));
                        state.header_printed = true;
                    }

                    // Complete lines are emitted immediately; the trailing
                    // partial line is buffered across polls. A terminal step's
                    // final unterminated line is flushed on this poll, which
                    // the old hold-back-until-next-poll logic dropped when the
                    // watch loop exited as soon as the pipeline was terminal.
                    let mut combined = std::mem::take(&mut state.pending);
                    combined.extend_from_slice(chunk);
                    let emit_end = if step_done {
                        combined.len()
                    } else {
                        complete_lines_end(&combined)
                    };

                    if emit_end > 0 {
                        let label = concurrent.then(|| step_tag(&step.name));
                        // Offsets and line cuts are in raw bytes; only the
                        // text shown is decoded (lossily).
                        let text = String::from_utf8_lossy(&combined[..emit_end]);
                        for line in text.lines() {
                            let num = line_numbers.then_some(state.line_no);
                            if g.json {
                                captured_logs.push(CiWatchLogLine {
                                    step: step.name.clone(),
                                    line_number: state.line_no,
                                    text: crate::output::sanitize_log_line(line).into_owned(),
                                });
                            }
                            emit(render_watch_log_line(theme, label.as_deref(), num, line));
                            state.line_no += 1;
                        }
                    }
                    state.pending = combined[emit_end..].to_vec();
                    // All fetched bytes are consumed; pending bytes are held
                    // in memory, so the next range starts after them.
                    state.offset = state.offset.saturating_add(chunk.len() as u64);
                }
                if step_done {
                    // A terminal step whose final chunk arrived earlier may
                    // still have a buffered partial line.
                    if !state.pending.is_empty() {
                        if !state.header_printed {
                            emit(render_watch_step_header(
                                theme,
                                &step.name,
                                step.state_name(),
                            ));
                            state.header_printed = true;
                        }
                        let label = concurrent.then(|| step_tag(&step.name));
                        let text = String::from_utf8_lossy(&state.pending);
                        for line in text.lines() {
                            let num = line_numbers.then_some(state.line_no);
                            if g.json {
                                captured_logs.push(CiWatchLogLine {
                                    step: step.name.clone(),
                                    line_number: state.line_no,
                                    text: crate::output::sanitize_log_line(line).into_owned(),
                                });
                            }
                            emit(render_watch_log_line(theme, label.as_deref(), num, line));
                            state.line_no += 1;
                        }
                        state.pending.clear();
                    }
                    state.terminal_polls = state.terminal_polls.saturating_add(1);
                    state.drained = chunk.is_empty() && state.pending.is_empty();
                }
            }
        }

        if is_terminal {
            break WatchOutcome::Completed;
        }
        if current.is_paused() {
            break WatchOutcome::Paused;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            break WatchOutcome::TimedOut;
        }
        // Rich spinner: state · current step · elapsed. Elapsed is derived
        // from the pipeline's created_on so it's correct even when we attach
        // to an already-running pipeline.
        let elapsed = pipeline_elapsed_secs(current.created_on.as_deref(), watch_started);
        let msg = match &current_step_name {
            Some(name) if include_logs => format!(
                "{} · {} · {}",
                current.state_name(),
                crate::commands::truncate(name, 30),
                human_duration(elapsed)
            ),
            _ => format!("{} · {}", current.state_name(), human_duration(elapsed)),
        };
        spinner.set_message(msg);
        let mut pause = Duration::from_secs(interval.max(1));
        if let Some(d) = deadline {
            pause = pause.min(d.saturating_duration_since(Instant::now()));
        }
        time::sleep(pause).await;
        // Poll errors are usually transient (network blip, timeout, 5xx): warn
        // and keep watching on the next tick instead of aborting a
        // long-running watch. Auth and not-found failures are fatal —
        // retrying can't fix those — and so is a long unbroken run of
        // failures, which would otherwise spin forever without a timeout.
        match client
            .get_pipeline(&repo.workspace, &repo.slug, &uuid)
            .await
        {
            Ok(p) => {
                current = p;
                poll_failures = 0;
            }
            Err(e) => {
                let reason = poll_failed(e, &mut poll_failures)?;
                emit(format!(
                    "warning: poll failed ({reason}), retrying next tick"
                ));
            }
        }
    };
    spinner.finish();
    if let Some((kind, cmd)) = &notify {
        let msg = watch_notify_message(&branch, outcome, current.state_name(), timeout_secs);
        notify_backend::notify(*kind, &msg, cmd.as_deref(), g.json);
    }

    let (raw_steps, steps_error) =
        match steps_for_pipeline(&client, &repo.workspace, &repo.slug, &uuid).await {
            Ok(steps) => (steps, None),
            Err(e) => {
                emit(format!("warning: failed to list pipeline steps ({e})"));
                (Vec::new(), Some(e.to_string()))
            }
        };
    let steps = raw_steps.iter().map(step_out).collect::<Vec<_>>();

    let final_state = current.state_name().to_string();
    let success =
        outcome == WatchOutcome::Completed && final_state.eq_ignore_ascii_case("SUCCESSFUL");
    let failing_step = pick_failed_step(&raw_steps);
    // `failure_log_partial`: the excerpt is only the end of a longer log, so
    // line numbers in it are not positions in the log.
    let mut failure_log_partial = false;
    let failure_log = if outcome == WatchOutcome::Completed && !success && !include_logs {
        // If --logs was on, we already streamed everything — no need to
        // dump the tail again. Only fetch the tail when --logs is off
        // (classic behavior: show last 120 lines of failing step on failure).
        //
        // The excerpt only needs the end of the log, so request the last
        // 64 KiB (`Range: bytes=-65536`) instead of downloading a
        // potentially multi-MB log in full. When the server (or an
        // intermediary) ignores the Range header the whole log arrives and
        // only its tail is kept.
        match failing_step.or_else(|| raw_steps.last()) {
            // An expired or stopped pipeline may never have run a step.
            None => None,
            // A missing log (404 — moved to long-term storage or never
            // written) or any other fetch failure must not fail a watch whose
            // result is already known: the pipeline's own exit code (5) is
            // the contract, not the excerpt fetch. No log at all omits the
            // excerpt instead of rendering an empty "last 120 log lines".
            Some(step) => match client
                .step_log_suffix_bytes(
                    &repo.workspace,
                    &repo.slug,
                    &uuid,
                    &step.uuid,
                    FAILURE_LOG_TAIL_BYTES as u64,
                )
                .await
            {
                Ok((bytes, honored)) => failure_log_tail(bytes, honored, FAILURE_LOG_TAIL_BYTES)
                    .map(|(text, partial)| {
                        failure_log_partial = partial;
                        text
                    }),
                Err(_) => None,
            },
        }
    } else {
        None
    };

    let out = CiWatchOut {
        uuid: uuid.clone(),
        final_state: final_state.clone(),
        duration_seconds: current.duration_in_seconds,
        success,
        outcome: outcome.as_str(),
        failing_step: failing_step.map(step_out),
        failure_log: failure_log.clone(),
        logs: captured_logs,
        steps_error,
    };

    let fmt = make_formatter(g);
    let mut human = match outcome {
        WatchOutcome::Completed => format!(
            "Pipeline {} in {}",
            theme.status_glyph(&final_state),
            human_duration(out.duration_seconds)
        ),
        WatchOutcome::Paused => format!(
            "Pipeline {} — paused at a manual step after {}",
            theme.status_glyph(&final_state),
            human_duration(watch_started.elapsed().as_secs())
        ),
        WatchOutcome::TimedOut => format!(
            "Pipeline {} — still {} after waiting {}",
            theme.status_glyph(&final_state),
            final_state,
            human_duration(timeout_secs)
        ),
    };
    let max_width = steps
        .iter()
        .map(|s| s.name.chars().count())
        .max()
        .unwrap_or(0)
        .max(18);
    for s in &steps {
        human.push_str(&format!(
            "\n  {} {:<width$}  {}",
            theme.status_glyph(&s.state),
            s.name,
            human_duration(s.duration_seconds),
            width = max_width
        ));
    }
    if let Some(log) = failure_log {
        if let Some(step) = &out.failing_step {
            human.push_str(&format!("\n\nFailing step: {}", step.name));
        }
        // Smart failure extraction: show the first error line with context
        // instead of a blind tail. Falls back to the last 120 lines when
        // nothing in the log classifies as an error.
        match extract_failure_context(&log, 10, 30) {
            Some((line_no, excerpt)) => {
                // Line numbers only mean something for a complete log.
                if failure_log_partial {
                    human.push_str(
                        "\n\n--- first error (in the last 64 KiB of the log) ± context ---\n",
                    );
                } else {
                    human.push_str(&format!(
                        "\n\n--- first error (line {line_no}) ± context ---\n"
                    ));
                }
                human.push_str(&highlight_log_chunk(theme, &excerpt));
            }
            None => {
                human.push_str("\n\n--- last 120 log lines ---\n");
                human.push_str(&last_lines(&log, 120));
            }
        }
    }
    fmt.print(&out, &human)?;

    match outcome {
        WatchOutcome::Completed if success => Ok(()),
        // Any completed pipeline that did not succeed (FAILED, ERROR, STOPPED,
        // EXPIRED) keeps the documented exit 5, so `ci watch && deploy` never
        // proceeds without a green build.
        WatchOutcome::Completed => Err(BitbucketError::PipelineFailed {
            build_number: Some(current.build_number),
            branch: Some(branch),
        }),
        WatchOutcome::Paused => Err(BitbucketError::Other(format!(
            "pipeline #{} on {branch} is paused at a manual step; run the step in Bitbucket, then watch again",
            current.build_number
        ))),
        WatchOutcome::TimedOut => Err(BitbucketError::Other(format!(
            "pipeline #{} on {branch} is still {final_state} after --wait-timeout {timeout_secs}s",
            current.build_number
        ))),
    }
}

/// Stream step logs in real time using HTTP Range requests.
///
/// With `all`, auto-advances to the next step when the current one finishes,
/// following the whole pipeline. `from_offset` resumes the first step from a
/// byte offset (reconnect after a dropped `tail`).
#[allow(clippy::too_many_arguments)]
pub async fn tail(
    g: &GlobalArgs,
    step: Option<&str>,
    pipeline: Option<&str>,
    branch: Option<&str>,
    interval: u64,
    follow: bool,
    notify: Option<String>,
    all: bool,
    line_numbers: bool,
    from_offset: u64,
) -> Result<()> {
    let notify = parse_notify_arg(notify.as_deref())?;
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let theme = Theme::current();

    // Resolve the pipeline UUID. An explicit UUID needs no local Git branch.
    let pipeline_uuid = match pipeline {
        Some(u) => ensure_uuid_braces(u),
        None => {
            let branch = match branch {
                Some(branch) => branch.to_string(),
                None => current_head()?.branch,
            };
            let p = client
                .latest_pipeline(&repo.workspace, &repo.slug, Some(&branch))
                .await?
                .ok_or_else(|| {
                    BitbucketError::NotFound(format!("no pipeline for branch '{branch}'"))
                })?;
            p.uuid
        }
    };

    // Resolve which step to tail.
    let steps = client
        .list_all_steps(&repo.workspace, &repo.slug, &pipeline_uuid)
        .await?;

    let selected = match step {
        Some(selector) => {
            let selector_uuid = normalize_uuid(selector);
            steps
                .iter()
                .find(|s| {
                    normalize_uuid(&s.uuid) == selector_uuid
                        || s.name.eq_ignore_ascii_case(selector)
                })
                .ok_or_else(|| BitbucketError::NotFound(format!("no step matching '{selector}'")))?
                .clone()
        }
        None => steps
            .iter()
            .find(|s| !s.is_terminal())
            .or_else(|| steps.last())
            .ok_or_else(|| BitbucketError::NotFound("no steps for pipeline".into()))?
            .clone(),
    };

    let step_name = selected.name.clone();
    let step_uuid = selected.uuid.clone();
    let short_uuid = step_uuid.trim_matches(|c| c == '{' || c == '}');

    // Fetch the pipeline to get its build number.
    let pipeline = client
        .get_pipeline(&repo.workspace, &repo.slug, &pipeline_uuid)
        .await?;
    let build_number = pipeline.build_number;
    let pipe_state = pipeline.state_name().to_string();

    // Clear the spinner before streaming.
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.finish();

    let header = render_tail_header(
        theme,
        &step_name,
        build_number,
        short_uuid,
        pipe_state.as_str(),
    );
    if g.json {
        crate::output::json::print_ndjson(&CiTailSummaryEvent {
            event: "header",
            pipeline_uuid: pipeline_uuid.clone(),
            step_uuid: step_uuid.clone(),
            step_name: step_name.clone(),
            state: pipe_state.clone(),
        })?;
    } else {
        crate::output::print_block(&format!("{header}\n"))?;
    }

    let mut offset: u64 = from_offset;
    let mut prev_state = selected.state_name().to_string();
    let mut step_is_terminal = selected.is_terminal();
    let started = Instant::now();
    let mut nums = LineNumState::new(1);
    let mut current_step_uuid = step_uuid.clone();
    let mut current_step_name = step_name.clone();
    // Steps already tailed — auto-advance never revisits a step.
    let mut tailed: std::collections::HashSet<String> =
        std::collections::HashSet::from([step_uuid.clone()]);

    'steps: loop {
        // Stream the current step until it reaches a terminal state.
        loop {
            let log_response = client
                .step_log_range_bytes(
                    &repo.workspace,
                    &repo.slug,
                    &pipeline_uuid,
                    &current_step_uuid,
                    offset,
                )
                .await;

            match log_response {
                Ok((body, range_honored)) => {
                    let (chunk, reset_offset) = unseen_log_chunk(&body, range_honored, offset);
                    if reset_offset {
                        offset = 0;
                    }

                    if !chunk.is_empty() {
                        // Only emit up to the last complete line. If the chunk
                        // doesn't end with '\n', hold back the partial trailing
                        // line so the next poll re-fetches it complete. Once
                        // the step is terminal nothing more will complete it,
                        // so its final unterminated line is printed too.
                        let printable_end = if step_is_terminal {
                            chunk.len()
                        } else {
                            complete_lines_end(chunk)
                        };

                        if printable_end > 0 {
                            let printable = &chunk[..printable_end];
                            if g.json {
                                emit_tail_log_json(
                                    &pipeline_uuid,
                                    &current_step_uuid,
                                    &current_step_name,
                                    printable,
                                    &mut nums,
                                    &mut offset,
                                )?;
                            } else {
                                let text = String::from_utf8_lossy(printable);
                                let rendered = if line_numbers {
                                    render_log_chunk_numbered(theme, &text, &mut nums)
                                } else {
                                    highlight_log_chunk(theme, &text)
                                };
                                crate::output::print_block(&rendered)?;
                                offset += printable_end as u64;
                            }
                        }
                    }
                }
                Err(error) => {
                    // No log file yet (step pending / no output flushed) is
                    // the same expected 404 as in `watch`: keep polling
                    // quietly instead of warning on every tick.
                    if matches!(error, BitbucketError::NotFound(_)) {
                        crate::log_debug!("no step log yet for {current_step_name} ({error})");
                    } else if !g.json {
                        crate::log_warn!("failed to stream logs for {current_step_name}: {error}");
                    }
                }
            }

            if step_is_terminal {
                break;
            }

            time::sleep(Duration::from_secs(interval.max(1))).await;
            let fresh_steps = match client
                .list_all_steps(&repo.workspace, &repo.slug, &pipeline_uuid)
                .await
            {
                Ok(steps) => steps,
                Err(e) => {
                    if matches!(e, BitbucketError::AuthFailed(_)) {
                        return Err(e);
                    }
                    if !g.json {
                        crate::log_warn!(
                            "failed to refresh pipeline steps ({e}), retrying next tick"
                        );
                    }
                    Vec::new()
                }
            };
            if let Some(fresh) = fresh_steps.iter().find(|s| s.uuid == current_step_uuid) {
                let new_state = fresh.state_name().to_string();
                if new_state != prev_state {
                    if !g.json {
                        let dash = if theme.unicode_enabled() {
                            "──"
                        } else {
                            "--"
                        };
                        crate::output::print_block(&format!(
                            "{}\n",
                            render_step_transition(theme, None, dash, &prev_state, &new_state)
                        ))?;
                    }
                    prev_state = new_state;
                }
                step_is_terminal = fresh.is_terminal();
            }
        }

        // --all: auto-advance to the next step when the pipeline is still
        // going. Prefer a step that's already running; fall back to the next
        // pending step so we attach before it starts.
        if all {
            let pipeline_done = match client
                .get_pipeline(&repo.workspace, &repo.slug, &pipeline_uuid)
                .await
            {
                Ok(p) => p.is_terminal(),
                Err(e) => {
                    if !g.json {
                        crate::log_warn!(
                            "could not check pipeline state ({e}); not advancing to further steps"
                        );
                    }
                    true
                }
            };
            if !pipeline_done {
                let fresh_steps = match client
                    .list_all_steps(&repo.workspace, &repo.slug, &pipeline_uuid)
                    .await
                {
                    Ok(steps) => steps,
                    Err(e) => {
                        if !g.json {
                            crate::log_warn!("could not refresh pipeline steps ({e})");
                        }
                        Vec::new()
                    }
                };
                let next = fresh_steps
                    .iter()
                    .find(|s| !tailed.contains(&s.uuid) && !s.is_terminal())
                    .or_else(|| fresh_steps.iter().find(|s| !tailed.contains(&s.uuid)));
                if let Some(next_step) = next {
                    current_step_uuid = next_step.uuid.clone();
                    current_step_name = next_step.name.clone();
                    tailed.insert(current_step_uuid.clone());
                    offset = 0;
                    // Keep numbering continuous across auto-advanced steps;
                    // resetting to 1 made `--line-numbers --all` restart for
                    // every step.
                    let next_line = nums.next;
                    nums = LineNumState::new(next_line);
                    prev_state = next_step.state_name().to_string();
                    step_is_terminal = next_step.is_terminal();
                    if g.json {
                        crate::output::json::print_ndjson(&CiTailSummaryEvent {
                            event: "header",
                            pipeline_uuid: pipeline_uuid.clone(),
                            step_uuid: current_step_uuid.clone(),
                            step_name: current_step_name.clone(),
                            state: next_step.state_name().to_string(),
                        })?;
                    } else {
                        let short = current_step_uuid.trim_matches(|c| c == '{' || c == '}');
                        let header = render_tail_header(
                            theme,
                            &current_step_name,
                            build_number,
                            short,
                            next_step.state_name(),
                        );
                        crate::output::print_block(&format!("\n{header}\n"))?;
                    }
                    continue 'steps;
                }
            }
        }

        // Not advancing — if --follow, poll a bit after terminal to catch
        // flushing logs, then exit.
        if follow {
            for _ in 0..3 {
                time::sleep(Duration::from_secs(interval.max(1))).await;
                let (body, range_honored) = match client
                    .step_log_range_bytes(
                        &repo.workspace,
                        &repo.slug,
                        &pipeline_uuid,
                        &current_step_uuid,
                        offset,
                    )
                    .await
                {
                    Ok(response) => response,
                    Err(error) => {
                        // No log file (404): nothing left to flush — stop
                        // instead of warning on every retry.
                        if matches!(error, BitbucketError::NotFound(_)) {
                            crate::log_debug!("no step log yet for {current_step_name} ({error})");
                            break;
                        }
                        if !g.json {
                            crate::log_warn!(
                                "failed to stream logs for {current_step_name}: {error}"
                            );
                        }
                        continue;
                    }
                };
                let (chunk, reset_offset) = unseen_log_chunk(&body, range_honored, offset);
                if reset_offset {
                    offset = 0;
                }
                if chunk.is_empty() {
                    break;
                }
                // The step is terminal here, so a final line without a
                // newline is complete as it stands: print everything.
                let printable = chunk;
                if g.json {
                    emit_tail_log_json(
                        &pipeline_uuid,
                        &current_step_uuid,
                        &current_step_name,
                        printable,
                        &mut nums,
                        &mut offset,
                    )?;
                } else {
                    let text = String::from_utf8_lossy(printable);
                    let rendered = if line_numbers {
                        render_log_chunk_numbered(theme, &text, &mut nums)
                    } else {
                        highlight_log_chunk(theme, &text)
                    };
                    crate::output::print_block(&rendered)?;
                    offset += printable.len() as u64;
                }
            }
        }
        break;
    }

    // Exit summary
    if g.json {
        crate::output::json::print_ndjson(&CiTailSummaryEvent {
            event: "summary",
            pipeline_uuid,
            step_uuid: current_step_uuid.clone(),
            step_name: current_step_name.clone(),
            state: prev_state.clone(),
        })?;
    } else {
        let elapsed = started.elapsed();
        let summary = render_tail_exit_summary(
            theme,
            &current_step_name,
            &prev_state,
            elapsed.as_secs_f64(),
        );
        crate::output::print_block(&format!("\n{summary}\n"))?;
    }
    // `notify` honors JSON mode internally (bell only); gating the whole call
    // on human output silently disabled `--notify` under `--json`.
    if let Some((kind, cmd)) = &notify {
        let msg = format!("step '{}' reached {}", current_step_name, prev_state);
        notify_backend::notify(*kind, &msg, cmd.as_deref(), g.json);
    }

    Ok(())
}

pub async fn logs(
    g: &GlobalArgs,
    uuid: Option<&str>,
    step: Option<&str>,
    failed: bool,
    latest: bool,
    output: Option<&str>,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let (uuid, smart_default) = match uuid {
        Some(uuid) => (ensure_uuid_braces(uuid), false),
        None => {
            let branch = current_head()?.branch;
            let pipeline = client
                .latest_pipeline(&repo.workspace, &repo.slug, Some(&branch))
                .await?
                .ok_or_else(|| {
                    BitbucketError::NotFound(format!("no pipeline for branch '{branch}'"))
                })?;
            (pipeline.uuid, true)
        }
    };

    let steps = steps_for_pipeline(&client, &repo.workspace, &repo.slug, &uuid).await?;
    let selected = select_step(&steps, step, failed, latest, smart_default)?;
    // Logs are arbitrary bytes: a file gets them exactly, while the terminal
    // and `--json` show a lossy UTF-8 decoding (so the JSON stays valid and a
    // single stray byte cannot fail the command).
    let bytes = client
        .step_log_bytes(&repo.workspace, &repo.slug, &uuid, &selected.uuid)
        .await?;
    let text = String::from_utf8_lossy(&bytes).into_owned();

    let out = CiLogsOut {
        pipeline_uuid: uuid.clone(),
        step: Some(selected.uuid.clone()),
        step_name: Some(selected.name.clone()),
        log: text.clone(),
    };

    if let Some(path) = output {
        std::fs::write(path, &bytes)
            .map_err(|e| BitbucketError::Other(format!("writing {path}: {e}")))?;
        let fmt = make_formatter(g);
        let human = format!("Wrote {} bytes to {path}", bytes.len());
        return fmt.print(&out, &human);
    }

    let fmt = make_formatter(g);
    fmt.print_paginated(&out, &text)
}

pub async fn steps(g: &GlobalArgs, uuid: Option<&str>) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let uuid = match uuid {
        Some(u) => ensure_uuid_braces(u),
        None => {
            let branch = current_head()?.branch;
            client
                .latest_pipeline(&repo.workspace, &repo.slug, Some(&branch))
                .await?
                .ok_or_else(|| {
                    BitbucketError::NotFound(format!("no pipeline for branch '{branch}'"))
                })?
                .uuid
        }
    };

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching steps...");
    let raw = client
        .list_all_steps(&repo.workspace, &repo.slug, &uuid)
        .await?;
    spinner.finish();

    #[derive(Debug, Serialize)]
    pub struct CiStepsOut {
        pub uuid: String,
        pub steps: Vec<StepSummary>,
    }

    let out = CiStepsOut {
        uuid: uuid.clone(),
        steps: raw.iter().map(step_out).collect(),
    };

    let fmt = make_formatter(g);
    let theme = Theme::current();
    let mut table = Table::new().headers(["Step", "State", "Duration"]);
    for (i, s) in raw.iter().enumerate() {
        table = table.add_row([
            format!("{}. {}", i + 1, s.name),
            theme.status_glyph(s.state_name()),
            human_duration(s.duration_in_seconds),
        ]);
    }
    fmt.print(&out, &table.render())
}

pub async fn tests(
    g: &GlobalArgs,
    uuid: Option<&str>,
    step: Option<&str>,
    failed: bool,
    latest: bool,
    limit: u32,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let pipeline_uuid = match uuid {
        Some(u) => ensure_uuid_braces(u),
        None => {
            let branch = current_head()?.branch;
            client
                .latest_pipeline(&repo.workspace, &repo.slug, Some(&branch))
                .await?
                .ok_or_else(|| {
                    BitbucketError::NotFound(format!("no pipeline for branch '{branch}'"))
                })?
                .uuid
        }
    };

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching steps...");
    let steps = client
        .list_all_steps(&repo.workspace, &repo.slug, &pipeline_uuid)
        .await?;
    spinner.finish();

    let selected = select_step(&steps, step, failed, latest, step.is_none())?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching test report...");
    let report = client
        .test_report(&repo.workspace, &repo.slug, &pipeline_uuid, &selected.uuid)
        .await?;
    spinner.set_message("Fetching test cases...");
    let cases = client
        .test_cases(
            &repo.workspace,
            &repo.slug,
            &pipeline_uuid,
            &selected.uuid,
            limit,
        )
        .await?;
    spinner.finish();

    #[derive(Debug, Serialize)]
    pub struct CiTestsOut {
        pub pipeline_uuid: String,
        pub step_uuid: String,
        pub step_name: String,
        pub report: TestReport,
        pub test_cases: Vec<TestCase>,
    }

    let out = CiTestsOut {
        pipeline_uuid: pipeline_uuid.clone(),
        step_uuid: selected.uuid.clone(),
        step_name: selected.name.clone(),
        report,
        test_cases: cases,
    };

    let fmt = make_formatter(g);
    let theme = Theme::current();
    let mut human = format!(
        "Test report for {} / {}\n",
        theme.bold(&selected.name),
        theme.dim(&pipeline_uuid)
    );
    human.push_str(&format!("{}\n", theme.separator()));
    human.push_str(&format!(
        "  {}  {}  {}  {}  {}\n",
        theme.status_glyph("SUCCESSFUL"),
        theme.status_glyph("FAILED"),
        theme.status_glyph("SKIPPED"),
        theme.status_glyph("ERROR"),
        theme.dim("Total"),
    ));
    human.push_str(&format!(
        "  {:>4}      {:>4}      {:>4}      {:>4}    {:>4}\n",
        out.report.successful,
        out.report.failed,
        out.report.skipped,
        out.report.errors,
        out.report.total,
    ));

    if !out.test_cases.is_empty() {
        human.push_str(&format!("\n{}{}\n", theme.label("Test cases:"), ""));
        let mut table = Table::new().headers(["Status", "Name", "Duration"]);
        for case in &out.test_cases {
            let state = match case.status.to_uppercase().as_str() {
                "SUCCESS" | "SUCCESSFUL" | "PASSED" => theme.success(&case.status),
                "FAILED" | "ERROR" => theme.error(&case.status),
                "SKIPPED" => theme.dim(&case.status),
                _ => theme.warn(&case.status),
            };
            table = table.add_row([
                state.into_owned(),
                case.test_name
                    .as_deref()
                    .or(case.test_key.as_deref())
                    .unwrap_or("-")
                    .to_string(),
                case.duration_in_seconds
                    .map(|d| format!("{d:.2}s"))
                    .unwrap_or_else(|| "-".into()),
            ]);
        }
        human.push_str(&table.render());
    }
    fmt.print(&out, &human)
}

pub async fn stop(
    g: &GlobalArgs,
    uuid: Option<&str>,
    branch: Option<&str>,
    yes: bool,
) -> Result<()> {
    if !confirm_destructive(g, yes, "Stop the running pipeline").await? {
        return aborted();
    }
    let repo = resolve_repo(g)?;
    let client = client(g)?;
    let pipeline_uuid = match uuid {
        Some(u) => ensure_uuid_braces(u),
        None => {
            let branch = match branch {
                Some(b) => b.to_string(),
                None => current_head()?.branch,
            };
            client
                .latest_pipeline(&repo.workspace, &repo.slug, Some(&branch))
                .await?
                .ok_or_else(|| {
                    BitbucketError::NotFound(format!("no pipeline for branch '{branch}'"))
                })?
                .uuid
        }
    };
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Stopping pipeline...");
    client
        .stop_pipeline(&repo.workspace, &repo.slug, &pipeline_uuid)
        .await?;
    spinner.finish();
    let fmt = make_formatter(g);
    fmt.print(
        &serde_json::json!({ "uuid": pipeline_uuid, "stopped": true }),
        &format!("Stopped pipeline {pipeline_uuid}"),
    )
}

pub async fn rerun(g: &GlobalArgs, branch: Option<&str>, yes: bool) -> Result<()> {
    // Refuse before the first network call: a caller that forgot `--yes` must
    // not have to wait for a round-trip to find out.
    ensure_confirmable(yes, "Rerun the latest pipeline")?;
    let repo = resolve_repo(g)?;
    let branch = match branch {
        Some(b) => b.to_string(),
        None => current_head()?.branch,
    };
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching latest pipeline...");
    let pipeline = client
        .latest_pipeline(&repo.workspace, &repo.slug, Some(&branch))
        .await?
        .ok_or_else(|| BitbucketError::NotFound(format!("no pipeline for branch '{branch}'")))?;
    spinner.finish();

    if !confirm_destructive(
        g,
        yes,
        &format!(
            "Rerun pipeline #{} (current state: {}) for branch '{}'",
            pipeline.build_number,
            pipeline.state_name(),
            branch,
        ),
    )
    .await?
    {
        return aborted();
    }

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Triggering rerun...");
    let new_pipeline = client
        .rerun_pipeline(&repo.workspace, &repo.slug, &pipeline.uuid)
        .await?;
    spinner.finish();
    let out = CiStatusOut {
        branch: branch.clone(),
        pipeline: Some(PipelineOut {
            uuid: new_pipeline.uuid.clone(),
            build_number: new_pipeline.build_number,
            state: new_pipeline.state_name().to_string(),
            duration_seconds: new_pipeline.duration_in_seconds,
            branch: new_pipeline.target.ref_name.clone(),
            commit: new_pipeline.target.commit.as_ref().map(|c| c.hash.clone()),
            steps: Vec::new(),
        }),
    };
    let fmt = make_formatter(g);
    let human = format!("Reran pipeline #{}", new_pipeline.build_number);
    if !g.json {
        fmt.print(&out, &format!("{human}\nNext: bbr ci watch"))
    } else {
        fmt.print(&out, &human)
    }
}

pub async fn trigger(
    g: &GlobalArgs,
    branch: Option<&str>,
    vars: &[String],
    secured: &[String],
) -> Result<()> {
    // Validate the variables before touching git or the network.
    let variables_payload = trigger_variables(vars, secured)?;
    let repo = resolve_repo(g)?;
    let branch = match branch {
        Some(b) => b.to_string(),
        None => current_head()?.branch,
    };
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message(format!("Triggering pipeline for '{branch}'..."));
    let pipeline = client
        .trigger_pipeline_with_variables(
            &repo.workspace,
            &repo.slug,
            &branch,
            variables_payload.as_deref(),
        )
        .await?;
    spinner.finish();

    let out = CiStatusOut {
        branch: branch.clone(),
        pipeline: Some(PipelineOut {
            uuid: pipeline.uuid.clone(),
            build_number: pipeline.build_number,
            state: pipeline.state_name().to_string(),
            duration_seconds: pipeline.duration_in_seconds,
            branch: pipeline.target.ref_name.clone(),
            commit: pipeline.target.commit.as_ref().map(|c| c.hash.clone()),
            steps: Vec::new(),
        }),
    };
    let fmt = make_formatter(g);
    let human = format!(
        "Triggered pipeline #{} for '{}'",
        pipeline.build_number, branch
    );
    if !g.json {
        fmt.print(&out, &format!("{human}\nNext: bbr ci watch"))
    } else {
        fmt.print(&out, &human)
    }
}

/// Parse `--var KEY=VALUE` pairs and `--secured KEY` flags into the API's
/// variables payload (`None` when there are no variables).
///
/// A malformed pair used to be dropped silently, triggering a pipeline without
/// the variable the caller asked for. Likewise a `--secured KEY` that matches
/// no `--var` (a typo, or a value the caller meant to hide) used to be ignored,
/// leaving the caller believing a secret was protected.
fn trigger_variables(
    vars: &[String],
    secured: &[String],
) -> Result<Option<Vec<serde_json::Value>>> {
    let mut variables: Vec<(&str, &str)> = Vec::with_capacity(vars.len());
    for var in vars {
        let (key, value) = var.split_once('=').ok_or_else(|| {
            BitbucketError::Usage(format!("invalid --var {var:?}: expected KEY=VALUE"))
        })?;
        if key.is_empty() {
            return Err(BitbucketError::Usage(format!(
                "invalid --var {var:?}: key must not be empty"
            )));
        }
        variables.push((key, value));
    }
    for key in secured {
        if !variables.iter().any(|(k, _)| k == key) {
            return Err(BitbucketError::Usage(format!(
                "--secured {key:?} matches no --var: pass the variable too (--var {key}=VALUE); \
                 nothing was triggered"
            )));
        }
    }
    if variables.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        variables
            .iter()
            .map(|(key, value)| {
                serde_json::json!({
                    "key": key,
                    "value": value,
                    "secured": secured.iter().any(|s| s == key),
                })
            })
            .collect(),
    ))
}

async fn steps_for_pipeline(
    client: &BitbucketClient,
    workspace: &str,
    slug: &str,
    uuid: &str,
) -> Result<Vec<PipelineStep>> {
    client.list_all_steps(workspace, slug, uuid).await
}

/// Return the portion of a log response that has not yet been emitted.
///
/// Logs are handled as raw bytes end to end (offsets are byte offsets, and a
/// stray non-UTF-8 byte must not wedge the stream at a fixed offset). A
/// response to an honored Range request already contains only new bytes. If
/// a server ignores Range and returns the complete log, discard the prefix
/// already emitted. If the log was truncated (the offset lies past its end),
/// restart from the full response and reset the caller's offset.
fn unseen_log_chunk(body: &[u8], range_honored: bool, offset: u64) -> (&[u8], bool) {
    if range_honored {
        return (body, false);
    }

    match usize::try_from(offset)
        .ok()
        .and_then(|start| body.get(start..))
    {
        Some(new_content) => (new_content, false),
        None => (body, true),
    }
}

/// Index just past the last newline of `buf` (`0` when it has none): the
/// length of the prefix made of complete lines. The remainder is a partial
/// line that a later poll may still extend.
fn complete_lines_end(buf: &[u8]) -> usize {
    buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
}

/// How much of a failed step's log the failure excerpt looks at.
const FAILURE_LOG_TAIL_BYTES: usize = 64 * 1024;

/// Turn the body of a "last `limit` bytes" request into the text the failure
/// excerpt is built from, plus whether it is only the end of a longer log.
///
/// `honored` says whether the server applied the suffix range; if not, `bytes`
/// is the whole log and only its tail is kept. A tail starts mid-line, so it
/// is cut to the first line boundary. An empty log yields `None`.
fn failure_log_tail(bytes: Vec<u8>, honored: bool, limit: usize) -> Option<(String, bool)> {
    if bytes.is_empty() {
        return None;
    }
    // A representation shorter than the suffix comes back whole either way.
    let partial = if honored {
        bytes.len() >= limit
    } else {
        bytes.len() > limit
    };
    let mut tail: &[u8] = &bytes;
    if bytes.len() > limit {
        tail = &bytes[bytes.len() - limit..];
    }
    if partial {
        if let Some(newline) = tail.iter().position(|&b| b == b'\n') {
            tail = &tail[newline + 1..];
        }
    }
    let text = String::from_utf8_lossy(tail).into_owned();
    (!text.is_empty()).then_some((text, partial))
}

/// Text of the `--notify` message when `ci watch` stops.
fn watch_notify_message(
    branch: &str,
    outcome: WatchOutcome,
    state: &str,
    timeout_secs: u64,
) -> String {
    match outcome {
        // The pipeline did not "reach" the state it was merely in when the
        // wait ran out.
        WatchOutcome::TimedOut => {
            format!("pipeline for '{branch}' timed out after {timeout_secs}s (still {state})")
        }
        WatchOutcome::Paused => format!("pipeline for '{branch}' paused at a manual step"),
        WatchOutcome::Completed => format!("pipeline for '{branch}' reached {state}"),
    }
}

/// Whether a step is running right now (not pending/ready, not finished).
fn is_in_progress(step: &PipelineStep) -> bool {
    step.state.name.eq_ignore_ascii_case("IN_PROGRESS")
}

/// The step to blame for a failed pipeline: the first one that `FAILED` or
/// hit an `ERROR`, else the first `STOPPED` one. A stopped step is usually
/// collateral of the real failure (or a manual stop), so it only wins when
/// nothing failed.
fn pick_failed_step(steps: &[PipelineStep]) -> Option<&PipelineStep> {
    let rank = |s: &PipelineStep| {
        if s.state_name().eq_ignore_ascii_case("STOPPED") {
            1
        } else {
            0
        }
    };
    steps
        .iter()
        .filter(|s| s.is_failed())
        .min_by_key(|s| rank(s))
}

/// Emit one NDJSON event per complete log line and advance the byte offset.
///
/// `nums` supplies stable line numbers even when `--line-numbers` is off; JSON
/// consumers get the same field regardless of presentation mode.
fn emit_tail_log_json(
    pipeline_uuid: &str,
    step_uuid: &str,
    step_name: &str,
    chunk: &[u8],
    nums: &mut LineNumState,
    offset: &mut u64,
) -> Result<()> {
    for line in chunk.split_inclusive(|&b| b == b'\n') {
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        let line_len = line.len() as u64;
        let event = CiTailLogEvent {
            event: "log",
            pipeline_uuid: pipeline_uuid.to_string(),
            step_uuid: step_uuid.to_string(),
            step_name: step_name.to_string(),
            line: String::from_utf8_lossy(body).into_owned(),
            line_number: nums.next,
            offset: *offset + line_len,
        };
        nums.next += 1;
        nums.at_line_start = true;
        *offset += line_len;
        crate::output::json::print_ndjson(&event)?;
    }
    Ok(())
}

fn select_step<'a>(
    steps: &'a [PipelineStep],
    selector: Option<&str>,
    failed: bool,
    latest: bool,
    smart_default: bool,
) -> Result<&'a PipelineStep> {
    if steps.is_empty() {
        return Err(BitbucketError::NotFound("no steps for pipeline".into()));
    }
    if let Some(selector) = selector {
        let selector_uuid = normalize_uuid(selector);
        return steps
            .iter()
            .find(|s| {
                normalize_uuid(&s.uuid) == selector_uuid || s.name.eq_ignore_ascii_case(selector)
            })
            .ok_or_else(|| BitbucketError::NotFound(format!("no step matching '{selector}'")));
    }
    if failed || smart_default {
        if let Some(step) = pick_failed_step(steps) {
            return Ok(step);
        }
        if failed {
            return Err(BitbucketError::NotFound(
                "no failed step for pipeline".into(),
            ));
        }
    }
    if latest || smart_default {
        return steps
            .last()
            .ok_or_else(|| BitbucketError::NotFound("no steps for pipeline".into()));
    }
    steps
        .first()
        .ok_or_else(|| BitbucketError::NotFound("no steps for pipeline".into()))
}

fn step_out(s: &PipelineStep) -> StepSummary {
    StepSummary {
        uuid: s.uuid.clone(),
        name: s.name.clone(),
        state: s.state_name().to_string(),
        duration_seconds: s.duration_in_seconds,
    }
}

fn last_lines(s: &str, n: usize) -> String {
    let mut result: Vec<&str> = s.lines().rev().take(n).collect();
    result.reverse();
    result.join("\n")
}

/// Format the header line for `bbr ci tail`.
fn render_tail_header(
    theme: &Theme,
    step_name: &str,
    build_number: u64,
    step_uuid: &str,
    pipe_state: &str,
) -> String {
    format!(
        "{} {} :: #{} :: {} :: {}",
        theme.dim("==>"),
        theme.bold(step_name),
        build_number,
        theme.dim(step_uuid),
        theme.dim(pipe_state)
    )
}

/// Format a state transition line for step logs.
fn render_step_transition(
    theme: &Theme,
    step_name: Option<&str>,
    prefix: &str,
    prev_state: &str,
    new_state: &str,
) -> String {
    let prev_glyph = theme.status_glyph(prev_state);
    let curr_glyph = theme.status_glyph(new_state);
    let arrow = if theme.unicode_enabled() { "→" } else { "->" };
    if let Some(name) = step_name {
        format!(
            "{} {} {} {}{} {}",
            theme.dim(prefix),
            theme.bold(name),
            prev_glyph,
            theme.dim(arrow),
            curr_glyph,
            theme.dim(new_state)
        )
    } else {
        format!(
            "{} {} {}{} {}",
            theme.dim(prefix),
            prev_glyph,
            theme.dim(arrow),
            curr_glyph,
            theme.bold(new_state)
        )
    }
}

/// Format a step header for `bbr ci watch --logs`.
fn render_watch_step_header(theme: &Theme, step_name: &str, state: &str) -> String {
    let corner = if theme.unicode_enabled() { "┌" } else { "==" };
    format!(
        "{} {}  {} {}",
        theme.dim(corner),
        theme.bold(step_name),
        theme.status_glyph(state),
        theme.dim(state)
    )
}

/// Classification of a streamed log line, used to make failures pop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogLineKind {
    Error,
    Warn,
    Normal,
}

/// Elapsed seconds for a pipeline, anchored to its `created_on` timestamp so
/// the counter is correct even when `bbr ci watch` attaches mid-run. Falls
/// back to the local watch duration when the timestamp is missing/unparseable.
fn pipeline_elapsed_secs(created_on: Option<&str>, watch_started: Instant) -> u64 {
    if let Some(ts) = created_on {
        if let Ok(dt) = ::time::OffsetDateTime::parse(
            ts,
            &::time::format_description::well_known::Iso8601::DEFAULT,
        ) {
            let now = ::time::OffsetDateTime::now_utc();
            let secs = (now - dt).whole_seconds();
            if secs >= 0 {
                return secs as u64;
            }
        }
    }
    watch_started.elapsed().as_secs()
}

/// Heuristically classify a log line. Favors recall for real failures while
/// ignoring zero-count test summaries (e.g. "0 failed", "0 warnings").
fn classify_log_line(line: &str) -> LogLineKind {
    let lower = line.to_ascii_lowercase();

    // Unambiguous failure signals.
    const STRONG: &[&str] = &[
        "fatal",
        "panic",
        "traceback",
        "assertion failed",
        "segmentation fault",
        "segfault",
        "core dumped",
        "✗",
    ];
    if STRONG.iter().any(|m| lower.contains(m)) {
        return LogLineKind::Error;
    }

    // error / failed / failure, ignoring zero-count summaries.
    let has_err_word =
        lower.contains("error") || lower.contains("failed") || lower.contains("failure");
    let zero_err = lower.contains("0 failed")
        || lower.contains("failed: 0")
        || lower.contains("0 failures")
        || lower.contains("0 error")
        || lower.contains("errors: 0")
        || lower.contains("error: 0");
    if has_err_word && !zero_err {
        return LogLineKind::Error;
    }

    const WARN: &[&str] = &["warning", "warn:", "deprecated", "deprecation"];
    let has_warn_word = WARN.iter().any(|m| lower.contains(m));
    let zero_warn = lower.contains("0 warning") || lower.contains("warnings: 0");
    if has_warn_word && !zero_warn {
        return LogLineKind::Warn;
    }

    LogLineKind::Normal
}

/// Apply error/warning coloring to a single log line. Colors are already gated
/// on TTY / NO_COLOR by the theme. The line is sanitized first: pipeline logs
/// can echo untrusted text (test names, PR content), so only SGR colors and the
/// final carriage-return redraw are kept.
fn highlight_log_line(theme: &Theme, line: &str) -> String {
    let line = crate::output::sanitize_log_line(line);
    match classify_log_line(&line) {
        LogLineKind::Error => theme.error(&line).into_owned(),
        LogLineKind::Warn => theme.warn(&line).into_owned(),
        LogLineKind::Normal => line.into_owned(),
    }
}

/// Highlight error/warning lines across a whole log chunk, preserving line
/// endings and any trailing partial line byte-for-byte. When colors are off
/// the output is identical to the input.
fn highlight_log_chunk(theme: &Theme, chunk: &str) -> String {
    let mut out = String::with_capacity(chunk.len());
    for piece in chunk.split_inclusive('\n') {
        let (body, nl) = match piece.strip_suffix('\n') {
            Some(b) => (b, "\n"),
            None => (piece, ""),
        };
        out.push_str(&highlight_log_line(theme, body));
        out.push_str(nl);
    }
    out
}

/// Short bracketed tag used to disambiguate interleaved parallel-step logs.
fn step_tag(name: &str) -> String {
    format!("[{}]", crate::commands::truncate(name, 14))
}

/// Smart failure extraction: locate the first line that classifies as an
/// error and return its 1-based line number plus an excerpt of `before`
/// lines above and `after` lines below. When the window doesn't reach the
/// end of the log, a short tail is appended (with an omission marker) so the
/// final state stays visible. Returns `None` when nothing looks like an
/// error — callers should fall back to a plain tail of the log.
fn extract_failure_context(log: &str, before: usize, after: usize) -> Option<(usize, String)> {
    let lines: Vec<&str> = log.lines().collect();
    let idx = lines
        .iter()
        .position(|l| classify_log_line(l) == LogLineKind::Error)?;
    let start = idx.saturating_sub(before);
    let end = (idx + 1 + after).min(lines.len());
    let mut out = lines[start..end].join("\n");
    if end < lines.len() {
        let remaining = lines.len() - end;
        if remaining <= after {
            // Small gap — show it in full rather than an omission marker.
            out.push('\n');
            out.push_str(&lines[end..].join("\n"));
        } else {
            let tail_n = 20.min(remaining);
            out.push_str(&format!(
                "\n[... {} lines omitted ...]\n",
                remaining - tail_n
            ));
            out.push_str(&lines[lines.len() - tail_n..].join("\n"));
        }
    }
    Some((idx + 1, out))
}

/// Line-numbering state for streamed log output. Tracks the next line number
/// and whether the cursor is at the start of a fresh line, so a chunk that
/// continues a partial line doesn't get a spurious number.
struct LineNumState {
    next: u64,
    at_line_start: bool,
}

impl LineNumState {
    fn new(start_line: u64) -> Self {
        Self {
            next: start_line,
            at_line_start: true,
        }
    }
}

/// Render a log chunk with a dim line-number gutter, continuing numbering
/// across chunk boundaries. A trailing partial line gets a number when it
/// starts a line; its continuation in the next chunk does not.
fn render_log_chunk_numbered(theme: &Theme, chunk: &str, nums: &mut LineNumState) -> String {
    let mut out = String::with_capacity(chunk.len() + chunk.lines().count() * 8);
    for piece in chunk.split_inclusive('\n') {
        let (body, nl) = match piece.strip_suffix('\n') {
            Some(b) => (b, "\n"),
            None => (piece, ""),
        };
        if nums.at_line_start {
            out.push_str(&theme.dim(&format!("{:>6}  ", nums.next)));
            nums.next += 1;
        }
        out.push_str(&highlight_log_line(theme, body));
        out.push_str(nl);
        nums.at_line_start = !nl.is_empty();
    }
    out
}

/// Format a log line for live streaming with the gutter character. When
/// `label` is `Some`, it is printed between the gutter and the line body so
/// concurrent parallel steps stay readable. When `line_no` is `Some`, a dim
/// line number is printed after the gutter.
fn render_watch_log_line(
    theme: &Theme,
    label: Option<&str>,
    line_no: Option<u64>,
    line: &str,
) -> String {
    let gutter = if theme.unicode_enabled() { "│" } else { "|" };
    let body = highlight_log_line(theme, line);
    let num = line_no.map(|n| theme.dim(&format!("{n:>6}  ")).into_owned());
    match (label, num) {
        (Some(tag), Some(n)) => format!("{} {} {} {}", theme.dim(gutter), theme.dim(tag), n, body),
        (Some(tag), None) => format!("{} {} {}", theme.dim(gutter), theme.dim(tag), body),
        (None, Some(n)) => format!("{} {} {}", theme.dim(gutter), n, body),
        (None, None) => format!("{} {}", theme.dim(gutter), body),
    }
}

/// Format the exit summary for `bbr ci tail`.
fn render_tail_exit_summary(
    theme: &Theme,
    step_name: &str,
    final_state: &str,
    elapsed_secs: f64,
) -> String {
    let dash = if theme.unicode_enabled() {
        "──"
    } else {
        "--"
    };
    format!(
        "{} {} {}  {}  {}",
        theme.dim(dash),
        theme.bold(step_name),
        theme.status_glyph(final_state),
        theme.dim(final_state),
        theme.dim(&format!("({:.1}s)", elapsed_secs))
    )
}

fn render_status(out: &CiStatusOut) -> String {
    let theme = Theme::current();
    let mut s = format!("{}\n", theme.bold(&out.branch));
    s.push_str(&format!("{}\n", theme.separator()));
    match &out.pipeline {
        Some(p) => {
            s.push_str(&format!(
                "\n  {}  Pipeline #{}  {}  ({})\n",
                theme.bullet(),
                p.build_number,
                theme.status_glyph(&p.state),
                human_duration(p.duration_seconds)
            ));
            s.push_str(&format!(
                "  {}{}\n",
                theme.label("Branch:"),
                p.branch.as_deref().unwrap_or("-")
            ));
            s.push_str(&format!(
                "  {}{}\n",
                theme.label("Commit:"),
                p.commit.as_deref().unwrap_or("-")
            ));
            if !p.steps.is_empty() {
                let max_width = p
                    .steps
                    .iter()
                    .map(|s| s.name.chars().count())
                    .max()
                    .unwrap_or(0)
                    .max(18);
                s.push_str(&format!("  {}\n", theme.label("Steps:")));
                for st in &p.steps {
                    s.push_str(&format!(
                        "    {} {:<width$}  {}\n",
                        theme.status_glyph(&st.state),
                        st.name,
                        human_duration(st.duration_seconds),
                        width = max_width
                    ));
                }
            }
        }
        None => s.push_str(&format!("  {}\n", theme.dim("No pipeline found."))),
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::pipeline::PipelineState;

    fn step(uuid: &str, name: &str, state: &str) -> PipelineStep {
        PipelineStep {
            uuid: uuid.into(),
            name: name.into(),
            state: PipelineState {
                name: state.into(),
                result: None,
                stage: None,
            },
            duration_in_seconds: 1,
            started_on: None,
            completed_on: None,
            links: Default::default(),
        }
    }

    #[test]
    fn selects_failed_step_first_for_smart_logs() {
        let steps = vec![
            step("{1}", "Build", "SUCCESSFUL"),
            step("{2}", "Test", "FAILED"),
        ];
        let selected = select_step(&steps, None, false, false, true).unwrap();
        assert_eq!(selected.name, "Test");
    }

    #[test]
    fn selector_matches_uuid_without_braces_or_name() {
        let steps = vec![step("{1}", "Build", "SUCCESSFUL")];
        assert_eq!(
            select_step(&steps, Some("1"), false, false, false)
                .unwrap()
                .name,
            "Build"
        );
        assert_eq!(
            select_step(&steps, Some("build"), false, false, false)
                .unwrap()
                .uuid,
            "{1}"
        );
    }

    #[test]
    fn select_step_returns_first_when_no_flags() {
        let steps = vec![
            step("{1}", "Build", "SUCCESSFUL"),
            step("{2}", "Test", "SUCCESSFUL"),
        ];
        let selected = select_step(&steps, None, false, false, false).unwrap();
        assert_eq!(selected.name, "Build");
    }

    #[test]
    fn select_step_returns_last_when_latest() {
        let steps = vec![
            step("{1}", "Build", "SUCCESSFUL"),
            step("{2}", "Test", "SUCCESSFUL"),
        ];
        let selected = select_step(&steps, None, false, true, false).unwrap();
        assert_eq!(selected.name, "Test");
    }

    #[test]
    fn select_step_failed_flag_errors_when_no_failed() {
        let steps = vec![step("{1}", "Build", "SUCCESSFUL")];
        let err = select_step(&steps, None, true, false, false).unwrap_err();
        assert!(format!("{err}").contains("no failed step"));
    }

    #[test]
    fn select_step_errors_on_empty() {
        let steps: Vec<PipelineStep> = vec![];
        let err = select_step(&steps, None, false, false, false).unwrap_err();
        assert!(format!("{err}").contains("no steps"));
    }

    #[test]
    fn select_step_errors_on_unknown_selector() {
        let steps = vec![step("{1}", "Build", "SUCCESSFUL")];
        let err = select_step(&steps, Some("nonexistent"), false, false, false).unwrap_err();
        assert!(format!("{err}").contains("no step matching"));
    }

    #[test]
    fn last_lines_returns_last_n_lines() {
        let s = "a\nb\nc\nd\ne";
        assert_eq!(last_lines(s, 3), "c\nd\ne");
    }

    #[test]
    fn last_lines_returns_all_when_fewer_lines_than_n() {
        let s = "a\nb";
        assert_eq!(last_lines(s, 5), "a\nb");
    }

    #[test]
    fn last_lines_handles_empty_string() {
        assert_eq!(last_lines("", 5), "");
    }

    #[test]
    fn last_lines_single_line() {
        assert_eq!(last_lines("hello", 1), "hello");
    }

    #[test]
    fn step_out_transforms_step() {
        let s = step("{uuid}", "Build", "SUCCESSFUL");
        let out = step_out(&s);
        assert_eq!(out.uuid, "{uuid}");
        assert_eq!(out.name, "Build");
        assert_eq!(out.state, "SUCCESSFUL");
        assert_eq!(out.duration_seconds, 1);
    }

    #[test]
    fn full_log_response_emits_only_unseen_suffix() {
        let full_log = b"first line\nsecond line\n";
        let (chunk, reset_offset) = unseen_log_chunk(full_log, false, "first line\n".len() as u64);

        assert_eq!(chunk, b"second line\n");
        assert!(!reset_offset);
    }

    #[test]
    fn range_response_is_already_unseen() {
        let (chunk, reset_offset) = unseen_log_chunk(b"second line\n", true, 11);

        assert_eq!(chunk, b"second line\n");
        assert!(!reset_offset);
    }

    #[test]
    fn truncated_full_log_resets_the_stream_offset() {
        let (chunk, reset_offset) = unseen_log_chunk(b"fresh log\n", false, 100);

        assert_eq!(chunk, b"fresh log\n");
        assert!(reset_offset);
    }

    /// A byte offset that lands inside a multi-byte character (or on an
    /// invalid byte) is just an offset: bytes, not chars, are the unit.
    #[test]
    fn byte_offsets_may_split_utf8_and_cross_invalid_bytes() {
        let (chunk, reset_offset) = unseen_log_chunk("é\n".as_bytes(), false, 1);
        assert_eq!(chunk, &"é\n".as_bytes()[1..]);
        assert!(!reset_offset);

        let log = b"ok\n\xff\xfe bad\nnext";
        let (chunk, reset_offset) = unseen_log_chunk(log, false, 3);
        assert_eq!(chunk, b"\xff\xfe bad\nnext");
        assert!(!reset_offset);
        // The offset advances past the bad bytes line by line.
        let first = complete_lines_end(chunk);
        assert_eq!(&chunk[..first], b"\xff\xfe bad\n");
        assert_eq!(
            String::from_utf8_lossy(&chunk[..first]),
            "\u{fffd}\u{fffd} bad\n"
        );
    }

    #[test]
    fn complete_lines_end_cuts_at_the_last_newline() {
        assert_eq!(complete_lines_end(b""), 0);
        assert_eq!(complete_lines_end(b"partial"), 0);
        assert_eq!(complete_lines_end(b"a\nb"), 2);
        assert_eq!(complete_lines_end(b"a\nb\n"), 4);
    }

    // ---- failure-log tail ----------------------------------------------------

    #[test]
    fn failure_tail_of_a_short_log_is_the_whole_log() {
        // Honored suffix on a log shorter than the window: returned whole,
        // first line included, and not flagged partial.
        let (text, partial) = failure_log_tail(b"line 1\nerror: x\n".to_vec(), true, 1024).unwrap();
        assert_eq!(text, "line 1\nerror: x\n");
        assert!(!partial);
    }

    #[test]
    fn failure_tail_of_an_honored_suffix_drops_the_cut_first_line() {
        // The server sent exactly the last 16 bytes, starting mid-line.
        let body = b"rtial\nline 2\nlast\n".to_vec();
        let limit = body.len();
        let (text, partial) = failure_log_tail(body, true, limit).unwrap();
        assert_eq!(text, "line 2\nlast\n");
        assert!(partial);
    }

    #[test]
    fn failure_tail_keeps_only_the_end_when_the_server_ignored_the_range() {
        let mut full = String::new();
        for i in 0..1000 {
            full.push_str(&format!("line {i:04}\n"));
        }
        let (text, partial) = failure_log_tail(full.clone().into_bytes(), false, 100).unwrap();
        assert!(partial);
        assert!(text.len() <= 100, "{}", text.len());
        assert!(
            text.starts_with("line "),
            "cut to a line boundary: {text:?}"
        );
        assert!(text.ends_with("line 0999\n"));
        // An unranged body no longer than the window is the complete log.
        let (text, partial) = failure_log_tail(b"a\nb\n".to_vec(), false, 4).unwrap();
        assert_eq!(text, "a\nb\n");
        assert!(!partial);
    }

    #[test]
    fn failure_tail_decodes_non_utf8_lossily_and_ignores_empty_logs() {
        let (text, _) = failure_log_tail(b"bad \xff byte\n".to_vec(), true, 1024).unwrap();
        assert_eq!(text, "bad \u{fffd} byte\n");
        assert!(failure_log_tail(Vec::new(), true, 1024).is_none());
    }

    // ---- failing-step choice (Q) ---------------------------------------------

    #[test]
    fn a_failed_step_is_preferred_over_an_earlier_stopped_one() {
        let steps = vec![
            step("{1}", "Build", "SUCCESSFUL"),
            step("{2}", "Integration", "STOPPED"),
            step("{3}", "Unit", "FAILED"),
            step("{4}", "Deploy", "STOPPED"),
        ];
        assert_eq!(pick_failed_step(&steps).unwrap().name, "Unit");
        // `ci logs` / `ci tests` use the same choice.
        assert_eq!(
            select_step(&steps, None, true, false, false).unwrap().name,
            "Unit"
        );
        assert_eq!(
            select_step(&steps, None, false, false, true).unwrap().name,
            "Unit"
        );
    }

    #[test]
    fn a_stopped_step_is_blamed_only_when_nothing_failed() {
        let steps = vec![
            step("{1}", "Build", "SUCCESSFUL"),
            step("{2}", "Test", "STOPPED"),
        ];
        assert_eq!(pick_failed_step(&steps).unwrap().name, "Test");
        assert!(pick_failed_step(&[step("{1}", "Build", "SUCCESSFUL")]).is_none());
        // An ERROR step counts as a real failure too.
        let steps = vec![
            step("{1}", "Test", "STOPPED"),
            step("{2}", "Deploy", "ERROR"),
        ];
        assert_eq!(pick_failed_step(&steps).unwrap().name, "Deploy");
    }

    // ---- parallel-step detection (P) -----------------------------------------

    #[test]
    fn only_running_steps_count_as_parallel() {
        assert!(is_in_progress(&step("{1}", "a", "IN_PROGRESS")));
        assert!(!is_in_progress(&step("{2}", "b", "PENDING")));
        assert!(!is_in_progress(&step("{3}", "c", "READY")));
        assert!(!is_in_progress(&step("{4}", "d", "COMPLETED")));
    }

    // ---- deadlines and poll failures (I, O) ----------------------------------

    #[test]
    fn deadline_is_unlimited_for_zero_and_does_not_overflow() {
        let now = Instant::now();
        assert!(deadline_after(now, 0).is_none());
        let soon = deadline_after(now, 5).unwrap();
        assert!(soon > now);
        // `Instant + Duration::from_secs(u64::MAX)` panics; this must not.
        assert!(deadline_after(now, u64::MAX).is_none());
    }

    #[test]
    fn poll_failures_abort_on_auth_and_not_found_and_after_a_streak() {
        let mut n = 0;
        assert!(poll_failed(BitbucketError::AuthFailed("no".into()), &mut n).is_err());
        assert!(poll_failed(BitbucketError::NotFound("gone".into()), &mut n).is_err());
        assert_eq!(n, 0, "fatal failures are not counted");

        let mut n = 0;
        for _ in 1..MAX_CONSECUTIVE_POLL_FAILURES {
            let reason = poll_failed(BitbucketError::Other("blip".into()), &mut n).unwrap();
            assert!(reason.contains("blip"));
        }
        let err = poll_failed(BitbucketError::Other("blip".into()), &mut n).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("giving up"), "{text}");
        assert!(text.contains("blip"), "{text}");
    }

    // ---- notify message (V) --------------------------------------------------

    #[test]
    fn notify_message_says_timed_out_instead_of_reached() {
        let timed_out = watch_notify_message("main", WatchOutcome::TimedOut, "IN_PROGRESS", 90);
        assert!(timed_out.contains("timed out after 90s"), "{timed_out}");
        assert!(!timed_out.contains("reached"), "{timed_out}");
        assert_eq!(
            watch_notify_message("main", WatchOutcome::Completed, "FAILED", 0),
            "pipeline for 'main' reached FAILED"
        );
        assert!(watch_notify_message("main", WatchOutcome::Paused, "PAUSED", 0).contains("paused"));
    }

    // ---- trigger variables (S) -----------------------------------------------

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn secured_flag_must_name_a_var() {
        let err = trigger_variables(&strings(&["A=1"]), &strings(&["B"])).unwrap_err();
        assert!(matches!(err, BitbucketError::Usage(_)), "{err:?}");
        assert!(err.to_string().contains("--secured \"B\""), "{err}");
        // With no --var at all, --secured is just as meaningless.
        assert!(trigger_variables(&[], &strings(&["B"])).is_err());
    }

    #[test]
    fn trigger_variables_marks_only_the_named_keys_secured() {
        let payload = trigger_variables(&strings(&["A=1", "TOKEN=x=y"]), &strings(&["TOKEN"]))
            .unwrap()
            .unwrap();
        assert_eq!(payload.len(), 2);
        assert_eq!(payload[0]["key"], "A");
        assert_eq!(payload[0]["secured"], false);
        assert_eq!(payload[1]["key"], "TOKEN");
        assert_eq!(payload[1]["value"], "x=y");
        assert_eq!(payload[1]["secured"], true);
        assert!(trigger_variables(&[], &[]).unwrap().is_none());
        assert!(trigger_variables(&strings(&["novalue"]), &[]).is_err());
        assert!(trigger_variables(&strings(&["=v"]), &[]).is_err());
    }

    // ---- UI formatting tests ------------------------------------------------

    fn no_color_theme() -> Theme {
        Theme::test_instance(false, true)
    }

    #[test]
    fn tail_header_includes_step_name_and_build_number() {
        let t = no_color_theme();
        let h = render_tail_header(&t, "Build & Test", 42, "abc-123", "IN_PROGRESS");
        assert!(h.contains("==>"));
        assert!(h.contains("Build & Test"));
        assert!(h.contains("#42"));
        assert!(h.contains("abc-123"));
        assert!(h.contains("IN_PROGRESS"));
    }

    #[test]
    fn tail_header_separator_is_double_colon() {
        let t = no_color_theme();
        let h = render_tail_header(&t, "Build", 1, "uuid", "PENDING");
        assert!(h.contains(" :: "), "header must use :: as field separator");
        // 5 fields: ==> step :: #N :: uuid :: state → 4 gaps → 3 " :: " strings
        assert_eq!(h.matches(" :: ").count(), 3);
    }

    #[test]
    fn tail_header_excludes_newline() {
        let t = no_color_theme();
        let h = render_tail_header(&t, "Build", 1, "uuid", "RUNNING");
        assert!(!h.contains('\n'));
    }

    #[test]
    fn tail_exit_summary_includes_step_and_state_and_elapsed() {
        let t = no_color_theme();
        let s = render_tail_exit_summary(&t, "Build", "SUCCESSFUL", 42.5);
        assert!(s.contains("Build"));
        assert!(s.contains("[ok]"));
        assert!(s.contains("SUCCESSFUL"));
        assert!(s.contains("42.5s"));
    }

    #[test]
    fn tail_exit_summary_starts_with_dash_prefix() {
        let t = no_color_theme();
        let s = render_tail_exit_summary(&t, "Build", "FAILED", 1.0);
        assert!(s.starts_with("──"));
    }

    #[test]
    fn tail_exit_summary_handles_exact_one_second() {
        let t = no_color_theme();
        let s = render_tail_exit_summary(&t, "Test", "SUCCESSFUL", 1.0);
        assert!(s.contains("(1.0s)"));
    }

    #[test]
    fn tail_exit_summary_handles_sub_second() {
        let t = no_color_theme();
        let s = render_tail_exit_summary(&t, "Build", "ERROR", 0.3);
        assert!(s.contains("(0.3s)"));
    }

    #[test]
    fn step_transition_with_name_includes_step_name() {
        let t = no_color_theme();
        let s = render_step_transition(&t, Some("Build"), "│", "IN_PROGRESS", "SUCCESSFUL");
        assert!(s.contains("Build"));
        assert!(s.contains("[~]")); // in_progress
        assert!(s.contains("[ok]")); // successful
        assert!(s.contains("→"));
    }

    #[test]
    fn step_transition_without_name_excludes_step_name() {
        let t = no_color_theme();
        let s = render_step_transition(&t, None, "──", "IN_PROGRESS", "FAILED");
        assert!(!s.contains("Build"));
        assert!(s.contains("[~]"));
        assert!(s.contains("[X]"));
        assert!(s.contains("→"));
    }

    #[test]
    fn step_transition_shows_old_then_new_state() {
        let t = no_color_theme();
        let s = render_step_transition(&t, None, "──", "PENDING", "SUCCESSFUL");
        let pending_pos = s.find("[.]").unwrap();
        let ok_pos = s.find("[ok]").unwrap();
        assert!(
            pending_pos < ok_pos,
            "old state [.] must appear before new state [ok]"
        );
    }

    #[test]
    fn step_transition_excludes_newline() {
        let t = no_color_theme();
        let s = render_step_transition(&t, Some("Build"), "│", "RUNNING", "SUCCESSFUL");
        assert!(!s.contains('\n'));
    }

    #[test]
    fn watch_step_header_uses_box_drawing_char() {
        let t = no_color_theme();
        let h = render_watch_step_header(&t, "Build", "IN_PROGRESS");
        assert!(h.contains("┌"), "header must start with box-drawing ┌");
    }

    #[test]
    fn watch_step_header_includes_step_name_and_state() {
        let t = no_color_theme();
        let h = render_watch_step_header(&t, "Test Suite", "FAILED");
        assert!(h.contains("Test Suite"));
        assert!(h.contains("[X]"));
        assert!(h.contains("FAILED"));
    }

    #[test]
    fn watch_step_header_shows_different_states() {
        let t = no_color_theme();
        let running = render_watch_step_header(&t, "Build", "IN_PROGRESS");
        let success = render_watch_step_header(&t, "Build", "SUCCESSFUL");
        let failed = render_watch_step_header(&t, "Build", "FAILED");
        assert!(running.contains("[~]"));
        assert!(success.contains("[ok]"));
        assert!(failed.contains("[X]"));
    }

    #[test]
    fn watch_log_line_uses_vertical_bar_gutter() {
        let t = no_color_theme();
        let line = render_watch_log_line(&t, None, None, "cargo build --release");
        assert!(
            line.starts_with("│ "),
            "log line must start with box gutter"
        );
        assert!(line.contains("cargo build --release"));
    }

    #[test]
    fn watch_log_line_preserves_user_content() {
        let t = no_color_theme();
        let line = render_watch_log_line(&t, None, None, "    Compiling bbr v0.2.0");
        assert!(line.contains("Compiling bbr v0.2.0"));
        assert!(line.starts_with("│     "));
    }

    #[test]
    fn watch_log_line_excludes_newline() {
        let t = no_color_theme();
        let line = render_watch_log_line(&t, None, None, "hello");
        assert!(!line.contains('\n'));
    }

    #[test]
    fn watch_log_line_with_label_inserts_tag_after_gutter() {
        let t = no_color_theme();
        let line = render_watch_log_line(&t, Some("[build]"), None, "running tests");
        assert!(
            line.starts_with("│ [build] "),
            "label must follow the gutter"
        );
        assert!(line.contains("running tests"));
    }

    #[test]
    fn watch_log_line_without_label_has_no_tag() {
        let t = no_color_theme();
        let line = render_watch_log_line(&t, None, None, "running tests");
        assert!(!line.contains("[build]"));
    }

    #[test]
    fn watch_log_line_with_line_number_inserts_number_after_gutter() {
        let t = no_color_theme();
        let line = render_watch_log_line(&t, None, Some(42), "running tests");
        assert!(
            line.starts_with("│     42  "),
            "line number must follow the gutter, got: {line}"
        );
        assert!(line.contains("running tests"));
    }

    #[test]
    fn watch_log_line_with_label_and_number_orders_label_then_number() {
        let t = no_color_theme();
        let line = render_watch_log_line(&t, Some("[build]"), Some(7), "x");
        let label_pos = line.find("[build]").unwrap();
        let num_pos = line.find("7").unwrap();
        assert!(label_pos < num_pos, "label must precede line number");
    }

    // ---- log line classification tests ------------------------------------

    #[test]
    fn classify_error_lines() {
        assert_eq!(
            classify_log_line("error[E0308]: mismatched types"),
            LogLineKind::Error
        );
        assert_eq!(classify_log_line("test foo ... FAILED"), LogLineKind::Error);
        assert_eq!(
            classify_log_line("thread 'main' panicked at src/main.rs:1"),
            LogLineKind::Error
        );
        assert_eq!(
            classify_log_line("fatal: not a git repository"),
            LogLineKind::Error
        );
        assert_eq!(
            classify_log_line("Traceback (most recent call last):"),
            LogLineKind::Error
        );
        assert_eq!(
            classify_log_line("Segmentation fault (core dumped)"),
            LogLineKind::Error
        );
    }

    #[test]
    fn classify_warn_lines() {
        assert_eq!(
            classify_log_line("warning: unused variable `x`"),
            LogLineKind::Warn
        );
        assert_eq!(
            classify_log_line("WARN: deprecated API in use"),
            LogLineKind::Warn
        );
    }

    #[test]
    fn classify_normal_lines() {
        assert_eq!(
            classify_log_line("Compiling bbr v0.2.1"),
            LogLineKind::Normal
        );
        assert_eq!(classify_log_line("running 42 tests"), LogLineKind::Normal);
        assert_eq!(
            classify_log_line("Finished release [optimized] target(s)"),
            LogLineKind::Normal
        );
    }

    #[test]
    fn classify_ignores_zero_count_summaries() {
        // "0 failed" / "0 warnings" are success summaries, not failures.
        assert_eq!(
            classify_log_line("test result: ok. 42 passed; 0 failed"),
            LogLineKind::Normal
        );
        assert_eq!(classify_log_line("0 warnings emitted"), LogLineKind::Normal);
        assert_eq!(
            classify_log_line("errors: 0, warnings: 0"),
            LogLineKind::Normal
        );
    }

    #[test]
    fn highlight_chunk_preserves_bytes_when_no_colors() {
        let t = no_color_theme();
        let chunk = "ok line\nerror: boom\n";
        assert_eq!(highlight_log_chunk(&t, chunk), chunk);
    }

    #[test]
    fn highlight_chunk_preserves_trailing_partial_line() {
        let t = no_color_theme();
        let chunk = "complete\npartial";
        assert_eq!(highlight_log_chunk(&t, chunk), chunk);
    }

    // ---- smart failure extraction tests (E) --------------------------------

    #[test]
    fn failure_context_finds_first_error_with_window() {
        let log = (1..=50)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\nerror: boom\n"
            + "after 1\nafter 2\n";
        let (line_no, excerpt) = extract_failure_context(&log, 3, 2).unwrap();
        assert_eq!(line_no, 51);
        assert!(excerpt.contains("line 48"));
        assert!(excerpt.contains("line 50"));
        assert!(excerpt.contains("error: boom"));
        assert!(excerpt.contains("after 1"));
        assert!(excerpt.contains("after 2"));
        // Window reaches the end → no omission marker.
        assert!(!excerpt.contains("omitted"));
    }

    #[test]
    fn failure_context_appends_tail_when_error_is_early() {
        let mut log = String::from("error: early boom\n");
        for i in 1..=100 {
            log.push_str(&format!("filler {i}\n"));
        }
        let (line_no, excerpt) = extract_failure_context(&log, 5, 10).unwrap();
        assert_eq!(line_no, 1);
        assert!(excerpt.contains("error: early boom"));
        assert!(excerpt.contains("lines omitted"));
        assert!(excerpt.contains("filler 100"));
    }

    #[test]
    fn failure_context_none_when_no_error_lines() {
        let log = "Compiling bbr v0.2.1\nFinished release\ntest result: ok. 42 passed; 0 failed\n";
        assert!(extract_failure_context(log, 5, 10).is_none());
    }

    #[test]
    fn failure_context_clamps_window_at_log_start() {
        let log = "error: first line fails\nsecond\nthird\n";
        let (line_no, excerpt) = extract_failure_context(log, 10, 2).unwrap();
        assert_eq!(line_no, 1);
        assert!(excerpt.starts_with("error: first line fails"));
    }

    // ---- numbered chunk rendering tests (G) --------------------------------

    #[test]
    fn numbered_chunk_numbers_each_line() {
        let t = no_color_theme();
        let mut nums = LineNumState::new(1);
        let out = render_log_chunk_numbered(&t, "alpha\nbeta\n", &mut nums);
        assert!(out.contains("     1  alpha\n"));
        assert!(out.contains("     2  beta\n"));
        assert_eq!(nums.next, 3);
        assert!(nums.at_line_start);
    }

    #[test]
    fn numbered_chunk_continues_across_boundaries() {
        let t = no_color_theme();
        let mut nums = LineNumState::new(1);
        render_log_chunk_numbered(&t, "one\ntwo\n", &mut nums);
        let out = render_log_chunk_numbered(&t, "three\n", &mut nums);
        assert!(out.contains("     3  three\n"));
    }

    #[test]
    fn numbered_chunk_no_number_for_partial_line_continuation() {
        let t = no_color_theme();
        let mut nums = LineNumState::new(1);
        // Chunk ends mid-line: the partial line gets a number...
        let out1 = render_log_chunk_numbered(&t, "start of line", &mut nums);
        assert!(out1.contains("     1  start of line"));
        assert!(!nums.at_line_start);
        // ...and its continuation in the next chunk does not.
        let out2 = render_log_chunk_numbered(&t, " continued\n", &mut nums);
        assert!(out2.starts_with(" continued\n"), "got: {out2:?}");
        assert_eq!(nums.next, 2);
    }

    #[test]
    fn numbered_chunk_preserves_bytes_when_no_colors() {
        let t = no_color_theme();
        let mut nums = LineNumState::new(1);
        let out = render_log_chunk_numbered(&t, "plain\n", &mut nums);
        assert_eq!(out, "     1  plain\n");
    }

    #[test]
    fn step_tag_truncates_long_names() {
        let tag = step_tag("A Very Long Step Name That Exceeds The Limit");
        assert!(tag.starts_with('['));
        assert!(tag.ends_with(']'));
        // [ + 14 cols + ellipsis ("…" or "...") + ] → bounded either way.
        assert!(tag.chars().count() <= 20, "tag must be bounded: {tag}");
    }

    #[test]
    fn pipeline_elapsed_falls_back_to_watch_duration() {
        let started = Instant::now();
        // Unparseable timestamp → fall back to local elapsed (~0s).
        assert_eq!(pipeline_elapsed_secs(Some("not-a-date"), started), 0);
        assert_eq!(pipeline_elapsed_secs(None, started), 0);
    }

    #[test]
    fn pipeline_elapsed_uses_created_on() {
        // A timestamp 60s in the past should yield ~60s elapsed.
        let past = ::time::OffsetDateTime::now_utc() - ::time::Duration::seconds(60);
        let ts = past
            .format(&::time::format_description::well_known::Iso8601::DEFAULT)
            .unwrap();
        let started = Instant::now();
        let elapsed = pipeline_elapsed_secs(Some(&ts), started);
        assert!((58..=62).contains(&elapsed), "expected ~60s, got {elapsed}");
    }

    #[test]
    fn all_formatters_are_no_newline() {
        let t = no_color_theme();
        assert!(!render_tail_header(&t, "B", 1, "u", "s").contains('\n'));
        assert!(!render_watch_step_header(&t, "B", "s").contains('\n'));
        assert!(!render_watch_log_line(&t, None, None, "l").contains('\n'));
        assert!(!render_tail_exit_summary(&t, "B", "s", 1.0).contains('\n'));
        assert!(!render_step_transition(&t, None, "│", "a", "b").contains('\n'));
    }
}

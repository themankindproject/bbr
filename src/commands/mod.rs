//! Subcommand implementations.

pub mod api;
pub mod audit;
pub mod auth;
pub mod batch;
pub mod ci;
pub mod ci_compare;
pub mod ci_schedules;
pub mod ci_vars;
pub mod commit;
pub mod completion;
pub mod config;
pub mod context;
pub mod dashboard;
pub mod deploy;
pub mod deploy_keys;
pub mod doctor;
pub mod export;
pub mod issue;
pub mod notify;
pub mod open;
pub mod picker;
pub mod pr;
pub mod repo;
pub mod schema;
pub mod search;
pub mod src_cmd;
pub mod stack;
pub mod status;
pub mod update;
pub mod webhook;
pub mod workspace;

use std::io::IsTerminal;
use std::sync::OnceLock;
use std::time::Duration;

use indicatif::{ProgressBar, ProgressStyle};

use crate::api::BitbucketClient;
use crate::cli::{resolve_api_base, GlobalArgs};
use crate::error::{BitbucketError, Result};
use crate::git::{self, Head, RepoIdentity};

/// Resolve credentials + API base into a ready-to-use client.
pub fn client(g: &GlobalArgs) -> Result<BitbucketClient> {
    let creds = crate::auth::resolve()?;
    let base = resolve_api_base(g);
    if let Some(timeout) = g.timeout {
        BitbucketClient::from_credentials_with_timeout(base, creds, timeout)
    } else {
        BitbucketClient::from_credentials(base, creds)
    }
}

static CACHED_REPO: OnceLock<RepoIdentity> = OnceLock::new();
static CACHED_HEAD: std::sync::Mutex<Option<Head>> = std::sync::Mutex::new(None);

/// Resolve the repo from explicit overrides, then active context, then git.
///
/// A complete explicit target bypasses context loading. With a partial or absent
/// override, invalid context configuration is an error, not permission to guess
/// a different repository from git. An omitted context slug may still use git.
pub fn resolve_repo(g: &GlobalArgs) -> Result<RepoIdentity> {
    let repo = resolve_repo_unchecked(g)?;
    // Every source (flags, BB_WORKSPACE/BB_SLUG, contexts, git) is validated
    // here, before the identity is formatted into any API URL path.
    git::validate_repo_identity(&repo)?;
    Ok(repo)
}

fn resolve_repo_unchecked(g: &GlobalArgs) -> Result<RepoIdentity> {
    let context = if g.workspace.is_some() && g.repo_slug.is_some() {
        None
    } else {
        active_repo_context()?
    };
    match (&g.workspace, &g.repo_slug) {
        (Some(ws), Some(slug)) => Ok(RepoIdentity {
            workspace: ws.clone(),
            slug: slug.clone(),
        }),
        (Some(ws), None) => {
            let slug = context
                .and_then(|entry| entry.slug)
                .or_else(|| current_repo().ok().map(|r| r.slug));
            match slug {
                Some(slug) => Ok(RepoIdentity {
                    workspace: ws.clone(),
                    slug,
                }),
                None => Err(BitbucketError::Git(
                    "--workspace was provided but the repo slug could not be resolved \
                     (no active context slug, no git remote). Pass --slug too."
                        .into(),
                )),
            }
        }
        (None, Some(slug)) => {
            let ws = context
                .map(|entry| entry.workspace)
                .or_else(default_workspace)
                .or_else(|| current_repo().ok().map(|r| r.workspace));
            match ws {
                Some(ws) => Ok(RepoIdentity {
                    workspace: ws,
                    slug: slug.clone(),
                }),
                None => Err(BitbucketError::Git(
                    "--slug was provided but the workspace could not be resolved \
                     (no active context workspace, no default workspace, no git remote). \
                     Pass --workspace too."
                        .into(),
                )),
            }
        }
        (None, None) => match context {
            Some(entry) => Ok(RepoIdentity {
                workspace: entry.workspace,
                slug: match entry.slug {
                    Some(slug) => slug,
                    None => current_repo()?.slug,
                },
            }),
            // A saved default workspace (`bbr config set workspace`) replaces
            // the workspace half of the git remote, like `--workspace` does;
            // the slug still comes from git.
            None => match default_workspace() {
                Some(workspace) => Ok(RepoIdentity {
                    workspace,
                    slug: current_repo()?.slug,
                }),
                None => current_repo(),
            },
        },
    }
}

/// Resolve only the workspace, for workspace-scoped commands (code search,
/// dashboard, repo create/delete/audit). Unlike [`resolve_repo`], a
/// repository slug is never required: `--workspace`/`BB_WORKSPACE`, then
/// the active context, then the default workspace saved by
/// `bbr config set workspace`, then the git remote.
pub fn resolve_workspace(g: &GlobalArgs) -> Result<String> {
    let workspace = if let Some(ws) = &g.workspace {
        ws.clone()
    } else if let Some(entry) = active_repo_context()? {
        entry.workspace
    } else if let Some(ws) = default_workspace() {
        ws
    } else {
        current_repo().map(|r| r.workspace).map_err(|_| {
            BitbucketError::Git(
                "could not resolve the workspace (no --workspace, no active context, \
                 no default workspace, no Bitbucket git remote). Pass --workspace or run \
                 `bbr config set workspace <ws>`."
                    .into(),
            )
        })?
    };
    git::validate_workspace(&workspace)?;
    Ok(workspace)
}

/// The default workspace stored by `bbr config set workspace`, if any.
///
/// It sits below flags/env and the active context and above git detection.
/// A credentials file that cannot be parsed is ignored here (every command
/// that needs credentials reports that itself); so is a blank value.
fn default_workspace() -> Option<String> {
    let creds = match crate::config::load_credentials() {
        Ok(creds) => creds?,
        Err(e) => {
            crate::log_debug!("ignoring default workspace: {e}");
            return None;
        }
    };
    creds
        .default
        .workspace
        .map(|ws| ws.trim().to_string())
        .filter(|ws| !ws.is_empty())
}

/// None means no active context was selected, not that its configuration failed.
fn active_repo_context() -> Result<Option<crate::config::ContextEntry>> {
    let cfg = crate::config::load_config()?;
    let Some(name) = cfg.active_context.as_ref() else {
        return Ok(None);
    };
    if name.trim().is_empty() {
        return Err(BitbucketError::Config(
            "active_context is empty; use `bbr context use <name>` or remove active_context from config.toml".into(),
        ));
    }
    let entry = cfg.contexts.get(name).ok_or_else(|| {
        BitbucketError::Config(format!(
            "active context {name:?} does not exist; use `bbr context list` and `bbr context use <name>` to select an existing context"
        ))
    })?;
    if entry.workspace.trim().is_empty()
        || entry
            .slug
            .as_ref()
            .is_some_and(|slug| slug.trim().is_empty())
    {
        return Err(BitbucketError::Config(format!(
            "active context {name:?} has an empty workspace or slug; repair config.toml (omit slug to infer it from git)"
        )));
    }
    Ok(Some(entry.clone()))
}

/// Detect the current repo identity from git (cached per process).
pub fn current_repo() -> Result<RepoIdentity> {
    if let Some(r) = CACHED_REPO.get() {
        return Ok(r.clone());
    }
    let repo = git::detect_repo()?;
    let _ = CACHED_REPO.set(repo.clone());
    Ok(repo)
}

/// Current branch + commit (cached per process).
pub fn current_head() -> Result<Head> {
    if let Ok(cache) = CACHED_HEAD.lock() {
        if let Some(h) = cache.as_ref() {
            return Ok(h.clone());
        }
    }
    let head = git::head()?;
    if let Ok(mut cache) = CACHED_HEAD.lock() {
        *cache = Some(head.clone());
    }
    Ok(head)
}

/// Re-read branch + commit from git, bypassing the process cache.
///
/// Long-running commands (`status --watch`) call this each tick so new
/// commits and branch switches become visible without a restart.
pub fn refresh_head() -> Result<Head> {
    let head = git::head()?;
    if let Ok(mut cache) = CACHED_HEAD.lock() {
        *cache = Some(head.clone());
    }
    Ok(head)
}

/// Read body text from one of: direct `--body`, a `--body-file`, or stdin
/// (when `body_stdin` is set). Returns the resolved text or an error if none.
///
/// Stdin is read via `tokio::task::spawn_blocking` so the async runtime is not
/// stalled while waiting for piped input.
pub async fn resolve_body(
    body: Option<&str>,
    body_file: Option<&str>,
    body_stdin: bool,
) -> Result<String> {
    if body_stdin {
        let buf = tokio::task::spawn_blocking(|| {
            use std::io::Read;
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            Ok::<String, std::io::Error>(buf)
        })
        .await
        .map_err(|e| BitbucketError::Other(format!("stdin read task panicked: {e}")))?
        .map_err(BitbucketError::Io)?;
        return Ok(buf);
    }
    if let Some(path) = body_file {
        return std::fs::read_to_string(path)
            .map_err(|e| BitbucketError::Other(format!("reading {path}: {e}")));
    }
    if let Some(b) = body {
        return Ok(b.to_string());
    }
    Err(BitbucketError::Other(
        "no body provided (use --body, --body-file, or --body-stdin)".into(),
    ))
}

/// Read a secret value from stdin (blocking; safe for use before/without the
/// async runtime touching stdin). Only the final line ending is removed:
/// leading/trailing spaces can be part of a webhook signing secret or env
/// value and must be preserved byte-for-byte.
///
/// Used by secret-taking commands (`variable set --stdin`, `webhook create
/// --secret-stdin`, `deploy-keys add --stdin`) so tokens don't appear in
/// `ps` output or shell history.
pub fn read_secret_stdin() -> Result<String> {
    use std::io::Read;
    let mut buf = String::new();
    std::io::stdin()
        .lock()
        .read_to_string(&mut buf)
        .map_err(BitbucketError::Io)?;
    Ok(strip_final_newline(&buf).to_string())
}

/// Resolve the `--secured` flag for an update: `None` means "keep the
/// variable's current setting".
pub(crate) fn preserved_secured(requested: Option<bool>, existing: bool) -> bool {
    requested.unwrap_or(existing)
}

fn strip_final_newline(value: &str) -> &str {
    let value = value.strip_suffix('\n').unwrap_or(value);
    value.strip_suffix('\r').unwrap_or(value)
}

/// Standard Formatter construction for command handlers.
///
/// Prefer this over `Formatter::from_json_flag` so `--no-pager` is honored.
pub fn make_formatter(g: &GlobalArgs) -> crate::output::Formatter {
    crate::output::Formatter::from_args(g.json, g.no_pager)
}

/// Human list output: show `empty` when there are no rows, otherwise the table.
pub fn table_or_empty(row_count: usize, empty: &str, table: String) -> String {
    if row_count == 0 {
        empty.to_string()
    } else {
        table
    }
}

/// Whether `BBR_QUIET` asks for quiet output. Read like the `--quiet` flag's
/// own `env` binding: empty and false-like values (`0`, `false`, `no`, `off`)
/// mean "not quiet".
fn quiet_from_env() -> bool {
    match std::env::var("BBR_QUIET") {
        Ok(v) => {
            let v = v.trim();
            !(v.is_empty()
                || ["0", "n", "no", "f", "false", "off"]
                    .iter()
                    .any(|f| v.eq_ignore_ascii_case(f)))
        }
        Err(_) => false,
    }
}

/// Create a spinner if stdout is a TTY and we're not in JSON or quiet mode.
///
/// Pass `g.quiet` as the `quiet` argument. The spinner is hidden when either
/// `json` or `quiet` is true, or when the `BBR_QUIET` env var is set.
pub fn make_spinner(json: bool, quiet: bool) -> ProgressBar {
    if json || quiet || quiet_from_env() {
        ProgressBar::hidden()
    } else {
        let pb = ProgressBar::new_spinner();
        // Force stderr so the spinner is visible even when stdout is redirected
        // or when the default draw-target auto-hides on some terminals.
        pb.set_draw_target(indicatif::ProgressDrawTarget::stderr_with_hz(20));
        pb.enable_steady_tick(Duration::from_millis(80));
        pb.set_style(
            ProgressStyle::with_template("{spinner:.cyan} {msg}")
                .unwrap_or_else(|_| ProgressStyle::default_spinner()),
        );
        pb.tick();
        pb
    }
}

/// RAII guard for a [`ProgressBar`] spinner.
///
/// The spinner is finished and cleared automatically when the guard is dropped,
/// so error-path early returns no longer leave a dangling spinner on screen.
///
/// ```rust,ignore
/// let _spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
/// _spinner.set_message("Loading…");
/// let data = client.fetch().await?; // spinner cleared even on error
/// ```
pub struct SpinnerGuard(pub ProgressBar);

impl SpinnerGuard {
    pub fn new(pb: ProgressBar) -> Self {
        Self(pb)
    }

    /// Delegate to the inner [`ProgressBar::set_message`].
    pub fn set_message(&self, msg: impl Into<std::borrow::Cow<'static, str>>) {
        self.0.set_message(msg);
    }

    /// Print a line above the spinner without disturbing it.
    ///
    /// The text is sanitized: callers print remote data (step names, log
    /// lines) here. Like any spinner output it is dropped while the spinner is
    /// hidden; use [`SpinnerGuard::println_visible`] for output the user asked for.
    pub fn println(&self, msg: impl AsRef<str>) {
        self.0
            .println(crate::output::sanitize_human_output(msg.as_ref()));
    }

    /// Like [`SpinnerGuard::println`], but written straight to stderr when the
    /// spinner is hidden (`--quiet`, `BBR_QUIET`, or a non-terminal stderr),
    /// so requested output such as `ci watch --logs` still reaches pipes and
    /// CI logs.
    pub fn println_visible(&self, msg: impl AsRef<str>) {
        let msg = crate::output::sanitize_human_output(msg.as_ref());
        if self.0.is_hidden() {
            use std::io::Write;
            let mut err = std::io::stderr().lock();
            let _ = writeln!(err, "{msg}");
        } else {
            self.0.println(msg);
        }
    }

    /// Finish and clear immediately (also called on drop).
    pub fn finish(&self) {
        self.0.finish_and_clear();
    }
}

impl Drop for SpinnerGuard {
    fn drop(&mut self) {
        self.0.finish_and_clear();
    }
}

/// Format seconds as a human-friendly duration string.
pub fn human_duration(secs: u64) -> String {
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let secs = secs % 60;
    if hours > 0 {
        format!("{}h {}m {}s", hours, mins, secs)
    } else if mins > 0 {
        format!("{}m {}s", mins, secs)
    } else {
        format!("{}s", secs)
    }
}

/// Truncate a string to `n` display columns, appending an ellipsis if truncated.
///
/// The result never exceeds `n` columns: the ellipsis width is reserved out
/// of the budget. (Previously the ellipsis was appended on top, so the
/// output could overshoot `n` by up to 3 columns and widen table columns.)
pub fn truncate(s: &str, n: usize) -> String {
    use unicode_width::UnicodeWidthStr;

    if n == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(s) <= n {
        return s.to_string();
    }

    let ellipsis = if crate::output::theme::Theme::current().unicode_enabled() {
        "\u{2026}"
    } else {
        "..."
    };
    let ellipsis_w = UnicodeWidthStr::width(ellipsis);

    // Too narrow to fit the ellipsis marker — hard-cut without one.
    if n < ellipsis_w {
        let mut out = String::new();
        let mut width = 0;
        for ch in s.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if width + cw > n {
                break;
            }
            out.push(ch);
            width += cw;
        }
        return out;
    }

    let budget = n - ellipsis_w;
    let mut out = String::new();
    let mut width = 0;
    for ch in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + cw > budget {
            break;
        }
        out.push(ch);
        width += cw;
    }
    out.push_str(ellipsis);
    out
}

/// Prompt the user for a yes/no confirmation on stderr.
/// Returns `true` if the user typed `y` or `yes`.
///
/// The prompt often embeds remote text (a PR title, a branch name), so it is
/// sanitized before it reaches the terminal.
pub async fn confirm(msg: &str) -> Result<bool> {
    let msg = crate::output::sanitize_human_output(msg).into_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::{BufRead, Write};
        let mut out = std::io::stderr().lock();
        out.write_all(msg.as_bytes()).map_err(BitbucketError::Io)?;
        out.flush().map_err(BitbucketError::Io)?;
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(BitbucketError::Io)?;
        let trimmed = line.trim();
        Ok(trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes"))
    })
    .await
    .map_err(|e| BitbucketError::Other(format!("confirm task panicked: {e}")))?
}

/// Refuse a destructive action that cannot obtain consent, *before* doing any
/// work.
///
/// Commands that need remote data to phrase their prompt (the PR title, the
/// target commit) still have to refuse before their first network call: a
/// caller that forgot `--yes` must learn that immediately, not after a slow
/// round-trip that ends in a confusing network error. Call this at the top of
/// such a command, then call [`confirm_destructive`] once the details are in
/// hand to run the actual prompt.
pub fn ensure_confirmable(yes: bool, action: &str) -> Result<()> {
    if yes {
        return Ok(());
    }
    let why = match prompt_block(std::io::stdin().is_terminal(), no_interactive()) {
        None => return Ok(()),
        Some(why) => why,
    };
    Err(BitbucketError::Usage(format!(
        "{action} needs confirmation, but {why}.\n\
         Pass --yes to proceed non-interactively."
    )))
}

/// Whether `BBR_NO_INTERACTIVE` is set: bbr must never prompt, even on a
/// terminal (agents drive bbr through a PTY and would block on `[y/N]`).
pub fn no_interactive() -> bool {
    std::env::var_os("BBR_NO_INTERACTIVE").is_some()
}

/// Why a confirmation prompt cannot be shown, or `None` when it can.
fn prompt_block(stdin_is_terminal: bool, no_interactive: bool) -> Option<&'static str> {
    if no_interactive {
        Some("BBR_NO_INTERACTIVE is set")
    } else if !stdin_is_terminal {
        Some("stdin is not a terminal")
    } else {
        None
    }
}

/// Gate a destructive action on an explicit confirmation.
///
/// This is the single confirmation path for every irreversible command, so
/// the prompt text and the failure mode stay consistent:
///
/// * `yes == true` (`--yes`) proceeds without prompting — the only
///   non-interactive way to consent.
/// * `--json` does **not** imply consent. It selects an output format, and
///   silently approving a merge or a delete because the caller asked for JSON
///   is how accidents happen.
/// * When stdin is not a terminal and `--yes` was not passed, this is a
///   **usage error (exit 64)** with an actionable message, instead of reading
///   EOF (which used to look like a "no" and exit 0) or blocking forever.
///
/// Returns `Ok(false)` only when an interactive user actually declined; the
/// caller must then call [`aborted`] so the run is not reported as success.
pub async fn confirm_destructive(_g: &GlobalArgs, yes: bool, action: &str) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    ensure_confirmable(yes, action)?;
    confirm(&confirm_prompt(action)).await
}

/// `Action? [y/N] `. Callers phrase actions either way (`Merge PR #5` or
/// `Delete branches? (y/n): `); strip a trailing question/hint so the prompt
/// never reads `...?? [y/N]`.
fn confirm_prompt(action: &str) -> String {
    let mut action = action.trim_end();
    loop {
        let trimmed = action
            .trim_end_matches(':')
            .trim_end()
            .trim_end_matches("(y/n)")
            .trim_end_matches("[y/N]")
            .trim_end()
            .trim_end_matches('?')
            .trim_end();
        if trimmed == action {
            break;
        }
        action = trimmed;
    }
    format!("{action}? [y/N] ")
}

/// The standard result for a declined action.
///
/// Every caller that got `Ok(false)` from [`confirm_destructive`] must return
/// this, so a cancelled destructive command never exits 0 — a script checking
/// `$?` would otherwise take the success branch for work that was never done.
/// The error prints `Aborted — nothing changed.` and exits 1.
pub fn aborted() -> Result<()> {
    Err(BitbucketError::Aborted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_prompts_never_double_the_question_mark() {
        assert_eq!(confirm_prompt("Merge PR #5"), "Merge PR #5? [y/N] ");
        assert_eq!(
            confirm_prompt("Delete 3 branch targets? (y/n): "),
            "Delete 3 branch targets? [y/N] "
        );
        assert_eq!(confirm_prompt("Remove alice?"), "Remove alice? [y/N] ");
    }

    #[test]
    fn human_duration_seconds_only() {
        assert_eq!(human_duration(30), "30s");
        assert_eq!(human_duration(0), "0s");
        assert_eq!(human_duration(59), "59s");
    }

    #[test]
    fn human_duration_minutes_and_seconds() {
        assert_eq!(human_duration(60), "1m 0s");
        assert_eq!(human_duration(90), "1m 30s");
        assert_eq!(human_duration(3599), "59m 59s");
    }

    #[test]
    fn human_duration_hours() {
        assert_eq!(human_duration(3600), "1h 0m 0s");
        assert_eq!(human_duration(3661), "1h 1m 1s");
        assert_eq!(human_duration(7202), "2h 0m 2s");
    }

    #[test]
    fn truncate_returns_string_when_shorter_than_limit() {
        assert_eq!(truncate("hello", 10), "hello");
    }

    #[test]
    fn truncate_returns_string_when_equal() {
        assert_eq!(truncate("hello", 5), "hello");
    }

    #[test]
    fn truncate_appends_ellipsis_when_longer() {
        // The ellipsis is reserved out of the budget: result is exactly 5
        // columns, never 5 + ellipsis.
        let result = truncate("hello world", 5);
        assert_eq!(result, "hell\u{2026}");
        assert_eq!(unicode_width::UnicodeWidthStr::width(result.as_str()), 5);
    }

    #[test]
    fn truncate_handles_empty() {
        assert_eq!(truncate("", 5), "");
    }

    #[test]
    fn truncate_result_never_exceeds_budget() {
        // The core contract: output width <= n for any input.
        for n in 1..=12 {
            let result = truncate("hello wörld, this is a long string", n);
            assert!(
                unicode_width::UnicodeWidthStr::width(result.as_str()) <= n,
                "truncate(_, {n}) produced width {} > {n}: {result:?}",
                unicode_width::UnicodeWidthStr::width(result.as_str())
            );
        }
    }

    #[test]
    fn truncate_handles_unicode() {
        let result = truncate("héllo wörld", 6);
        assert!(result.ends_with('\u{2026}'));
        assert!(unicode_width::UnicodeWidthStr::width(result.as_str()) <= 6);
    }

    #[test]
    fn truncate_handles_wide_cjk() {
        // Each CJK ideograph is 2 columns wide; result must fit in 5.
        let result = truncate("日本語テスト", 5);
        assert!(result.ends_with('\u{2026}'));
        assert!(unicode_width::UnicodeWidthStr::width(result.as_str()) <= 5);
    }

    #[test]
    fn make_spinner_hidden_in_json_mode() {
        let pb = make_spinner(true, false);
        assert!(pb.is_hidden());
    }

    #[test]
    fn make_spinner_hidden_in_quiet_mode() {
        let pb = make_spinner(false, true);
        assert!(pb.is_hidden());
    }

    #[test]
    fn table_or_empty_returns_message_when_no_rows() {
        assert_eq!(
            table_or_empty(0, "No items found.", "table".into()),
            "No items found."
        );
    }

    #[test]
    fn table_or_empty_returns_table_when_rows_present() {
        assert_eq!(
            table_or_empty(2, "No items found.", "table".into()),
            "table"
        );
    }

    #[tokio::test]
    async fn resolve_body_direct() {
        let result = resolve_body(Some("hello"), None, false).await.unwrap();
        assert_eq!(result, "hello");
    }

    #[tokio::test]
    async fn resolve_body_errors_without_source() {
        let err = resolve_body(None, None, false).await.unwrap_err();
        assert!(format!("{err}").contains("no body provided"));
    }

    #[test]
    fn secret_stdin_strips_only_the_line_ending() {
        assert_eq!(strip_final_newline("  s3cret  \n"), "  s3cret  ");
        assert_eq!(strip_final_newline("  s3cret  \r\n"), "  s3cret  ");
        assert_eq!(strip_final_newline("secret"), "secret");
        assert_eq!(strip_final_newline(""), "");
    }

    #[test]
    fn prompting_is_blocked_by_no_interactive_even_on_a_terminal() {
        assert_eq!(prompt_block(true, false), None);
        assert_eq!(
            prompt_block(true, true),
            Some("BBR_NO_INTERACTIVE is set"),
            "a TTY must not bypass BBR_NO_INTERACTIVE"
        );
        assert_eq!(prompt_block(false, false), Some("stdin is not a terminal"));
        assert_eq!(prompt_block(false, true), Some("BBR_NO_INTERACTIVE is set"));
    }

    #[test]
    fn quiet_env_follows_boolean_spelling() {
        let _guard = crate::test_support::env_lock();
        for (value, expected) in [
            ("1", true),
            ("true", true),
            ("yes", true),
            ("", false),
            ("0", false),
            ("false", false),
            ("OFF", false),
        ] {
            std::env::set_var("BBR_QUIET", value);
            assert_eq!(quiet_from_env(), expected, "BBR_QUIET={value:?}");
        }
        std::env::remove_var("BBR_QUIET");
        assert!(!quiet_from_env());
    }

    #[test]
    fn omitted_secured_flag_preserves_the_existing_value() {
        assert!(preserved_secured(None, true));
        assert!(!preserved_secured(None, false));
        assert!(preserved_secured(Some(true), false));
        assert!(!preserved_secured(Some(false), true));
    }
}

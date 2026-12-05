//! `bbr doctor` — environment self-check.
//!
//! Reports on everything that commonly breaks: git presence, repo identity,
//! credentials and their file permissions, API reachability, token scopes,
//! rate-limit headroom, pager tooling, and version currency. Every check
//! reports a finding; nothing aborts the run. Exit code stays 0 unless
//! `--strict` is passed AND at least one check failed — so `bbr doctor`
//! is safe to paste into bug reports without breaking scripts.

use serde::Serialize;

use crate::cli::GlobalArgs;
use crate::commands::client;
use crate::error::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

impl Status {
    /// The glyph without styling, so rows can be padded by its visible width.
    fn plain_glyph(self) -> &'static str {
        match self {
            Status::Ok => "[ok]",
            Status::Warn => "!",
            Status::Fail => "[X]",
        }
    }

    fn glyph(self) -> String {
        let theme = crate::output::theme::Theme::current();
        match self {
            Status::Ok => theme.status_glyph("SUCCESSFUL"),
            Status::Warn => theme.warn("!").into_owned(),
            Status::Fail => theme.status_glyph("FAILED"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
}

fn check(name: &'static str, status: Status, detail: impl Into<String>) -> Check {
    Check {
        name,
        status,
        detail: detail.into(),
    }
}

/// Run all checks sequentially. Each check absorbs its own errors — a
/// failing check is data, not an early exit.
async fn run_checks(g: &GlobalArgs) -> Vec<Check> {
    let mut checks = vec![
        check_git(),
        check_repo_identity(g),
        check_credentials(),
        check_creds_permissions(),
        check_pager_tools(),
    ];
    // Online checks last; each needs the client.
    match online_checks(g).await {
        Ok(mut online) => checks.append(&mut online),
        Err(e) => checks.push(check(
            "api",
            Status::Fail,
            format!("could not build client: {e}"),
        )),
    }
    checks
}

fn check_git() -> Check {
    match std::process::Command::new("git").arg("--version").output() {
        Ok(out) if out.status.success() => {
            let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
            check("git", Status::Ok, v)
        }
        Ok(out) => check(
            "git",
            Status::Fail,
            format!("git --version exited {}", out.status),
        ),
        Err(e) => check("git", Status::Fail, format!("cannot spawn git: {e}")),
    }
}

fn check_repo_identity(g: &GlobalArgs) -> Check {
    match crate::commands::resolve_repo(g) {
        Ok(repo) => check(
            "repo identity",
            Status::Ok,
            format!("{}/{}", repo.workspace, repo.slug),
        ),
        Err(e) => check(
            "repo identity",
            Status::Fail,
            format!("{e} (or pass --workspace/--slug)"),
        ),
    }
}

fn check_credentials() -> Check {
    match crate::auth::resolve_with_source() {
        Ok((creds, source)) => {
            let source = match source {
                crate::auth::CredentialSource::Environment => "environment",
                crate::auth::CredentialSource::ConfigFile => "config file",
            };
            check(
                "credentials",
                Status::Ok,
                format!("{} (from {})", creds.username, source),
            )
        }
        Err(_) => check(
            "credentials",
            Status::Fail,
            "none found — run `bbr auth setup` or set BITBUCKET_USERNAME + BITBUCKET_TOKEN",
        ),
    }
}

fn check_creds_permissions() -> Check {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Some(path) = crate::config::credentials_path() else {
            return check(
                "creds permissions",
                Status::Warn,
                "no config dir resolvable",
            );
        };
        if !path.exists() {
            return check("creds permissions", Status::Warn, "no credentials file");
        }
        match std::fs::metadata(&path) {
            Ok(meta) => {
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o077 == 0 {
                    check(
                        "creds permissions",
                        Status::Ok,
                        format!("{:o}", mode & 0o777),
                    )
                } else {
                    check(
                        "creds permissions",
                        Status::Warn,
                        format!(
                            "{:o} is too permissive — bbr will fix it to 0600 on next auth use",
                            mode & 0o777
                        ),
                    )
                }
            }
            Err(e) => check(
                "creds permissions",
                Status::Warn,
                format!("stat failed: {e}"),
            ),
        }
    }
    #[cfg(not(unix))]
    check(
        "creds permissions",
        Status::Warn,
        "not applicable on this platform",
    )
}

fn check_pager_tools() -> Check {
    let less = which_exists("less");
    let bat = which_exists("bat");
    match (less, bat) {
        (true, true) => check("pager tools", Status::Ok, "less, bat"),
        (true, false) => check(
            "pager tools",
            Status::Warn,
            "bat missing — diffs page but aren't syntax-highlighted by bat (bbr has built-in highlighting)",
        ),
        (false, _) => check("pager tools", Status::Warn, "less missing — output won't page"),
    }
}

fn which_exists(bin: &str) -> bool {
    let pathext = std::env::var("PATHEXT").ok();
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                executable_names(bin, pathext.as_deref())
                    .iter()
                    .any(|name| is_executable_file(&dir.join(name)))
            })
        })
        .unwrap_or(false)
}

/// File names that can satisfy a lookup for `bin` on this platform.
#[cfg(unix)]
fn executable_names(bin: &str, _pathext: Option<&str>) -> Vec<String> {
    vec![bin.to_string()]
}

#[cfg(not(unix))]
fn executable_names(bin: &str, pathext: Option<&str>) -> Vec<String> {
    windows_executable_names(bin, pathext)
}

/// Windows resolves `less` to `less.exe`, `less.cmd`, … using `PATHEXT`; a
/// bare-name lookup never finds them. A name that already carries one of the
/// extensions is tried as given.
#[cfg_attr(unix, allow(dead_code))]
fn windows_executable_names(bin: &str, pathext: Option<&str>) -> Vec<String> {
    let exts: Vec<String> = pathext
        .filter(|p| !p.trim().is_empty())
        .unwrap_or(".COM;.EXE;.BAT;.CMD")
        .split(';')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .collect();
    let lower = bin.to_ascii_lowercase();
    let mut names = Vec::new();
    if exts
        .iter()
        .any(|e| lower.ends_with(&e.to_ascii_lowercase()))
    {
        names.push(bin.to_string());
    }
    names.extend(exts.iter().map(|e| format!("{bin}{e}")));
    names
}

fn is_executable_file(p: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        p.is_file()
            && std::fs::metadata(p)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
    }
    #[cfg(not(unix))]
    p.is_file()
}

/// Online checks: reachability, quota, version currency. Scopes are NOT
/// probed with writes; a scope table only appears when the user's own calls
/// produce a 403 with the standard envelope.
async fn online_checks(g: &GlobalArgs) -> Result<Vec<Check>> {
    let mut checks = Vec::new();
    let client = client(g)?;

    match client.current_user().await {
        Ok(user) => {
            checks.push(check(
                "api reachable",
                Status::Ok,
                format!(
                    "authenticated as {} ({})",
                    user.display_name,
                    client
                        .rate_limit_remaining()
                        .map(|r| r.to_string())
                        .as_deref()
                        .unwrap_or("quota unknown")
                ),
            ));
            match client.rate_limit_remaining() {
                Some(remaining) if remaining < 100 => checks.push(check(
                    "rate limit",
                    Status::Warn,
                    format!(
                        "{remaining} requests left this hour — batch operations will pace down"
                    ),
                )),
                Some(remaining) => checks.push(check(
                    "rate limit",
                    Status::Ok,
                    format!("{remaining} requests remaining this hour"),
                )),
                None => checks.push(check(
                    "rate limit",
                    Status::Warn,
                    "no rate-limit header seen yet",
                )),
            }
        }
        Err(crate::error::BitbucketError::AuthFailed(msg)) => {
            checks.push(check("api reachable", Status::Fail, msg));
            checks.push(check(
                "token scopes",
                Status::Fail,
                "run `bbr auth test`; required scopes: read:user, read:repository, read:pullrequest, read:pipeline (+ write variants for PR/pipeline actions)",
            ));
        }
        Err(e) => {
            checks.push(check("api reachable", Status::Fail, e.to_string()));
        }
    }

    // Version currency — non-fatal on any error.
    match crate::commands::update::outdated_version().await {
        Ok(Some(latest)) => checks.push(check(
            "version",
            Status::Warn,
            format!(
                "{} in use, {latest} available (`bbr update`)",
                env!("CARGO_PKG_VERSION")
            ),
        )),
        Ok(None) => checks.push(check(
            "version",
            Status::Ok,
            format!("{} (latest)", env!("CARGO_PKG_VERSION")),
        )),
        Err(e) => checks.push(check(
            "version",
            Status::Warn,
            format!("update check failed: {e}"),
        )),
    }

    Ok(checks)
}

/// Append spaces after already-styled `text` so the *visible* width is
/// `width`. Padding a styled string with `{:<N}` counts its ANSI escape bytes
/// as columns and misaligns every colored row.
fn pad_styled(text: &str, visible_width: usize, width: usize) -> String {
    format!("{text}{}", " ".repeat(width.saturating_sub(visible_width)))
}

/// First line of a check's detail, for the one-row-per-check table. Multi-line
/// details (an API error with a scope table) would break the layout; the full
/// text stays in the JSON output.
fn first_line(detail: &str) -> &str {
    detail.lines().next().unwrap_or("").trim_end()
}

fn render_human(checks: &[Check]) -> String {
    let theme = crate::output::theme::Theme::current();
    let mut s = format!("{} bbr doctor\n", theme.bold("Environment check"));
    s.push_str(&format!("{}\n", theme.separator()));
    let name_w = checks.iter().map(|c| c.name.len()).max().unwrap_or(4);
    for c in checks {
        let label = c.status.label();
        let colored_label = match c.status {
            Status::Ok => theme.success(label).into_owned(),
            Status::Warn => theme.warn(label).into_owned(),
            Status::Fail => theme.error(label).into_owned(),
        };
        // Pad before styling (see `pad_styled`): glyphs go in a fixed 4-column
        // gutter so ok/fail rows ([ok] / [X]) and the warn row (!) stay
        // vertically aligned, names in a name-wide column, labels in 5.
        s.push_str(&format!(
            " {} {}  {} {}\n",
            pad_styled(&c.status.glyph(), c.status.plain_glyph().len(), 4),
            pad_styled(&theme.bold(c.name), c.name.len(), name_w),
            pad_styled(&colored_label, label.len(), 5),
            first_line(&c.detail),
        ));
    }
    let fails = checks.iter().filter(|c| c.status == Status::Fail).count();
    let warns = checks.iter().filter(|c| c.status == Status::Warn).count();
    s.push_str(&format!(
        "\n{} ok, {warns} warn, {fails} fail\n",
        checks.len() - fails - warns
    ));
    s
}

pub async fn run(g: &GlobalArgs, strict: bool) -> Result<()> {
    let checks = run_checks(g).await;
    let fmt = crate::commands::make_formatter(g);
    fmt.print(&checks, &render_human(&checks))?;

    let any_fail = checks.iter().any(|c| c.status == Status::Fail);
    if strict && any_fail {
        return Err(crate::error::BitbucketError::Other(
            "one or more checks failed (--strict)".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Strip SGR sequences so a rendered row can be measured by what a user sees.
    fn visible(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for n in chars.by_ref() {
                    if n == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn sample() -> Vec<Check> {
        vec![
            check("git", Status::Ok, "git version 2.50"),
            check("rate limit", Status::Warn, "few requests left"),
            check("api reachable", Status::Fail, "boom"),
        ]
    }

    #[test]
    fn padding_counts_visible_width_not_escape_bytes() {
        let styled = "\x1b[1;32mok\x1b[0m";
        let padded = pad_styled(styled, 2, 5);
        assert_eq!(visible(&padded), "ok   ");
        assert_eq!(pad_styled("abc", 3, 2), "abc", "never truncates");
    }

    #[test]
    fn plain_rows_have_aligned_columns() {
        let out = render_human(&sample());
        let rows: Vec<&str> = out.lines().filter(|l| l.starts_with(' ')).collect();
        assert_eq!(rows.len(), 3, "{out}");
        // Detail starts in the same visible column on every row.
        let starts: Vec<usize> = rows
            .iter()
            .map(|r| {
                let v = visible(r);
                v.find("git version")
                    .or_else(|| v.find("few requests"))
                    .or_else(|| v.find("boom"))
                    .unwrap()
            })
            .collect();
        assert!(starts.windows(2).all(|w| w[0] == w[1]), "{starts:?}\n{out}");
    }

    #[test]
    fn multi_line_details_render_on_one_row() {
        let checks = vec![
            check(
                "api reachable",
                Status::Fail,
                "HTTP 403 Forbidden: denied\n\n  Scope  Status\n  repo:write  MISSING",
            ),
            check("git", Status::Ok, "git version 2"),
        ];
        let out = render_human(&checks);
        assert!(out.contains("HTTP 403 Forbidden: denied"), "{out}");
        assert!(
            !out.contains("MISSING"),
            "continuation lines dropped: {out}"
        );
        assert_eq!(
            out.lines().filter(|l| l.starts_with(' ')).count(),
            2,
            "{out}"
        );
    }

    #[test]
    fn windows_lookup_tries_pathext_extensions() {
        let names = windows_executable_names("less", Some(".COM;.EXE;.BAT"));
        assert_eq!(names, ["less.COM", "less.EXE", "less.BAT"]);
        // Default PATHEXT when the variable is unset or blank.
        assert!(windows_executable_names("bat", None).contains(&"bat.EXE".to_string()));
        assert!(windows_executable_names("bat", Some("  ")).contains(&"bat.CMD".to_string()));
        // An explicit extension is tried as given first.
        let names = windows_executable_names("less.exe", Some(".COM;.EXE"));
        assert_eq!(names[0], "less.exe");
    }

    #[cfg(unix)]
    #[test]
    fn unix_lookup_uses_the_bare_name() {
        assert_eq!(executable_names("less", Some(".EXE")), ["less"]);
    }
}

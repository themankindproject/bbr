//! Notification backends for `ci watch` / `ci tail` `--notify`.
//!
//! Three backends:
//! - `bell` — terminal bell (`\x07`); the default when `--notify` is passed
//!   without a value.
//! - `desktop` — OS desktop notification via `notify-send` (Linux) or
//!   `osascript` (macOS); silently skipped when the binary is not available.
//! - `command` — run a user-supplied shell command (`sh -c`) with `%m` standing
//!   for the notification message (for custom tooling / CI hooks). The message
//!   is only ever passed in the `BBR_NOTIFY_MESSAGE` environment variable,
//!   never spliced into the command text. Not supported on Windows.
//!
//! Bell output is always written to stderr (never stdout), so piping stays
//! clean. Desktop / command backends are suppressed under `--json` to keep
//! machine-readable runs side-effect-free.

use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyKind {
    Bell,
    Desktop,
    Command,
}

/// Parse a `--notify` argument.
///
/// Accepts `None` (not passed) → no notification, or the value
/// `bell` / `desktop` / `command=<cmd>`. Anything else is a usage error.
pub fn parse_notify(v: Option<&str>) -> Result<Option<(NotifyKind, Option<String>)>, String> {
    match v {
        None => Ok(None),
        Some("bell") => Ok(Some((NotifyKind::Bell, None))),
        Some("desktop") => Ok(Some((NotifyKind::Desktop, None))),
        Some(s) if s.starts_with("command=") => {
            // The command runs through `sh -c`; there is no equally safe way
            // to pass the message through `cmd.exe` (it re-parses expanded
            // variables), so say so up front instead of after the pipeline.
            if cfg!(windows) {
                return Err(
                    "--notify command=<cmd> is not supported on Windows (it needs a POSIX `sh`); \
                     use 'bell' or 'desktop'"
                        .to_string(),
                );
            }
            let cmd = s.strip_prefix("command=").unwrap_or(s);
            if cmd.trim().is_empty() {
                return Err("--notify command= value must be non-empty".to_string());
            }
            Ok(Some((NotifyKind::Command, Some(cmd.to_string()))))
        }
        // `--notify` takes an optional value, so `bbr ci tail --notify build`
        // hands the positional `build` to the flag; say how to avoid that.
        Some(other) => Err(format!(
            "invalid --notify value '{other}' (expected 'bell', 'desktop', or 'command=<cmd>'); \
             if '{other}' was meant as a positional argument, write --notify=<backend> or put \
             --notify after it"
        )),
    }
}

/// Emit a notification.
///
/// * `message` is the human-facing summary (e.g. `"pipeline #42 finished FAILED"`).
/// * `command` is the raw shell string for `NotifyKind::Command` (only used there).
///
/// The function never returns an error: an unavailable desktop binary or a
/// failed custom command is logged to stderr and swallowed. The `--json` flag
/// gates the desktop / command backends (bell is still allowed because it is
/// just a control character on stderr and doesn't pollute stdout).
pub fn notify(kind: NotifyKind, message: &str, command: Option<&str>, json: bool) {
    match kind {
        NotifyKind::Bell => eprint!("\x07"),
        NotifyKind::Desktop => {
            if json {
                return;
            }
            send_desktop(message);
        }
        NotifyKind::Command => {
            if json {
                return;
            }
            run_command(command.unwrap_or(""), message);
        }
    }
}

/// Desktop notification via the platform's default notifier.
///
/// - Linux: `notify-send -a bbr <message>`
/// - macOS: `osascript -e 'display notification "<message>" with title "bbr"'`
///
/// No other platforms are supported; this is a no-op with a one-line note on
/// stderr.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn send_desktop(message: &str) {
    #[cfg(target_os = "linux")]
    {
        if which("notify-send") {
            if let Err(e) = Command::new("notify-send")
                .arg("-a")
                .arg("bbr")
                .arg(message)
                .spawn()
            {
                eprintln!("warning: failed to spawn notify-send: {e}");
            }
        } else {
            eprintln!("warning: notify-send not found; falling back to bell");
            eprint!("\x07");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if which("osascript") {
            // osascript -e 'display notification "<msg>" with title "bbr"'
            let quoted = escape_apple_script(message);
            if let Err(e) = Command::new("osascript")
                .arg("-e")
                .arg(format!(
                    "display notification \"{quoted}\" with title \"bbr\""
                ))
                .spawn()
            {
                eprintln!("warning: failed to spawn osascript: {e}");
            }
        } else {
            eprintln!("warning: osascript not found; falling back to bell");
            eprint!("\x07");
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn send_desktop(_message: &str) {
    eprintln!(
        "warning: desktop notifications not supported on this platform; falling back to bell"
    );
    eprint!("\x07");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn which(binary: &str) -> bool {
    // PATH lookup via `which` (portable, no extra deps). A missing `which`
    // itself means we can't verify, so we treat the binary as available and
    // let the spawn error surface (caught above).
    Command::new("which")
        .arg(binary)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(true)
}

/// Escape a string for embedding in an AppleScript double-quoted literal.
/// Backslashes and double-quotes are the only characters that need escaping.
#[cfg(target_os = "macos")]
fn escape_apple_script(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Environment variable carrying the notification message to `--notify
/// command=` commands.
const MESSAGE_ENV: &str = "BBR_NOTIFY_MESSAGE";

/// Run a custom shell command; `%m` stands for the message.
///
/// Runs via `sh -c` so shell syntax (pipes, `&&`, etc.) works. A non-zero
/// exit is logged to stderr but does not fail the command that triggered the
/// notification.
///
/// # Security
///
/// The message is built from remote API data (branch names, pipeline step
/// names, commit messages), so it must never become part of the shell text.
/// It is exported as `BBR_NOTIFY_MESSAGE` and each `%m` in the command is
/// rewritten to a *reference* to that variable (see
/// [`expand_message_placeholders`]); the shell never parses message bytes as
/// syntax, whatever quoting the command uses.
fn run_command(cmd: &str, message: &str) {
    let status = shell_command(cmd, message).status();
    match status {
        Ok(s) if !s.success() => {
            eprintln!("warning: --notify command exited non-zero: {s}");
        }
        Err(e) => eprintln!("warning: failed to run --notify command: {e}"),
        _ => {}
    }
}

/// The `sh -c` invocation for a `--notify command=` string.
fn shell_command(cmd: &str, message: &str) -> Command {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(expand_message_placeholders(cmd))
        .env(MESSAGE_ENV, message);
    command
}

/// Rewrite every `%m` in `cmd` into a reference to `$BBR_NOTIFY_MESSAGE`
/// that is correct for the shell quoting context it appears in, so `%m`
/// always arrives as exactly one word holding the message:
///
/// * unquoted: `"$BBR_NOTIFY_MESSAGE"`
/// * inside double quotes: `${BBR_NOTIFY_MESSAGE}` (braced, so adjacent text
///   such as `"%mx"` is not read as part of the variable name)
/// * inside single quotes: `'"$BBR_NOTIFY_MESSAGE"'` (close the quote, expand,
///   reopen it)
///
/// Backslash-escaped characters outside single quotes are skipped, so `\%m`
/// is a literal `%m`. The result never contains message text, so even if the
/// quote tracking is fooled (quotes nested inside `$(...)` or backticks are
/// not tracked; write `"$BBR_NOTIFY_MESSAGE"` there) the worst outcome is a
/// misquoted word, never code execution.
fn expand_message_placeholders(cmd: &str) -> String {
    #[derive(Clone, Copy, PartialEq)]
    enum Quote {
        None,
        Single,
        Double,
    }

    let mut out = String::with_capacity(cmd.len() + 32);
    let mut quote = Quote::None;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Quote::None | Quote::Double, '\\') => {
                out.push(c);
                out.extend(chars.next());
            }
            (Quote::None, '\'') => {
                quote = Quote::Single;
                out.push(c);
            }
            (Quote::Single, '\'') => {
                quote = Quote::None;
                out.push(c);
            }
            (Quote::None, '"') => {
                quote = Quote::Double;
                out.push(c);
            }
            (Quote::Double, '"') => {
                quote = Quote::None;
                out.push(c);
            }
            (_, '%') if chars.peek() == Some(&'m') => {
                chars.next();
                out.push_str(match quote {
                    Quote::None => "\"$BBR_NOTIFY_MESSAGE\"",
                    Quote::Double => "${BBR_NOTIFY_MESSAGE}",
                    Quote::Single => "'\"$BBR_NOTIFY_MESSAGE\"'",
                });
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_notify_none_returns_none() {
        assert_eq!(parse_notify(None).unwrap(), None);
    }

    #[test]
    fn parse_notify_bell() {
        assert_eq!(
            parse_notify(Some("bell")).unwrap(),
            Some((NotifyKind::Bell, None))
        );
    }

    #[test]
    fn parse_notify_desktop() {
        assert_eq!(
            parse_notify(Some("desktop")).unwrap(),
            Some((NotifyKind::Desktop, None))
        );
    }

    #[test]
    fn parse_notify_command_with_value() {
        assert_eq!(
            parse_notify(Some("command=notify-send hi %m")).unwrap(),
            Some((NotifyKind::Command, Some("notify-send hi %m".to_string())))
        );
    }

    #[test]
    fn parse_notify_command_empty_rejected() {
        assert!(parse_notify(Some("command=")).is_err());
        assert!(parse_notify(Some("command=   ")).is_err());
    }

    #[test]
    fn parse_notify_unknown_rejected() {
        let e = parse_notify(Some("sms")).unwrap_err();
        assert!(e.contains("invalid --notify value"));
        let e = parse_notify(Some("bell=foo")).unwrap_err();
        assert!(e.contains("invalid --notify value"));
    }

    #[test]
    fn parse_notify_command_prefix_is_stripped_once() {
        if cfg!(windows) {
            return;
        }
        assert_eq!(
            parse_notify(Some("command=command=x")).unwrap(),
            Some((NotifyKind::Command, Some("command=x".to_string())))
        );
    }

    #[test]
    fn parse_notify_unknown_value_hints_at_the_positional_pitfall() {
        // `bbr ci tail --notify build` hands the step name to the flag.
        let e = parse_notify(Some("build")).unwrap_err();
        assert!(e.contains("invalid --notify value 'build'"), "{e}");
        assert!(e.contains("--notify=<backend>"), "{e}");
        assert!(e.contains("after it"), "{e}");
    }

    #[test]
    fn placeholder_expansion_is_quote_context_aware() {
        let ex = expand_message_placeholders;
        assert_eq!(ex("echo %m"), r#"echo "$BBR_NOTIFY_MESSAGE""#);
        assert_eq!(
            ex(r#"echo "x %m y""#),
            r#"echo "x ${BBR_NOTIFY_MESSAGE} y""#
        );
        assert_eq!(ex("echo '%m'"), r#"echo ''"$BBR_NOTIFY_MESSAGE"''"#);
        // Quotes of the other kind do not change context.
        assert_eq!(
            ex(r#"echo "it's %m""#),
            r#"echo "it's ${BBR_NOTIFY_MESSAGE}""#
        );
        assert_eq!(ex(r#"echo '"%m"'"#), r#"echo '"'"$BBR_NOTIFY_MESSAGE"'"'"#);
        // Escaped quote does not open a context; escaped percent is literal.
        assert_eq!(ex(r"echo \' %m"), r#"echo \' "$BBR_NOTIFY_MESSAGE""#);
        assert_eq!(ex(r"echo \%m"), r"echo \%m");
        // Escaped quote inside double quotes does not close them.
        assert_eq!(ex(r#"echo "a\"%m""#), r#"echo "a\"${BBR_NOTIFY_MESSAGE}""#);
        // Not a placeholder.
        assert_eq!(ex("echo 100%"), "echo 100%");
        assert_eq!(ex("echo %x"), "echo %x");
    }

    /// Messages shaped like remote-controlled step/branch names.
    #[cfg(unix)]
    fn hostile_messages(dir: &std::path::Path) -> Vec<String> {
        let canary = dir.join("pwned");
        let c = canary.display();
        vec![
            format!("$(touch {c})"),
            format!("`touch {c}`"),
            format!("x; touch {c} #"),
            format!("'; touch {c}; '"),
            format!("\"; touch {c}; \""),
            "a'b\"c\\d $HOME ${HOME} %m *".to_string(),
            "two  spaces and\ttab".to_string(),
        ]
    }

    /// Run `template` (a `--notify command=` string) through the real
    /// `sh -c` path and return what its `printf` saw.
    #[cfg(unix)]
    fn run_template(template: &str, message: &str) -> String {
        let out = shell_command(template, message).output().unwrap();
        assert!(
            out.status.success(),
            "{template:?} failed for {message:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// The real end-to-end guarantee: a hostile message must neither execute
    /// nor be re-split, in every quoting context a command can use.
    #[cfg(unix)]
    #[test]
    fn hostile_messages_never_execute_and_arrive_as_one_argument() {
        let dir = tempfile::tempdir().unwrap();
        let canary = dir.path().join("pwned");
        // (context, template, text around `%m` in the template's argument)
        let cases = [
            ("unquoted", "printf '<%s>' %m", "", ""),
            ("double", "printf '<%s>' \"%m\"", "", ""),
            ("double, adjacent text", "printf '<%s>' \"a%mz\"", "a", "z"),
            ("single", "printf '<%s>' '%m'", "", ""),
            (
                "single, adjacent text",
                "printf '<%s>' 'a %m z'",
                "a ",
                " z",
            ),
        ];
        for message in hostile_messages(dir.path()) {
            for (context, template, before, after) in cases {
                assert_eq!(
                    run_template(template, &message),
                    format!("<{before}{message}{after}>"),
                    "{context} context mangled {message:?}"
                );
                assert!(
                    !canary.exists(),
                    "{context} context executed {message:?} ({})",
                    canary.display()
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn every_placeholder_in_one_command_gets_its_own_context() {
        let out = run_template("printf '<%s>' '%m' \"%m\" %m \\%m", "$(echo pwned) it's");
        assert_eq!(
            out,
            "<$(echo pwned) it's><$(echo pwned) it's><$(echo pwned) it's><%m>"
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_command_does_not_execute_injected_payload() {
        let dir = tempfile::tempdir().unwrap();
        let canary = dir.path().join("pwned");
        let hostile = format!("step; touch {} #", canary.display());
        run_command("true %m", &hostile);
        run_command("true \"%m\"", &hostile);
        run_command("true '%m'", &hostile);
        assert!(
            !canary.exists(),
            "hostile notify message escaped the shell quoting: {}",
            canary.display()
        );
    }
}

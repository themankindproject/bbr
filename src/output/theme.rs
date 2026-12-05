//! Color / decoration theme. Respects `NO_COLOR`, `CLICOLOR`, `CLICOLOR_FORCE`, and TTY detection.

use std::borrow::Cow;
use std::io::{self, IsTerminal};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::OnceLock;

use colored::Colorize;

/// Global theme singleton (cheap to compute once).
static THEME: OnceLock<Theme> = OnceLock::new();

/// Atomic override for color. 0 = unset, 1 = force off, 2 = force on.
static COLOR_OVERRIDE: AtomicU8 = AtomicU8::new(0);
/// Atomic override for unicode. 0 = unset, 1 = force off, 2 = force on.
static UNICODE_OVERRIDE: AtomicU8 = AtomicU8::new(0);

/// Tracks whether the theme has already been initialized (for warning on late overrides).
static THEME_INITIALIZED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    colors: bool,
    unicode: bool,
    /// Resolved background preset: drives syntect palette + diff tints.
    light_bg: bool,
}

/// Terminal background preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Dark,
    Light,
}

impl Preset {
    /// Resolve the preset from an explicit config value (`"dark"`, `"light"`,
    /// anything else = auto) with env detection fallback. Unknown/None values
    /// defer to [`Preset::from_env`], which itself defaults to [`Preset::Dark`].
    pub fn resolve(cfg_value: Option<&str>) -> Self {
        match cfg_value {
            Some("dark") => Preset::Dark,
            Some("light") => Preset::Light,
            _ => Self::from_env().unwrap_or(Preset::Dark),
        }
    }

    /// Best-effort background detection from `COLORFGBG="<fg>;<bg>"`.
    ///
    /// Convention (rxvt/screen lineage): background codes 6 and 7 (cyan /
    /// white) and the bright variants 9-15 indicate a light background.
    /// Code 8 is bright black / dark gray and must stay dark.
    /// Detection is unreliable outside those emulators — users should prefer
    /// an explicit `ui.theme` setting; this only powers the `auto` default.
    fn from_env() -> Option<Self> {
        let fgbg = std::env::var("COLORFGBG").ok()?;
        let bg = fgbg.rsplit(';').next()?.trim().parse::<u8>().ok()?;
        Some(if matches!(bg, 6 | 7 | 9..=15) {
            Preset::Light
        } else {
            Preset::Dark
        })
    }
}

impl Theme {
    pub fn current() -> &'static Theme {
        THEME.get_or_init(|| {
            let colors = Self::resolve_colors();
            let unicode = match UNICODE_OVERRIDE.load(Ordering::Acquire) {
                1 => false,
                2 => true,
                _ => true,
            };
            // Config load is fallible and theme init must not fail: a config
            // error just means the default preset.
            let preset = crate::config::load_config()
                .ok()
                .and_then(|cfg| cfg.ui_theme().map(str::to_string));
            let light_bg = Preset::resolve(preset.as_deref()) == Preset::Light;
            THEME_INITIALIZED.store(true, Ordering::Release);
            Theme {
                colors,
                unicode,
                light_bg,
            }
        })
    }

    /// The color decision: an explicit flag override, else environment and
    /// TTY detection.
    fn resolve_colors() -> bool {
        match COLOR_OVERRIDE.load(Ordering::Acquire) {
            1 => false,
            2 => true,
            _ => Self::detect_colors(),
        }
    }

    /// Make the `colored` crate follow the theme's color decision.
    ///
    /// `colored` keeps its own process-wide switch, initialised from
    /// `NO_COLOR`/`CLICOLOR`/TTY. Without this, `--color always` flipped
    /// [`Theme::colors_enabled`] but every styled string was still rendered
    /// plain when piped (or when `NO_COLOR` was set), and `--color never`
    /// could not override `CLICOLOR_FORCE`. Call once, after the flag
    /// overrides are registered and before any output.
    pub fn apply_color_policy() {
        colored::control::set_override(Self::resolve_colors());
    }

    /// Detect color support from environment variables and TTY state.
    ///
    /// Used when no CLI override is set (`--color auto` without `--no-color`).
    /// CLI flags are applied earlier via [`Theme::set_color_override`] and win
    /// over env vars (`--no-color` > `--color` > env > TTY).
    ///
    /// Env/TTY precedence when auto:
    /// 1. `CLICOLOR_FORCE` (non-"0" value) → force colors on
    /// 2. `NO_COLOR` (any value) → force colors off
    /// 3. `CLICOLOR=0` → force colors off
    /// 4. Otherwise → colors enabled only if stdout is a TTY
    fn detect_colors() -> bool {
        // CLICOLOR_FORCE overrides everything (unless set to "0")
        let force_color = std::env::var("CLICOLOR_FORCE")
            .ok()
            .map(|v| v != "0")
            .unwrap_or(false);
        if force_color {
            return true;
        }

        // NO_COLOR disables color unconditionally
        let no_color = std::env::var_os("NO_COLOR").is_some();
        if no_color {
            return false;
        }

        // CLICOLOR=0 disables color
        if std::env::var("CLICOLOR").ok().as_deref() == Some("0") {
            return false;
        }

        // Default: colors only if stdout is a TTY
        io::stdout().is_terminal()
    }

    /// Set a color override. Can be called at any time before the first `Theme::current()` access.
    /// If called after the theme is already initialized, logs a warning via `tracing` and the
    /// override will not take effect for this process.
    pub fn set_color_override(force_color: bool) {
        let val = if force_color { 2u8 } else { 1u8 };
        COLOR_OVERRIDE.store(val, Ordering::Release);
        if THEME_INITIALIZED.load(Ordering::Acquire) {
            crate::log_warn!(
                "set_color_override({}) called after Theme was already initialized; \
                 override will not take effect",
                force_color
            );
        }
    }

    /// Set a unicode override. Can be called at any time before the first `Theme::current()` access.
    /// If called after the theme is already initialized, logs a warning via `tracing` and the
    /// override will not take effect for this process.
    pub fn set_unicode_override(enable_unicode: bool) {
        let val = if enable_unicode { 2u8 } else { 1u8 };
        UNICODE_OVERRIDE.store(val, Ordering::Release);
        if THEME_INITIALIZED.load(Ordering::Acquire) {
            crate::log_warn!(
                "set_unicode_override({}) called after Theme was already initialized; \
                 override will not take effect",
                enable_unicode
            );
        }
    }

    pub fn colors_enabled(&self) -> bool {
        self.colors
    }

    pub fn unicode_enabled(&self) -> bool {
        self.unicode
    }

    /// True when the resolved theme preset targets a light terminal background.
    /// Drives syntect palette selection and diff tint colors.
    pub fn is_light(&self) -> bool {
        self.light_bg
    }

    /// Create a test theme with explicit settings. Only available in tests.
    #[cfg(test)]
    pub(crate) fn test_instance(colors: bool, unicode: bool) -> Theme {
        Theme {
            colors,
            unicode,
            light_bg: false,
        }
    }

    // --- semantic helpers -------------------------------------------------

    pub fn success<'a>(&self, s: &'a str) -> Cow<'a, str> {
        if self.colors {
            Cow::Owned(s.green().to_string())
        } else {
            Cow::Borrowed(s)
        }
    }

    pub fn warn<'a>(&self, s: &'a str) -> Cow<'a, str> {
        if self.colors {
            Cow::Owned(s.yellow().to_string())
        } else {
            Cow::Borrowed(s)
        }
    }

    pub fn error<'a>(&self, s: &'a str) -> Cow<'a, str> {
        if self.colors {
            Cow::Owned(s.red().to_string())
        } else {
            Cow::Borrowed(s)
        }
    }

    pub fn dim<'a>(&self, s: &'a str) -> Cow<'a, str> {
        if self.colors {
            Cow::Owned(s.dimmed().to_string())
        } else {
            Cow::Borrowed(s)
        }
    }

    pub fn bold<'a>(&self, s: &'a str) -> Cow<'a, str> {
        if self.colors {
            Cow::Owned(s.bold().to_string())
        } else {
            Cow::Borrowed(s)
        }
    }

    /// Dimmed label for field names (e.g. "Branch:", "Commit:").
    pub fn label(&self, s: &str) -> String {
        if self.colors {
            format!("{} ", s.dimmed())
        } else {
            format!("{s} ")
        }
    }

    /// Separator line matching the terminal width.
    pub fn separator(&self) -> String {
        let width = terminal_width().unwrap_or(80);
        let ch = if self.unicode { "─" } else { "-" };
        let line = ch.repeat(width.min(120));
        if self.colors {
            line.dimmed().to_string()
        } else {
            line
        }
    }

    /// A subtle section header glyph.
    pub fn bullet(&self) -> &'static str {
        if self.unicode {
            if self.colors {
                "●"
            } else {
                "*"
            }
        } else {
            "*"
        }
    }

    /// Standardized checkmark for success indicators.
    pub fn checkmark(&self) -> &'static str {
        if self.unicode {
            "✓"
        } else {
            "OK"
        }
    }

    /// Status glyph that is safe in plain (no-color) output.
    pub fn status_glyph(&self, state: &str) -> String {
        if matches_ignore_ascii_case(state, &["SUCCESSFUL", "SUCCESS", "PASSED"]) {
            self.success("[ok]").into_owned()
        } else if matches_ignore_ascii_case(state, &["FAILED", "ERROR"]) {
            self.error("[X]").into_owned()
        } else if matches_ignore_ascii_case(state, &["STOPPED", "CANCELLED", "CANCELED"]) {
            self.warn("[!]").into_owned()
        } else if matches_ignore_ascii_case(state, &["INPROGRESS", "IN_PROGRESS", "RUNNING"]) {
            self.warn("[~]").into_owned()
        } else if matches_ignore_ascii_case(state, &["PENDING", "QUEUED"]) {
            self.dim("[.]").into_owned()
        } else {
            self.dim("[?]").into_owned()
        }
    }

    /// Color a pipeline/deployment/step state name for display.
    ///
    /// Kept beside [`Theme::status_glyph`] so the state vocabulary and its colors
    /// live in one place: `ci list` used to re-derive this mapping inline, which
    /// meant a new state (say `PAUSED`) would be colored in one view and not the
    /// other.
    pub fn state_label<'a>(&self, state: &'a str) -> Cow<'a, str> {
        if matches_ignore_ascii_case(state, &["SUCCESSFUL", "SUCCESS", "PASSED"]) {
            self.success(state)
        } else if matches_ignore_ascii_case(state, &["FAILED", "ERROR"]) {
            self.error(state)
        } else if matches_ignore_ascii_case(
            state,
            &[
                "STOPPED",
                "CANCELLED",
                "CANCELED",
                "PAUSED",
                "INPROGRESS",
                "IN_PROGRESS",
                "RUNNING",
            ],
        ) {
            self.warn(state)
        } else {
            self.dim(state)
        }
    }
}

fn matches_ignore_ascii_case(s: &str, values: &[&str]) -> bool {
    values.iter().any(|v| s.eq_ignore_ascii_case(v))
}

/// Best-effort terminal width.
///
/// Resolution order:
/// 1. `$COLUMNS` environment variable (works everywhere including CI overrides).
/// 2. `TIOCGWINSZ` ioctl on Unix (no subprocess, instant); the console
///    size via comfy-table's crossterm on other platforms (Windows).
/// 3. Fall back to 80.
pub fn terminal_width() -> Option<usize> {
    // 1. Respect explicit override (useful in CI and scripts).
    if let Ok(cols) = std::env::var("COLUMNS") {
        if let Ok(n) = cols.parse::<usize>() {
            if n > 0 {
                return Some(n);
            }
        }
    }

    // 2. ioctl(TIOCGWINSZ) — Linux / macOS only, no subprocess.
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // Try stdout first, then stderr (one of them is likely a tty).
        for fd in [std::io::stdout().as_raw_fd(), std::io::stderr().as_raw_fd()] {
            if let Some(w) = tiocgwinsz(fd) {
                if w > 0 {
                    return Some(w);
                }
            }
        }
    }

    // 3. Everywhere else (Windows): ask the console through crossterm, which
    //    comfy-table already links; no extra dependency.
    #[cfg(not(unix))]
    {
        if let Some(w) = console_width() {
            return Some(w);
        }
    }

    None
}

/// Console width via comfy-table (crossterm `terminal::size`). It only reports
/// a width when stdout is a terminal.
#[cfg_attr(unix, allow(dead_code))]
fn console_width() -> Option<usize> {
    comfy_table::Table::new()
        .width()
        .filter(|w| *w > 0)
        .map(usize::from)
}

/// Call `TIOCGWINSZ` on the given file descriptor and return the column count.
#[cfg(unix)]
fn tiocgwinsz(fd: std::os::unix::io::RawFd) -> Option<usize> {
    // `libc::winsize` layout: ws_row, ws_col, ws_xpixel, ws_ypixel — all u16.
    #[repr(C)]
    struct Winsize {
        ws_row: u16,
        ws_col: u16,
        _ws_xpixel: u16,
        _ws_ypixel: u16,
    }
    let mut ws = Winsize {
        ws_row: 0,
        ws_col: 0,
        _ws_xpixel: 0,
        _ws_ypixel: 0,
    };
    // SAFETY: `ws` is a valid C struct, `fd` is a raw file descriptor.
    // TIOCGWINSZ is 0x5413 on Linux / 0x40087468 on macOS — use the
    // platform constant via `libc`.
    let ret = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
    if ret == 0 && ws.ws_col > 0 {
        Some(ws.ws_col as usize)
    } else {
        None
    }
}

/// Call `TIOCGWINSZ` on the given file descriptor and return the row count.
#[cfg(unix)]
fn tiocgwinsz_rows(fd: std::os::unix::io::RawFd) -> Option<usize> {
    #[repr(C)]
    struct Winsize {
        ws_row: u16,
        ws_col: u16,
        _ws_xpixel: u16,
        _ws_ypixel: u16,
    }
    let mut ws = Winsize {
        ws_row: 0,
        ws_col: 0,
        _ws_xpixel: 0,
        _ws_ypixel: 0,
    };
    // SAFETY: same as `tiocgwinsz` above.
    let ret = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
    if ret == 0 && ws.ws_row > 0 {
        Some(ws.ws_row as usize)
    } else {
        None
    }
}

/// Best-effort terminal height (rows).
///
/// Resolution order:
/// 1. `$LINES` environment variable.
/// 2. `TIOCGWINSZ` ioctl on Unix (no subprocess, instant).
/// 3. `None` — caller decides the fallback.
pub fn terminal_height() -> Option<usize> {
    if let Ok(lines) = std::env::var("LINES") {
        if let Ok(n) = lines.parse::<usize>() {
            if n > 0 {
                return Some(n);
            }
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        for fd in [std::io::stdout().as_raw_fd(), std::io::stderr().as_raw_fd()] {
            if let Some(h) = tiocgwinsz_rows(fd) {
                if h > 0 {
                    return Some(h);
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::status::render_watch_footer;

    #[test]
    fn no_color_disables() {
        let t = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        assert!(!t.colors_enabled());
    }

    #[test]
    fn state_label_colors_the_whole_state_vocabulary() {
        let plain = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        // With colors disabled the label is just the state back.
        for state in ["SUCCESSFUL", "FAILED", "IN_PROGRESS", "PENDING", "weird"] {
            assert_eq!(plain.state_label(state), state);
        }

        // The `colored` crate auto-disables when stdout is not a TTY (as in
        // this test), so force it on for the colored assertions.
        colored::control::set_override(true);
        let colored = Theme {
            colors: true,
            unicode: true,
            light_bg: false,
        };
        for state in ["SUCCESSFUL", "FAILED", "IN_PROGRESS", "PENDING", "weird"] {
            let out = colored.state_label(state);
            assert!(out.contains(state), "{state} should survive coloring");
            assert!(out.contains('\u{1b}'), "{state} should be colored");
        }
        colored::control::unset_override();

        // And with colors off, the label is the bare state — piped output and
        // `--no-color` must stay byte-clean.
        let plain = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        assert_eq!(plain.state_label("FAILED"), "FAILED");
    }

    #[test]
    fn status_glyph_maps_successful_states() {
        let t = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        assert_eq!(t.status_glyph("SUCCESSFUL"), "[ok]");
        assert_eq!(t.status_glyph("SUCCESS"), "[ok]");
        assert_eq!(t.status_glyph("PASSED"), "[ok]");
        assert_eq!(t.status_glyph("successful"), "[ok]");
    }

    #[test]
    fn status_glyph_maps_failed_states() {
        let t = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        assert_eq!(t.status_glyph("FAILED"), "[X]");
        assert_eq!(t.status_glyph("ERROR"), "[X]");
    }

    #[test]
    fn status_glyph_maps_stopped_states() {
        let t = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        assert_eq!(t.status_glyph("STOPPED"), "[!]");
        assert_eq!(t.status_glyph("CANCELLED"), "[!]");
        assert_eq!(t.status_glyph("CANCELED"), "[!]");
    }

    #[test]
    fn status_glyph_maps_inprogress_states() {
        let t = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        assert_eq!(t.status_glyph("INPROGRESS"), "[~]");
        assert_eq!(t.status_glyph("IN_PROGRESS"), "[~]");
        assert_eq!(t.status_glyph("RUNNING"), "[~]");
    }

    #[test]
    fn status_glyph_maps_pending_states() {
        let t = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        assert_eq!(t.status_glyph("PENDING"), "[.]");
        assert_eq!(t.status_glyph("QUEUED"), "[.]");
    }

    #[test]
    fn status_glyph_fallback_for_unknown() {
        let t = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        assert_eq!(t.status_glyph("UNKNOWN"), "[?]");
    }

    #[test]
    fn separator_uses_reasonable_width() {
        let t = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        let sep = t.separator();
        assert!(!sep.is_empty());
        let width = terminal_width().unwrap_or(80).min(120);
        assert_eq!(sep.chars().count(), width);
    }

    #[test]
    fn bullet_is_asterisk_when_no_color() {
        let t = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        assert_eq!(t.bullet(), "*");
    }

    #[test]
    fn label_appends_space() {
        let t = Theme {
            colors: false,
            unicode: true,
            light_bg: false,
        };
        assert_eq!(t.label("Branch:"), "Branch: ");
    }

    #[test]
    fn matches_ignore_ascii_case_works() {
        assert!(matches_ignore_ascii_case(
            "SUCCESS",
            &["success", "SUCCESSFUL"]
        ));
        assert!(!matches_ignore_ascii_case(
            "FAILED",
            &["success", "SUCCESSFUL"]
        ));
    }

    #[test]
    fn preset_explicit_values_win() {
        assert_eq!(Preset::resolve(Some("light")), Preset::Light);
        assert_eq!(Preset::resolve(Some("dark")), Preset::Dark);
    }

    #[test]
    fn preset_unknown_value_falls_back_to_env_or_dark() {
        // Unknown strings behave like auto. With COLORFGBG unset the
        // resolution must land on Dark (the safe default).
        let _guard = crate::test_support::env_lock();
        std::env::remove_var("COLORFGBG");
        assert_eq!(Preset::resolve(Some("bogus")), Preset::Dark);
        assert_eq!(Preset::resolve(None), Preset::Dark);
        std::env::remove_var("COLORFGBG");
    }

    #[test]
    fn preset_auto_reads_colorfgbg() {
        let _guard = crate::test_support::env_lock();
        std::env::set_var("COLORFGBG", "0;15"); // white bg → light
        assert_eq!(Preset::resolve(None), Preset::Light);
        std::env::set_var("COLORFGBG", "15;0"); // black bg → dark
        assert_eq!(Preset::resolve(None), Preset::Dark);
        std::env::set_var("COLORFGBG", "15;8"); // bright black / dark gray → dark
        assert_eq!(Preset::resolve(None), Preset::Dark);
        std::env::remove_var("COLORFGBG");
    }

    #[test]
    fn preset_colorfgbg_garbage_is_dark() {
        let _guard = crate::test_support::env_lock();
        std::env::set_var("COLORFGBG", "not;parseable");
        assert_eq!(Preset::resolve(None), Preset::Dark);
        std::env::remove_var("COLORFGBG");
    }

    #[test]
    fn watch_footer_renders_quota_or_placeholder() {
        assert_eq!(
            render_watch_footer(5, Some(843)),
            "refreshing every 5s · quota 843 · Ctrl+C to stop"
        );
        assert_eq!(
            render_watch_footer(10, None),
            "refreshing every 10s · quota — · Ctrl+C to stop"
        );
    }
}

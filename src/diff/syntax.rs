//! Syntect-backed syntax highlighting for pretty diffs.

use std::path::Path;
use std::sync::OnceLock;

use syntect::easy::HighlightLines;
use syntect::highlighting::{Style, Theme, ThemeSet};
use syntect::parsing::SyntaxSet;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
static THEME_SET: OnceLock<ThemeSet> = OnceLock::new();

/// Lines longer than this (bytes) are not syntax-highlighted.
///
/// syntect's cost grows quickly with line length, and a minified file is one
/// multi-hundred-KB line. Such lines render as plain colored text.
pub const MAX_HIGHLIGHT_LINE_BYTES: usize = 4096;

fn syntax_set() -> &'static SyntaxSet {
    // The renderer feeds lines WITHOUT their trailing newline, so the
    // no-newlines syntax definitions are required: with the newline-terminated
    // definitions a `#` or `//` line comment never sees its closing `\n` and
    // bleeds into every following line.
    SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_nonewlines)
}

/// Fallback used only if syntect's bundled theme set is unexpectedly empty.
///
/// `ThemeSet::load_defaults` ships dozens of themes, so this is unreachable in
/// practice — but with `panic = "abort"` in release builds, an `expect` here
/// would mean a core dump rather than a degraded diff. A default (unstyled)
/// theme still renders the diff, just without color.
static FALLBACK_THEME: OnceLock<Theme> = OnceLock::new();

fn theme() -> &'static Theme {
    let ts = THEME_SET.get_or_init(ThemeSet::load_defaults);
    // Palette follows the resolved background preset: dark terminals get
    // base16-ocean.dark, light terminals get InspiredGitHub (high-contrast
    // on white, ships in syntect defaults).
    let preferred = if crate::output::theme::Theme::current().is_light() {
        "InspiredGitHub"
    } else {
        "base16-ocean.dark"
    };
    ts.themes
        .get(preferred)
        .or_else(|| ts.themes.values().next())
        .unwrap_or_else(|| FALLBACK_THEME.get_or_init(Theme::default))
}

fn syntax_for_path(path: &str) -> &'static syntect::parsing::SyntaxReference {
    let ss = syntax_set();
    // Do not use `find_syntax_for_file`: it opens the path when the extension
    // is unknown. The path comes from the remote diff, so that would touch
    // (and potentially block on) a local FIFO/device. Extension lookup is
    // sufficient and never performs I/O.
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .and_then(|ext| ss.find_syntax_by_extension(ext))
        .unwrap_or_else(|| ss.find_syntax_plain_text())
}

/// Per-file highlighter that advances parse state line-by-line.
pub struct FileHighlighter {
    inner: Option<HighlightLines<'static>>,
}

impl FileHighlighter {
    /// Build a highlighter for `path` when `enabled`; otherwise a no-op.
    pub fn new(path: &str, enabled: bool) -> Self {
        if !enabled {
            return Self { inner: None };
        }
        Self {
            inner: Some(HighlightLines::new(syntax_for_path(path), theme())),
        }
    }

    /// Advance parse state without using the styles (e.g. collapsed context).
    pub fn advance(&mut self, line: &str) {
        let _ = self.highlight(line);
    }

    /// Highlight one line; returns `(style, text)` spans covering `line`.
    pub fn highlight<'a>(&mut self, line: &'a str) -> Vec<(Style, &'a str)> {
        if line.len() > MAX_HIGHLIGHT_LINE_BYTES {
            return Vec::new();
        }
        let Some(h) = self.inner.as_mut() else {
            return Vec::new();
        };
        match h.highlight_line(line, syntax_set()) {
            Ok(spans) if !spans.is_empty() => spans,
            _ => Vec::new(),
        }
    }
}

/// One-shot highlight (no multi-line state) — used for side-by-side rows.
pub fn highlight_line(path: &str, line: &str) -> Vec<(Style, String)> {
    let mut h = FileHighlighter::new(path, true);
    h.highlight(line)
        .into_iter()
        .map(|(s, t)| (s, t.to_string()))
        .collect()
}

/// Truncate styled spans to `max_width` display columns, appending `…` when needed.
pub fn truncate_spans(spans: &[(Style, &str)], max_width: usize) -> Vec<(Style, String)> {
    let total: usize = spans.iter().map(|(_, t)| t.width()).sum();
    if total <= max_width {
        return spans.iter().map(|(s, t)| (*s, (*t).to_string())).collect();
    }
    if max_width == 0 {
        return Vec::new();
    }
    let budget = max_width.saturating_sub(1);
    let mut out: Vec<(Style, String)> = Vec::new();
    let mut w = 0usize;
    'spans: for (style, text) in spans {
        let mut buf = String::new();
        for ch in text.chars() {
            let cw = ch.width().unwrap_or(0);
            if w + cw > budget {
                if !buf.is_empty() {
                    out.push((*style, buf));
                }
                out.push((*style, "\u{2026}".to_string()));
                break 'spans;
            }
            buf.push(ch);
            w += cw;
        }
        if !buf.is_empty() {
            out.push((*style, buf));
        }
    }
    if out.is_empty() {
        out.push((Style::default(), "\u{2026}".to_string()));
    }
    out
}

/// Split spans into wrapped rows of at most `max_width` display columns.
///
/// Unlike [`truncate_spans`] nothing is discarded: overflow becomes
/// additional rows. Used by `--wrap` mode so long lines stay fully visible.
pub fn wrap_spans(spans: &[(Style, &str)], max_width: usize) -> Vec<Vec<(Style, String)>> {
    let mut rows: Vec<Vec<(Style, String)>> = vec![Vec::new()];
    if max_width == 0 {
        return rows;
    }
    let mut w = 0usize;
    for (style, text) in spans {
        for ch in text.chars() {
            let cw = ch.width().unwrap_or(0);
            if w + cw > max_width {
                rows.push(Vec::new());
                w = 0;
            }
            // `rows` starts with one element and is only ever pushed to, so
            // this is always `Some`; written without `expect` so a future
            // change cannot turn a rendering edge case into an abort.
            if let Some(row) = rows.last_mut() {
                match row.last_mut() {
                    // Extend the previous span when styles match (fewer escapes).
                    Some((s, t)) if *s == *style => t.push(ch),
                    _ => row.push((*style, ch.to_string())),
                }
            }
            w += cw;
        }
    }
    rows
}

/// Emit 24-bit ANSI for spans (no background); ends with reset.
pub fn spans_to_ansi(spans: &[(Style, String)]) -> String {
    let mut out = String::new();
    for (style, text) in spans {
        if text.is_empty() {
            continue;
        }
        let c = style.foreground;
        out.push_str(&format!("\x1b[38;2;{};{};{}m", c.r, c.g, c.b));
        out.push_str(text);
    }
    out.push_str("\x1b[0m");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styles_of(spans: &[(Style, &str)]) -> Vec<(Style, String)> {
        spans.iter().map(|(s, t)| (*s, (*t).to_string())).collect()
    }

    /// Highlight `next` after `comment`, and on a fresh highlighter; a line
    /// comment must not change how the following line is coloured.
    fn comment_does_not_bleed(path: &str, comment: &str, next: &str) {
        let mut carried = FileHighlighter::new(path, true);
        assert!(!carried.highlight(comment).is_empty());
        let after_comment = styles_of(&carried.highlight(next));

        let mut fresh = FileHighlighter::new(path, true);
        let alone = styles_of(&fresh.highlight(next));

        assert!(!alone.is_empty());
        assert_eq!(
            after_comment, alone,
            "{path}: {comment:?} bled into the next line"
        );
    }

    #[test]
    fn hash_comment_does_not_colour_the_next_line() {
        comment_does_not_bleed("script.py", "# just a comment", "value = compute(1, 2)");
        comment_does_not_bleed("run.sh", "# just a comment", "echo \"hello\"");
    }

    #[test]
    fn slash_comment_does_not_colour_the_next_line() {
        comment_does_not_bleed("lib.rs", "// just a comment", "let value = compute(1, 2);");
    }

    #[test]
    fn overlong_lines_are_not_highlighted() {
        let mut h = FileHighlighter::new("bundle.js", true);
        let long = format!("var a = \"{}\";", "x".repeat(MAX_HIGHLIGHT_LINE_BYTES));
        assert!(h.highlight(&long).is_empty());
        // The highlighter still works for normal lines afterwards.
        assert!(!h.highlight("var b = 1;").is_empty());
        assert!(highlight_line("bundle.js", &long).is_empty());
    }
}

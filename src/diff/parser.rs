//! Unified diff parser.
//!
//! Parses raw `git diff` / unified diff output into structured Rust types
//! representing files, hunks, and individual lines.

use serde::Serialize;

/// The kind of a single diff line.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Addition,
    Deletion,
}

/// A single line in a diff hunk.
#[derive(Debug, Clone, Serialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    /// Old line number (None for additions in a new file, or when unknown).
    pub old_lineno: Option<u32>,
    /// New line number (None for deletions that no longer exist).
    pub new_lineno: Option<u32>,
    /// The line content (without leading `+`, `-`, or ` `).
    pub content: String,
    /// True when the next marker is `\ No newline at end of file`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_newline: bool,
}

/// A hunk (chunk) of a diff, starting with `@@ -a,b +c,d @@`.
#[derive(Debug, Clone, Serialize)]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    /// The hunk header text after `@@` (e.g. ` fn foo()`).
    pub header: String,
    pub lines: Vec<DiffLine>,
}

/// The status of a file in a diff.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Deleted,
    Modified,
    Renamed,
}

/// A single file in the diff output.
#[derive(Debug, Clone, Serialize)]
pub struct DiffFile {
    pub status: FileStatus,
    pub old_path: String,
    pub new_path: String,
    pub hunks: Vec<DiffHunk>,
    /// Number of added lines across all hunks.
    #[serde(skip_serializing_if = "is_zero")]
    pub additions: u32,
    /// Number of deleted lines across all hunks.
    #[serde(skip_serializing_if = "is_zero")]
    pub deletions: u32,
    /// True when the diff marks this as a binary file change.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Parse the paths from a `diff --git` header line.
///
/// Git quotes each side independently (C-style, and only for control
/// characters, `"`, `\`, and non-ASCII bytes; never for spaces), so any mix of
/// quoted and unquoted sides occurs, e.g.
/// `diff --git "a/r\303\251sum\303\251.txt" b/resume.txt`. Each side is parsed on its
/// own. When both sides are unquoted and may contain spaces the split is
/// ambiguous; a non-rename header repeats one path on both sides, so the split
/// whose halves are equal wins. Renames between names with spaces are resolved
/// by the `rename from`/`rename to` lines, which take precedence over this
/// header (see `DiffFileBuilder::resolved`).
pub fn parse_diff_git_paths(line: &str) -> (String, String) {
    let rest = line
        .strip_prefix("diff --git ")
        .unwrap_or(line)
        .trim_end_matches(['\r', '\n'])
        .trim_start();
    if rest.is_empty() {
        return ("unknown".into(), "unknown".into());
    }

    let sides = if rest.starts_with('"') {
        parse_one_quoted(rest).map(|(first, tail)| {
            let tail = tail.trim_start();
            let second = match parse_one_quoted(tail) {
                Some((second, _)) => second,
                None => tail.to_string(),
            };
            (
                strip_side_prefix(&first, "a/"),
                strip_side_prefix(&second, "b/"),
            )
        })
    } else if let Some(idx) = rest.find(" \"") {
        // Unquoted first path, quoted second: an unquoted path never contains
        // `"`, so the first ` "` starts the second token.
        parse_one_quoted(&rest[idx + 1..]).map(|(second, _)| {
            (
                strip_side_prefix(&rest[..idx], "a/"),
                strip_side_prefix(&second, "b/"),
            )
        })
    } else {
        split_unquoted_sides(rest)
    };
    if let Some(sides) = sides {
        return sides;
    }

    // Fallback: first whitespace split (legacy / unusual)
    if let Some((a, b)) = rest.split_once(' ') {
        return (strip_ab_prefix(a), strip_ab_prefix(b));
    }
    let p = strip_ab_prefix(rest);
    (p.clone(), p)
}

/// Split `a/<old> b/<new>` when neither side is quoted. Unquoted paths may
/// contain spaces (even ` b/`), so every ` b/` is a candidate separator and
/// the candidate with equal halves wins; otherwise the first candidate.
fn split_unquoted_sides(rest: &str) -> Option<(String, String)> {
    let after_a = rest.strip_prefix("a/")?;
    let mut first = None;
    for (idx, _) in after_a.match_indices(" b/") {
        // `idx + 3` skips the separator and the `b/` prefix, so this is
        // already the new path. Stripping `b/` again corrupted a real
        // directory named `b/` (`a/x b/b/y` became `y`).
        let old = &after_a[..idx];
        let new = &after_a[idx + 3..];
        if old == new {
            return Some((old.to_string(), new.to_string()));
        }
        first.get_or_insert((old, new));
    }
    first.map(|(old, new)| (old.to_string(), new.to_string()))
}

fn strip_side_prefix(path: &str, prefix: &str) -> String {
    path.strip_prefix(prefix).unwrap_or(path).to_string()
}

fn strip_ab_prefix(path: &str) -> String {
    let path = path.trim().trim_matches('"');
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
        .to_string()
}

/// Parse a leading `"..."` C-style string; return (unescaped, remainder).
///
/// Git quotes non-ASCII paths by octal-escaping each *byte* of the UTF-8
/// encoding (`café` is `caf\303\251`), so escapes are collected as raw bytes
/// and decoded as UTF-8 once the closing quote is reached. Decoding each
/// escape as its own code point produced mojibake (`cafÃ©`).
fn parse_one_quoted(s: &str) -> Option<(String, &str)> {
    if !s.starts_with('"') {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 1; // after opening quote
    let mut out: Vec<u8> = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                return Some((String::from_utf8_lossy(&out).into_owned(), &s[i..]));
            }
            b'\\' => {
                i += 1;
                if i >= bytes.len() {
                    return None;
                }
                let (byte, consumed) = unescape_byte(bytes, i)?;
                out.push(byte);
                i += consumed;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    None
}

/// Unescape starting at `i` (first char after `\`). Returns (byte, bytes consumed).
fn unescape_byte(bytes: &[u8], i: usize) -> Option<(u8, usize)> {
    let b = *bytes.get(i)?;
    match b {
        b'n' => Some((b'\n', 1)),
        b't' => Some((b'\t', 1)),
        b'r' => Some((b'\r', 1)),
        b'"' => Some((b'"', 1)),
        b'\\' => Some((b'\\', 1)),
        b'a' => Some((0x07, 1)),
        b'b' => Some((0x08, 1)),
        b'f' => Some((0x0c, 1)),
        b'v' => Some((0x0b, 1)),
        b'0'..=b'7' => {
            let mut val: u32 = (b - b'0') as u32;
            let mut n = 1;
            while n < 3 {
                if let Some(&d) = bytes.get(i + n) {
                    if (b'0'..=b'7').contains(&d) {
                        val = val * 8 + (d - b'0') as u32;
                        n += 1;
                        continue;
                    }
                }
                break;
            }
            // `\777` exceeds a byte; git never emits it.
            Some((u8::try_from(val).ok()?, n))
        }
        other => Some((other, 1)),
    }
}

/// Decode the path operand of a `---`/`+++`/`rename`/`copy` line.
///
/// Quoted operands are C-unquoted. An unquoted `---`/`+++` operand ends at the
/// first tab (`tab_terminated`): git appends a tab to names containing spaces,
/// and other unified-diff producers put a timestamp after it.
fn decode_path_operand(s: &str, tab_terminated: bool) -> String {
    if let Some((path, _)) = parse_one_quoted(s) {
        return path;
    }
    let s = if tab_terminated {
        s.split('\t').next().unwrap_or(s)
    } else {
        s
    };
    s.trim_end_matches('\r').to_string()
}

/// Split a raw diff into per-file chunks at `diff --git` lines.
///
/// Chunks are slices of `raw`, so concatenating a subset re-emits those files
/// byte for byte (CRLF content, mode lines and index lines included). Text
/// before the first `diff --git` line is dropped.
pub fn split_raw_files(raw: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = Vec::new();
    let mut pos = 0;
    for segment in raw.split_inclusive('\n') {
        if segment.starts_with("diff --git ") {
            starts.push(pos);
        }
        pos += segment.len();
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = starts.get(i + 1).copied().unwrap_or(raw.len());
            &raw[start..end]
        })
        .collect()
}

/// Resolved `(old_path, new_path)` of one chunk from [`split_raw_files`],
/// read from its header lines only. Uses the same rules as [`parse`], so
/// pathspec filtering and rendering always agree on a file's paths.
fn section_paths(section: &str) -> (String, String) {
    let mut lines = section.lines();
    let mut builder = DiffFileBuilder::new(lines.next().unwrap_or(""));
    for line in lines {
        if line.starts_with("@@ ") {
            break;
        }
        if line.starts_with("--- ") || line.starts_with("+++ ") {
            builder.set_paths(line);
        } else {
            builder.apply_meta_line(line);
        }
    }
    let (_, old, new) = builder.resolved();
    (old, new)
}

/// Filter a raw unified diff to the files matching `pathspecs`.
///
/// The selected files are copied from `raw` verbatim: line endings (CRLF
/// content included) are never rewritten, so the result still feeds
/// `git apply`.
pub fn filter_raw_diff(raw: &str, pathspecs: &[String]) -> String {
    if pathspecs.is_empty() {
        return raw.to_string();
    }
    let mut out = String::new();
    for section in split_raw_files(raw) {
        let (old, new) = section_paths(section);
        if crate::diff::pathspec::matches_file(pathspecs, &old, &new) {
            out.push_str(section);
        }
    }
    out
}

/// Parse a raw unified diff string into a list of file diffs.
///
/// Returns an empty vec if the input contains no diff output (e.g. empty diff).
pub fn parse(raw: &str) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    let mut current_file: Option<DiffFileBuilder> = None;
    let mut current_hunk: Option<DiffHunkBuilder> = None;
    let mut seen_header = false;

    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            // Flush current hunk/file before starting a new one
            if let Some(file) = current_file.take() {
                if let Some(hunk) = current_hunk.take() {
                    files.push(file.finish(Some(hunk)));
                } else {
                    files.push(file.finish(None));
                }
            } else {
                current_hunk = None;
            }
            seen_header = true;
            current_file = Some(DiffFileBuilder::new(line));
            continue;
        }

        // Binary files have "Binary files a/... and b/... differ"
        if line.starts_with("Binary files ") && line.ends_with(" differ") {
            if let Some(ref mut file) = current_file {
                file.binary = true;
            }
            continue;
        }

        // File mode / index / new-file / deleted-file / rename / copy lines:
        // not rendered, but they decide the file's status and paths.
        if let Some(ref mut file) = current_file {
            // Inside a hunk, `--- ` / `+++ ` can be real content: a deletion
            // of a line beginning `-- ` becomes `--- …`. Treat the line as a
            // header only when the hunk is not still expecting the
            // corresponding side's lines.
            let deletion_content = line.starts_with("--- ")
                && current_hunk
                    .as_ref()
                    .is_some_and(DiffHunkBuilder::expects_old);
            let addition_content = line.starts_with("+++ ")
                && current_hunk
                    .as_ref()
                    .is_some_and(DiffHunkBuilder::expects_new);
            if (line.starts_with("+++ ") || line.starts_with("--- "))
                && !deletion_content
                && !addition_content
            {
                file.set_paths(line);
                continue;
            }
            if file.apply_meta_line(line) {
                continue;
            }
        } else {
            // If there's no diff --git header yet but we see ---/+++, start a builder
            if !seen_header && (line.starts_with("--- ") || line.starts_with("+++ ")) {
                current_file = Some(DiffFileBuilder::new_from_paths(line));
                continue;
            }
        }

        // Hunk header
        if let Some(header) = parse_hunk_header(line) {
            if let Some(file) = current_file.as_mut() {
                // Flush the previous hunk: add its counts AND push it to the file
                if let Some(prev_hunk) = current_hunk.take() {
                    file.add_hunk_counts(&prev_hunk);
                    file.push_hunk(prev_hunk);
                }
                current_hunk = Some(DiffHunkBuilder::new(header));
            } else {
                // Orphan hunk without a file header - create a minimal file
                current_file = Some(DiffFileBuilder::new_from_hunk());
                current_hunk = Some(DiffHunkBuilder::new(header));
            }
            continue;
        }

        // Content line (starts with ' ', '+', or '-')
        if let Some(ref mut hunk) = current_hunk {
            if line.starts_with('+') || line.starts_with('-') || line.starts_with(' ') {
                hunk.add_line(line);
                continue;
            }
            // `\ No newline at end of file` applies to the preceding content line.
            if line.starts_with('\\') {
                if let Some(last) = hunk.lines.last_mut() {
                    last.no_newline = true;
                }
                continue;
            }
        }

        // A bare empty line inside a hunk. Whitespace-stripping tools (mail
        // clients, chat relays, some editors) turn the blank context line ` `
        // into ``. While the hunk still expects both old and new lines it can
        // only be that context line; dropping it would shift every later
        // line number.
        if line.is_empty() {
            if let Some(hunk) = current_hunk.as_mut() {
                if hunk.expects_old() && hunk.expects_new() {
                    hunk.add_line(" ");
                }
            }
        }
    }

    // Flush final hunk/file
    if let Some(hunk) = current_hunk {
        if let Some(file) = current_file.take() {
            files.push(file.finish(Some(hunk)));
        } else {
            let builder = DiffFileBuilder::new("");
            let file = builder.finish(Some(hunk));
            files.push(file);
        }
    } else if let Some(file) = current_file.take() {
        files.push(file.finish(None));
    }

    files
}

/// Parse `@@ -old_start,old_lines +new_start,new_lines @@ header` from a hunk line.
fn parse_hunk_header(line: &str) -> Option<HunkHeader> {
    // Do not trim: a context line is prefixed with a space, so a line such as
    // " @@ -1,3 +1,4 @@" is content, not a new hunk. Unified hunk headers are
    // always at column zero.
    if !line.starts_with("@@ ") {
        return None;
    }
    let rest = line.strip_prefix("@@ ")?;

    // Find the second @@
    let end = rest.find(" @@")?;
    let ranges = &rest[..end];
    // The header repeats source text (the enclosing function line), which a
    // hostile PR controls: strip escape sequences like line content.
    let header = sanitize_terminal_escapes(rest[end + 3..].trim());

    // Parse ranges: "-old_start,old_lines +new_start,new_lines"
    let parts: Vec<&str> = ranges.split_whitespace().collect();
    if parts.len() != 2 {
        return None;
    }

    let (old_part, new_part) = (parts[0], parts[1]);

    let (old_start, old_lines) = parse_range(old_part, '-')?;
    let (new_start, new_lines) = parse_range(new_part, '+')?;

    Some(HunkHeader {
        old_start,
        old_lines,
        new_start,
        new_lines,
        header,
    })
}

fn parse_range(s: &str, prefix: char) -> Option<(u32, u32)> {
    let s = s.strip_prefix(prefix)?;
    if let Some((start, count)) = s.split_once(',') {
        Some((start.parse().ok()?, count.parse().ok()?))
    } else {
        // If no comma, the count is implicitly 1
        Some((s.parse().ok()?, 1))
    }
}

struct HunkHeader {
    old_start: u32,
    old_lines: u32,
    new_start: u32,
    new_lines: u32,
    header: String,
}

struct DiffHunkBuilder {
    old_start: u32,
    old_lines: u32,
    new_start: u32,
    new_lines: u32,
    header: String,
    lines: Vec<DiffLine>,
    /// Running line numbers
    old_lineno: u32,
    new_lineno: u32,
    /// Lines still expected by the hunk header. Used to tell a real
    /// `---`/`+++` file header from a deletion/addition whose content begins
    /// with `--`/`++`.
    old_remaining: u32,
    new_remaining: u32,
}

impl DiffHunkBuilder {
    fn expects_old(&self) -> bool {
        self.old_remaining > 0
    }

    fn expects_new(&self) -> bool {
        self.new_remaining > 0
    }
}

impl DiffHunkBuilder {
    fn from_header(h: HunkHeader) -> Self {
        DiffHunkBuilder {
            old_start: h.old_start,
            old_lines: h.old_lines,
            new_start: h.new_start,
            new_lines: h.new_lines,
            header: h.header,
            lines: Vec::new(),
            old_lineno: h.old_start,
            new_lineno: h.new_start,
            old_remaining: h.old_lines,
            new_remaining: h.new_lines,
        }
    }

    fn new(h: HunkHeader) -> Self {
        Self::from_header(h)
    }

    fn add_line(&mut self, line: &str) {
        let (kind, content) = match line.chars().next() {
            Some(' ') => (DiffLineKind::Context, &line[1..]),
            Some('+') => (DiffLineKind::Addition, &line[1..]),
            Some('-') => (DiffLineKind::Deletion, &line[1..]),
            _ => return,
        };

        let (old_lineno, new_lineno) = match kind {
            DiffLineKind::Context => {
                let o = self.old_lineno;
                let n = self.new_lineno;
                self.old_lineno = self.old_lineno.saturating_add(1);
                self.new_lineno = self.new_lineno.saturating_add(1);
                self.old_remaining = self.old_remaining.saturating_sub(1);
                self.new_remaining = self.new_remaining.saturating_sub(1);
                (Some(o), Some(n))
            }
            DiffLineKind::Addition => {
                let n = self.new_lineno;
                self.new_lineno = self.new_lineno.saturating_add(1);
                self.new_remaining = self.new_remaining.saturating_sub(1);
                (None, Some(n))
            }
            DiffLineKind::Deletion => {
                let o = self.old_lineno;
                self.old_lineno = self.old_lineno.saturating_add(1);
                self.old_remaining = self.old_remaining.saturating_sub(1);
                (Some(o), None)
            }
        };

        self.lines.push(DiffLine {
            kind,
            old_lineno,
            new_lineno,
            content: sanitize_terminal_escapes(content),
            no_newline: false,
        });
    }
}

/// Strip ANSI/OSC escape sequences from untrusted diff content to prevent
/// terminal escape injection attacks. Malicious diffs from the API could
/// contain sequences that clear screen, change title, or exfiltrate data.
fn sanitize_terminal_escapes(s: &str) -> String {
    // Fast path: no escape character present (vast majority of lines)
    if !s.contains('\x1b') && !s.contains('\u{9b}') {
        return s.to_string();
    }
    // Slow path: strip escape sequences
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    // Consume the '[' we just peeked, then the CSI body:
                    // parameters and intermediates up to a final byte 0x40-0x7E.
                    chars.next();
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // Consume the ']' we just peeked, then the OSC body up to
                    // ST (ESC \ or BEL).
                    chars.next();
                    for c in chars.by_ref() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if ch == '\u{9b}' {
            for c in chars.by_ref() {
                if ('\x40'..='\x7e').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Parse a `rename from|to` / `copy from|to` line.
fn path_context(line: &str) -> Option<PathCtx> {
    let operand = |prefix: &str| {
        line.strip_prefix(prefix)
            .map(|path| decode_path_operand(path, false))
    };
    operand("rename from ")
        .map(PathCtx::RenameFrom)
        .or_else(|| operand("rename to ").map(PathCtx::RenameTo))
        .or_else(|| operand("copy from ").map(PathCtx::CopyFrom))
        .or_else(|| operand("copy to ").map(PathCtx::CopyTo))
}

/// Parse the blob hashes from `index <old>..<new>[ mode]`.
fn parse_index_hashes(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix("index ")?;
    let (old, tail) = rest.split_once("..")?;
    let new = tail.split_whitespace().next().unwrap_or(tail);
    (!old.is_empty() && !new.is_empty()).then_some((old, new))
}

/// Git's empty-blob hash for SHA-1 and SHA-256 repositories. An empty file
/// change has no hunks, so without this it was indistinguishable from a
/// binary file.
fn is_empty_blob(hash: &str) -> bool {
    hash.starts_with("e69de29") || hash.starts_with("473a0f4c")
}

/// The all-zero hash git prints for the side of an index line that does not
/// exist (the old side of an added file, the new side of a deleted one).
fn is_null_blob(hash: &str) -> bool {
    !hash.is_empty() && hash.bytes().all(|b| b == b'0')
}

enum PathCtx {
    RenameFrom(String),
    RenameTo(String),
    CopyFrom(String),
    CopyTo(String),
}

/// The operand of a `---` / `+++` line.
enum SidePath {
    /// `/dev/null`: the file does not exist on this side.
    Null,
    Path(String),
}

struct DiffFileBuilder {
    /// Paths from the `diff --git` header; a fallback only, because the
    /// header is ambiguous for unquoted names with spaces.
    header_old: String,
    header_new: String,
    /// `--- ` / `+++ ` operands (`a/` / `b/` stripped).
    minus: Option<SidePath>,
    plus: Option<SidePath>,
    /// `new file mode` / `deleted file mode` seen.
    new_file: bool,
    deleted_file: bool,
    hunks: Vec<DiffHunk>,
    binary: bool,
    additions: u32,
    deletions: u32,
    rename_from: Option<String>,
    rename_to: Option<String>,
    copy_from: Option<String>,
    copy_to: Option<String>,
    /// Set by `old mode` / `new mode`. A mode-only change has no hunks and
    /// must not be mistaken for a binary file.
    mode_changed: bool,
    /// Blob hashes from the `index <old>..<new>` line. Git's empty blob hashes
    /// identify an empty added/deleted text file, which also has no hunks.
    old_blob: Option<String>,
    new_blob: Option<String>,
}

impl DiffFileBuilder {
    fn blank(header_old: String, header_new: String) -> Self {
        DiffFileBuilder {
            header_old,
            header_new,
            minus: None,
            plus: None,
            new_file: false,
            deleted_file: false,
            hunks: Vec::new(),
            binary: false,
            additions: 0,
            deletions: 0,
            rename_from: None,
            rename_to: None,
            copy_from: None,
            copy_to: None,
            mode_changed: false,
            old_blob: None,
            new_blob: None,
        }
    }

    fn new(diff_line: &str) -> Self {
        let (old_path, new_path) = parse_diff_git_paths(diff_line);
        Self::blank(old_path, new_path)
    }

    fn new_from_paths(line: &str) -> Self {
        let mut builder = Self::blank(String::new(), String::new());
        builder.set_paths(line);
        builder
    }

    fn new_from_hunk() -> Self {
        Self::blank(String::new(), String::new())
    }

    /// Record a `---` / `+++` path line.
    fn set_paths(&mut self, line: &str) {
        // Git quotes unusual paths: --- "a/my file.rs", +++ "b/caf\303\251"
        let operand = decode_path_operand(&line[4..], true);
        let side = |prefix: &str| {
            if operand == "/dev/null" {
                SidePath::Null
            } else {
                SidePath::Path(strip_side_prefix(&operand, prefix))
            }
        };
        if line.starts_with("--- ") {
            self.minus = Some(side("a/"));
        } else if line.starts_with("+++ ") {
            self.plus = Some(side("b/"));
        }
    }

    /// Apply a header line other than `---`/`+++` (rename/copy, mode, index
    /// and similarity lines). Returns false when `line` is not one of them.
    fn apply_meta_line(&mut self, line: &str) -> bool {
        if let Some(ctx) = path_context(line) {
            match ctx {
                PathCtx::RenameFrom(p) => self.rename_from = Some(p),
                PathCtx::RenameTo(p) => self.rename_to = Some(p),
                PathCtx::CopyFrom(p) => self.copy_from = Some(p),
                PathCtx::CopyTo(p) => self.copy_to = Some(p),
            }
            return true;
        }
        if line.starts_with("new file mode ") {
            self.new_file = true;
            return true;
        }
        if line.starts_with("deleted file mode ") {
            self.deleted_file = true;
            return true;
        }
        if line.starts_with("old mode ") || line.starts_with("new mode ") {
            self.mode_changed = true;
            return true;
        }
        if let Some((old_blob, new_blob)) = parse_index_hashes(line) {
            self.old_blob = Some(old_blob.to_string());
            self.new_blob = Some(new_blob.to_string());
            return true;
        }
        line.starts_with("index ")
            || line.starts_with("similarity index ")
            || line.starts_with("dissimilarity index ")
    }

    fn is_copy(&self) -> bool {
        self.copy_from.is_some() || self.copy_to.is_some()
    }

    /// Final status and paths.
    ///
    /// An added file has no old path (`""`) and a deleted file has no new
    /// path (`""`), as documented in `docs/output-schema.md`. Otherwise the
    /// authoritative sources win over the `diff --git` header: `rename from`/
    /// `rename to`, then `---`/`+++`. A copy is reported as an added file
    /// (the schema has no copy status); the source path is not kept.
    fn resolved(&self) -> (FileStatus, String, String) {
        let status = if self.deleted_file || matches!(self.plus, Some(SidePath::Null)) {
            FileStatus::Deleted
        } else if self.new_file || matches!(self.minus, Some(SidePath::Null)) || self.is_copy() {
            FileStatus::Added
        } else if self.rename_from.is_some() || self.rename_to.is_some() {
            FileStatus::Renamed
        } else {
            FileStatus::Modified
        };
        let side_path = |side: &Option<SidePath>| match side {
            Some(SidePath::Path(p)) => Some(p.clone()),
            _ => None,
        };
        let old_path = if status == FileStatus::Added {
            String::new()
        } else {
            self.rename_from
                .clone()
                .or_else(|| side_path(&self.minus))
                .unwrap_or_else(|| self.header_old.clone())
        };
        let new_path = if status == FileStatus::Deleted {
            String::new()
        } else {
            self.rename_to
                .clone()
                .or_else(|| side_path(&self.plus))
                .unwrap_or_else(|| self.header_new.clone())
        };
        (status, old_path, new_path)
    }

    fn add_hunk_counts(&mut self, hunk: &DiffHunkBuilder) {
        for line in &hunk.lines {
            match line.kind {
                DiffLineKind::Addition => self.additions += 1,
                DiffLineKind::Deletion => self.deletions += 1,
                DiffLineKind::Context => {}
            }
        }
    }

    fn push_hunk(&mut self, hunk: DiffHunkBuilder) {
        self.hunks.push(DiffHunk {
            old_start: hunk.old_start,
            old_lines: hunk.old_lines,
            new_start: hunk.new_start,
            new_lines: hunk.new_lines,
            header: hunk.header,
            lines: hunk.lines,
        });
    }

    fn finish(mut self, last_hunk: Option<DiffHunkBuilder>) -> DiffFile {
        if let Some(hunk_builder) = last_hunk {
            self.add_hunk_counts(&hunk_builder);
            self.push_hunk(hunk_builder);
        }

        let (status, old_path, new_path) = self.resolved();

        // Bitbucket's diff omits the "Binary files ... differ" marker: a
        // changed file that carries no hunks and no line counts is binary
        // (the API only lists files that actually changed). The exceptions are
        // changes that legitimately have no hunks:
        // - an empty file added or deleted: the real side is git's empty blob
        //   and the other side is null (an empty <-> binary change is still
        //   binary, so one empty side alone is not enough);
        // - a pure rename, copy, or mode change: no content change, i.e. the
        //   index line is absent or names the same blob on both sides.
        if !self.binary && self.hunks.is_empty() && self.additions == 0 && self.deletions == 0 {
            let empty_text_file = match status {
                FileStatus::Added => {
                    self.new_blob.as_deref().is_some_and(is_empty_blob)
                        && self.old_blob.as_deref().is_none_or(is_null_blob)
                }
                FileStatus::Deleted => {
                    self.old_blob.as_deref().is_some_and(is_empty_blob)
                        && self.new_blob.as_deref().is_none_or(is_null_blob)
                }
                _ => false,
            };
            let content_unchanged = match (&self.old_blob, &self.new_blob) {
                (Some(old), Some(new)) => old == new,
                _ => true,
            };
            let metadata_only =
                status == FileStatus::Renamed || self.is_copy() || self.mode_changed;
            if !empty_text_file && !(metadata_only && content_unchanged) {
                self.binary = true;
            }
        }

        DiffFile {
            status,
            old_path,
            new_path,
            hunks: self.hunks,
            additions: self.additions,
            deletions: self.deletions,
            binary: self.binary,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIMPLE_DIFF: &str = "\
diff --git a/src/main.rs b/src/main.rs
index abc123..def456 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,5 +1,6 @@
 fn hello() {
-    println!(\"goodbye\");
+    println!(\"hello\");
+    println!(\"world\");
 }

 fn main() {
";

    #[test]
    fn test_parse_simple_diff() {
        let files = parse(SIMPLE_DIFF);
        assert_eq!(files.len(), 1, "should parse one file");

        let file = &files[0];
        assert_eq!(file.status, FileStatus::Modified);
        assert_eq!(file.old_path, "src/main.rs");
        assert_eq!(file.new_path, "src/main.rs");
        assert_eq!(file.additions, 2);
        assert_eq!(file.deletions, 1);
        assert_eq!(file.hunks.len(), 1);

        let hunk = &file.hunks[0];
        assert_eq!(hunk.old_start, 1);
        assert_eq!(hunk.new_start, 1);
        // The bare empty line in the fixture is the hunk's blank context
        // line (the header counts 5 old / 6 new lines), so it is kept.
        assert_eq!(hunk.lines.len(), 7);
        assert_eq!(hunk.lines[5].kind, DiffLineKind::Context);
        assert_eq!(hunk.lines[5].content, "");
        assert_eq!(hunk.lines[5].old_lineno, Some(4));
        assert_eq!(hunk.lines[5].new_lineno, Some(5));
        assert_eq!(hunk.lines[6].old_lineno, Some(5));
        assert_eq!(hunk.lines[6].new_lineno, Some(6));

        // Context line 1 — leading space in diff is stripped
        assert_eq!(hunk.lines[0].kind, DiffLineKind::Context);
        assert_eq!(hunk.lines[0].old_lineno, Some(1));
        assert_eq!(hunk.lines[0].new_lineno, Some(1));
        assert_eq!(hunk.lines[0].content, "fn hello() {");

        // Deleted line
        assert_eq!(hunk.lines[1].kind, DiffLineKind::Deletion);
        assert_eq!(hunk.lines[1].old_lineno, Some(2));
        assert_eq!(hunk.lines[1].new_lineno, None);
        assert_eq!(hunk.lines[1].content, "    println!(\"goodbye\");");

        // Added line
        assert_eq!(hunk.lines[2].kind, DiffLineKind::Addition);
        assert_eq!(hunk.lines[2].old_lineno, None);
        assert_eq!(hunk.lines[2].new_lineno, Some(2));
        assert_eq!(hunk.lines[2].content, "    println!(\"hello\");");
    }

    #[test]
    fn test_parse_new_file() {
        let diff = "\
diff --git a/new_file.rs b/new_file.rs
new file mode 100644
index 0000000..abc1234
--- /dev/null
+++ b/new_file.rs
@@ -0,0 +1,3 @@
+fn new_func() {
+    println!(\"new\");
+}
";
        let files = parse(diff);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].status, FileStatus::Added);
        assert_eq!(files[0].new_path, "new_file.rs");
        assert_eq!(files[0].additions, 3);
        assert_eq!(files[0].deletions, 0);
    }

    #[test]
    fn test_parse_deleted_file() {
        let diff = "\
diff --git a/deleted.rs b/deleted.rs
deleted file mode 100644
index abc1234..0000000
--- a/deleted.rs
+++ /dev/null
@@ -1,4 +0,0 @@
-fn old_func() {
-    println!(\"delete me\");
-}
";
        let files = parse(diff);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].status, FileStatus::Deleted);
        assert_eq!(files[0].old_path, "deleted.rs");
        assert_eq!(files[0].additions, 0);
        assert_eq!(files[0].deletions, 3);
    }

    #[test]
    fn test_parse_multiple_files() {
        let diff = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,1 +1,1 @@
-foo
+bar
diff --git a/b.rs b/b.rs
--- a/b.rs
+++ b/b.rs
@@ -1,1 +1,1 @@
-old
+new
";
        let files = parse(diff);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].new_path, "a.rs");
        assert_eq!(files[1].new_path, "b.rs");
        assert_eq!(files[0].additions, 1);
        assert_eq!(files[1].deletions, 1);
    }

    #[test]
    fn test_parse_empty_diff() {
        let files = parse("");
        assert!(files.is_empty(), "empty string should produce no files");
    }

    #[test]
    fn test_parse_hunk_header() {
        let h = parse_hunk_header("@@ -10,4 +20,5 @@ fn foo()").unwrap();
        assert_eq!(h.old_start, 10);
        assert_eq!(h.old_lines, 4);
        assert_eq!(h.new_start, 20);
        assert_eq!(h.new_lines, 5);
        assert_eq!(h.header, "fn foo()");
    }

    #[test]
    fn test_parse_hunk_header_single_line() {
        let h = parse_hunk_header("@@ -1 +1 @@").unwrap();
        assert_eq!(h.old_start, 1);
        assert_eq!(h.old_lines, 1);
        assert_eq!(h.new_start, 1);
        assert_eq!(h.new_lines, 1);
        assert!(h.header.is_empty());
    }

    #[test]
    fn test_parse_hunk_header_no_match() {
        assert!(parse_hunk_header("normal line").is_none());
        assert!(parse_hunk_header("").is_none());
    }

    #[test]
    fn test_parse_rename() {
        let diff = "\
diff --git a/old.rs b/new.rs
similarity index 100%
rename from old.rs
rename to new.rs
--- a/old.rs
+++ b/new.rs
@@ -1,1 +1,1 @@
-foo
+bar
";
        let files = parse(diff);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].status, FileStatus::Renamed);
        assert_eq!(files[0].old_path, "old.rs");
        assert_eq!(files[0].new_path, "new.rs");
    }

    #[test]
    fn test_rejects_non_diff_input() {
        let diff = "This is just some text\nNot a diff at all\n";
        let files = parse(diff);
        assert!(files.is_empty(), "non-diff text should produce no files");
    }

    #[test]
    fn test_counts_are_correct() {
        let diff = "\
diff --git a/src/main.rs b/src/main.rs
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,5 +1,8 @@
 unchanged
+add1
+add2
-del1
+add3
 unchanged
-del2
 unchanged
+add4
";
        let files = parse(diff);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].additions, 4);
        assert_eq!(files[0].deletions, 2);
    }

    #[test]
    fn test_parse_multiple_hunks_preserved() {
        let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,4 +1,4 @@
 fn first() {
-    old1();
+    new1();
 }
@@ -10,4 +10,4 @@
 fn second() {
-    old2();
+    new2();
 }
@@ -20,4 +20,4 @@
 fn third() {
-    old3();
+    new3();
 }
";
        let files = parse(diff);
        assert_eq!(files.len(), 1, "should parse one file");

        let file = &files[0];
        assert_eq!(file.hunks.len(), 3, "all three hunks should be preserved");
        assert_eq!(file.additions, 3);
        assert_eq!(file.deletions, 3);

        // Verify each hunk has the correct start lines
        assert_eq!(file.hunks[0].old_start, 1);
        assert_eq!(file.hunks[1].old_start, 10);
        assert_eq!(file.hunks[2].old_start, 20);

        // Verify each hunk has lines (not empty)
        assert_eq!(file.hunks[0].lines.len(), 4);
        assert_eq!(file.hunks[1].lines.len(), 4);
        assert_eq!(file.hunks[2].lines.len(), 4);
    }

    #[test]
    fn test_sanitizes_terminal_escape_sequences() {
        // Diff content containing malicious ANSI escape sequences
        let diff = "diff --git a/evil.rs b/evil.rs\n\
--- a/evil.rs\n\
+++ b/evil.rs\n\
@@ -1,1 +1,3 @@\n \
normal line\n\
+\x1b[2J\x1b[Hinjected clear screen\n\
+safe line\n";
        let files = parse(diff);
        assert_eq!(files.len(), 1);
        let hunk = &files[0].hunks[0];
        // The escape sequences should be stripped from content
        assert_eq!(hunk.lines[1].content, "injected clear screen");
        assert_eq!(hunk.lines[2].content, "safe line");
    }

    #[test]
    fn test_sanitizes_osc_sequences() {
        let diff = "diff --git a/osc.rs b/osc.rs\n\
--- a/osc.rs\n\
+++ b/osc.rs\n\
@@ -1,1 +1,1 @@\n\
-old\n\
+\x1b]0;pwned title\x07new content\n";
        let files = parse(diff);
        let hunk = &files[0].hunks[0];
        // OSC sequence (set terminal title) should be stripped
        assert_eq!(hunk.lines[1].content, "new content");
    }

    #[test]
    fn test_parse_binary_file() {
        let diff = "\
diff --git a/logo.png b/logo.png
new file mode 100644
index 0000000..abc1234
Binary files /dev/null and b/logo.png differ
";
        let files = parse(diff);
        assert_eq!(files.len(), 1);
        assert!(files[0].binary, "binary marker should be preserved");
        assert!(files[0].hunks.is_empty());
        assert_eq!(files[0].new_path, "logo.png");
    }

    #[test]
    fn test_parse_no_newline_at_eof() {
        let diff = "\
diff --git a/a.txt b/a.txt
--- a/a.txt
+++ b/a.txt
@@ -1,1 +1,1 @@
-old
\\ No newline at end of file
+new
\\ No newline at end of file
";
        let files = parse(diff);
        assert_eq!(files.len(), 1);
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines.len(), 2);
        assert!(lines[0].no_newline);
        assert!(lines[1].no_newline);
        assert_eq!(lines[0].content, "old");
        assert_eq!(lines[1].content, "new");
    }

    #[test]
    fn test_parse_pure_rename_no_hunks() {
        let diff = "\
diff --git a/old.rs b/new.rs
similarity index 100%
rename from old.rs
rename to new.rs
";
        let files = parse(diff);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].status, FileStatus::Renamed);
        assert!(files[0].hunks.is_empty());
        assert_eq!(files[0].old_path, "old.rs");
        assert_eq!(files[0].new_path, "new.rs");
    }

    #[test]
    fn test_parse_diff_git_paths_with_spaces() {
        let (old, new) = parse_diff_git_paths(r#"diff --git "a/my file.rs" "b/my file.rs""#);
        assert_eq!(old, "my file.rs");
        assert_eq!(new, "my file.rs");
    }

    #[test]
    fn test_parse_diff_git_paths_unquoted() {
        let (old, new) = parse_diff_git_paths("diff --git a/src/main.rs b/src/main.rs");
        assert_eq!(old, "src/main.rs");
        assert_eq!(new, "src/main.rs");
    }

    #[test]
    fn test_parse_quoted_path_in_full_diff() {
        let diff = "\
diff --git \"a/my file.rs\" \"b/my file.rs\"
--- \"a/my file.rs\"
+++ \"b/my file.rs\"
@@ -1,1 +1,1 @@
-foo
+bar
";
        let files = parse(diff);
        assert_eq!(files.len(), 1);
        // ---/+++ may also set paths; either source should yield the spaced name
        assert!(
            files[0].new_path == "my file.rs" || files[0].old_path == "my file.rs",
            "got old={} new={}",
            files[0].old_path,
            files[0].new_path
        );
    }

    #[test]
    fn octal_escaped_utf8_paths_decode_as_utf8() {
        let (old, new) = parse_diff_git_paths(
            r#"diff --git "a/caf\303\251.txt" "b/\346\227\245\346\234\254.md""#,
        );
        assert_eq!(old, "café.txt");
        assert_eq!(new, "日本.md");
    }

    #[test]
    fn full_diff_with_non_ascii_quoted_paths_and_rename() {
        let diff = "\
diff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251 v2.txt\"
similarity index 90%
rename from \"caf\\303\\251.txt\"
rename to \"caf\\303\\251 v2.txt\"
--- \"a/caf\\303\\251.txt\"
+++ \"b/caf\\303\\251 v2.txt\"
@@ -1 +1 @@
-a
+b
";
        let files = parse(diff);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].old_path, "café.txt");
        assert_eq!(files[0].new_path, "café v2.txt");
        assert_eq!(files[0].status, FileStatus::Renamed);
    }

    #[test]
    fn invalid_utf8_escapes_and_overflow_do_not_panic() {
        let (old, _) = parse_diff_git_paths(r#"diff --git "a/x\377y" "b/x\377y""#);
        assert!(old.starts_with('x') && old.ends_with('y'), "{old:?}");
        // \777 is out of byte range: falls back to the unquoted parser.
        let _ = parse_diff_git_paths(r#"diff --git "a/\777" "b/\777""#);
    }

    #[test]
    fn hunk_header_text_is_stripped_of_escape_sequences() {
        let diff = "\
diff --git a/x.rs b/x.rs
--- a/x.rs
+++ b/x.rs
@@ -1,1 +1,1 @@ fn \u{1b}[2J\u{1b}]52;c;aGk=\u{7}evil()
-a
+b
";
        let files = parse(diff);
        let header = &files[0].hunks[0].header;
        assert_eq!(header, "fn evil()");
    }

    #[test]
    fn test_filter_raw_diff_by_pathspec() {
        let diff = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,1 +1,1 @@
-foo
+bar
diff --git a/b.rs b/b.rs
--- a/b.rs
+++ b/b.rs
@@ -1,1 +1,1 @@
-old
+new
";
        let filtered = filter_raw_diff(diff, &["a.rs".into()]);
        assert!(filtered.contains("a.rs"));
        assert!(!filtered.contains("b.rs"));
        assert!(filtered.contains("+bar"));
        assert!(!filtered.contains("+new"));
    }

    #[test]
    fn test_sanitize_preserves_clean_content() {
        // Normal content without escape sequences should pass through unchanged
        assert_eq!(
            sanitize_terminal_escapes("fn main() { println!(\"hello\"); }"),
            "fn main() { println!(\"hello\"); }"
        );
        assert_eq!(sanitize_terminal_escapes(""), "");
        assert_eq!(sanitize_terminal_escapes("tabs\there"), "tabs\there");
    }

    #[test]
    fn test_sanitize_strips_csi_sequences() {
        // SGR color codes and cursor movement must not survive: a diff line
        // is untrusted remote content.
        assert_eq!(sanitize_terminal_escapes("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(sanitize_terminal_escapes("\x1b[2Jcleared"), "cleared");
        assert_eq!(sanitize_terminal_escapes("\x1b[1;1Hmoved"), "moved");
        // An unterminated CSI at end-of-string must not panic or hang.
        assert_eq!(sanitize_terminal_escapes("tail\x1b[38;2;1"), "tail");
    }

    #[test]
    fn test_sanitize_strips_osc_sequences() {
        // OSC 52 is the clipboard-hijack vector; both terminators count.
        assert_eq!(sanitize_terminal_escapes("\x1b]52;c;cGF5bG9hZA==\x07"), "");
        assert_eq!(
            sanitize_terminal_escapes("\x1b]0;evil title\x1b\\kept"),
            "kept"
        );
        // Unterminated OSC at end-of-string.
        assert_eq!(sanitize_terminal_escapes("tail\x1b]52;c;data"), "tail");
    }

    #[test]
    fn test_sanitize_handles_every_truncation_of_an_escape() {
        // Feeding every prefix of a hostile line to the sanitizer must never
        // panic. This is the property that the two-branch peek/consume in
        // `sanitize_terminal_escapes` has to preserve.
        let hostile = "\x1b[31mred\x1b]52;c;x\x07\x1b[0m\x1b\\";
        for end in 0..=hostile.len() {
            if hostile.is_char_boundary(end) {
                let _ = sanitize_terminal_escapes(&hostile[..end]);
            }
        }
    }

    #[test]
    fn deleted_line_starting_with_dashes_is_content_not_a_header() {
        let raw = "diff --git a/q.sql b/q.sql\n--- a/q.sql\n+++ b/q.sql\n@@ -1,2 +1,2 @@\n context\n--- old sql comment\n+new line\n";
        let files = parse(raw);
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.old_path, "q.sql");
        assert_eq!(f.new_path, "q.sql");
        assert_eq!(f.hunks.len(), 1);
        assert_eq!(f.deletions, 1);
        assert_eq!(f.additions, 1);
        let contents: Vec<&str> = f.hunks[0]
            .lines
            .iter()
            .map(|l| l.content.as_str())
            .collect();
        assert!(contents.contains(&"-- old sql comment"));
        assert!(contents.contains(&"new line"));
    }

    #[test]
    fn context_line_that_looks_like_a_hunk_header_stays_context() {
        let raw =
            "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n @@ -9,9 +9,9 @@\n-old\n+new\n";
        let files = parse(raw);
        assert_eq!(files[0].hunks.len(), 1);
        assert_eq!(files[0].hunks[0].lines[0].content, "@@ -9,9 +9,9 @@");
    }

    #[test]
    fn b_directory_component_is_preserved() {
        assert_eq!(
            parse_diff_git_paths("diff --git a/x b/b/y"),
            ("x".into(), "b/y".into())
        );
    }

    #[test]
    fn empty_added_file_is_not_binary() {
        let raw =
            "diff --git a/empty.txt b/empty.txt\nnew file mode 100644\nindex 0000000..e69de29\n";
        let files = parse(raw);
        assert_eq!(files[0].status, FileStatus::Added);
        assert!(!files[0].binary, "empty added file must render as text");
    }

    #[test]
    fn mode_only_change_is_not_binary() {
        let raw = "diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n";
        let files = parse(raw);
        assert!(!files[0].binary, "mode-only change must not be binary");
    }

    #[test]
    fn huge_hunk_line_numbers_saturate_instead_of_panicking() {
        let raw =
            "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -4294967295,1 +4294967295,1 @@\n-a\n+b\n";
        let files = parse(raw);
        assert_eq!(files[0].hunks.len(), 1);
        assert_eq!(files[0].deletions, 1);
    }

    // ---- added/deleted path contract (docs/output-schema.md) ----

    #[test]
    fn added_file_has_empty_old_path_and_deleted_file_has_empty_new_path() {
        let added = parse(
            "diff --git a/n.rs b/n.rs\nnew file mode 100644\nindex 0000000..abc1234\n--- /dev/null\n+++ b/n.rs\n@@ -0,0 +1 @@\n+x\n",
        );
        assert_eq!(added[0].status, FileStatus::Added);
        assert_eq!(added[0].old_path, "");
        assert_eq!(added[0].new_path, "n.rs");

        let deleted = parse(
            "diff --git a/d.rs b/d.rs\ndeleted file mode 100644\nindex abc1234..0000000\n--- a/d.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n",
        );
        assert_eq!(deleted[0].status, FileStatus::Deleted);
        assert_eq!(deleted[0].old_path, "d.rs");
        assert_eq!(deleted[0].new_path, "");

        // The JSON contract: added -> old_path "", deleted -> new_path "".
        let json = serde_json::to_value(&added[0]).unwrap();
        assert_eq!(json["status"], "added");
        assert_eq!(json["old_path"], "");
        let json = serde_json::to_value(&deleted[0]).unwrap();
        assert_eq!(json["status"], "deleted");
        assert_eq!(json["new_path"], "");
    }

    #[test]
    fn added_and_deleted_files_without_path_lines_keep_the_contract() {
        // Empty files have no ---/+++ lines: only the header names them.
        let added =
            parse("diff --git a/e.txt b/e.txt\nnew file mode 100644\nindex 0000000..e69de29\n");
        assert_eq!(added[0].old_path, "");
        assert_eq!(added[0].new_path, "e.txt");
        let deleted =
            parse("diff --git a/e.txt b/e.txt\ndeleted file mode 100644\nindex e69de29..0000000\n");
        assert_eq!(deleted[0].status, FileStatus::Deleted);
        assert_eq!(deleted[0].old_path, "e.txt");
        assert_eq!(deleted[0].new_path, "");
    }

    #[test]
    fn dev_null_alone_decides_added_and_deleted() {
        let added = parse("diff --git a/f b/f\n--- /dev/null\n+++ b/f\n@@ -0,0 +1 @@\n+x\n");
        assert_eq!(added[0].status, FileStatus::Added);
        assert_eq!(added[0].old_path, "");
        let deleted = parse("diff --git a/f b/f\n--- a/f\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n");
        assert_eq!(deleted[0].status, FileStatus::Deleted);
        assert_eq!(deleted[0].new_path, "");
    }

    #[test]
    fn pathspec_filtering_uses_the_resolved_paths() {
        let raw = "diff --git a/n.rs b/n.rs\nnew file mode 100644\nindex 0000000..e69de29\ndiff --git a/d.rs b/d.rs\ndeleted file mode 100644\nindex e69de29..0000000\n";
        assert_eq!(
            filter_raw_diff(raw, &["n.rs".into()]),
            split_raw_files(raw)[0]
        );
        assert_eq!(
            filter_raw_diff(raw, &["d.rs".into()]),
            split_raw_files(raw)[1]
        );
        assert_eq!(
            filter_raw_diff(raw, &[":!n.rs".into()]),
            split_raw_files(raw)[1]
        );
    }

    // ---- diff --git header: each side is quoted independently ----

    #[test]
    fn header_with_only_the_old_side_quoted_is_decoded() {
        let (old, new) =
            parse_diff_git_paths(r#"diff --git "a/r\303\251sum\303\251.txt" b/resume.txt"#);
        assert_eq!(old, "résumé.txt");
        assert_eq!(new, "resume.txt");
    }

    #[test]
    fn header_with_only_the_new_side_quoted_is_decoded() {
        let (old, new) =
            parse_diff_git_paths(r#"diff --git a/resume.txt "b/r\303\251sum\303\251.txt""#);
        assert_eq!(old, "resume.txt");
        assert_eq!(new, "résumé.txt");
    }

    #[test]
    fn pure_rename_with_one_quoted_side_resolves_from_rename_lines() {
        // No ---/+++ lines follow a pure rename, so nothing else corrects the
        // header; the rename lines carry the true names.
        let raw = "diff --git \"a/r\\303\\251sum\\303\\251.txt\" b/resume.txt\nsimilarity index 100%\nrename from \"r\\303\\251sum\\303\\251.txt\"\nrename to resume.txt\n";
        let files = parse(raw);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].status, FileStatus::Renamed);
        assert_eq!(files[0].old_path, "résumé.txt");
        assert_eq!(files[0].new_path, "resume.txt");
        assert!(!files[0].binary);
    }

    #[test]
    fn unquoted_names_with_spaces_use_the_equal_halves_split() {
        assert_eq!(
            parse_diff_git_paths("diff --git a/my file.txt b/my file.txt"),
            ("my file.txt".into(), "my file.txt".into())
        );
        // A directory literally called "b" after a space must not split early.
        assert_eq!(
            parse_diff_git_paths("diff --git a/my dir b/x.txt b/my dir b/x.txt"),
            ("my dir b/x.txt".into(), "my dir b/x.txt".into())
        );
    }

    #[test]
    fn rename_between_unquoted_names_with_spaces_prefers_rename_lines() {
        let raw = "diff --git a/old name.txt b/new name.txt\nsimilarity index 100%\nrename from old name.txt\nrename to new name.txt\n";
        let files = parse(raw);
        assert_eq!(files[0].old_path, "old name.txt");
        assert_eq!(files[0].new_path, "new name.txt");
        // Filtering agrees with parsing.
        assert!(!filter_raw_diff(raw, &["new name.txt".into()]).is_empty());
        assert!(!filter_raw_diff(raw, &["old name.txt".into()]).is_empty());
    }

    #[test]
    fn path_lines_with_trailing_tab_are_trimmed() {
        // Git appends a tab after unquoted names containing spaces.
        let raw = "diff --git a/my file.txt b/my file.txt\nindex 1111111..2222222 100644\n--- a/my file.txt\t\n+++ b/my file.txt\t\n@@ -1 +1 @@\n-a\n+b\n";
        let files = parse(raw);
        assert_eq!(files[0].old_path, "my file.txt");
        assert_eq!(files[0].new_path, "my file.txt");
    }

    // ---- binary heuristic ----

    #[test]
    fn empty_to_binary_and_binary_to_empty_changes_are_binary() {
        for index in ["e69de29..abc1234", "abc1234..e69de29"] {
            let raw = format!("diff --git a/f b/f\nindex {index} 100644\n");
            let files = parse(&raw);
            assert_eq!(files[0].status, FileStatus::Modified, "{index}");
            assert!(files[0].binary, "{index}: one empty side is not enough");
        }
    }

    #[test]
    fn new_and_deleted_binary_files_without_marker_are_binary() {
        let added =
            parse("diff --git a/b.png b/b.png\nnew file mode 100644\nindex 0000000..abc1234\n");
        assert!(added[0].binary);
        let deleted =
            parse("diff --git a/b.png b/b.png\ndeleted file mode 100644\nindex abc1234..0000000\n");
        assert!(deleted[0].binary);
    }

    #[test]
    fn empty_deleted_file_is_not_binary() {
        let files = parse("diff --git a/e b/e\ndeleted file mode 100644\nindex e69de29..0000000\n");
        assert_eq!(files[0].status, FileStatus::Deleted);
        assert!(!files[0].binary);
    }

    #[test]
    fn sha256_empty_blob_counts_as_empty() {
        let files = parse(
            "diff --git a/e b/e\nnew file mode 100644\nindex 0000000..473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813\n",
        );
        assert!(!files[0].binary);
    }

    #[test]
    fn pure_copy_is_added_and_not_binary() {
        let raw = "diff --git a/src.txt b/dst.txt\nsimilarity index 100%\ncopy from src.txt\ncopy to dst.txt\n";
        let files = parse(raw);
        assert_eq!(files.len(), 1);
        // The schema has no copy status: a copy is a new file.
        assert_eq!(files[0].status, FileStatus::Added);
        assert_eq!(files[0].old_path, "");
        assert_eq!(files[0].new_path, "dst.txt");
        assert!(!files[0].binary, "a pure copy has no hunks by design");
    }

    #[test]
    fn mode_change_combined_with_a_content_change_but_no_hunks_is_binary() {
        let raw = "diff --git a/b.bin b/b.bin\nold mode 100644\nnew mode 100755\nindex abc1234..def5678\n";
        assert!(parse(raw)[0].binary);
        // The same mode change with an unchanged blob is metadata only.
        let raw = "diff --git a/b.bin b/b.bin\nold mode 100644\nnew mode 100755\nindex abc1234..abc1234\n";
        assert!(!parse(raw)[0].binary);
    }

    #[test]
    fn rename_with_changed_blob_and_no_hunks_is_binary() {
        let raw = "diff --git a/a.bin b/b.bin\nsimilarity index 90%\nrename from a.bin\nrename to b.bin\nindex abc1234..def5678 100644\n";
        let files = parse(raw);
        assert_eq!(files[0].status, FileStatus::Renamed);
        assert!(files[0].binary);
    }

    // ---- blank lines inside hunks ----

    #[test]
    fn empty_line_in_hunk_is_a_blank_context_line_with_correct_numbers() {
        // A relay stripped the single space from the blank context line.
        let raw = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,4 +1,4 @@\n one\n\n-three\n+THREE\n four\n";
        let files = parse(raw);
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines.len(), 5, "{lines:?}");
        let shape: Vec<_> = lines
            .iter()
            .map(|l| (l.kind, l.old_lineno, l.new_lineno, l.content.as_str()))
            .collect();
        assert_eq!(
            shape,
            vec![
                (DiffLineKind::Context, Some(1), Some(1), "one"),
                (DiffLineKind::Context, Some(2), Some(2), ""),
                (DiffLineKind::Deletion, Some(3), None, "three"),
                (DiffLineKind::Addition, None, Some(3), "THREE"),
                (DiffLineKind::Context, Some(4), Some(4), "four"),
            ]
        );
    }

    #[test]
    fn empty_lines_after_a_complete_hunk_are_not_content() {
        let raw = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n\n\ndiff --git a/g b/g\n--- a/g\n+++ b/g\n@@ -1 +1 @@\n-c\n+d\n";
        let files = parse(raw);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].hunks[0].lines.len(), 2);
        assert_eq!(files[1].hunks[0].lines.len(), 2);
    }

    #[test]
    fn empty_line_is_skipped_when_only_one_side_still_expects_lines() {
        // Old side done (deleted one line), new side still expecting one: an
        // empty line cannot be context.
        let raw = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n-a\n\n+b\n";
        let files = parse(raw);
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines.len(), 2, "{lines:?}");
    }

    // ---- verbatim filtering ----

    #[test]
    fn filter_raw_diff_is_byte_preserving_for_crlf_content() {
        let a = "diff --git a/a.txt b/a.txt\nindex 1111111..2222222 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n keep\r\n-old\r\n+new\r\n";
        let b = "diff --git a/b.txt b/b.txt\nold mode 100644\nnew mode 100755\n";
        let raw = format!("{a}{b}");
        let only_a = filter_raw_diff(&raw, &["a.txt".into()]);
        assert_eq!(only_a, a);
        assert!(only_a.contains("-old\r\n+new\r\n"));
        assert_eq!(filter_raw_diff(&raw, &["b.txt".into()]), b);
        assert_eq!(filter_raw_diff(&raw, &["*.txt".into()]), raw);
        assert_eq!(filter_raw_diff(&raw, &["nope".into()]), "");
    }

    #[test]
    fn filter_raw_diff_keeps_a_relay_that_made_every_line_crlf() {
        let raw = "diff --git a/a.txt b/a.txt\r\n--- a/a.txt\r\n+++ b/a.txt\r\n@@ -1 +1 @@\r\n-old\r\n+new\r\n";
        assert_eq!(filter_raw_diff(raw, &["a.txt".into()]), raw);
        assert_eq!(parse(raw)[0].new_path, "a.txt");
    }

    #[test]
    fn filter_raw_diff_does_not_add_a_trailing_newline() {
        let raw = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+y\n\\ No newline at end of file";
        assert_eq!(filter_raw_diff(raw, &["a".into()]), raw);
    }

    #[test]
    fn split_raw_files_slices_cover_the_input_after_the_first_header() {
        let raw = "preamble\ndiff --git a/a b/a\n+x\ndiff --git a/b b/b\n+y";
        let parts = split_raw_files(raw);
        assert_eq!(
            parts,
            vec!["diff --git a/a b/a\n+x\n", "diff --git a/b b/b\n+y"]
        );
        assert!(split_raw_files("no headers here\n").is_empty());
    }
}

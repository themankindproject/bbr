//! Pretty diff rendering for `bbr pr diff`.
//!
//! This module parses raw unified diff text into structured types,
//! computes intra-line word-level changes, and renders a beautiful
//! terminal output with box-drawing, line numbers, and ANSI colors.

pub mod align;
pub mod parser;
pub mod pathspec;
pub mod renderer;
pub mod syntax;
pub mod word_diff;

pub use parser::{
    filter_raw_diff, parse, parse_diff_git_paths, DiffFile, DiffHunk, DiffLine, DiffLineKind,
    FileStatus,
};
pub use pathspec::matches_any as pathspec_matches_any;
pub use renderer::{
    render, render_name_only, render_name_status, render_to, DiffRenderOptions, RenderMode,
};

/// Hold a raw diff body as text without losing bytes.
///
/// A diff embeds file contents in whatever encoding the files use, so it is
/// not necessarily UTF-8. A body that is not UTF-8 is decoded as Latin-1 (one
/// char per byte, flag `true`): every diff marker is ASCII, so selection and
/// pathspec filtering behave exactly as on UTF-8, and [`encode_raw`] maps the
/// text back to the original bytes.
pub fn decode_raw(bytes: Vec<u8>) -> (String, bool) {
    match String::from_utf8(bytes) {
        Ok(text) => (text, false),
        Err(e) => (
            e.into_bytes().iter().map(|&b| char::from(b)).collect(),
            true,
        ),
    }
}

/// Inverse of [`decode_raw`]: the exact original bytes.
pub fn encode_raw(text: &str, latin1: bool) -> Vec<u8> {
    if latin1 {
        // Every char came from one byte, so the conversion is lossless.
        text.chars()
            .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
            .collect()
    } else {
        text.as_bytes().to_vec()
    }
}

/// Text for parsing and display: invalid UTF-8 sequences become U+FFFD.
pub fn display_raw(text: String, latin1: bool) -> String {
    if latin1 {
        String::from_utf8_lossy(&encode_raw(&text, true)).into_owned()
    } else {
        text
    }
}

/// Keep files selected by the pathspecs (see [`pathspec::matches_file`]:
/// either path may match an include; either path may trigger an exclude).
pub fn filter_files(mut files: Vec<DiffFile>, pathspecs: &[String]) -> Vec<DiffFile> {
    if pathspecs.is_empty() {
        return files;
    }
    files.retain(|f| pathspec::matches_file(pathspecs, &f.old_path, &f.new_path));
    files
}

/// A single `--file` selector: either a 1-based index/range or a pathspec glob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileSelector {
    Index(usize),
    Range(usize, usize),
    Glob(String),
}

/// Parse `--file` values like `"3"`, `"1-5"`, or `"src/api/*.rs"` into
/// selectors. Tokens that parse as an index or range become indices;
/// anything else is treated as a glob.
///
/// Numeric selectors are validated: `0`, reversed ranges, and numbers that
/// overflow `usize` are usage errors. Silently dropping them used to widen
/// the output to the whole diff.
///
/// The CLI splits `--file` values on commas before they get here, so a glob
/// cannot contain a comma; use `-- PATHSPEC` for such names. Pathspec magic
/// (`:!PAT`, `:(exclude)PAT`) is only supported after `--`.
pub fn parse_file_selectors(values: &[String]) -> crate::error::Result<Vec<FileSelector>> {
    let mut out = Vec::new();
    for value in values {
        let v = value.trim();
        if v.is_empty() {
            continue;
        }
        if v.chars().all(|c| c.is_ascii_digit()) {
            let n = v.parse::<usize>().map_err(|_| {
                crate::error::BitbucketError::Usage(format!(
                    "invalid --file index {v:?}: must be a positive integer"
                ))
            })?;
            if n == 0 {
                return Err(crate::error::BitbucketError::Usage(
                    "invalid --file index 0: indices are 1-based".into(),
                ));
            }
            out.push(FileSelector::Index(n));
            continue;
        }
        if let Some((lo, hi)) = v.split_once('-') {
            if let (Ok(lo), Ok(hi)) = (lo.trim().parse::<usize>(), hi.trim().parse::<usize>()) {
                if lo >= 1 && hi >= lo {
                    out.push(FileSelector::Range(lo, hi));
                    continue;
                }
                return Err(crate::error::BitbucketError::Usage(format!(
                    "invalid --file range {v:?}: expected START-END with 1 <= START <= END"
                )));
            }
        }
        if v.starts_with(':') {
            return Err(crate::error::BitbucketError::Usage(format!(
                "invalid --file selector {v:?}: pathspec magic is only supported after `--`"
            )));
        }
        out.push(FileSelector::Glob(v.to_string()));
    }
    Ok(out)
}

/// Indices (0-based, into `files`) picked by the selectors.
///
/// Index and range selectors use the *original* file-list numbering (the
/// numbers shown in the file index); globs are matched against old/new paths.
/// An empty selector list picks every file.
pub fn select_file_indices(files: &[DiffFile], selectors: &[FileSelector]) -> Vec<usize> {
    if selectors.is_empty() {
        return (0..files.len()).collect();
    }
    files
        .iter()
        .enumerate()
        .filter(|(i, f)| {
            let idx = i + 1;
            selectors.iter().any(|sel| match sel {
                FileSelector::Index(n) => *n == idx,
                FileSelector::Range(lo, hi) => idx >= *lo && idx <= *hi,
                FileSelector::Glob(g) => {
                    pathspec::matches_file(std::slice::from_ref(g), &f.old_path, &f.new_path)
                }
            })
        })
        .map(|(i, _)| i)
        .collect()
}

/// Filter files by selectors; see [`select_file_indices`].
///
/// Returns the filtered list; when nothing matches, returns an empty vec so
/// callers can report "no file matched".
pub fn select_files(files: &[DiffFile], selectors: &[FileSelector]) -> Vec<DiffFile> {
    select_file_indices(files, selectors)
        .into_iter()
        .map(|i| files[i].clone())
        .collect()
}

/// Select files from a raw diff by `--file` selectors, returning the chosen
/// files' original text verbatim.
///
/// The raw text is cut at `diff --git` boundaries and the chosen chunks are
/// concatenated as they were received: index/mode lines, empty-file and
/// mode-only changes, and CRLF content all survive, so the result can feed
/// `--raw`, pathspec filtering, parsing and rendering exactly as if the server
/// had sent only those files. (Rebuilding the text from parsed files used to
/// drop all of that.)
///
/// Returns `None` when `raw` has no files to select from (the caller keeps
/// the diff as is); `Some("")` when no file matched.
pub fn select_raw_files(raw: &str, selectors: &[FileSelector]) -> Option<String> {
    let mut sections = parser::split_raw_files(raw);
    if sections.is_empty() {
        // A plain unified diff without `diff --git` headers is one file.
        if parse(raw).is_empty() {
            return None;
        }
        sections.push(raw);
    }
    // One `diff --git` chunk is exactly one parsed file, so chunk numbers are
    // the file-index numbers shown by `pr view --diff`.
    let mut files: Vec<DiffFile> = Vec::with_capacity(sections.len());
    for section in &sections {
        files.extend(parse(section).into_iter().take(1));
    }
    if files.len() != sections.len() {
        return None;
    }
    Some(
        select_file_indices(&files, selectors)
            .into_iter()
            .map(|i| sections[i])
            .collect(),
    )
}

#[cfg(test)]
mod selector_tests {
    use super::*;

    #[test]
    fn non_utf8_diffs_round_trip_through_filtering_byte_for_byte() {
        let raw: &[u8] = b"diff --git a/latin.txt b/latin.txt\n--- a/latin.txt\n+++ b/latin.txt\n@@ -1 +1 @@\n-caf\xe9\n+caf\xe9s\r\n\
diff --git a/other.txt b/other.txt\n--- a/other.txt\n+++ b/other.txt\n@@ -1 +1 @@\n-a\n+b\n";
        let (text, latin1) = decode_raw(raw.to_vec());
        assert!(latin1);
        assert_eq!(encode_raw(&text, latin1), raw, "lossless without filtering");
        let kept = filter_raw_diff(&text, &["latin.txt".to_string()]);
        let bytes = encode_raw(&kept, latin1);
        assert!(bytes.starts_with(b"diff --git a/latin.txt"));
        assert!(
            bytes.windows(6).any(|w| w == b"caf\xe9s\r"),
            "file bytes kept exactly"
        );
        assert!(!bytes.windows(9).any(|w| w == b"other.txt"));
        // Display/parse text is valid UTF-8 with a replacement character.
        let shown = display_raw(kept, latin1);
        let files = parse(&shown);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].new_path, "latin.txt");
        // UTF-8 bodies pass through untouched.
        let (utf8, flag) = decode_raw("é".as_bytes().to_vec());
        assert!(!flag && utf8 == "é");
    }

    fn file(old: &str, new: &str) -> DiffFile {
        crate::diff::parser::parse(&format!("--- a/{old}\n+++ b/{new}\n@@ -0,0 +1 @@\n+line\n"))
            .into_iter()
            .next()
            .expect("one file")
    }

    #[test]
    fn parse_selectors_indices_and_ranges() {
        let sels = parse_file_selectors(&["3".into(), "1-5".into()]).unwrap();
        assert_eq!(
            sels,
            vec![FileSelector::Index(3), FileSelector::Range(1, 5)]
        );
    }

    #[test]
    fn parse_selectors_globs_pass_through() {
        let sels = parse_file_selectors(&["src/api/*.rs".into()]).unwrap();
        assert_eq!(sels, vec![FileSelector::Glob("src/api/*.rs".into())]);
    }

    #[test]
    fn parse_selectors_invalid_numeric_tokens_are_errors() {
        assert!(parse_file_selectors(&["10-2".into()]).is_err());
        assert!(parse_file_selectors(&["0".into()]).is_err());
        assert!(parse_file_selectors(&["999999999999999999999999".into()]).is_err());
        // A non-numeric token containing a dash is still a valid glob.
        assert_eq!(
            parse_file_selectors(&["src/foo-bar.rs".into()]).unwrap(),
            vec![FileSelector::Glob("src/foo-bar.rs".into())]
        );
    }

    #[test]
    fn select_by_index_matches_original_numbering() {
        let files = [file("a", "a"), file("b", "b"), file("c", "c")];
        let picked = select_files(&files, &parse_file_selectors(&["2".into()]).unwrap());
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].new_path, "b");
    }

    #[test]
    fn select_by_range_keeps_order() {
        let files = [
            file("a", "a"),
            file("b", "b"),
            file("c", "c"),
            file("d", "d"),
        ];
        let picked = select_files(&files, &parse_file_selectors(&["1-3".into()]).unwrap());
        assert_eq!(picked.len(), 3);
        assert_eq!(picked[0].new_path, "a");
        assert_eq!(picked[2].new_path, "c");
    }

    #[test]
    fn select_no_match_yields_empty() {
        let files = [file("a", "a")];
        let picked = select_files(&files, &parse_file_selectors(&["9".into()]).unwrap());
        assert!(picked.is_empty());
    }

    /// Four files covering what a rebuild from parsed data used to lose.
    const MIXED: &str = "\
diff --git a/crlf.txt b/crlf.txt
index 1111111..2222222 100644
--- a/crlf.txt
+++ b/crlf.txt
@@ -1,2 +1,2 @@
 keep\r
-old\r
+new\r
diff --git a/empty.sh b/empty.sh
new file mode 100755
index 0000000..e69de29
diff --git a/run.sh b/run.sh
old mode 100644
new mode 100755
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index e69de29..0000000
";

    fn sections() -> Vec<&'static str> {
        parser::split_raw_files(MIXED)
    }

    fn pick(selectors: &[&str]) -> Option<String> {
        let selectors: Vec<String> = selectors.iter().map(|s| s.to_string()).collect();
        select_raw_files(MIXED, &parse_file_selectors(&selectors).unwrap())
    }

    #[test]
    fn select_raw_files_returns_original_text_verbatim() {
        let all = sections();
        assert_eq!(all.len(), 4);
        for (i, expected) in all.iter().enumerate() {
            assert_eq!(
                pick(&[&(i + 1).to_string()]).as_deref(),
                Some(*expected),
                "file {}",
                i + 1
            );
        }
        // Ranges keep file order and concatenate verbatim.
        assert_eq!(pick(&["2-3"]).unwrap(), format!("{}{}", all[1], all[2]));
    }

    #[test]
    fn select_raw_files_keeps_crlf_content() {
        let picked = pick(&["1"]).unwrap();
        assert!(picked.contains("-old\r\n+new\r\n"), "{picked:?}");
        assert!(picked.contains("index 1111111..2222222 100644\n"));
        let files = parse(&picked);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].additions, 1);
    }

    #[test]
    fn select_raw_files_keeps_empty_added_file_text_not_binary() {
        let picked = pick(&["2"]).unwrap();
        // Mode and index lines survive, so the file is still an empty text
        // file rather than a binary change.
        assert!(picked.contains("new file mode 100755\n"));
        assert!(picked.contains("index 0000000..e69de29\n"));
        let files = parse(&picked);
        assert_eq!(files[0].status, FileStatus::Added);
        assert!(!files[0].binary, "empty added file must stay text");
    }

    #[test]
    fn select_raw_files_keeps_mode_only_change_not_binary() {
        let picked = pick(&["3"]).unwrap();
        assert!(picked.contains("old mode 100644\nnew mode 100755\n"));
        let files = parse(&picked);
        assert_eq!(files[0].status, FileStatus::Modified);
        assert!(!files[0].binary, "mode-only change must stay text");
    }

    #[test]
    fn select_raw_files_keeps_empty_deleted_file_not_binary() {
        let files = parse(&pick(&["4"]).unwrap());
        assert_eq!(files[0].status, FileStatus::Deleted);
        assert_eq!(files[0].old_path, "gone.txt");
        assert_eq!(files[0].new_path, "");
        assert!(!files[0].binary);
    }

    #[test]
    fn select_raw_files_by_glob_and_pathspec_filter_compose() {
        let picked = pick(&["*.sh"]).unwrap();
        assert_eq!(
            picked,
            format!("{}{}", sections()[1], sections()[2]),
            "glob selects both shell files, in original order"
        );
        // A later `--` pathspec narrows the verbatim text further.
        let narrowed = filter_raw_diff(&picked, &["run.sh".into()]);
        assert_eq!(narrowed, sections()[2]);
    }

    #[test]
    fn select_raw_files_no_match_is_empty_and_non_diff_is_none() {
        assert_eq!(pick(&["9"]).as_deref(), Some(""));
        assert_eq!(select_raw_files("", &[]), None);
        assert_eq!(select_raw_files("just some text\n", &[]), None);
    }

    #[test]
    fn select_raw_files_handles_plain_unified_diff_without_git_header() {
        let raw = "--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n-a\n+b\n";
        let sels = parse_file_selectors(&["1".into()]).unwrap();
        assert_eq!(select_raw_files(raw, &sels).as_deref(), Some(raw));
    }

    #[test]
    fn selector_globs_match_either_side_of_a_rename_and_skip_empty_sides() {
        let raw = "diff --git a/old.rs b/new.rs\nsimilarity index 100%\nrename from old.rs\nrename to new.rs\n";
        for glob in ["old.rs", "new.rs"] {
            let sels = parse_file_selectors(&[glob.into()]).unwrap();
            assert!(!select_raw_files(raw, &sels).unwrap().is_empty(), "{glob}");
        }
        // An added file's old side is empty and never matches; its new side does.
        let added = parse("diff --git a/n b/n\nnew file mode 100644\nindex 0000000..e69de29\n");
        assert_eq!(added[0].old_path, "");
        assert_eq!(filter_files(added.clone(), &[".".into()]).len(), 1);
        assert_eq!(filter_files(added, &["zzz".into()]).len(), 0);
    }

    #[test]
    fn parse_selectors_reject_pathspec_magic() {
        let err = parse_file_selectors(&[":!src/gen".into()]).unwrap_err();
        assert!(matches!(err, crate::error::BitbucketError::Usage(_)));
    }

    #[test]
    fn filter_files_supports_exclude_magic() {
        let raw = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1 +1 @@\n-a\n+b\n";
        let kept = filter_files(parse(raw), &[":(exclude)*.md".into()]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].new_path, "src/a.rs");
        let text = filter_raw_diff(raw, &[":!*.md".into()]);
        assert!(text.contains("src/a.rs") && !text.contains("README.md"));
    }
}

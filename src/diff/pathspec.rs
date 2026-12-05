//! Pathspec matching for `bbr pr diff -- PATH…` filters.
//!
//! Supported magic is limited to exclusion (`:(exclude)PAT`, `:!PAT`,
//! `:^PAT`); any other leading `:` form is rejected by [`validate`] rather
//! than silently matched as a literal file name.

use crate::error::{BitbucketError, Result};

/// A classified pathspec: include pattern or exclude pattern.
enum Spec<'a> {
    Include(&'a str),
    Exclude(&'a str),
}

/// Split exclusion magic off a pathspec.
///
/// Returns `Err(reason)` for any other `:` magic (`:(top)`, `:(glob)`,
/// `:/`, …), which this matcher does not implement.
fn classify(spec: &str) -> std::result::Result<Spec<'_>, String> {
    if let Some(rest) = spec.strip_prefix(":(") {
        let Some((magic, pattern)) = rest.split_once(')') else {
            return Err(format!("unterminated pathspec magic in {spec:?}"));
        };
        if magic.split(',').all(|word| word.trim() == "exclude") {
            return Ok(Spec::Exclude(pattern));
        }
        return Err(format!(
            "unsupported pathspec magic {:?} in {spec:?}; only exclude (`:(exclude)`, `:!`, `:^`) is supported",
            format!(":({magic})")
        ));
    }
    if let Some(pattern) = spec.strip_prefix(":!").or_else(|| spec.strip_prefix(":^")) {
        return Ok(Spec::Exclude(pattern));
    }
    if spec.starts_with(':') {
        return Err(format!(
            "unsupported pathspec magic in {spec:?}; only exclude (`:(exclude)`, `:!`, `:^`) is supported"
        ));
    }
    Ok(Spec::Include(spec))
}

/// Reject pathspecs that use magic this matcher does not implement, so a
/// typo such as `:(top)src` is a usage error instead of an empty diff.
pub fn validate(pathspecs: &[String]) -> Result<()> {
    for spec in pathspecs {
        classify(spec).map_err(BitbucketError::Usage)?;
    }
    Ok(())
}

/// Return true if `path` matches the pathspecs.
/// Empty `pathspecs` matches everything.
pub fn matches_any(pathspecs: &[String], path: &str) -> bool {
    matches_file(pathspecs, path, "")
}

/// Return true if a file whose old/new paths are given is selected by the
/// pathspecs. An empty side (the missing side of an added/deleted file) never
/// matches.
///
/// Include patterns are OR-ed: a file is selected when either of its paths
/// matches one. Exclude patterns (`:!PAT`) remove a file when either of its
/// paths matches. With only exclude patterns, everything else is selected.
/// Empty `pathspecs` matches everything.
pub fn matches_file(pathspecs: &[String], old_path: &str, new_path: &str) -> bool {
    if pathspecs.is_empty() {
        return true;
    }
    let sides: Vec<&str> = [old_path, new_path]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect();
    if sides.is_empty() {
        return false;
    }
    let mut has_include = false;
    let mut included = false;
    for spec in pathspecs {
        // Unsupported magic is rejected up front by `validate`; match it
        // literally here so library callers never panic.
        let (pattern, exclude) = match classify(spec) {
            Ok(Spec::Include(p)) => (p, false),
            Ok(Spec::Exclude(p)) => (p, true),
            Err(_) => (spec.as_str(), false),
        };
        let hit = sides.iter().any(|path| matches_one(pattern, path));
        if exclude {
            if hit {
                return false;
            }
        } else {
            has_include = true;
            included |= hit;
        }
    }
    included || !has_include
}

/// Match a single pathspec against a repo-relative path.
///
/// Supported forms:
/// - everything: `.`, `./` or an empty string
/// - exact: `src/foo.rs`
/// - directory prefix: `src/` or `src`
/// - basename: `foo.rs` matches `src/foo.rs`
/// - wildcards: `*` (any run) and `?` (one char), including across `/`
/// - `**/`: zero or more directories (`src/**/x.rs` matches `src/x.rs`)
pub fn matches_one(spec: &str, path: &str) -> bool {
    let spec = normalize(spec);
    let path = normalize(path);
    if spec.is_empty() || spec == "." {
        return !path.is_empty();
    }
    if spec.contains('*') || spec.contains('?') {
        return wildcard_match(&spec, &path);
    }
    if path == spec {
        return true;
    }
    // Directory prefix: "src" or "src/" → "src/…"
    let dir = spec.trim_end_matches('/');
    if let Some(rest) = path.strip_prefix(dir) {
        if rest.is_empty() || rest.starts_with('/') {
            return true;
        }
    }
    // Basename / suffix: "foo.rs" → "…/foo.rs"
    if let Some(idx) = path.rfind('/') {
        if path[idx + 1..] == *spec {
            return true;
        }
    }
    false
}

fn normalize(s: &str) -> String {
    let s = s.trim().trim_start_matches("./");
    s.replace('\\', "/")
}

/// One element of a compiled wildcard pattern.
#[derive(Clone, Copy)]
enum Tok {
    Lit(char),
    /// `?`: exactly one character.
    One,
    /// `*`: any run of characters, `/` included.
    Star,
    /// `**/` as a whole path component: nothing, or any run ending in `/`.
    DirStar,
}

fn tokenize(pattern: &str) -> Vec<Tok> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut toks = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                let start = i;
                while i < chars.len() && chars[i] == '*' {
                    i += 1;
                }
                let component_start = start == 0 || chars[start - 1] == '/';
                if i - start >= 2 && component_start && chars.get(i) == Some(&'/') {
                    i += 1;
                    toks.push(Tok::DirStar);
                } else {
                    toks.push(Tok::Star);
                }
            }
            '?' => {
                toks.push(Tok::One);
                i += 1;
            }
            c => {
                toks.push(Tok::Lit(c));
                i += 1;
            }
        }
    }
    toks
}

/// Glob match: `*` = any chars, `?` = one char, `**/` = zero or more
/// directories. No brace expansion or character classes.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let toks = tokenize(pattern);
    let text: Vec<char> = text.chars().collect();
    let n = text.len();
    // `next[j]`: does toks[i + 1..] match text[j..]? Rebuilt per token, from
    // the end of the pattern backwards: O(pattern × text) time, O(text) space.
    let mut next = vec![false; n + 1];
    next[n] = true;
    for tok in toks.iter().rev() {
        let mut cur = vec![false; n + 1];
        for j in (0..=n).rev() {
            cur[j] = match *tok {
                Tok::Lit(c) => j < n && text[j] == c && next[j + 1],
                Tok::One => j < n && next[j + 1],
                Tok::Star => next[j] || (j < n && cur[j + 1]),
                Tok::DirStar => {
                    next[j] || (j < n && ((text[j] == '/' && next[j + 1]) || cur[j + 1]))
                }
            };
        }
        next = cur;
    }
    next[0]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn specs(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn exact_and_prefix() {
        assert!(matches_one("src/foo.rs", "src/foo.rs"));
        assert!(matches_one("src/", "src/foo.rs"));
        assert!(matches_one("src", "src/foo.rs"));
        assert!(!matches_one("src", "src2/foo.rs"));
    }

    #[test]
    fn basename() {
        assert!(matches_one("foo.rs", "src/foo.rs"));
        assert!(!matches_one("foo.rs", "src/bar.rs"));
    }

    #[test]
    fn wildcards() {
        assert!(matches_one("src/*.rs", "src/foo.rs"));
        assert!(matches_one("*foo.rs", "a/b/foo.rs"));
        assert!(matches_one("src/f?o.rs", "src/foo.rs"));
        assert!(!matches_one("src/*.rs", "src/foo.toml"));
    }

    #[test]
    fn matches_any_or() {
        let specs = vec!["a.rs".into(), "b.rs".into()];
        assert!(matches_any(&specs, "lib/a.rs"));
        assert!(!matches_any(&specs, "lib/c.rs"));
        assert!(matches_any(&[], "anything"));
    }

    #[test]
    fn dot_and_empty_match_everything() {
        for spec in [".", "./", "", "  "] {
            assert!(matches_one(spec, "src/foo.rs"), "{spec:?}");
            assert!(matches_one(spec, "top.rs"), "{spec:?}");
        }
        assert!(matches_any(&specs(&["."]), "a/b/c.rs"));
        assert!(matches_any(&specs(&[""]), "a/b/c.rs"));
        // The missing side of an added/deleted file is never a match.
        assert!(!matches_any(&specs(&["."]), ""));
    }

    #[test]
    fn double_star_slash_matches_zero_or_more_directories() {
        assert!(matches_one("src/**/x.rs", "src/x.rs"));
        assert!(matches_one("src/**/x.rs", "src/a/x.rs"));
        assert!(matches_one("src/**/x.rs", "src/a/b/x.rs"));
        assert!(!matches_one("src/**/x.rs", "src/a/y.rs"));
        assert!(!matches_one("src/**/x.rs", "lib/x.rs"));
        assert!(matches_one("**/x.rs", "x.rs"));
        assert!(matches_one("**/x.rs", "a/b/x.rs"));
        assert!(matches_one("**/test/**/*.rs", "test/a.rs"));
        assert!(matches_one("**/test/**/*.rs", "crate/test/deep/a.rs"));
        // `**` that is not a whole component behaves like a plain `*`.
        assert!(matches_one("src/a**b.rs", "src/a/long/b.rs"));
        assert!(!matches_one("src/a**/b.rs", "src/ab.rs"));
    }

    #[test]
    fn exclude_magic_removes_matches() {
        let s = specs(&["src/", ":!src/gen"]);
        assert!(matches_file(&s, "src/a.rs", "src/a.rs"));
        assert!(!matches_file(&s, "src/gen/b.rs", "src/gen/b.rs"));
        assert!(!matches_file(&s, "lib/c.rs", "lib/c.rs"));

        for form in [":(exclude)*.md", ":!*.md", ":^*.md"] {
            let s = specs(&[form]);
            // Exclude-only keeps everything else.
            assert!(matches_any(&s, "src/a.rs"), "{form}");
            assert!(!matches_any(&s, "README.md"), "{form}");
        }
    }

    #[test]
    fn exclude_applies_to_either_side_of_a_rename() {
        let s = specs(&[":!old.rs"]);
        assert!(!matches_file(&s, "old.rs", "new.rs"));
        assert!(matches_file(&s, "a.rs", "b.rs"));
        // Added file: only the new side exists.
        assert!(matches_file(&s, "", "new.rs"));
    }

    #[test]
    fn validate_rejects_unsupported_magic() {
        assert!(validate(&specs(&["src/", ":!x", ":(exclude)y", ":^z"])).is_ok());
        for bad in [":(top)src", ":/src", ":(glob)*.rs", ":", ":(exclude"] {
            let err = validate(&specs(&[bad])).unwrap_err();
            assert!(matches!(err, BitbucketError::Usage(_)), "{bad}: {err:?}");
        }
    }
}

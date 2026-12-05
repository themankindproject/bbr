//! `bbr search` — code search across a workspace.
//!
//! Uses `POST /workspaces/{workspace}/codesearch`, the replacement for the
//! removed `GET /workspaces/{workspace}/search/code`. The request is a JSON
//! body (search term, optional filters, page size); paging is cursor based
//! (`request_id` + `pagination.next_cursor`).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::BitbucketClient;
use crate::cli::GlobalArgs;
use crate::commands::{client, make_formatter, make_spinner, resolve_workspace, SpinnerGuard};
use crate::error::{BitbucketError, Result};

/// Largest `config.max_results` the endpoint accepts per request.
const MAX_RESULTS_PER_PAGE: usize = 100;

/// Longest `query.search_term` the endpoint accepts.
const MAX_SEARCH_TERM_CHARS: usize = 1024;

#[derive(Debug, Serialize)]
pub struct SearchOut {
    pub query: String,
    pub results: Vec<SearchResult>,
    /// Server-reported (approximate) match count from the first page, never
    /// less than the number of results returned.
    pub total: u64,
}

#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub file: String,
    /// One entry per matched line: `path:line  text`.
    pub content_matches: Vec<String>,
    /// Repository name, when the response lets us attribute the file to one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Link to the file on Bitbucket, when provided.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// One page of the `codesearch` response (only the documented fields).
#[derive(Debug, Default, Deserialize)]
pub(crate) struct CodeSearchPage {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) repositories: Vec<SearchRepository>,
    #[serde(default)]
    pub(crate) matched_files: Vec<MatchedFile>,
    #[serde(default)]
    pub(crate) pagination: Option<SearchPagination>,
    #[serde(default)]
    pub(crate) metadata: Option<SearchMetadata>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SearchRepository {
    #[serde(default)]
    pub(crate) url: Option<String>,
    #[serde(default)]
    pub(crate) name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SearchPagination {
    #[serde(default)]
    pub(crate) next_cursor: Option<String>,
    #[serde(default)]
    pub(crate) has_more: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SearchMetadata {
    #[serde(default)]
    pub(crate) total_count: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct MatchedFile {
    #[serde(default)]
    pub(crate) path: Option<String>,
    #[serde(default)]
    pub(crate) url: Option<String>,
    #[serde(default)]
    pub(crate) matched_chunks: Vec<MatchedChunk>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct MatchedChunk {
    #[serde(default)]
    pub(crate) source_code: Option<String>,
    #[serde(default)]
    pub(crate) line_range: Option<LineRange>,
    #[serde(default)]
    pub(crate) matched_line_numbers: Vec<u64>,
    /// `[line, start_column, end_column]` triples.
    #[serde(default)]
    pub(crate) matched_ranges: Vec<Vec<u64>>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct LineRange {
    #[serde(default)]
    pub(crate) start: Option<u64>,
}

/// Everything collected across pages.
#[derive(Debug, Default)]
pub(crate) struct SearchApiResponse {
    pub(crate) files: Vec<MatchedFile>,
    pub(crate) repositories: Vec<SearchRepository>,
    pub(crate) total: Option<u64>,
}

/// `repository` filter for `--repo`: a slug matches exactly, a pattern containing
/// `*` or `?` is sent as a wildcard.
fn repository_filter(repo: &str) -> Value {
    if repo.contains(['*', '?']) {
        json!({"attribute": "repository", "wildcard": repo})
    } else {
        json!({"attribute": "repository", "eq": repo})
    }
}

/// Build the request body for one page.
///
/// `continuation` is `(request_id, next_cursor)` from the previous page. The
/// search term and filters must be identical on every page.
fn search_request(
    query: &str,
    repo: Option<&str>,
    max_results: usize,
    continuation: Option<(&str, &str)>,
) -> Value {
    let mut search = json!({ "search_term": query });
    if let Some(repo) = repo {
        search["filters"] = repository_filter(repo);
    }
    let mut body = json!({
        "query": search,
        "config": { "max_results": max_results },
    });
    if let Some((request_id, cursor)) = continuation {
        body["request_id"] = json!(request_id);
        body["pagination"] = json!({ "next_cursor": cursor });
    }
    body
}

fn validate_query(query: &str) -> Result<()> {
    if query.trim().is_empty() {
        return Err(BitbucketError::Usage(
            "search query must not be blank".into(),
        ));
    }
    if query.chars().count() > MAX_SEARCH_TERM_CHARS {
        return Err(BitbucketError::Usage(format!(
            "search query is too long (max {MAX_SEARCH_TERM_CHARS} characters)"
        )));
    }
    Ok(())
}

impl BitbucketClient {
    /// `POST /workspaces/{workspace}/codesearch` — up to `limit` matched files,
    /// following the cursor across pages. `repo` restricts the search to one
    /// repository slug (or a `*`/`?` pattern).
    pub(crate) async fn search_code(
        &self,
        workspace: &str,
        query: &str,
        repo: Option<&str>,
        limit: u32,
    ) -> Result<SearchApiResponse> {
        let limit = limit as usize;
        let mut out = SearchApiResponse::default();
        if limit == 0 {
            return Ok(out);
        }
        let path = format!("/workspaces/{workspace}/codesearch");
        let mut continuation: Option<(String, String)> = None;
        let mut seen_cursors = HashSet::new();
        let mut first = true;
        loop {
            let remaining = limit - out.files.len();
            let body = search_request(
                query,
                repo,
                remaining.min(MAX_RESULTS_PER_PAGE),
                continuation
                    .as_ref()
                    .map(|(id, cursor)| (id.as_str(), cursor.as_str())),
            );
            let page: CodeSearchPage = self.post(&path, &body).await?;
            if first {
                // The count is approximate and only meaningful on page 1.
                out.total = page.metadata.as_ref().and_then(|m| m.total_count);
                first = false;
            }
            let returned = page.matched_files.len();
            out.files
                .extend(page.matched_files.into_iter().take(remaining));
            out.repositories.extend(page.repositories);
            if out.files.len() >= limit || returned == 0 {
                break;
            }
            let Some(next) = page
                .pagination
                .filter(|p| p.has_more)
                .and_then(|p| p.next_cursor)
            else {
                break;
            };
            let request_id = page
                .id
                .or_else(|| continuation.as_ref().map(|(id, _)| id.clone()));
            let Some(request_id) = request_id else {
                crate::log_warn!(
                    "code search response has more results but no id to continue from; \
                     returning the first {} results",
                    out.files.len()
                );
                break;
            };
            if !seen_cursors.insert(next.clone()) {
                return Err(BitbucketError::Other(
                    "pagination cycle detected; code search repeated a cursor".into(),
                ));
            }
            continuation = Some((request_id, next));
        }
        Ok(out)
    }
}

/// Explain the documented failure modes of the endpoint.
fn with_search_hint(err: BitbucketError) -> BitbucketError {
    match err {
        BitbucketError::AuthFailed(msg) => BitbucketError::AuthFailed(format!(
            "{msg}\n  code search needs an Atlassian API token (or a workspace, project or \
             repository access token) with the read:repository:bitbucket and \
             read:workspace:bitbucket scopes, and the caller must be a workspace member; \
             app passwords and API keys are rejected with 403"
        )),
        BitbucketError::NotFound(msg) => BitbucketError::NotFound(format!(
            "{msg}\n  the workspace does not exist, or code search is not enabled for it"
        )),
        other => other,
    }
}

pub async fn run(g: &GlobalArgs, query: &str, repo_filter: Option<&str>, limit: u32) -> Result<()> {
    validate_query(query)?;
    let repo_filter = match repo_filter.map(str::trim) {
        Some("") => {
            return Err(BitbucketError::Usage("--repo must not be empty".into()));
        }
        other => other,
    };
    let workspace = resolve_workspace(g)?;
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message(format!("Searching for '{query}'..."));
    let api_resp = client
        .search_code(&workspace, query, repo_filter, limit)
        .await
        .map_err(with_search_hint)?;
    spinner.finish();

    let results: Vec<SearchResult> = api_resp
        .files
        .iter()
        .map(|file| to_result(file, &api_resp.repositories))
        .collect();
    let out = SearchOut {
        query: query.to_string(),
        total: api_resp.total.unwrap_or(0).max(results.len() as u64),
        results,
    };

    let human = render_search(&out);
    make_formatter(g).print(&out, &human)
}

fn to_result(file: &MatchedFile, repositories: &[SearchRepository]) -> SearchResult {
    let path = file.path.as_deref().unwrap_or("(unknown)").to_string();
    SearchResult {
        content_matches: content_matches(&path, file),
        repository: repository_name(file, repositories),
        url: file.url.clone(),
        file: path,
    }
}

/// Attribute a file to one of the repositories listed in the response: the
/// repository whose URL prefixes the file URL, or the only repository listed.
fn repository_name(file: &MatchedFile, repositories: &[SearchRepository]) -> Option<String> {
    let by_url = file.url.as_deref().and_then(|url| {
        repositories
            .iter()
            .filter(|r| r.name.is_some())
            .filter(|r| {
                r.url.as_deref().is_some_and(|base| {
                    let base = base.trim_end_matches('/');
                    url.strip_prefix(base)
                        .is_some_and(|rest| rest.starts_with('/'))
                })
            })
            .max_by_key(|r| r.url.as_deref().map_or(0, str::len))
    });
    match (by_url, repositories) {
        (Some(repo), _) => repo.name.clone(),
        (None, [only]) => only.name.clone(),
        _ => None,
    }
}

/// `path:line  text` for every matched line of a file, ordered and
/// de-duplicated across overlapping chunks.
fn content_matches(path: &str, file: &MatchedFile) -> Vec<String> {
    let mut numbered: BTreeMap<u64, String> = BTreeMap::new();
    let mut unnumbered: Vec<String> = Vec::new();
    for chunk in &file.matched_chunks {
        for (line, text) in chunk_matches(chunk) {
            match line {
                Some(n) => {
                    numbered.entry(n).or_insert(text);
                }
                None => unnumbered.push(text),
            }
        }
    }
    numbered
        .into_iter()
        .map(|(n, text)| format!("{path}:{n}  {text}"))
        .chain(unnumbered.into_iter().map(|text| format!("{path}  {text}")))
        .collect()
}

/// The matched lines of one chunk with their file line numbers.
///
/// `source_code` holds the chunk's lines starting at `line_range.start`;
/// `matched_line_numbers` / `matched_ranges` say which of them contain the term
/// as a whole word. Both can be empty for a chunk that still matched, in which
/// case the first non-blank line stands in as the snippet.
fn chunk_matches(chunk: &MatchedChunk) -> Vec<(Option<u64>, String)> {
    let Some(source) = chunk.source_code.as_deref() else {
        return Vec::new();
    };
    let start = chunk.line_range.as_ref().and_then(|r| r.start);
    let lines: Vec<&str> = source.lines().collect();

    let matched: BTreeSet<u64> = chunk
        .matched_line_numbers
        .iter()
        .copied()
        .chain(
            chunk
                .matched_ranges
                .iter()
                .filter_map(|r| r.first().copied()),
        )
        .collect();

    let mut out = Vec::new();
    if let Some(start) = start {
        for n in matched {
            let Some(text) = n
                .checked_sub(start)
                .and_then(|idx| lines.get(idx as usize))
                .map(|l| l.trim_end())
                .filter(|l| !l.trim().is_empty())
            else {
                continue;
            };
            out.push((Some(n), text.to_string()));
        }
    }
    if out.is_empty() {
        if let Some((idx, text)) = lines.iter().enumerate().find(|(_, l)| !l.trim().is_empty()) {
            out.push((start.map(|s| s + idx as u64), text.trim_end().to_string()));
        }
    }
    out
}

fn render_search(out: &SearchOut) -> String {
    if out.results.is_empty() {
        return format!("No results for '{}'.", out.query);
    }
    let mut s = format!("{} result(s) for '{}'\n", out.total, out.query);
    for r in &out.results {
        let repo = r
            .repository
            .as_deref()
            .map(|name| format!("  ({name})"))
            .unwrap_or_default();
        let _ = std::fmt::Write::write_fmt(&mut s, format_args!("  {}{repo}\n", r.file));
        for m in &r.content_matches {
            let _ = std::fmt::Write::write_fmt(&mut s, format_args!("    {m}\n"));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(source: &str, start: u64, matched: &[u64]) -> MatchedChunk {
        MatchedChunk {
            source_code: Some(source.to_string()),
            line_range: Some(LineRange { start: Some(start) }),
            matched_line_numbers: matched.to_vec(),
            matched_ranges: Vec::new(),
        }
    }

    #[test]
    fn first_page_body_has_term_and_page_size_only() {
        let body = search_request("logr", None, 20, None);
        assert_eq!(
            body,
            json!({"query": {"search_term": "logr"}, "config": {"max_results": 20}})
        );
    }

    #[test]
    fn repo_scope_is_a_repository_filter() {
        let body = search_request("logr", Some("my-repo"), 50, None);
        assert_eq!(
            body["query"]["filters"],
            json!({"attribute": "repository", "eq": "my-repo"})
        );
        let body = search_request("logr", Some("svc-*"), 50, None);
        assert_eq!(
            body["query"]["filters"],
            json!({"attribute": "repository", "wildcard": "svc-*"})
        );
    }

    #[test]
    fn continuation_pages_carry_request_id_and_cursor() {
        let body = search_request("logr", Some("r"), 10, Some(("req-1", "cur-1")));
        assert_eq!(body["request_id"], "req-1");
        assert_eq!(body["pagination"], json!({"next_cursor": "cur-1"}));
        // Term and filters must be identical to the first page.
        assert_eq!(body["query"]["search_term"], "logr");
        assert_eq!(body["query"]["filters"]["eq"], "r");
    }

    #[test]
    fn blank_and_oversized_terms_are_usage_errors() {
        assert!(validate_query("  ").is_err());
        assert!(validate_query(&"x".repeat(MAX_SEARCH_TERM_CHARS + 1)).is_err());
        assert!(validate_query(&"x".repeat(MAX_SEARCH_TERM_CHARS)).is_ok());
        assert!(validate_query("TODO").is_ok());
    }

    #[test]
    fn snippets_use_matched_line_numbers_and_chunk_offsets() {
        let c = chunk("fn a() {}\n    let logr = 1;\nfn b() {}\n", 40, &[41]);
        assert_eq!(
            chunk_matches(&c),
            vec![(Some(41), "    let logr = 1;".to_string())]
        );
    }

    #[test]
    fn matched_ranges_also_mark_matched_lines() {
        let mut c = chunk("one\ntwo logr\nthree\n", 10, &[]);
        c.matched_ranges = vec![vec![11, 4, 8]];
        assert_eq!(chunk_matches(&c), vec![(Some(11), "two logr".to_string())]);
    }

    #[test]
    fn chunk_without_matched_lines_falls_back_to_its_first_line() {
        let c = chunk("\n  use logr;\nmore\n", 5, &[]);
        assert_eq!(
            chunk_matches(&c),
            vec![(Some(6), "  use logr;".to_string())]
        );
        let no_range = MatchedChunk {
            source_code: Some("alpha\n".into()),
            ..MatchedChunk::default()
        };
        assert_eq!(chunk_matches(&no_range), vec![(None, "alpha".to_string())]);
    }

    #[test]
    fn overlapping_chunks_are_deduplicated_and_ordered() {
        let file = MatchedFile {
            path: Some("src/a.rs".into()),
            url: None,
            matched_chunks: vec![
                chunk("b\nlogr two\n", 9, &[10]),
                chunk("logr one\nb\n", 3, &[3]),
                chunk("b\nlogr two\n", 9, &[10]),
            ],
        };
        assert_eq!(
            content_matches("src/a.rs", &file),
            vec![
                "src/a.rs:3  logr one".to_string(),
                "src/a.rs:10  logr two".to_string()
            ]
        );
    }

    #[test]
    fn documented_response_shape_parses_into_results() {
        let page: CodeSearchPage = serde_json::from_value(json!({
            "id": "550e8400-e29b-41d4-a716-446655440000",
            "pagination": {"next_cursor": "abc", "has_more": true},
            "metadata": {"total_count": 42},
            "repositories": [
                {"url": "https://bitbucket.org/ws/svc", "host": "bitbucket.org", "ns": "ws", "name": "svc"},
                {"url": "https://bitbucket.org/ws/svc-two", "host": "bitbucket.org", "ns": "ws", "name": "svc-two"}
            ],
            "matched_files": [{
                "path": "cmd/main.go",
                "name": "main.go",
                "language": null,
                "url": "https://bitbucket.org/ws/svc-two/src/abc123/cmd/main.go",
                "repositoryId": "r-2",
                "version": "abc123",
                "matched_chunks": [{
                    "source_code": "func main() {\n\tlogr.Info()\n}\n",
                    "line_range": {"start": 7, "end": 9},
                    "matched_line_numbers": [8],
                    "matched_ranges": [[8, 1, 5]]
                }]
            }]
        }))
        .unwrap();
        assert_eq!(page.metadata.unwrap().total_count, Some(42));
        assert!(page.pagination.as_ref().unwrap().has_more);
        let result = to_result(&page.matched_files[0], &page.repositories);
        assert_eq!(result.file, "cmd/main.go");
        // The longest matching repository URL wins over a shorter prefix.
        assert_eq!(result.repository.as_deref(), Some("svc-two"));
        assert_eq!(result.content_matches, vec!["cmd/main.go:8  \tlogr.Info()"]);
    }

    #[test]
    fn single_listed_repository_is_used_when_urls_do_not_match() {
        let file = MatchedFile {
            path: Some("a".into()),
            ..MatchedFile::default()
        };
        let one = [SearchRepository {
            url: None,
            name: Some("only".into()),
        }];
        assert_eq!(repository_name(&file, &one).as_deref(), Some("only"));
        assert_eq!(repository_name(&file, &[]), None);
    }

    #[test]
    fn search_errors_explain_token_requirements() {
        let msg = with_search_hint(BitbucketError::AuthFailed("HTTP 403".into())).to_string();
        assert!(msg.contains("app passwords"), "{msg}");
        assert!(msg.contains("read:workspace:bitbucket"), "{msg}");
        assert!(matches!(
            with_search_hint(BitbucketError::Other("x".into())),
            BitbucketError::Other(_)
        ));
    }

    #[test]
    fn render_lists_files_and_snippets() {
        let out = SearchOut {
            query: "logr".into(),
            total: 3,
            results: vec![SearchResult {
                file: "a.go".into(),
                content_matches: vec!["a.go:1  logr".into()],
                repository: Some("svc".into()),
                url: None,
            }],
        };
        let text = render_search(&out);
        assert!(text.contains("3 result(s) for 'logr'"));
        assert!(text.contains("a.go  (svc)"));
        assert!(text.contains("    a.go:1  logr"));
    }
}

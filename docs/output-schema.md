# `bbr` JSON output schema (v0.1)

All `bbr <cmd> --json` output is stable JSON, printed pretty to stdout. The
shape for each command is documented below. Field names are `snake_case` and
stable across v0.1.x (breaking changes are reserved for v0.2+).

## `bbr status --json`

```json
{
  "branch": "feat/x",
  "commit": "765d8bec",
  "pr": {
    "id": 467,
    "state": "OPEN",
    "title": "...",
    "source": "feat/x",
    "destination": "main",
    "url": "https://bitbucket.org/.../pull-requests/467",
    "author": "bravo1goingdark",
    "reviewers": [
      { "display_name": "bob", "approved": true, "state": "approved" }
    ]
  },
  "open_prs": [],
  "pipeline": {
    "uuid": "{abc-123}",
    "state": "SUCCESSFUL",
    "duration_seconds": 172,
    "branch": "test-ci",
    "commit": "4644ec4b",
    "steps": [
      { "name": "Run Tests", "state": "SUCCESSFUL", "duration_seconds": 172 }
    ]
  }
}
```

`pr` is the latest open PR for the branch (or `null`). `open_prs` lists all open PRs for the branch (includes `pr` when present). `pipeline` is `null` when absent.

## `bbr pr list --json`

```json
{
  "workspace": "sdadev",
  "slug": "bvrm",
  "state": "open",
  "pull_requests": [
    {
      "id": 467,
      "state": "OPEN",
      "title": "...",
      "source": "feat/x",
      "destination": "main",
      "author": "...",
      "url": "https://...",
      "updated_on": "2026-06-27T10:00:00Z"
    }
  ]
}
```

## `bbr pr view --json`

```json
{
  "id": 467,
  "state": "OPEN",
  "title": "...",
  "description": "...",
  "source": "feat/x",
  "destination": "main",
  "author": "...",
  "url": "https://...",
  "comment_count": 3,
  "task_count": 0,
  "close_source_branch": false
}
```

## `bbr pr create --json`

```json
{ "id": 468, "url": "https://...", "state": "OPEN" }
```

## `bbr pr comment --json`

```json
{ "pr_id": 467, "posted": true }
```

## `bbr pr comments --json`

```json
{
  "pr_id": 467,
  "comments": [
    {
      "id": 10,
      "body": "Looks good",
      "author": "Ash",
      "parent_id": null,
      "deleted": false,
      "created_on": "2026-06-27T10:00:00Z",
      "updated_on": "2026-06-27T10:00:00Z"
    }
  ]
}
```

## `bbr pr tasks --json`

```json
{
  "pr_id": 467,
  "tasks": [
    {
      "id": 20,
      "state": "UNRESOLVED",
      "body": "Update docs",
      "creator": "Ash",
      "assignee": "Sam",
      "created_on": "2026-06-27T10:00:00Z",
      "updated_on": "2026-06-27T10:00:00Z"
    }
  ]
}
```

## `bbr pr commits --json`

```json
{
  "pr_id": 467,
  "commits": [
    {
      "hash": "abc123",
      "message": "Fix bug",
      "author": "Dev <dev@example.com>",
      "date": "2026-06-27T10:00:00Z"
    }
  ]
}
```

## `bbr pr statuses --json`

```json
{
  "pr_id": 467,
  "statuses": [
    {
      "state": "SUCCESSFUL",
      "key": "lint",
      "name": "Lint",
      "url": "https://ci.example/lint",
      "description": "all good",
      "refname": "feat/x"
    }
  ]
}
```

## `bbr pr conflicts --json`

```json
{
  "pr_id": 467,
  "conflicts": [
    {
      "path": "src/lib.rs",
      "conflict_type": "content",
      "kind": null
    }
  ]
}
```

## `bbr pr request-changes --json`

```json
{ "id": 467, "changes_requested": true }
```

`bbr pr unrequest-changes --json` uses the same shape with
`"changes_requested": false`.

## `bbr ci status --json`

```json
{
  "branch": "feat/x",
  "pipeline": {
    "uuid": "{abc-123}",
    "build_number": 42,
    "state": "SUCCESSFUL",
    "duration_seconds": 172,
    "branch": "test-ci",
    "commit": "4644ec4b",
    "steps": [
      { "name": "Run Tests", "state": "SUCCESSFUL", "duration_seconds": 172 }
    ]
  }
}
```

## `bbr ci watch --json`

Emits a single JSON object when watching stops:

```json
{
  "uuid": "{abc-123}",
  "final_state": "SUCCESSFUL",
  "duration_seconds": 172,
  "success": true,
  "outcome": "completed"
}
```

`outcome` is `completed` (the pipeline finished), `paused` (halted at a manual
step; `final_state` is `PAUSED`), or `timed_out` (`--wait-timeout` elapsed;
`final_state` is the last observed state). `success` is `true` only for a
completed `SUCCESSFUL` pipeline. A completed pipeline that did not succeed
(`FAILED`, `ERROR`, `STOPPED`, `EXPIRED`) exits with code `5`; `paused` and
`timed_out` exit with code `1`. The `failing_step` and `failure_log` fields
appear when a completed pipeline did not succeed and `--logs` was not used.
`failure_log` contains the last portion of the failing step's log: at most the
last 64 KiB (fetched with `Range: bytes=-65536`; if the server ignores ranges
the whole log is downloaded but only its last 64 KiB is kept), cut to a line
boundary. A log shorter than 64 KiB is returned whole. Bytes that are not valid
UTF-8 appear as U+FFFD. The failing step is the first `FAILED`/`ERROR` step,
else the first `STOPPED` one.

## `bbr ci logs --json`

```json
{
  "pipeline_uuid": "abc-123",
  "step": "step-1",
  "step_name": "Run Tests",
  "log": "<log text>"
}
```

Step logs are arbitrary bytes. `log` is their UTF-8 decoding with invalid bytes
replaced by U+FFFD, so the document is always valid JSON; `--output FILE` writes
the exact bytes instead.

## `bbr ci rerun --json`

Same shape as `bbr ci trigger --json` (`{ "branch": ..., "pipeline": { ... } }`),
describing the **new** pipeline the re-run started (Bitbucket has no rerun
endpoint, so a re-run is a new pipeline on the original's ref and commit).

## `bbr deploy list --json` / `bbr deploy view --json`

`deploy list` prints an array of deployments; `deploy view` prints
`{ "deployment": { ... }, "pipeline_build", "commit_hash", "release_name", "release_url", "state_url" }`.
Each deployment object:

```json
{
  "uuid": "{d1}",
  "environment": "production",
  "state": "FAILED",
  "pipeline_build": 7,
  "commit_hash": "cafe1234abcd",
  "last_update": "2026-08-30T10:05:00.123456+00:00"
}
```

`state` is `IN_PROGRESS`, `UNDEPLOYED`, or, for a finished deployment, its
outcome `SUCCESSFUL` / `FAILED` / `STOPPED` (Bitbucket reports these as
`state.name = COMPLETED` with the outcome in `state.status`; a deployment that
reports no status stays `COMPLETED`). `last_update` is the full timestamp as
returned by the API (the text table shows only the date).

`deploy view --wait` prints this receipt with the state the wait ended in, then
exits `0` (ended without failing), `5` (`FAILED`/`STOPPED`) or `1` (still running
when `--wait-timeout` elapsed; `0` means no limit).

## `bbr auth setup --json`

Provide `--username` and either `--token-stdin` (recommended) or `--token`.
JSON mode never opens an interactive prompt. The success receipt contains no
secret and confirms only local storage, not successful authentication:

```json
{
  "saved": true,
  "username": "you@example.com",
  "path": "/home/user/.config/bbr/credentials.toml"
}
```

The path is platform-dependent. Use `bbr auth test` to validate the token.
Machine-readable schema: `bbr schema auth-setup`.

## `bbr auth status --json`

```json
{
  "authenticated": true,
  "username": "you@example.com",
  "credential_kind": "atlassian_api_token",
  "display_name": "Your Name",
  "account_id": "{...}",
  "source": "environment",
  "rate_limit_remaining": 950
}
```

`credential_kind` is `"atlassian_api_token"` or `null` when not authenticated.
`source` is `"environment"`, `"config-file"`, or `"none"`.
`rate_limit_remaining` is omitted until at least one API response has returned the header.

## `bbr doctor --json`

Emits a JSON array of check results. The command always exits 0 unless
`--strict` is passed and at least one check has status `fail`.

```json
[
  { "name": "git", "status": "ok", "detail": "git version 2.53.0" },
  { "name": "repo identity", "status": "ok", "detail": "ws/slug" },
  { "name": "credentials", "status": "fail", "detail": "none found — run `bbr auth setup` ..." },
  { "name": "creds permissions", "status": "warn", "detail": "no credentials file" },
  { "name": "pager tools", "status": "warn", "detail": "bat missing — ..." },
  { "name": "api reachable", "status": "fail", "detail": "HTTP 401: ..." },
  { "name": "rate limit", "status": "warn", "detail": "no rate-limit header seen yet" },
  { "name": "version", "status": "ok", "detail": "0.2.2 (latest)" }
]
```

`status` is one of `"ok" | "warn" | "fail"`. Check names are stable; new
checks may be added over time, so consume by name, not position.

## `bbr config path --json` / `bbr config show --json`

`config path` reports only the two file locations:

```json
{
  "config_path": "/home/user/.config/bbr/config.toml",
  "credentials_path": "/home/user/.config/bbr/credentials.toml"
}
```

`config show` adds the stored values. `workspace` and `username` are `null`
when not set (a default workspace can be stored before any login):

```json
{
  "config_path": "...",
  "credentials_path": "...",
  "workspace": "my-ws",
  "username": null,
  "has_token": false
}
```

## `bbr repo audit --json`

```json
{
  "workspace": "ws",
  "total_repos": 2,
  "repos": [
    {
      "slug": "api",
      "branch_restrictions_count": 4,
      "has_approval_requirement": true,
      "required_approvals": 2,
      "has_default_reviewers": true,
      "default_reviewer_count": 1,
      "issues": [{ "severity": "info", "message": "Branch deletion allowed" }]
    },
    {
      "slug": "locked-down",
      "branch_restrictions_count": null,
      "has_approval_requirement": null,
      "required_approvals": null,
      "has_default_reviewers": null,
      "default_reviewer_count": null,
      "issues": [{ "severity": "error", "message": "could not fetch branch restrictions: ..." }]
    }
  ],
  "summary": { "total_issues": 2, "errors": 1, "warnings": 0, "info": 1 }
}
```

The count and flag fields are `null` when the API call that supplies them
failed: unknown is never reported as zero or `false`, and no "none configured"
finding is raised for it. All repositories in the workspace are audited.

## Themes

Diff and syntax-highlight colors follow a background preset:

```sh
bbr config set ui.theme dark    # deep tints + base16-ocean.dark (default look)
bbr config set ui.theme light   # pale tints + InspiredGitHub palette
bbr config set ui.theme auto    # detect via COLORFGBG, fall back to dark
```

The setting lives in `config.toml` under `[ui]` and applies to the next run.

## `bbr repo info --json`

```json
{
  "workspace": "sdadev",
  "slug": "bvrm",
  "full_name": "sdadev/bvrm",
  "scm": "git",
  "private": true,
  "language": "Rust",
  "description": "...",
  "web_url": "https://bitbucket.org/sdadev/bvrm"
}
```

## `bbr repo tags --json`

```json
[
  {
    "name": "v1.0.0",
    "target": "abc123",
    "date": "2026-06-27T10:00:00Z"
  }
]
```

## `bbr repo create --json`

Same shape as `bbr repo info --json`. Repositories are created **private** unless
`--public` is passed, so `private` is `true` by default.

## `bbr search --json`

```json
{
  "query": "TODO",
  "total": 7,
  "results": [
    {
      "file": "src/lib.rs",
      "content_matches": ["src/lib.rs:42  // TODO: later"],
      "repository": "svc",
      "url": "https://bitbucket.org/ws/svc/src/abc123/src/lib.rs"
    }
  ]
}
```

`total` is the server's approximate match count from the first page (never less
than `results.length`); `results` is capped by `--limit`. `content_matches` has one
`path:line  text` entry per matched line, ordered by line. `repository` and `url`
are omitted when the API does not provide them.

## `bbr src cat --json`

```json
{ "path": "Cargo.toml", "git_ref": "main", "content": "[package]\n..." }
```

`content` is text: a file that is not valid UTF-8 fails with an error (use
`bbr src cat` without `--json` to get the exact bytes).

## `bbr workspace list --json`

```json
{
  "workspaces": [
    { "slug": "myteam", "name": "myteam", "uuid": "{...}", "administrator": true }
  ]
}
```

`name` is the workspace name when the API returns one, otherwise the slug.
`administrator` says whether you administer the workspace; `--role admin` lists
only those.

## `bbr update --json`

```json
{
  "current_version": "0.4.1",
  "latest_version": "v0.5.0",
  "up_to_date": true,
  "release_url": "https://github.com/themankindproject/bbr/releases/tag/v0.5.0",
  "install_hint": null,
  "installed": true,
  "install_path": "/home/user/.local/bin/bbr"
}
```

`bbr update --check` (or an already-current install) reports `installed: false` and
omits `install_path`; `up_to_date` is `false` with an `install_hint` when a newer
release exists. After a successful install `current_version` is the version that
was running, `latest_version` is what is now installed, and `installed` is `true`.

## `bbr issue`

Removed: Bitbucket Cloud shut down its issue tracker (UI and API) on 2026-08-20.
Every `bbr issue *` subcommand exits `1` without any request; with `--json` the
error object on stderr has `"kind": "generic"`.

## `bbr commit status set --json`

```json
{
  "commit": "abc123",
  "key": "lint",
  "state": "SUCCESSFUL",
  "name": "Lint",
  "url": "https://ci.example/lint",
  "description": "all good",
  "refname": "feat/x"
}
```

## `bbr pr diff --json`

```json
{
  "id": 467,
  "files": [
    {
      "status": "modified",
      "old_path": "src/main.rs",
      "new_path": "src/main.rs",
      "additions": 3,
      "deletions": 1,
      "hunks": [
        {
          "old_start": 42,
          "old_lines": 4,
          "new_start": 42,
          "new_lines": 6,
          "header": "fn foo()",
          "lines": [
            { "kind": "context",  "old_lineno": 42, "new_lineno": 42, "content": "fn foo() {" },
            { "kind": "deletion", "old_lineno": 43, "new_lineno": null, "content": "    bar()" },
            { "kind": "addition", "old_lineno": null, "new_lineno": 43, "content": "    baz()" },
            { "kind": "context",  "old_lineno": 44, "new_lineno": 44, "content": "}" }
          ]
        }
      ]
    },
    {
      "status": "added",
      "old_path": "",
      "new_path": "src/lib.rs",
      "additions": 5,
      "deletions": 0,
      "hunks": []
    },
    {
      "status": "modified",
      "old_path": "logo.png",
      "new_path": "logo.png",
      "binary": true,
      "hunks": []
    }
  ],
  "summary": {
    "files_changed": 3,
    "additions": 8,
    "deletions": 1
  }
}
```

`status` values: `"added"`, `"deleted"`, `"modified"`, `"renamed"`.  
`old_path` is `""` for `added` files and `new_path` is `""` for `deleted` files; for
`renamed` files they are the old and new names. A pure copy (`copy from`/`copy to`)
is reported as `added` (the source path is not kept; Bitbucket does not run copy
detection).  
`kind` values per line: `"context"`, `"addition"`, `"deletion"`.  
`old_lineno` is `null` for additions; `new_lineno` is `null` for deletions.  
`binary` is `true` for binary file changes (omitted when false). Bitbucket
sends no `Binary files … differ` marker, so a changed file with no hunks is
binary unless it is an empty file that was added or deleted, or a pure rename,
copy or mode-only change (no content change).  
`hunks` is empty for binary files or files with no parseable diff content.

`--raw` cannot be combined with `--json`: that is a usage error (exit `64`) with
the normal error object on stderr. `--json` takes precedence over
`--name-only` / `--name-status`: when `--json` is set the structured shape above
is always emitted. `--file` and `-- PATHSPEC` narrow `files` and `summary` before
output.

`--name-status` (human output, not JSON) prints one line per file:
`A<TAB>path`, `D<TAB>path`, `M<TAB>path`, and `R<TAB>old<TAB>new` for renames
(git adds a similarity score, `R100`; Bitbucket reports none).

## `bbr pr stack land --json`

Emits a result after landing starts, including partial failures:

```json
{
  "merged": [101],
  "failed": [
    { "pr_id": 102, "branch": "feature-2", "reason": "authentication failed: ..." }
  ]
}
```

A nonempty `failed` list produces a nonzero exit and the normal error object on
stderr. API failures preserve their mapped exit code; checkpoint failures exit
`1`. An ID can appear in both arrays if its remote merge succeeded but saving its
local checkpoint failed. Already-MERGED PRs reconciled on retry appear in `merged`
without a repeated merge request. When a merged PR's dependent PR cannot be
retargeted, the merged PR appears in both arrays and its `reason` names the
dependent PR; rerunning `land` resumes from there. Validation errors before landing starts emit
only the error on stderr. Local branch cleanup is best-effort with warnings and
does not change the confirmed remote merge outcome.

## `bbr pr stack abort --json`

```json
{
  "declined": [101],
  "branches_deleted": ["remote/feature-1", "local/feature-1"],
  "branches_kept": ["feature-2"]
}
```

`branches_kept` lists local branches that were left in place because HEAD does
not contain their commits (unmerged local work is never deleted); their PRs are
declined and their remote branches deleted, so the abort still completes.
Delete them with `git branch -D` once they are no longer needed.

A partial abort emits this receipt on stdout, exits nonzero, and reports the error
on stderr. `declined` includes previously-declined PRs reconciled during retry;
`branches_deleted` includes only branches deleted in this invocation (already
absent branches are not repeated). Entries remain pending until cleanup and the
local checkpoint succeed. API errors preserve their mapped exit codes, while
local Git/checkpoint failures use exit `1`. Validation failures before execution
emit only an error. The receipt alone does not imply the whole abort completed.

`pr stack rebase --json` likewise preserves its `{ "steps": [...] }` receipt
but now exits nonzero when a rebase or subsequent push fails. Step `status` is
`ok`, `conflict` (rebase failed; nothing was pushed), `error` (push failed), or
`skipped` (rebased locally but not pushed because an earlier push failed).

## `bbr batch * --json`

After confirmation, `merge-approved`, `rerun-failed`, and `cleanup-merged`
print `{ "succeeded": [...], "failed": [...] }` (each entry `{ id, description,
error }`). Any `failed` entry produces exit `1` and an error object on stderr;
the receipt on stdout is still complete. `merge-approved` re-checks each PR just
before merging, and a PR that no longer qualifies is listed under `failed` with
the reason in `error`.

## Exit codes

| Code | Meaning |
|------|---------|
| 0 | success |
| 1 | generic error |
| 2 | auth error |
| 3 | not found |
| 4 | rate limited |
| 5 | pipeline failed (`bbr ci watch`) or deployment failed (`bbr deploy view --wait`) |
| 64 | usage error (invalid flags/arguments — distinct from operation failures) |

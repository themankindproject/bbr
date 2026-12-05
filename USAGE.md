# bbr Usage Guide

> Complete reference for `bbr`, the Bitbucket Cloud CLI.

---

- [Quick Start](#quick-start)
- [Global Flags](#global-flags)
- [Commands](#commands)
  - [`bbr status`](#bbr-status)
  - [`bbr pr`](#bbr-pr)
  - [`bbr batch`](#bbr-batch)
  - [`bbr ci`](#bbr-ci)
  - [`bbr variable`](#bbr-variable)
  - [`bbr deploy-keys`](#bbr-deploy-keys)
  - [`bbr search`](#bbr-search)
  - [`bbr repo`](#bbr-repo)
  - [`bbr commit`](#bbr-commit)
  - [`bbr open`](#bbr-open)
  - [`bbr auth`](#bbr-auth)
  - [`bbr config`](#bbr-config)
  - [`bbr api`](#bbr-api)
  - [`bbr completion`](#bbr-completion)
  - [`bbr update`](#bbr-update)
  - [`bbr workspace`](#bbr-workspace)
- [Authentication](#authentication)
- [Exit Codes](#exit-codes)
- [JSON Schema](#json-schema)
- [Scripting Patterns](#scripting-patterns)
- [Error Handling](#error-handling)
- [Environment Variables](#environment-variables)

---

## Quick Start

```bash
export BITBUCKET_USERNAME="you@example.com"
export BITBUCKET_TOKEN="<api-token>"

bbr status                       # PR + CI for current branch
bbr pr list                      # open PRs
bbr pr create --title T --body B
bbr ci trigger                   # trigger a pipeline for current branch
bbr open pr                      # open current PR in browser

# Power features
bbr status --export slack        # Slack-ready standup snippet
bbr pr dashboard                 # workspace-wide PR dashboard
bbr batch merge-approved         # merge all approved PRs (--min-approvals, default 1)
bbr ci compare last 42           # compare latest vs build #42
bbr ci trigger --branch main     # trigger pipeline on main
bbr search "TODO:"               # code search across workspace
bbr repo audit                   # SOC2-readiness compliance check
bbr pr stack init my-stack       # start a stacked PR chain
bbr update                       # self-update to latest release
```

---

## Global Flags

These flags are available on **every** subcommand:

| Flag | Short | Description |
|------|-------|-------------|
| `--json` | | Emit stable JSON instead of human output |
| `--verbose` | `-v` | Increase verbosity (`-v` = debug, `-vv` = trace) |
| `--workspace <WS>` | | Override workspace inferred from git remote (env: `BB_WORKSPACE`) |
| `--slug <SLUG>` | | Override repo slug inferred from git remote (env: `BB_SLUG`) |
| `--api-base <URL>` | | Override the Bitbucket API base URL (env: `BITBUCKET_API_BASE`) |
| `--no-pager` | | Disable output paging (don't pipe through `less`). Paging uses `$PAGER` (default `less -F -R -X`); for any other pager `LESS=FRX` is set unless you set `LESS` yourself, so colors render. `bat` gets `--color=never` when color is off |
| `--quiet` | `-q` | Suppress spinners, log lines and the update notice (env: `BBR_QUIET`; `0`, `false`, `no`, `off` and an empty value mean not quiet) |
| `--color <WHEN>` | | Color output: `auto` (default), `always`, or `never`. `always` colors piped output and beats `NO_COLOR`; precedence is `--no-color` > `--color` > `CLICOLOR_FORCE` > `NO_COLOR` > `CLICOLOR=0` > TTY detection |
| `--no-color` | | Disable color (same as `--color never`; wins over `--color`) |
| `--no-unicode` | | Use ASCII instead of Unicode (for terminals without UTF-8 support) |
| `--timeout <SECS>` | | HTTP request timeout in seconds, 1–3600 (env: `BBR_TIMEOUT`, default: 30) |

---

## Commands

### `bbr status`

PR + CI overview for the current branch — the killer feature. Running `bbr` with no subcommand shows a workspace-level overview (current-branch PRs with reviewers/approvals, recent open PRs, recent CI).

When the branch has multiple open PRs, each is listed with its own reviewers and approval counts.

```bash
bbr                                 # overview (current branch + recent PRs/CI)
bbr status                          # full PR + CI view
bbr status --short                  # compact single-line
bbr status --watch [--interval N]   # live refresh every N seconds (default 5)
bbr status --json                   # machine-readable JSON
bbr status --export slack           # Slack mrkdwn standup snippet
bbr status --export markdown        # GitHub-flavored Markdown snippet
```

`--json` includes `pr` (latest open PR for the branch), `open_prs` (all open PRs for the branch), plus pipeline and commit statuses.
#### `--short`

One-line summary ideal for scripts and status bars:

```
sdadev/bvrm-backend  feat/av1-ffprobe-timeout  cedc6b27d5  #467 OPEN | SUCCESSFUL  7m 48s
```

#### `--watch`

Live-tail mode that refreshes the terminal every N seconds (Ctrl+C to stop):

```
bbr status --watch (refreshing every 5s — Ctrl+C to stop)

sdadev/bvrm-backend
feat/av1-ffprobe-timeout  cedc6b27d5

PR #467 — open
  feat/av1-ffprobe-timeout -> main
  Title: create frame_utils_1_2 with ffprobe-based AV1 detection
  Comments: 0  /  Tasks: 0

Pipeline
────────────────────────────────────
  [ok] SUCCESSFUL  (7m 48s)
  Branch: test-ci  /  Commit: 4644ec4b
  [ok] Run Tests           7m 48s
```

`--export` cannot be combined with `--watch` or `--short` (usage error, exit `64`); with `--json` the machine-readable shape is printed instead.

#### `--export slack`

Copies a Slack mrkdwn block ready to paste into a standup thread. Remote text (PR titles, branch names, author and reviewer names, step names) is escaped as Slack requires (`&` `<` `>` become `&amp;` `&lt;` `&gt;`), so a title such as `<!channel>` cannot ping a channel:

```
*Status for `feat/my-branch` (`myws/myrepo`)*
• PR #467 "Fix AV1 detection" — *OPEN*
  → main | by @alice | 2 comments, 0 tasks
  Reviewers: @bob (approved), @carol
• Pipeline — *SUCCESSFUL*
  Duration: 7m 48s
```

#### `--export markdown`

Produces GitHub-flavored Markdown for PR descriptions, wikis, or Notion:

```markdown
## Status for `feat/my-branch` (`myws/myrepo`)

### Pull Request
- **#467** "Fix AV1 detection" — OPEN → main (by @alice)
  - Comments: 2 | Tasks: 0
  - Reviewers: @bob ✅, @carol

### Pipeline
- **SUCCESSFUL** — Duration: 7m 48s
```

---

### `bbr pr`

Pull request operations.

#### `bbr pr list`

```bash
bbr pr list                                  # open PRs (default)
bbr pr list --state merged                   # merged PRs
bbr pr list --state all --limit 50           # all states, more results
bbr pr list --author "John"                  # filter by author display name
bbr pr list --reviewer "Jane"                # by display name/nickname (matched client-side)
bbr pr list --author "{account-uuid}"        # by account UUID or account id (filtered server-side)
bbr pr list --source-branch "feat/x"         # filter by source branch
bbr pr list --sort created_on --order asc    # sort by creation date, ascending
bbr pr list --json                           # JSON array
```

Sort fields: `created_on`, `updated_on` (default), `title`. Order: `desc` (default), `asc`.

Output: table with columns `ID  State  Title  Source  Destination  Author  URL`.

#### `bbr pr view`

```bash
bbr pr view                          # current branch's open PR
bbr pr view 467                      # by ID
bbr pr view --diff                   # append pretty diff to output
bbr pr view --diff --side-by-side    # side-by-side inline diff
bbr pr view --diff --context 5       # more context lines
bbr pr view --side-by-side           # implies --diff
bbr pr view --diff --no-word-diff    # full-line changes only
bbr pr view --diff --no-syntax       # disable syntect highlighting
bbr pr view --comments               # show comments inline
bbr pr view --json
```

#### `bbr pr create`

```bash
bbr pr create --title "Fix X" --body "Description"
bbr pr create --title "Fix X" --body-file pr.md
bbr pr create --title "Fix X" --body-stdin       # body from stdin
bbr pr create --title "Fix X" --draft            # create as draft PR
bbr pr create --title "Fix X" \
  --src feat/x --dst main                        # explicit branches
bbr pr create --title "Fix X" \
  --close-source-branch                          # auto-close source
bbr pr create --title "Fix X" \
  --reviewer "{uuid}" --reviewer "557058:..."    # account UUIDs or account ids (repeatable)
bbr pr create --title "Fix X" --push             # push branch first, then create
bbr pr create --title "Fix X" --push --force     # overwrite a diverged branch (force-with-lease)
```

Defaults: `--src` = current branch, `--dst` = repo default branch. `--force` requires `--push`.

#### `bbr pr update`

```bash
bbr pr update 467 --title "New title"
bbr pr update 467 --description "New description"
bbr pr update 467 --title "New" --description "New"
```

#### `bbr pr comment`

```bash
bbr pr comment 467 --body "Looks good!"
bbr pr comment 467 --body-file review.md
bbr pr comment 467 --reply-to 123 --body "Agreed"   # reply to a comment
bbr pr comment delete 467 1234                       # delete a comment (confirms on TTY)
bbr pr comment delete 467 1234 --yes                 # skip the confirmation prompt
```

#### `bbr pr approve / unapprove / decline / merge`

```bash
bbr pr approve 467                               # approve
bbr pr approve 467 --message "LGTM!"             # approve with comment
bbr pr unapprove 467                             # remove approval
bbr pr decline 467                               # decline (close without merging)
bbr pr merge 467                                 # merge with confirmation prompt
bbr pr merge 467 --close-source-branch           # close source branch after merge
bbr pr merge 467 --strategy squash               # merge strategy: merge_commit | squash | fast_forward
bbr pr merge 467 --message "closes #123"         # custom merge commit message
bbr pr merge 467 --yes                           # skip the confirmation prompt
bbr pr merge-check 467                           # can this PR merge? (conflicts/statuses/approvals)
bbr pr add-reviewer 467 "{uuid}"                 # account UUID or Atlassian account id
bbr pr remove-reviewer 467 alice
```

#### `bbr pr checkout`

Check out a PR's source branch locally:

```bash
bbr pr checkout 467
```

The branch is fetched and checked out under its own name, tracking
`origin/<branch>`. If the local branch already exists it is fast-forwarded to
the PR's tip; a branch with local commits that diverge is left as is (error).
A PR from a fork is checked out as `pr-<id>` so a fork branch that shares a
name with one of yours (say `main`) never moves your branch. `--json` returns
`{"id", "branch" (local), "source_branch"}`.

#### `bbr pr diff`

Print the diff for a PR. Default output is a rendered pretty diff with box-drawn
file headers, line numbers, word-level highlighting, syntect syntax highlighting,
and ANSI colors. Use `--raw` to pipe the unified diff through `bat`/`less` instead.

```bash
bbr pr diff 467                          # pretty diff (default)
bbr pr diff                              # open PR for the current branch
bbr pr diff 467 --raw                    # bypass pretty renderer, use bat/less
bbr pr diff 467 --context 5              # more context lines around changes
bbr pr diff 467 --side-by-side           # side-by-side view
bbr pr diff 467 --no-word-diff           # disable intra-line word highlighting
bbr pr diff 467 --no-syntax              # disable syntect syntax highlighting
bbr pr diff 467 --name-only              # paths only
bbr pr diff 467 --name-status            # status letter + path (tab-separated)
bbr pr diff 467 --file 3                 # one file, by its number in the file index
bbr pr diff 467 --file 1-4 --raw | git apply   # verbatim subset of the patch
bbr pr diff 467 -- src/main.rs           # filter to pathspec(s) after `--`
bbr pr diff 467 -- "src/*.rs"            # glob pathspecs supported
bbr pr diff 467 -- . ':!*.lock'          # everything except lock files
bbr pr diff 467 --json                   # structured JSON with file/hunk/line data
bbr pr diff 467 --no-color               # plain text, no ANSI
```

Selecting files:

- `--file` takes 1-based file-index numbers (`3`, `1-5`), pathspec globs, or a mix.
  Values are split on commas (`--file 1,4,docs/*`), so a glob cannot contain a
  comma; put such names after `--` instead. Pathspec magic (`:!`) is not accepted
  in `--file`.
- Pathspecs after `--`: `.` (or an empty string) matches everything; `*` and `?`
  also cross `/`; `**/` matches zero or more directories (`src/**/x.rs` matches
  `src/x.rs`). `:!PAT`, `:^PAT` and `:(exclude)PAT` exclude files; with only
  exclusions everything else is kept. Any other `:` magic (`:(top)`, `:/`, …) is a
  usage error (exit 64).
- `--raw` is byte-exact: `--file` and `--` filters cut whole files out of the
  server's text (CRLF content, `index`/mode lines and empty-file entries
  included), so the output can be piped to `git apply`.
- `--name-status` prints `A`, `D`, `M`, or `R<TAB>old<TAB>new` (renames; git adds a
  similarity score such as `R100`, which Bitbucket does not report). Pure copies are
  listed as `A`.
- `--side-by-side --wrap` continues over-wide lines on extra rows in each column;
  those rows carry syntax colours but no word-level highlight. Without `--wrap`
  they are truncated with `…`.
- Very long lines stay fast: word-level highlighting is skipped when either line of
  a pair is over 2 KB, and syntax highlighting for lines over 4 KB.

Output (pretty mode):

```
── ─ ~ src/main.rs ── modified ── [████░░░░] +2, -1 ────────
@@ -1,3 +1,4 @@
  1  1   │ fn hello() {
  2      - │     println!("goodbye");
     2 + │     println!("hello");
     3 + │     println!("world");
  3  4   │ }
 1 file changed, 2 insertions(+), 1 deletion(-) [████████████]
```

#### `bbr pr diffstat`

Show a per-file change summary (status, path, insertions, deletions).

```bash
bbr pr diffstat 467                            # by ID
bbr pr diffstat                                # current branch's open PR
bbr pr diffstat 467 --json                     # machine-readable API payload
```

#### `bbr pr patch`

Download the unified patch for a PR. Uses `bat` for syntax highlighting when available.

```bash
bbr pr patch 467                               # print to stdout (exact bytes when piped, e.g. | git am)
bbr pr patch 467 --output fix.patch            # write to file
bbr pr patch                                   # current branch's open PR
```

#### Review data subcommands

All default to the current branch's PR when ID is omitted.

```bash
bbr pr comments [<id>] [--limit 50]
bbr pr tasks [<id>] [--limit 50]
bbr pr commits [<id>] [--limit 50]
bbr pr statuses [<id>] [--limit 50]    # commit build statuses
bbr pr conflicts [<id>]                # merge conflict info
```

Change requests:

```bash
bbr pr request-changes 467
bbr pr unrequest-changes 467
```

#### `bbr pr dashboard`

Cross-workspace PR dashboard — shows all PRs awaiting your review, all your open PRs, and recent merged activity. Scans up to 15 most recently updated repos concurrently. Repo list is cached for 24 hours at `~/.config/bbr/cache/dashboard-repos-{workspace}.json`.

```bash
bbr pr dashboard                         # full workspace dashboard
bbr pr dashboard --repos 50              # limit to 50 repos scanned
bbr pr dashboard --filter "api"          # only repos matching "api" in name/slug
bbr pr dashboard --json                  # machine-readable JSON
```

Output sections:

```
● PR Dashboard — myworkspace (@alice)
────────────────────────────────────────────

Needs Your Review (2)
  PR #83   myrepo         "Add caching layer" → main  by @bob
  PR #101  payments-api   "Fix idempotency" → main    by @carol

Your Open PRs (1)
  PR #92   myrepo         "Refactor auth" → main  OPEN  1 approvals

Recent Activity
  merged  myrepo         PR #88 "Bump deps" by @alice
  merged  payments-api   PR #97 "Hotfix null" by @bob
```

#### `bbr pr stack`

Manage stacked PR chains — a sequence of dependent branches/PRs where each targets the one below it. State is stored in `.bbr/stack.toml` in the repo root.

```bash
# Initialise a new stack on current branch
bbr pr stack init my-stack

# Initialise on an explicit base branch
bbr pr stack init my-stack --base main

# Add a branch to the active stack (creates PR automatically)
bbr pr stack add feat/step-1
bbr pr stack add feat/step-2

# Switch which stack subsequent commands use (when you have more than one)
bbr pr stack use other-stack

# Show active stack status with live PR states
bbr pr stack list

# Rebase all branches bottom-up onto their parents
bbr pr stack rebase

# Rebase and immediately force-push (--force-with-lease)
bbr pr stack rebase --push

# Merge all PRs in the stack bottom-up (with confirmation)
bbr pr stack land
bbr pr stack land --strategy squash   # custom merge strategy
bbr pr stack land --yes               # skip confirmation

# Decline all PRs, delete the remote branches, and delete local branches
# already merged into HEAD (unmerged local branches are kept and listed)
bbr pr stack abort
bbr pr stack abort --yes              # skip confirmation
```

`stack list` output:

```
● Active stack: my-stack (base: main)
────────────────────────────────
  1. feat/step-1    PR #110  OPEN    → main
  2. feat/step-2    PR #111  OPEN    → feat/step-1
```

With multiple stacks, the list also shows all names with `*` on the active one, and a hint for `bbr pr stack use <name>`. New stacks from `init` become active automatically; aborting the active stack falls back to the first remaining stack.

Stack saves replace `.bbr/stack.toml` atomically rather than truncating it.
`init` refuses unreadable or malformed existing state; repair the file rather than
reinitializing over it. Legacy files without `active` use the first stack, but an
explicit active name that no longer exists is an error. Recover with
`bbr pr stack use <existing-name>` (inspect `.bbr/stack.toml` for names if needed).

`land` requires positive, unique PR IDs and literal branch names for every
entry before it starts. Each PR must still have the recorded source branch and
repository, and an OPEN PR must target the branch the stack expects; anything
else stops before a merge. OPEN can be merged, MERGED is reconciled without
another merge request, and other states stop the run.

Bitbucket does not move a pull request whose destination branch is deleted, so
`land` keeps a parent's branch while it merges it (`close_source_branch: false`),
retargets each open child PR to the branch the parent landed in, and only then
deletes the parent branch through the API. The saved stack records the new
parent. If a retarget fails, the parent branch is kept and the run stops; rerun
`land` to resume (the merged parent is reconciled, the child is retargeted and
landed). The top PR uses `close_source_branch: true`. Squash merges of stacked
parents can make a child's diff repeat the parent's changes; `land` warns when
`--strategy squash` is used on a stack. After each confirmed merge,
it saves the remaining entries before processing the next PR. The last checkpoint
removes only the completed stack; an empty `.bbr/stack.toml` is retained when no
stacks remain. Local cleanup uses safe deletion and warns if a branch is retained.

Partial failures emit the `{ "merged": [...], "failed": [...] }` result and exit
nonzero (API failures retain their normal exit codes). Checkpoint failures exit
`1`, name the already-merged PR, and stop before local cleanup or another merge.
Detected intervening config edits also stop the run without overwriting that edit.

`abort` validates branch names and positive, unique PR IDs before remote work.
It refuses the current branch, stack base branches, duplicate stack names, and
branches shared by or used as a parent in another stack. Each PR must match the recorded source branch and resolved repository;
only OPEN/DECLINED states are accepted. A failed or unconfirmed decline stops
before any branch deletion. Remote branches are deleted through the resolved
Bitbucket repository API, not an inferred Git `origin`. Local deletion is
non-forced and requires ancestry to HEAD even if a cached upstream ref contains
the branch: unmerged commits or other Git errors leave the entry pending.

Each fully cleaned entry is checkpointed before the next entry starts. Retry
reconciles already-declined PRs and absent branches. Partial aborts preserve the
`{ "declined": [...], "branches_deleted": [...] }` receipt and exit nonzero;
consult stderr and the remaining stack before retrying. `rebase` also returns a
nonzero exit on a rebase or push failure while preserving its step receipt.

`rebase` validates every branch and parent name first (revision syntax such as
`main@{1}` is rejected), rebases the whole chain locally, and only then
force-pushes with `--push`: a conflict part-way pushes nothing. If a push fails,
later branches are reported as `skipped` (rebased locally, not pushed). The
branch you started on is checked out again afterwards.

> **Note:** `rebase` and `land` require a clean working tree. Stack operations are
> **not transactional** across Bitbucket, Git, and the state file. Inspect remote
> state and `.bbr/stack.toml` before retrying after interruption: a remote merge can
> succeed before its local checkpoint. The retry checks MERGED state to avoid
> resubmitting that merge. Config-change checks are optimistic, not file locks;
> avoid concurrent stack writers. Remote deletion or decline can complete before
> a local failure; failed operations are not automatically rolled back. Branch
> recreation and concurrent local/remote edits remain races requiring review.

---

### `bbr batch`

Safe bulk operations with a **Plan/Apply** pattern — always shows a table of what will happen before executing. Supports `--dry-run` to stop after the plan, `--yes` to skip the confirmation prompt, and `--max <n>` to cap how many items are processed.

#### `bbr batch merge-approved`

Merge every open PR that has at least `--min-approvals` approvals (default 1;
the author's own approval does not count) and no outstanding "changes requested".

```bash
bbr batch merge-approved                         # current repo
bbr batch merge-approved --repo other-slug       # specific repo slug
bbr batch merge-approved --strategy squash       # merge strategy
bbr batch merge-approved --dry-run               # plan only, no changes
bbr batch merge-approved --yes                   # skip confirmation
bbr batch merge-approved --max 10                # process at most 10 PRs
bbr batch merge-approved --close-source-branch   # also close source branches after merge
bbr batch merge-approved --json                  # machine-readable plan/result
```

Source branches are never closed unless `--close-source-branch` is passed.
Draft PRs and PRs with changes requested are never planned. A PR whose merge is
accepted but not yet complete (a merge queue answers `202 Accepted`) is reported
as accepted, not merged. Just before each merge the PR is fetched again and
skipped (reported under `failed`) if it is no longer open, became a draft, lost
approvals below `--min-approvals`, had changes requested, or changed branches
since the plan was shown. All `batch` commands print their result receipt and
then exit `1` if any action failed, so `bbr batch ... && next-step` stops on a
partial failure.

Plan output:

```
Proposed Merge Plan:
  PR ID  Title                Source      Destination  Approvals
  ─────────────────────────────────────────────────────────────
  467    Fix AV1 detection    feat/av1    main         2
  472    Update deps          chore/deps  main         1
```

#### `bbr batch rerun-failed`

Rerun the latest failed pipeline per branch (deduplicates by branch, keeps only most recent).

```bash
bbr batch rerun-failed                           # all branches
bbr batch rerun-failed --branch "feat/x"         # single branch filter
bbr batch rerun-failed --repo other-slug
bbr batch rerun-failed --dry-run
bbr batch rerun-failed --yes
```

#### `bbr batch cleanup-merged-branches`

Delete merged branches. Protects `main`, `master`, `develop`, `production`, `release/*`, and `hotfix/*` automatically.

```bash
bbr batch cleanup-merged-branches               # local branches only
bbr batch cleanup-merged-branches --remote      # also delete remote branches
bbr batch cleanup-merged-branches --dry-run
bbr batch cleanup-merged-branches --yes
```

> **Note:** Local deletion uses `git branch -d` (safe delete). Remote deletion calls the Bitbucket API.

---

### `bbr ci`

Pipeline / CI operations.

#### `bbr ci list`

```bash
bbr ci list                          # latest pipelines for current branch
bbr ci list --branch main            # specific branch
bbr ci list --limit 20               # max results (default 10)
bbr ci list --no-steps               # skip per-pipeline step fetches (faster)
bbr ci list --json
```

Output: table with columns `#  State  Step  Duration`. Non-terminal pipelines include step rows; use `--no-steps` for a pipeline-only listing.

#### `bbr ci status`

```bash
bbr ci status                        # latest pipeline for current branch
bbr ci status --branch main
bbr ci status --json
```

#### `bbr ci steps`

Lists steps across every API page. Log/test selectors also search the complete
step list, so a failed or named step on a later page can be selected. The JSON
shape stays `{ "uuid": "...", "steps": [...] }`; pagination metadata is internal.

```bash
bbr ci steps                         # steps for latest pipeline (current branch)
bbr ci steps <uuid>                  # steps for a specific pipeline
bbr ci steps --json
```

Output: table with columns `Step  State  Duration`.

#### `bbr ci watch`

Live-tail a running pipeline until it completes, pauses at a manual step, or
`--wait-timeout` elapses.

```bash
bbr ci watch                         # current branch
bbr ci watch --branch main
bbr ci watch --logs                  # stream step logs in real-time while watching
bbr ci watch --interval 10           # poll interval in seconds (default 5)
bbr ci watch --wait-timeout 1800     # give up after 30 minutes (default and 0: no limit)
bbr ci watch --notify                # ring the terminal bell when the pipeline finishes
bbr ci watch --notify desktop        # OS desktop notification on finish
bbr ci watch --notify 'command=notify-send bbr "%m"'   # run a custom command (%m = message)
bbr ci watch --logs --line-numbers   # prefix streamed lines with line numbers
bbr ci watch --logs --from-offset 12345   # resume streaming from a byte offset
```

When `--logs` is active, step output is streamed with box-drawn headers as it arrives. Error and warning lines are highlighted (red/yellow) when colors are enabled; piped output is unchanged. If parallel steps stream at once, each line is tagged with its step name (`│ [build] …`) so interleaved output stays readable. The spinner shows the pipeline state, current step, and elapsed time. On failure without `--logs`, the failing step's log is searched for the first error line, which is shown with surrounding context (10 lines before, 30 after, plus a short tail); if nothing classifies as an error, the last 120 lines are shown instead. Only the last 64 KiB of that log is fetched (`Range: bytes=-65536`), so for a long log the excerpt says "first error (in the last 64 KiB of the log)" instead of giving a line number; a log shorter than that is read whole and reports the real line number. The failing step is the first `FAILED`/`ERROR` step, else the first `STOPPED` one. `--from-offset` resumes a dropped watch from a byte offset (the offset is the number of log bytes already streamed).

`--notify` takes an optional BACKEND: bare `--notify` (the default, equivalent to `--notify bell`) rings the terminal bell, `--notify desktop` posts an OS desktop notification, and `--notify command=<cmd>` runs a shell command (`sh -c`) in which `%m` stands for the notification message. Bell output goes to stderr (piping stays clean); the desktop and command backends are skipped under `--json`. When the wait runs out the message says the pipeline *timed out* rather than that it reached a state.

The message is never pasted into the shell text, because it contains remote names (branches, steps) that could otherwise inject commands. It is exported as `$BBR_NOTIFY_MESSAGE`, and each `%m` is rewritten into a reference to that variable that fits where it sits: unquoted `%m`, `"%m"` and `'%m'` all hand the command the message as one intact word. Write `\%m` for a literal `%m`. Inside `$(...)` or backticks use `"$BBR_NOTIFY_MESSAGE"` yourself. `command=` is not supported on Windows (it needs a POSIX `sh`); use `bell` or `desktop` there.

Because the value is optional, `--notify` followed by a word takes that word as the backend: `bbr ci tail --notify build` is an error (`invalid --notify value 'build'`). Write `--notify=<backend>`, or put `--notify` after the positional (`bbr ci tail build --notify`).

Streamed log lines, step transitions, and poll warnings go to **stderr** (also
when stderr is piped or `--quiet` hides the spinner); the final summary or
`--json` receipt goes to stdout. A failed step listing is reported as a warning
and retried rather than silently showing no output. Finished steps whose logs
have been fully read are not re-requested on later polls. Steps whose log file
does not exist yet — a pending step, or one that has not flushed its first
bytes (Bitbucket answers `404` for these) — are polled quietly instead of
warning on every tick; pending steps are not requested at all. A failed status poll is retried on the next tick, but a `404` (the pipeline is gone) or an auth failure ends the watch at once, and so do 10 failed polls in a row, so a watch without `--wait-timeout` cannot spin forever on a dead endpoint. Step logs are handled as raw bytes: bytes that are not valid UTF-8 are shown as `�` instead of stopping the stream, and a finished step's last line is printed even if it has no trailing newline. Lines are tagged with the step name (`│ [build] …`) only while two or more steps are actually running.

| Outcome | Exit | `outcome` (JSON) |
|---------|------|------------------|
| Completed `SUCCESSFUL` | `0` | `completed` |
| Completed `FAILED`, `ERROR`, `STOPPED`, or `EXPIRED` | `5` | `completed` |
| Paused at a manual step | `1` | `paused` |
| `--wait-timeout` reached | `1` | `timed_out` |

A paused or timed-out watch never reports success, so `bbr ci watch && deploy`
only proceeds after a green build.

#### `bbr ci tail`

Stream logs from a running (or just-finished) step in real time using HTTP Range requests.

```bash
bbr ci tail                          # first in-progress step, latest pipeline, current branch
bbr ci tail "Build & Test"           # by step name
bbr ci tail <step-uuid>              # by step UUID
bbr ci tail --pipeline <uuid>        # specific pipeline
bbr ci tail --branch main            # specific branch
bbr ci tail --interval 2             # poll every 2s (default 3)
bbr ci tail --follow                 # after the step ends, poll up to 3 more times for late log output
bbr ci tail --notify                 # ring the terminal bell when the step finishes
bbr ci tail --notify desktop         # OS desktop notification on finish
bbr ci tail --notify 'command=notify-send bbr "%m"'   # run a custom command (%m = message)
bbr ci tail build --notify           # a bare --notify goes after the positional (or write --notify=bell)
bbr ci tail --all                    # auto-advance to the next step when one finishes
bbr ci tail --line-numbers           # prefix streamed lines with line numbers
bbr ci tail --from-offset 12345      # resume streaming from a byte offset
```

Output: log text streamed to stdout with a header line (`==> StepName :: #42 :: uuid :: STATE`) and an exit summary showing elapsed time. Error and warning lines are highlighted (red/yellow) when colors are enabled. Terminal control sequences in log text are removed (color codes are kept) and carriage-return progress redraws show their final state; use `--json` (NDJSON events, one per complete line) for the raw lines, or `bbr ci logs --output FILE` for the exact log bytes. With `--all`, when the current step finishes and the pipeline is still running, tail automatically switches to the next step (preferring one already running, else the next pending one) and prints a fresh header. `--from-offset` resumes a dropped tail from a byte offset. Offsets are raw byte offsets: logs are not required to be UTF-8, and a stray byte is shown as `�` without stalling the stream. Once a step is finished its last line is printed even without a trailing newline. `--follow` polls at most 3 more times after the step ends, stopping at the first poll that brings nothing new. `--notify` works the same as on `ci watch` (see above).

#### `bbr ci trigger`

Trigger a new pipeline for a branch. Supports custom pipeline variables via `--var`.

```bash
bbr ci trigger                       # current branch
bbr ci trigger --branch main
bbr ci trigger --var DEPLOY_ENV=staging                # set a variable
bbr ci trigger --var DEPLOY_ENV=prod --var REGION=us-east-1  # multiple variables
bbr ci trigger --var SECRET_TOKEN=abc --secured SECRET_TOKEN  # encrypted variable
bbr ci trigger --branch main --var DEPLOY_ENV=staging --json
```

`--secured KEY` must name a `--var KEY=...` given on the same command; a key that matches no variable is a usage error (exit `64`) and nothing is triggered, so a typo cannot leave a secret unprotected. `ci trigger` starts the branch's default pipeline; it cannot select a custom pipeline or a commit (use the Bitbucket UI's *Run pipeline* for those).

#### `bbr ci rerun`

Rerun the latest pipeline for a branch. Confirms first; `--yes` skips the
prompt (required when stdin is not a terminal). Bitbucket has no "rerun"
endpoint, so this starts a *new* pipeline (the receipt shows the new build
number) on the same ref, commit and pipeline selector as the original;
variables from the original are not carried over.

```bash
bbr ci rerun                         # current branch
bbr ci rerun --branch main
bbr ci rerun --branch main --yes     # non-interactive
```

#### `bbr ci stop`

Stop a running pipeline. Confirms first; `--yes` skips the prompt.

```bash
bbr ci stop                          # latest running pipeline on current branch
bbr ci stop <uuid>                   # specific pipeline UUID
bbr ci stop --branch main
bbr ci stop --yes                    # non-interactive
```

#### `bbr ci tests`

Pipeline test reports from Bitbucket's test reporting API. Shows pass/fail/skip/error totals and individual test cases.

```bash
bbr ci tests                         # latest pipeline (current branch); first failed step, else last
bbr ci tests <uuid>                  # specific pipeline
bbr ci tests --step <step-uuid>      # specific step UUID or name
bbr ci tests --failed                # report for the first failing step (error if none failed)
bbr ci tests --latest                # report for the last step
bbr ci tests --limit 100             # max test cases (default 50)
bbr ci tests --json
```

Output:
```
Test report for Run Tests / {abc-123}
─────────────────────────────────────
  [ok]  [failed]  [skip]  [err]  Total
     38        2       1       0     41

Test cases:
  Status  │ Name                  │ Duration
  ────────┼───────────────────────┼─────────
  [ok]    │ test_foo              │ 1.23s
  [fail]  │ test_bar              │ 0.45s
  [skip]  │ test_baz              │ -
```

#### `bbr ci logs`

```bash
bbr ci logs                          # smart default: failed step, else latest
bbr ci logs --failed                 # require a failed step
bbr ci logs --latest                 # latest step from latest pipeline
bbr ci logs <uuid>                   # first step's log for a pipeline
bbr ci logs <uuid> --failed          # failed step for a pipeline
bbr ci logs <uuid> --step <step-uuid> # specific step UUID or name
bbr ci logs --output ./pipeline.log  # write log to file (not stdout)
```

`--step`, `--failed`, and `--latest` are mutually exclusive; passing more than
one is a usage error (exit `64`) rather than a silent precedence rule.

Logs are arbitrary bytes. `--output` writes them exactly as received; on the
terminal and in `--json` bytes that are not valid UTF-8 are shown as `�` (so
the JSON stays valid). With no selector the step is the first `FAILED`/`ERROR`
step, else the first `STOPPED` one, else the last step.

#### `bbr ci compare`

Compare two pipeline runs side by side. Resolves pipeline references flexibly: UUID, build number, or `last`/`latest` for the most recent run on the current branch.

```bash
bbr ci compare last 42               # latest vs build #42
bbr ci compare 42 57                 # build #42 vs build #57
bbr ci compare <uuid-a> <uuid-b>     # by UUID
bbr ci compare last last             # compare two copies of latest (edge case)
bbr ci compare 42 57 --json          # machine-readable deltas
```

Output:

```
Pipeline Comparison
  A: #42 (feat/av1) — [ok] — 7m 48s
  B: #57 (feat/av1) — [fail] — 9m 12s

Step Duration Deltas
  Step              A       B       Δ
  ──────────────────────────────────────────────────────
  Install           23s     25s     +2s
  Build             180s    220s    +40s  ←
  Run Tests         245s    307s    +62s

Test Results
              A         B
  Passed      38        35
  Failed      2         5
  New failures: test_timeout_handling, test_retry_logic
  Fixed:       test_connection_pool
```

The step with the largest absolute duration delta is highlighted with `←`. Steps are paired by name, and by order of appearance when a name repeats. If no test reports exist for either pipeline (the API answers `404`) the test section is omitted; any other failure fetching reports (rate limit, server error) is an error rather than a silently empty comparison. Failed tests are matched by name, falling back to the test key, and `failed`/`error` statuses are compared case-insensitively.

#### `bbr ci schedules`

Manage cron-based pipeline schedules.

```bash
bbr ci schedules list
bbr ci schedules create --cron "0 0 2 * * ? *" --branch main              # daily at 02:00 UTC
bbr ci schedules create --cron "0 30 9 ? * MON-FRI *" --branch main --pipeline "Nightly"
bbr ci schedules view <uuid>
bbr ci schedules update <uuid> --enabled false     # pause (or true to resume)
bbr ci schedules delete <uuid> [--yes]
bbr ci schedules executions <uuid>
```

`--cron` is a Quartz expression with **seven** fields (second, minute, hour, day-of-month, month, day-of-week, year), for example `0 0 12 * * ? *` for every day at 12:00 UTC; a classic five-field crontab line such as `0 2 * * *` is rejected as a usage error (exit `64`) before any request. Without `--pipeline` the schedule runs the branch's own pipeline definition (selector `branches`, pattern = the branch); `--pipeline NAME` selects the custom pipeline `NAME`.

A schedule can only be enabled or disabled after creation: `update` accepts just `--enabled`, rejects `--cron` (delete the schedule and create a new one instead) and rejects an update that changes nothing, both with exit `64`.

---

### `bbr variable`

Manage repository pipeline variables (alias of `bbr ci vars`).

```bash
bbr variable list
bbr variable set KEY value [--secured]
bbr variable delete KEY              # asks for confirmation
bbr variable delete KEY --yes        # non-interactive
```

`variable set` without a value (`--value` / `--stdin`) is a usage error (exit `64`); `variable delete` of a key that does not exist exits `3` (not found).

---

### `bbr deploy-keys`

Manage repository SSH deploy keys.

```bash
bbr deploy-keys list
bbr deploy-keys add --key "ssh-rsa AAAA..." --label "ci-runner"
bbr deploy-keys view <key_id>
bbr deploy-keys delete <key_id> [--yes]
```

`deploy-keys add` without a key (`--key` / `--stdin`) is a usage error (exit `64`).

---

### `bbr search`

Search code across all repos in the workspace with Bitbucket's code search
(`POST /workspaces/{workspace}/codesearch`; it replaced the removed
`search/code` endpoint). Only the workspace is needed, so it works outside a
repository (`--workspace`, `BB_WORKSPACE`, the active context, or the git remote).
Results follow the API's cursor across pages up to `--limit`, including limits
above 100. The JSON `total` (and human headline) is the server's approximate match
count from the first page (never less than the number of results returned). A
later-page failure aborts without partial output.

The query is a lexical search term (at most 1024 characters, not blank); the old
`repo:` / `lang:` qualifiers are not part of it. `--repo` scopes the search with a
repository filter and accepts a slug, or a `*`/`?` pattern such as `svc-*`.

```bash
bbr search "TODO:"                     # search for TODOs
bbr search "fn main" --limit 50        # max results (default 20)
bbr search "class Repository" --json   # machine-readable
bbr search "error" --repo my-service   # search within specific repo
bbr search "retry" --repo 'svc-*'      # repositories matching a pattern
```

Code search requires an Atlassian API token with the `read:repository:bitbucket`
and `read:workspace:bitbucket` scopes (or a workspace, project or repository access
token), and you must be a workspace member. App passwords and API keys are
rejected with `403`.

Output:
```
4 result(s) for 'TODO:'
  src/api/pr.rs  (bbr)
    src/api/pr.rs:142  // TODO: handle pagination
  src/commands/pr.rs  (bbr)
    src/commands/pr.rs:89  // TODO: extract helper
```

---

### `bbr src`

Read files and list directories in the remote repository without cloning.

```bash
bbr src cat Cargo.toml                       # file at the current branch
bbr src cat Cargo.toml --git-ref v1.2.0      # at a tag, branch, or commit hash
bbr src cat src/main.rs -r feature/login     # branch names with '/' work too
bbr src ls src/ --json                       # directory listing
```

A ref containing `/` is resolved to its commit through the branch (then tag)
API first, because the source endpoint takes the revision as a single path
segment. `src cat` prints the file's exact bytes when stdout is redirected
(`bbr src cat x > x`, binary files included); on a terminal, control sequences in
the file are removed. `--json` can only carry text, so it fails for a file that is
not valid UTF-8.

---

### `bbr issue` (removed)

Bitbucket Cloud removed its issue tracker (UI and API) on 2026-08-20. Every
`bbr issue *` subcommand now exits with code 1 and
`Bitbucket Cloud removed its issue tracker (UI and API) on 2026-08-20; track issues in Jira instead.`
without making any request. The command group is hidden from `--help`; use
[Jira](https://www.atlassian.com/software/jira) for issue tracking.

---

### `bbr repo`

Repository metadata.

```bash
bbr repo info                        # workspace, slug, language, url, etc.
bbr repo branches [--limit 50]       # remote branches, newest commit first (table)
bbr repo tags [--limit 50]           # remote tags, newest first (table)
bbr repo commits [--branch main] [--limit 50]  # commits (table)
```

All support `--json`.

`repo commits` lists the checked-out git branch by default (when the target is the
repository in the current checkout and HEAD is on a branch). With a detached HEAD, outside a
checkout, or for another repository selected with `--workspace`/`--slug`, it lists
commits from **all** branches; pass `--branch` to choose one.

#### `bbr repo permissions`

List user and group permissions for the repository:

```bash
bbr repo permissions                       # table of users and groups
bbr repo permissions --json                # machine-readable
```

#### `bbr repo default-reviewers`

```bash
bbr repo default-reviewers list
bbr repo default-reviewers add '{11111111-2222-3333-4444-555555555555}'   # account UUID
bbr repo default-reviewers add 557058:f58131cb-b67d-43c7-b30d-6b58d40bd077  # Atlassian account id
bbr repo default-reviewers remove '{11111111-2222-3333-4444-555555555555}'
```

Bitbucket no longer resolves usernames, so `add`/`remove` take an account UUID
(`{...}`, braces optional) or an Atlassian account id; a plain username is rejected
before any request.

Output:
```
● ws/repo
────────────────────
Type    Name              Permission
User    alice@example.com  admin
User    bob@example.com    write
Group   developers         write
```

#### `bbr repo create`

Create a new repository in the current workspace. Repositories are **private by
default**; pass `--public` to create a public one (`--private` is accepted and is
the default; the two flags cannot be combined). Only the workspace is needed
(`--workspace`, `BB_WORKSPACE`, the active context, or the git remote).

```bash
bbr repo create my-new-repo                    # private
bbr repo create my-new-repo --public           # public
bbr repo create my-new-repo --description "A new service" --language rust
bbr repo create my-new-repo --workspace myws --json
```

The old `--enable-issues` flag is hidden and fails with an error: the Bitbucket
issue tracker no longer exists.

#### `bbr repo delete`

Delete a repository (permanent, requires confirmation):

```bash
bbr repo delete my-old-repo                    # with confirmation prompt
bbr repo delete my-old-repo --yes              # skip confirmation
```

#### `bbr repo fork`

Fork a repository:

```bash
bbr repo fork                                  # fork current repo
bbr repo fork --name my-fork                   # custom fork name
bbr repo fork --target-workspace other-ws      # fork to different workspace
```

#### `bbr repo create-branch`

Create a remote branch:

```bash
bbr repo create-branch feature/new             # from current HEAD
bbr repo create-branch feature/new --from abc123  # from specific commit
```

#### `bbr repo create-tag`

Create a remote tag:

```bash
bbr repo create-tag v1.0.0                     # lightweight tag on current HEAD
bbr repo create-tag v1.0.0 --message "Release" # annotated tag
bbr repo create-tag v1.0.0 --target abc123     # tag specific commit
```

#### `bbr repo audit`

Audit repository compliance and SOC2-readiness. Checks branch restrictions, approval requirements, push protection on main, force-push restrictions, and default reviewer configuration.

```bash
bbr repo audit                       # audit all repos in the workspace
bbr repo audit my-repo               # audit a specific repo slug
bbr repo audit --json                # machine-readable full audit report
```

The audit is workspace-scoped: the workspace comes from `--workspace`/`BB_WORKSPACE`, the active context, the saved default workspace, or the git remote, and no repository slug is needed (`--slug`/`BB_SLUG` are ignored; name a single repo with the positional argument). Every repository is audited, however many pages the workspace spans.

If a repository's branch restrictions or default reviewers cannot be fetched, that part is reported as unknown: the matching `--json` fields (`branch_restrictions_count`, `has_approval_requirement`, `has_default_reviewers`, `default_reviewer_count`) are `null`, no "none configured" finding is raised for it, and a `could not fetch ...` error is listed instead. Restrictions that use the branching model (`production` / `development` branch types) count as protecting the main branch.

Severity levels:
| Level | Icon | Meaning |
|-------|------|---------|
| `error` | `✖` | Serious compliance gap — must fix |
| `warning` | `⚠` | Recommended practice not followed |
| `info` | `ℹ` | Informational finding |

Checks performed per repository:

| Check | Severity |
|-------|----------|
| No branch restrictions at all | warning |
| No approval requirement for PRs | warning |
| Fewer than 2 required approvers | error |
| Direct pushes allowed to main/master | error |
| Force push / rewrite history allowed | warning |
| Branch deletion allowed | info |
| No default reviewers configured | info |

Output:

```
● Audit — myworkspace — 3 repos
────────────────────────────────

myrepo (3 issues)
  ✖ Direct pushes allowed to main/master branch
  ⚠ Force pushing/rewriting history allowed
  ℹ No default reviewers configured

payments-api ✓ (0 issues)

legacy-service (1 issues)
  ✖ Only 1 required approver (recommend ≥ 2)

Summary: 4 issues (2 errors, 1 warnings, 1 info)
```

---

### `bbr commit`

Create or update a build status on a commit. Defaults to HEAD when commit is omitted.

```bash
bbr commit status set [<commit>] \
  --key lint \
  --state successful \
  --name "Lint" \
  --url "$CI_JOB_URL" \
  --description "All checks passed" \
  --refname "$BITBUCKET_BRANCH"
```

Accepted states: `successful`, `failed`, `inprogress`, `stopped`.

---

### `bbr deploy`

Deployment and environment management.

```bash
bbr deploy list                            # list deployments
bbr deploy view <deployment-uuid>          # show a single deployment
bbr deploy view <deployment-uuid> --wait   # poll until it ends (exit 5 on FAILED/STOPPED)
bbr deploy env list                        # list environments
bbr deploy env create staging --env-type staging   # create environment
bbr deploy env create prod --env-type production
```

Environment types: `test`, `staging`, `production`.

A deployment's state is `IN_PROGRESS`, `UNDEPLOYED`, or `COMPLETED`, and a
`COMPLETED` deployment carries its outcome in `state.status`
(`SUCCESSFUL`, `FAILED` or `STOPPED`). `bbr` reports that outcome as the state
(text and JSON `state` alike), so a failed deployment shows as `FAILED` rather
than `COMPLETED`. JSON `last_update` is the full timestamp; the table shortens
it to the date.

`deploy view` accepts the UUID with or without braces. `--wait` polls every
`--interval` seconds (default 5) until the deployment ends, giving up after
`--wait-timeout` seconds (default 600; `0` waits without a limit). The receipt
is printed with the state the wait ended in, and the exit code carries the
outcome (mirroring `ci watch`):

| Outcome | Exit |
|---------|------|
| `SUCCESSFUL` (or `UNDEPLOYED`) | `0` |
| `FAILED` or `STOPPED` | `5` |
| `--wait-timeout` reached, still running | `1` |

A failed poll is retried on the next tick; a `404` or an auth failure ends the
wait at once, as do 10 failed polls in a row.

**Starting a deployment.** Bitbucket's public API cannot start a deployment:
deployments only run as steps of a pipeline. `bbr deploy trigger` and
`bbr deploy rollback` therefore do nothing but explain this (exit `1`, before
any request) and are hidden from `--help`; they are still accepted so existing
scripts get the explanation instead of a usage error. Run the pipeline that
contains the deployment step instead:

```bash
bbr ci trigger --branch release                      # the branch's default pipeline
bbr ci trigger --branch release --var DEPLOY_ENV=prod   # with pipeline variables (--secured KEY to hide one)
bbr deploy list                                      # find the deployment it starts
bbr deploy view <deployment-uuid> --wait
```

`bbr ci trigger` cannot select a custom pipeline or a commit; start those from
the Bitbucket UI (*Pipelines* > *Run pipeline*). To roll back, run the
deployment pipeline on the commit you want live.

#### Environment variables

```bash
bbr deploy env vars list <env-uuid>        # list env variables
bbr deploy env vars set <env-uuid> KEY value   # set variable
bbr deploy env vars set <env-uuid> KEY value --secured  # encrypted
bbr deploy env vars delete <env-uuid> KEY  # delete variable (confirms; --yes to skip)
```

Deleting a key that does not exist exits `3` (not found).

---

### `bbr open`

Open Bitbucket pages in your browser. With `--json`, prints the URL without launching a browser.

```bash
bbr open                           # repository page
bbr open repo                      # same
bbr open pr-list                   # PR list
bbr open pr                        # current branch's open PR
bbr open pr 467                    # PR by ID
bbr open pipelines                 # pipelines list
bbr open ci                        # latest pipeline for current branch
bbr open ci --branch main
```

---

### `bbr auth`

Credential management.

```bash
bbr auth setup                     # interactive credential setup
bbr auth setup --username you@example.com --token-stdin < /secure/path/token.txt
bbr auth setup --username you@example.com --token-stdin --json < /secure/path/token.txt
bbr auth test                      # validate credentials against /user
bbr auth status                    # show auth method + rate-limit remaining
bbr auth logout                    # remove stored credentials
```

For CI, environment authentication avoids writing a credentials file. When a
stored credential is needed, prefer `--token-stdin` over `--token`: command-line
tokens may be visible in process listings and shell history. Stdin is limited to
64 KiB of UTF-8 text and surrounding whitespace is trimmed. Empty usernames or
tokens fail with exit `64` without replacing existing credentials.

Bare setup prompts only when stdin and stderr are terminals, `--json` is absent,
and `BBR_NO_INTERACTIVE` is unset. Otherwise, provide `--username` and a token
source. `--token-stdin` requires piped/file input and conflicts with `--token`.
Setup stores credentials; it does not validate them against Bitbucket. JSON mode
returns `{ "saved": true, "username": "...", "path": "..." }`, never the token.
Run `bbr auth test` to verify access afterward.

`auth status` still succeeds with `authenticated: false` when credentials are
missing, but now exits nonzero for corrupt or unreadable credential files.

`bbr auth status` output:
```
Authenticated as Your Name (you@example.com) via config-file
API rate limit remaining: 950
```

`bbr auth test` output:
```
✓ Authenticated as Your Name (you@example.com)
```

---

### `bbr config`

View and manage local bbr configuration.

```bash
bbr config path                    # print config and credentials file paths
bbr config show                    # show current config (username, workspace, etc.)
bbr config set workspace my-ws     # persist a default workspace
```

`bbr config show` output:
```
config_path:      /home/user/.config/bbr/config.toml
credentials_path: /home/user/.config/bbr/credentials.toml
workspace:        my-workspace
username:         alice@example.com
has_token:        true
```

Settable keys: `workspace` (a default workspace, stored in `credentials.toml`; an empty value clears it) and `ui.theme` (`dark`, `light` or `auto`; stored in `config.toml`). An unknown key or an invalid theme is a usage error (exit `64`).

The default workspace is used when no `--workspace`/`BB_WORKSPACE` and no active context names one, and it replaces the workspace half of the git remote (the repository slug still comes from git unless `--slug` is given). Workspace-scoped commands (`repo create/delete/audit`, `search`, `pr dashboard`) use it the same way. Setting it does not create a login: `config show` reports `username: (not set)` until `bbr auth setup` stores one.

`bbr config path --json` prints exactly `{ "config_path": ..., "credentials_path": ... }`; `bbr config show --json` adds `workspace`, `username` and `has_token`.

If `config.toml` or `credentials.toml` is a symlink (dotfile managers do this), saves write through it: the link target is replaced and the link is kept.

---

### `bbr context`

Manage named workspace/repo profiles for quick switching between projects.

```bash
bbr context create work --set-workspace mycompany --set-slug api --set-active
bbr context create personal --set-workspace myuser
bbr context list                     # shows all contexts (* = active)
bbr context use personal             # switch active context
bbr context delete personal
bbr context list --json
```

**Resolution priority** for each workspace/slug field:
1. `--workspace` / `--slug` CLI flags (highest)
2. `BB_WORKSPACE` / `BB_SLUG` environment overrides
3. Active context from `~/.config/bbr/config.toml`
4. Default workspace saved with `bbr config set workspace` (workspace only)
5. Git remote detection (lowest)

If both fields are explicit (flags and/or environment), the context file is not
needed. Otherwise, malformed/unreadable configuration, a missing active-context
entry, or an empty active workspace/slug fails with a config error (exit `1`)
before repository-scoped API calls. It never silently selects the Git repository
instead. Use `bbr context list` and `bbr context use <name>` to repair a stale
selection; fix invalid TOML directly, or supply both explicit overrides.

A missing config file or no active context still allows Git fallback. An omitted
context slug also allows Git fallback for that field; an explicitly empty slug
is an error, not an omission.

Config file format (`~/.config/bbr/config.toml`):
```toml
active_context = "work"

[contexts.work]
workspace = "mycompany"
slug = "api"

[contexts.personal]
workspace = "myuser"
```

The `slug` field is optional — when omitted, slug is still inferred from the git remote.

Git detection prefers a supported `origin`, then scans other remotes. HTTP(S)
remotes must use `bitbucket.org`; SSH supports `git@bitbucket.org:workspace/repo.git`,
`ssh://git@bitbucket.org/workspace/repo.git`, and `altssh.bitbucket.org:443`.
Unrelated hosts such as `github.com` and `gitlab.com` are not Bitbucket identities.
Paths must contain exactly two nonempty ASCII slug segments (letters, digits,
`-`, `_`, `.`), without dot segments, percent escapes, queries, or fragments.

Single-label SSH aliases such as `git@work-bitbucket:workspace/repo.git` remain
supported. bbr trusts that local alias; it does **not** inspect SSH configuration
to verify its destination. For dotted aliases or custom hosting, supply an explicit
workspace/slug or context pointing to the intended Bitbucket Cloud repository.

---

### `bbr api`

Raw authenticated passthrough to any Bitbucket REST API endpoint. JSON responses are pretty-printed; a non-JSON response to a plain `GET` (a diff, a raw file) is written to stdout byte for byte, so it can be redirected or piped.

```bash
bbr api GET /user
bbr api GET /repositories/myws/myrepo
bbr api POST /repositories/myws/myrepo/refs/tags --data '{"name":"v1.0","target":{"hash":"abc123"}}'
bbr api GET /repositories/myws/myrepo/pullrequests --paginate   # up to --limit (default 10000)
bbr api GET /repositories/myws/myrepo/pullrequests/7/diff > pr7.diff   # non-JSON body, verbatim
```

The method is case-insensitive (`get` = `GET`) and must be one of `GET`, `POST`, `PUT`, `PATCH`, `DELETE`. An unknown method, or `--paginate` with a non-GET method or with `--data`, is a usage error (exit `64`) reported before any request is made.

`--paginate` follows the API's absolute `next` links sequentially, preserving
opaque cursors, filters, and server order. It stops at `--limit` or when there is
no next link, not when a page is short/empty or `size` metadata appears exhausted.
The shared paginator uses this behavior for list commands too, including limits
of 100 or fewer. This replaces speculative numeric-page parallel fetching;
large listings may take more round trips, but bbr no longer guesses page URLs.

Next links must stay on the same origin and under the configured API base path.
Repeated links and traversal beyond 10,000 pages fail explicitly instead of
returning a silently partial list. Each page retains the normal HTTP retry policy.

Schedule execution lists and workspace lists now honor the
requested item limit across multiple pages. Directory listings, pipeline and
environment variable lists, and schedule lists (which have no item-limit flag)
follow next links until the end, subject to the page safety cap. Variable updates
use the complete list to distinguish create from update; a later-page failure
aborts rather than treating an unseen key as absent.

Pairs well with `jq` for exploration:

```bash
bbr api GET /repositories/myws/myrepo/pullrequests \
  --paginate | jq '[.[] | {id, title, state}]'
```

---

### `bbr completion`

```bash
# Print completion script to stdout
bbr completion bash > /etc/bash_completion.d/bbr
bbr completion zsh  > "${fpath[1]}/_bbr"
bbr completion fish > ~/.config/fish/completions/bbr.fish

# Auto-install for the detected shell ($SHELL)
bbr completion --install
```

`--install` writes the script under your home directory and appends one block to your shell rc file (`~/.bashrc`, `~/.zshrc`, `~/.config/fish/config.fish`, the PowerShell profile). The rc file is only ever appended to, never rewritten: if it cannot be read (other than not existing) the install stops and leaves it untouched, and running it again adds nothing. For zsh the block sets `fpath` and then re-runs `compinit`, because `fpath` is only scanned when `compinit` runs.

---

### `bbr update`

Self-update `bbr` to the latest GitHub release. Downloads the correct binary for your platform from GitHub Releases and replaces the current binary.

```bash
bbr update                            # check + auto-install if newer
bbr update --check                    # check only, no install
bbr update --json                     # machine-readable version info / install receipt
bbr update --quiet                    # no "Updated bbr" confirmation
```

With `--json`, a successful install prints a receipt (`installed: true`,
`install_path`); see [JSON Schema](#json-schema). A copy managed by Homebrew, Scoop,
Nix or a distro package (`/usr/bin`, `/bin`, `/snap`) is refused with the
right upgrade command; `/usr/local/bin` counts as self-managed unless it links into a
Homebrew Cellar. Release tags are validated (`v1.2.3`, optionally with a `-prerelease`
suffix) before anything is compared or printed, and the downloaded archive must
contain a regular, non-empty `bbr` file.

Background version check: running bare `bbr` automatically checks for updates once per 24 hours and prints a notice to stderr if a newer version is available. The check is silently skipped in CI environments, under `--json`, under `--quiet`/`BBR_QUIET`, and when stderr is not a terminal.

---

### `bbr workspace`

Manage Bitbucket workspaces.

```bash
bbr workspace list                           # list accessible workspaces
bbr workspace list --role admin              # only workspaces you administer
bbr workspace list --limit 50                # max results (default 25)
bbr workspace list --json                    # machine-readable
```

Bitbucket reports only whether you are an administrator of each workspace, so
`--role admin` (sent as `administrator=true`) is the only role filter; `member` and
`contributor` are rejected. Each JSON entry carries `administrator`. The workspace
`name` is shown only when the API provides one (otherwise the JSON `name` repeats the slug).

Output:
```
Workspaces
────────────────────
  myteam               [admin]
  opensource
```

---

## Authentication

`bbr` checks credential sources in priority order:

### 1. Environment variables (CI / scripts)

```bash
export BITBUCKET_USERNAME="you@example.com"
export BITBUCKET_TOKEN="..."            # Atlassian API token
```

### 2. Config file (local dev)

Created by `bbr auth setup`:

```toml
# ~/.config/bbr/credentials.toml
[default]
username = "you@example.com"
token = "..."
```

Platform paths:
- **Linux**: `~/.config/bbr/credentials.toml`
- **macOS**: `~/.config/bbr/credentials.toml` (bbr uses the XDG location on macOS too, honoring `XDG_CONFIG_HOME`; it does not use `~/Library/Application Support`)
- **Windows**: `%APPDATA%\bbr\credentials.toml`

### Required scopes

Atlassian API-token scopes use the `read|write|admin|delete:<area>:bitbucket`
form. A `write:` scope does not imply its `read:` counterpart, so request both
when you need both. Authoritative reference:
[API token permissions](https://support.atlassian.com/bitbucket-cloud/docs/api-token-permissions/).

| Scope | Required for |
|-------|--------------|
| `read:user:bitbucket` | `auth test`, `auth status`, `pr dashboard` |
| `read:repository:bitbucket` | repo info, branches, commits, `src`, code search (with `read:workspace:bitbucket`) |
| `write:repository:bitbucket` | commit statuses |
| `read:pullrequest:bitbucket` | reading PRs, comments, tasks, diffs, conflicts |
| `write:pullrequest:bitbucket` | create/approve/decline/merge PRs, comments, tasks |
| `read:pipeline:bitbucket` | pipelines, steps, logs, test reports |
| `write:pipeline:bitbucket` | trigger/rerun/stop pipelines, schedule changes |
| `read:webhook:bitbucket` / `write:webhook:bitbucket` | `bbr webhook` (optional) |
| `read:ssh-key:bitbucket` / `write:ssh-key:bitbucket` / `delete:ssh-key:bitbucket` | `bbr deploy-keys` (optional) |
| `read:workspace:bitbucket` | `bbr workspace list`, `bbr search` (optional) |
| `delete:repository:bitbucket` | `bbr repo delete` (optional, destructive) |

A `401`/`403` from one command usually means the token is missing that command's
scope; `bbr doctor` and `bbr auth test` report what the API returns.

---

## Confirmations & Non-Interactive Use

Every destructive command (`pr merge`, `pr decline`, `pr comment delete`,
`repo delete`, `webhook delete`, `deploy-keys delete`, `ci schedules delete`,
`ci vars delete` / `variable delete`, `deploy env vars delete`, `ci rerun`,
`ci stop`, `batch *`, `stack land|abort`) runs through one
confirmation path with consistent rules:

| Situation | Behaviour |
|-----------|-----------|
| `--yes` passed | Proceeds without prompting. |
| Interactive TTY, no `--yes` | Prompts on **stderr**; `y`/`yes` proceeds, anything else declines. |
| **No TTY**, no `--yes` | **Exits `64`** (usage error) with `Pass --yes to proceed non-interactively.` |
| User declines | Prints `Aborted — nothing changed.` and exits `1` (JSON error kind `aborted`). |

`--json` selects an **output format only** — it never implies consent. A script
that asks for JSON still must pass `--yes` to perform a destructive action.

```bash
bbr pr merge 467 --yes            # non-interactive: approved explicitly
bbr repo delete old-repo --yes --json
```

Because a missing `--yes` on a non-TTY is a usage error rather than a silent
success, a CI job that forgets the flag fails loudly instead of hanging on a
prompt or reporting success for work that never happened.

Commands that need remote data to phrase their prompt (`pr merge` names the PR
title and branches, `ci rerun` names the pipeline) check for
consent **before** their first network request, so a caller that forgot `--yes`
is told immediately rather than after a slow round-trip ends in a network
error. `batch *` accepts `--dry-run` without consent, since listing the plan
changes nothing.

---

## Exit Codes

| Code | Meaning |
|------|---------|
| 0 | success |
| 1 | generic error |
| 2 | auth failure |
| 3 | not found (also an HTTP `410 Gone`: Bitbucket has removed that API; or a missing context name) |
| 4 | rate limited |
| 5 | pipeline failed (`bbr ci watch`) or deployment failed (`bbr deploy view --wait`) |
| 64 | usage error (invalid flags/arguments, or a destructive command without `--yes` on a non-interactive stdin) |

Exit codes are a stable public contract — scripts can branch on `$?`. Usage
errors (unknown flags, invalid values) exit with `64` (BSD sysexits) so they
never collide with the operation codes above.

---

## JSON Schema

All data commands accept `--json`. Output is stable and suitable for scripting.

### Common patterns

```bash
bbr status --json         # { branch, commit, repo, pr?, open_prs, pipeline?, commit_statuses }
bbr auth status --json    # { authenticated, username, source, rate_limit_remaining? }
bbr pr list --json        # { workspace, slug, state, pull_requests: [...] }
bbr ci status --json      # { branch, pipeline: { uuid, state, steps, ... } }
bbr ci list --json        # { branch, pipelines: [...] }  # add --no-steps to skip step detail
bbr pr dashboard --json   # { workspace, user, needs_review, my_prs, recent_activity, repo_count }
bbr batch merge-approved --dry-run --json  # { dry_run, action_count, actions: [...] }
bbr ci compare 42 57 --json  # { a, b, step_deltas, test_deltas }
bbr repo audit --json     # { workspace, total_repos, repos: [...], summary }
bbr pr stack list --json  # { name, base_branch, stacks, prs: [...] }
bbr search "TODO" --json  # { query, total, results: [{ file, content_matches, repository?, url? }] }
bbr update --json         # { current_version, latest_version, up_to_date, release_url, install_hint, installed, install_path? }
```

---

## Scripting Patterns

```bash
# Check PR state
bbr status --json | jq -r '.pr.state'

# Get PR URL
bbr pr view --json | jq -r '.url'

# Create PR and get URL
bbr pr create --title "Fix" --body-file body.md --json | jq -r '.url'

# Wait for CI, fail the script if pipeline fails
bbr ci watch --branch "$BRANCH" --interval 10

# List PRs with details
bbr pr list --state open --json | jq -c '.pull_requests[] | {id, title}'

# Check commit status
bbr pr statuses --json | jq -r '.statuses[] | select(.state == "FAILED") | .key'

# Post standup to Slack (via curl + incoming webhook)
bbr status --export slack | curl -s -X POST \
  -H 'Content-type: application/json' \
  --data "{\"text\": \"$(cat -)\"}" \
  "$SLACK_WEBHOOK_URL"

# Audit all repos and fail CI if any errors found
ERRORS=$(bbr repo audit --json | jq '.summary.errors')
if [ "$ERRORS" -gt 0 ]; then
  echo "Compliance audit failed: $ERRORS errors"
  exit 1
fi

# Find which step got slower between two builds
bbr ci compare 50 60 --json | jq '.step_deltas | max_by(.duration_delta) | {name, duration_delta}'

# Batch cleanup dry-run then apply
bbr batch cleanup-merged-branches --dry-run
bbr batch cleanup-merged-branches --remote --yes
```

---

## Error Handling

All errors go to stderr with a clear message:

```bash
$ bbr status
bbr: no Bitbucket credentials found; run `bbr auth setup` or set BITBUCKET_USERNAME + BITBUCKET_TOKEN

$ bbr pr stack rebase
bbr: Working directory is dirty. Please commit or stash changes before rebasing.
```

Exit codes are stable — scripts can branch on `$?`.

---

## Environment Variables

| Variable | Description | Default |
|----------|-------------|---------|
| `BITBUCKET_USERNAME` | Bitbucket username (email) | — |
| `BITBUCKET_TOKEN` | Atlassian API token | — |
| `BITBUCKET_API_BASE` | API base URL | `https://api.bitbucket.org/2.0` |
| `BB_WORKSPACE` | Default workspace override | — |
| `BB_SLUG` | Default repo slug override | — |
| `BBR_QUIET` | Suppress spinners, log lines and the update notice (same as `--quiet`) | — |
| `BBR_TIMEOUT` | HTTP request timeout in seconds (1–3600) | 30 |
| `BBR_NO_INTERACTIVE` | Never prompt, even on a terminal: destructive commands then need `--yes` (exit `64` without it) and bare `auth setup` is refused | — |
| `NO_COLOR` | Disable color output (any value); `--color always` overrides it | — |
| `CLICOLOR_FORCE` | Force color on (unless `0`) | — |
| `CLICOLOR` | Set to `0` to disable color | — |
| `XDG_CONFIG_HOME` | Config directory (Linux and macOS) | `~/.config` |
| `RUST_LOG` | Log level: `off`, `error`, `warn`, `info`, `debug`, `trace` (overrides `--verbose`) | — |

//! Clap command definition and CLI entry point.

use std::process::ExitCode;

use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;

use crate::error::{report, report_json, ExitCode as AppExitCode, Result};

/// Exit code clap uses for usage errors (unknown flags, bad values).
///
/// This deliberately differs from [`AppExitCode::Generic`] so that usage
/// errors don't collide with the documented exit-code contract (scripts can
/// distinguish "you typed it wrong" from "the operation failed").
const USAGE_ERROR_EXIT: u8 = 64;

/// When to emit ANSI color output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorChoice {
    /// Use color if the output is a TTY and `NO_COLOR` is not set (default).
    Auto,
    /// Always use color, even when piped.
    Always,
    /// Never use color.
    Never,
}
/// Default Bitbucket Cloud REST API base.
pub const DEFAULT_API_BASE: &str = "https://api.bitbucket.org/2.0";

/// Global flags available on every subcommand.
#[derive(Debug, Args, Clone)]
pub struct GlobalArgs {
    /// Emit stable JSON instead of pretty human output.
    #[arg(long, global = true, action = ArgAction::SetTrue)]
    pub json: bool,

    /// Override the Bitbucket API base URL (mostly for tests).
    #[arg(long, global = true, env = "BITBUCKET_API_BASE", hide = true)]
    pub api_base: Option<String>,

    /// Increase verbosity (-v debug, -vv trace).
    #[arg(short, long, global = true, action = ArgAction::Count)]
    pub verbose: u8,

    /// Override the workspace inferred from git remote.
    #[arg(long, global = true, env = "BB_WORKSPACE")]
    pub workspace: Option<String>,

    /// Override the repo slug inferred from git remote.
    #[arg(long = "slug", global = true, env = "BB_SLUG")]
    pub repo_slug: Option<String>,

    /// Disable output paging (no less).
    #[arg(long, global = true, action = ArgAction::SetTrue)]
    pub no_pager: bool,

    /// Suppress non-essential output: spinners, log lines and the update notice (for scripting).
    #[arg(
        short,
        long,
        global = true,
        action = ArgAction::SetTrue,
        env = "BBR_QUIET",
        // `BBR_QUIET=1` must work: the default bool parser for a flag only
        // accepts the literals `true`/`false` and would reject it outright.
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub quiet: bool,

    /// When to use color: auto (default), always, or never.
    ///
    /// Precedence: `--no-color` > `--color` > `CLICOLOR_FORCE` > `NO_COLOR` >
    /// `CLICOLOR=0` > TTY detection.
    #[arg(long, global = true, value_enum, default_value = "auto")]
    pub color: ColorChoice,

    /// Disable ANSI color output (same as `--color never`; wins over `--color`).
    #[arg(long, global = true, action = ArgAction::SetTrue)]
    pub no_color: bool,

    /// Use ASCII characters instead of Unicode (for terminals that don't support UTF-8).
    #[arg(long, global = true, action = ArgAction::SetTrue)]
    pub no_unicode: bool,

    /// HTTP request timeout in seconds, 1-3600 (default: 30).
    #[arg(long, global = true, env = "BBR_TIMEOUT", value_parser = parse_timeout_secs)]
    pub timeout: Option<u64>,
}

/// `bbr` — a Bitbucket Cloud CLI.
#[derive(Debug, Parser)]
#[command(
    name = "bbr",
    version,
    about = "BitBucket Remote — a Bitbucket Cloud CLI for coding agents and humans",
    long_about = None,
    propagate_version = true,
    after_help = "Common workflows:\n  bbr                        overview: PR + CI for the current branch\n  bbr ci watch --logs        stream build logs live\n  bbr pr create --title \"..\" && bbr open pr\n  bbr doctor                 environment self-check"
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Show PR and CI status for the current branch.
    Status {
        #[command(flatten)]
        g: GlobalArgs,
        /// Watch mode — refresh every N seconds.
        #[arg(long)]
        watch: bool,
        /// Poll interval in seconds (used with --watch).
        #[arg(long, default_value_t = 5)]
        interval: u64,
        /// Compact single-line output.
        #[arg(long)]
        short: bool,
        /// Export format (slack|markdown). Cannot be combined with --watch or --short.
        #[arg(long, value_parser = ["slack", "markdown"], conflicts_with_all = ["watch", "short"])]
        export: Option<String>,
    },
    /// Pull request operations.
    Pr {
        #[command(subcommand)]
        action: PrAction,
    },
    /// Batch operations on PRs and pipelines.
    Batch {
        #[command(subcommand)]
        action: BatchAction,
    },
    /// Pipeline / CI operations.
    Ci {
        #[command(subcommand)]
        action: CiAction,
    },
    /// Repository metadata.
    Repo {
        #[command(subcommand)]
        action: RepoAction,
    },
    /// Commit metadata and build statuses.
    Commit {
        #[command(subcommand)]
        action: CommitAction,
    },
    /// Open Bitbucket pages in your browser.
    Open {
        #[command(subcommand)]
        action: Option<OpenAction>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Credential management.
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// Emit shell completions to stdout or install them.
    Completion {
        /// Target shell (auto-detected from `$SHELL` when omitted).
        shell: Option<Shell>,
        /// Install the completion script for the detected shell.
        #[arg(long)]
        install: bool,
    },
    /// View or set configuration.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Manage named workspace/repo profiles.
    Context {
        #[command(subcommand)]
        action: ContextAction,
    },
    /// Make an authenticated API request to any Bitbucket endpoint.
    Api {
        /// HTTP method (GET, POST, PUT, DELETE).
        method: String,
        /// API path (e.g. /repositories/ws/slug).
        path: String,
        /// JSON body to send (for POST/PUT).
        #[arg(long)]
        data: Option<String>,
        /// Follow pagination and emit merged values array.
        #[arg(long)]
        paginate: bool,
        /// Max items to fetch with --paginate (guards memory on huge repos).
        #[arg(long, default_value_t = 10000, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Repository webhook management.
    Webhook {
        #[command(subcommand)]
        action: WebhookAction,
    },
    /// Browse remote source files.
    Src {
        #[command(subcommand)]
        action: SrcAction,
    },
    /// Deployment and environment operations.
    Deploy {
        #[command(subcommand)]
        action: DeployAction,
    },
    /// Removed: Bitbucket Cloud shut down its issue tracker on 2026-08-20 (use Jira).
    #[command(hide = true)]
    Issue {
        #[command(subcommand)]
        action: IssueAction,
    },
    /// Search code across the workspace.
    ///
    /// Needs an Atlassian API token with the read:repository:bitbucket and
    /// read:workspace:bitbucket scopes (or a workspace/project/repository access
    /// token); app passwords and API keys are rejected with 403.
    Search {
        /// Search term (lexical, at most 1024 characters).
        query: String,
        /// Limit search to a repository slug, or a `*`/`?` pattern such as `svc-*`.
        #[arg(long)]
        repo: Option<String>,
        /// Max results.
        #[arg(long, default_value_t = 20, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Print JSON schema for a command's --json output.
    Schema {
        /// Name of the model schema to print (e.g. status, pr, ci, repo, webhook, src).
        model: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Check for and install updates.
    Update {
        /// Check only, don't install.
        #[arg(long)]
        check: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Run environment self-checks (git, credentials, API, tooling).
    Doctor {
        /// Exit non-zero when any check fails (for CI/scripts).
        #[arg(long)]
        strict: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Workspace operations.
    Workspace {
        #[command(subcommand)]
        action: WorkspaceAction,
    },
    /// Manage pipeline variables (list, set, delete).
    Variable {
        #[command(subcommand)]
        action: VariableAction,
    },
    /// Manage repository deploy keys.
    #[command(name = "deploy-keys")]
    DeployKeys {
        #[command(subcommand)]
        action: DeployKeysAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum WorkspaceAction {
    /// List workspaces you have access to.
    List {
        /// Only list workspaces you administer. Bitbucket reports just whether you
        /// are an administrator of each workspace, so `admin` is the only role.
        #[arg(long, value_parser = ["admin"])]
        role: Option<String>,
        /// Max results.
        #[arg(long, default_value_t = 25, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum VariableAction {
    /// List pipeline variables for the repository.
    List {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Set a pipeline variable (creates or updates).
    Set {
        /// Variable key name.
        key: String,
        /// Variable value.
        #[arg(long, conflicts_with = "stdin")]
        value: Option<String>,
        /// Read the value from stdin instead of the command line (keeps it
        /// out of `ps` output and shell history).
        #[arg(long)]
        stdin: bool,
        /// Mark variable as secured/encrypted (value hidden after creation).
        /// Omit on update to preserve the variable's current setting; pass
        /// `--secured=false` to explicitly downgrade it.
        #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
        secured: Option<bool>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Delete a pipeline variable by key name.
    Delete {
        /// Variable key name to delete.
        key: String,
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum DeployKeysAction {
    /// List deploy keys for the current repository.
    List {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Add a new deploy key to the repository.
    Add {
        /// SSH public key (e.g. ssh-rsa AAAA...).
        #[arg(long, conflicts_with = "stdin")]
        key: Option<String>,
        /// Read the SSH public key from stdin instead of the command line.
        #[arg(long)]
        stdin: bool,
        /// Human-readable label for the key.
        #[arg(long)]
        label: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// View a specific deploy key by ID.
    View {
        /// Deploy key ID.
        key_id: u64,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Delete a deploy key by ID.
    Delete {
        /// Deploy key ID.
        key_id: u64,
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
#[command(
    after_help = "Examples:\n  bbr pr create --title \"Add login API\" --body \"Implements #12\"\n  bbr pr create --title \"..\" --draft --reviewer \"{uuid}\" --close-source-branch\n  git push && bbr pr create --title \"..\"   # branch is picked from HEAD"
)]
pub enum PrAction {
    /// List pull requests in the current repo.
    List {
        #[arg(
            long,
            value_parser = ["open", "merged", "declined", "all"],
            help = "filter by state (open|merged|declined|all)",
            default_value = "open"
        )]
        state: String,
        #[arg(long, help = "max results to return", default_value_t = 25, value_parser = parse_limit)]
        limit: u32,
        #[arg(
            long,
            help = "filter by author: account UUID ({...}) or Atlassian account id (server-side), \
                    or display name/nickname (matched client-side, case-insensitive)"
        )]
        author: Option<String>,
        #[arg(long, help = "filter by source branch name")]
        source_branch: Option<String>,
        #[arg(
            long,
            help = "filter by reviewer: account UUID ({...}) or Atlassian account id (server-side), \
                    or display name/nickname (matched client-side, case-insensitive)"
        )]
        reviewer: Option<String>,
        #[arg(
            long,
            value_parser = ["created_on", "updated_on", "title"],
            help = "sort field (created_on|updated_on|title)",
            default_value = "updated_on"
        )]
        sort: String,
        #[arg(
            long,
            value_parser = ["asc", "desc"],
            help = "sort direction (asc|desc)",
            default_value = "desc"
        )]
        order: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// View a single pull request (defaults to the current branch's PR).
    View {
        /// Pull request ID (defaults to current branch's open PR).
        id: Option<u64>,
        /// Show the diff inline.
        #[arg(long)]
        diff: bool,
        /// Side-by-side diff (implies `--diff`).
        #[arg(long)]
        side_by_side: bool,
        /// Context lines around changes when showing a diff (default: 3).
        #[arg(long, default_value_t = 3)]
        context: usize,
        /// Enable word-level highlighting (default).
        #[arg(long, group = "view_word_diff")]
        word_diff: bool,
        /// Disable word-level highlighting.
        #[arg(long, group = "view_word_diff")]
        no_word_diff: bool,
        /// Disable syntect syntax highlighting in the pretty diff.
        #[arg(long)]
        no_syntax: bool,
        /// Show comments inline.
        #[arg(long)]
        comments: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Create a pull request.
    Create {
        #[arg(long, help = "PR title (required)")]
        title: String,
        /// PR description body. Mutually exclusive with `--body-file`/`--body-stdin`.
        #[arg(long, group = "pr_create_body")]
        body: Option<String>,
        /// Read the body from a file. Mutually exclusive with `--body`/`--body-stdin`.
        #[arg(long, group = "pr_create_body")]
        body_file: Option<String>,
        /// Read the body from stdin. Mutually exclusive with `--body`/`--body-file`.
        #[arg(long, group = "pr_create_body")]
        body_stdin: bool,
        #[arg(long, help = "source branch (default: current branch)")]
        src: Option<String>,
        #[arg(long, help = "destination branch (default: repo default)")]
        dst: Option<String>,
        #[arg(long, help = "close source branch after merge")]
        close_source_branch: bool,
        #[arg(long, help = "create as draft")]
        draft: bool,
        #[arg(
            long,
            help = "reviewer account UUID ({...}) or Atlassian account id (repeatable); usernames are not accepted"
        )]
        reviewer: Vec<String>,
        /// Push the source branch to origin before creating the PR.
        ///
        /// A branch that is not yet on the remote is pushed first; if the
        /// remote branch already exists and has diverged, the push is refused
        /// unless `--force` is given.
        #[arg(long)]
        push: bool,
        /// Push with `--force-with-lease` when the remote branch has diverged
        /// (used with `--push`). Safe form of force push: refuses if the
        /// remote has commits that are not present locally.
        #[arg(long, requires = "push")]
        force: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Comment on a pull request.
    Comment {
        /// Pull request ID.
        id: u64,
        /// Comment body. Mutually exclusive with `--body-file`/`--body-stdin`.
        #[arg(long, group = "pr_comment_body")]
        body: Option<String>,
        /// Read the body from a file. Mutually exclusive with `--body`/`--body-stdin`.
        #[arg(long, group = "pr_comment_body")]
        body_file: Option<String>,
        /// Read the body from stdin. Mutually exclusive with `--body`/`--body-file`.
        #[arg(long, group = "pr_comment_body")]
        body_stdin: bool,
        #[arg(long, help = "reply to a specific comment ID")]
        reply_to: Option<u64>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List comments on a pull request.
    Comments {
        /// Pull request ID (defaults to current branch's open PR).
        id: Option<u64>,
        #[arg(long, help = "max results to return", default_value_t = 50, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Delete a comment on a pull request.
    CommentDelete {
        /// Pull request ID.
        id: u64,
        /// Comment ID to delete.
        comment_id: u64,
        /// Skip the confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List tasks on a pull request.
    Tasks {
        /// Pull request ID (defaults to current branch's open PR).
        id: Option<u64>,
        #[arg(long, help = "max results to return", default_value_t = 50, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List commits on a pull request.
    Commits {
        /// Pull request ID (defaults to current branch's open PR).
        id: Option<u64>,
        #[arg(long, help = "max results to return", default_value_t = 50, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List commit statuses on a pull request.
    Statuses {
        /// Pull request ID (defaults to current branch's open PR).
        id: Option<u64>,
        #[arg(long, help = "max results to return", default_value_t = 50, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List merge conflicts on a pull request.
    Conflicts {
        /// Pull request ID (defaults to current branch's open PR).
        id: Option<u64>,
        #[arg(long, help = "max results to return", default_value_t = 50, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Check whether a pull request can be merged (conflicts, statuses, approvals).
    MergeCheck {
        /// Pull request ID (defaults to current branch's open PR).
        id: Option<u64>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Add a reviewer to a pull request.
    AddReviewer {
        /// Pull request ID.
        id: u64,
        /// Account UUID ({...}) or Atlassian account id. Usernames are not accepted.
        user: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Remove a reviewer from a pull request.
    RemoveReviewer {
        /// Pull request ID.
        id: u64,
        /// Account UUID ({...}) or Atlassian account id. Usernames are not accepted.
        user: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Request changes on a pull request.
    RequestChanges {
        id: u64,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Clear your change request on a pull request.
    UnrequestChanges {
        id: u64,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Merge a pull request.
    Merge {
        id: u64,
        #[arg(long, help = "close source branch after merge")]
        close_source_branch: bool,
        #[arg(
            long,
            value_parser = ["merge_commit", "squash", "fast_forward"],
            help = "merge strategy (merge_commit|squash|fast_forward)"
        )]
        strategy: Option<String>,
        #[arg(long, help = "custom merge commit message")]
        message: Option<String>,
        /// Skip the interactive confirmation prompt.
        #[arg(long)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Approve a pull request.
    Approve {
        id: u64,
        /// Comment to post before approving.
        #[arg(long)]
        message: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Remove your approval from a pull request.
    Unapprove {
        id: u64,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Decline a pull request.
    Decline {
        /// Pull request ID.
        id: u64,
        /// Skip the interactive confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Checkout a pull request's source branch locally.
    Checkout {
        id: u64,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Show the diff for a pull request.
    Diff {
        /// Pull request ID (defaults to the open PR for the current branch).
        id: Option<u64>,
        /// Output raw diff text (legacy behavior: pipe through bat/less).
        #[arg(long)]
        raw: bool,
        /// Use side-by-side view instead of unified.
        #[arg(long, conflicts_with = "raw")]
        side_by_side: bool,
        /// Number of context lines around changes (default: 3).
        #[arg(long, default_value_t = 3)]
        context: usize,
        /// Enable word-level highlighting (default).
        #[arg(long, group = "diff_word_diff")]
        word_diff: bool,
        /// Disable word-level highlighting.
        #[arg(long, group = "diff_word_diff")]
        no_word_diff: bool,
        /// Disable syntect syntax highlighting in the pretty diff.
        #[arg(long, conflicts_with = "raw")]
        no_syntax: bool,
        /// Show only file paths (like `git diff --name-only`).
        #[arg(long, conflicts_with_all = ["raw", "side_by_side", "name_status"])]
        name_only: bool,
        /// Show status letter + path (like `git diff --name-status`):
        /// tab-separated, `R<TAB>old<TAB>new` for renames (no similarity score).
        #[arg(long, conflicts_with_all = ["raw", "side_by_side", "name_only"])]
        name_status: bool,
        /// Wrap long lines at terminal width instead of truncating them.
        /// In `--side-by-side` a wrapped line drops its word-level highlight.
        #[arg(long, conflicts_with = "raw")]
        wrap: bool,
        /// Show only these files: 1-based index from the file list (e.g. `3`
        /// or `1-5,9`) and/or pathspec globs. Repeatable / comma-separated:
        /// values are split on commas, so a glob cannot contain one (use
        /// `-- PATH` for that).
        ///
        /// Examples: `bbr pr diff --file 3`, `bbr pr diff --file 1-4`,
        /// `bbr pr diff --file "src/api/*.rs"`
        #[arg(long, value_name = "SEL", value_delimiter = ',')]
        file: Vec<String>,
        /// Limit the diff to these pathspecs (pass after `--`). `.` matches
        /// everything, `**/` matches any number of directories, and
        /// `:!PAT` / `:^PAT` / `:(exclude)PAT` exclude files; other `:`
        /// magic is rejected.
        ///
        /// Examples: `bbr pr diff 12 -- src/`, `bbr pr diff -- "*.rs"`,
        /// `bbr pr diff -- . ':!*.lock'`
        #[arg(last = true, value_name = "PATH")]
        paths: Vec<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Show diffstat (file change summary) for a pull request.
    Diffstat {
        id: Option<u64>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Download the unified patch for a pull request.
    Patch {
        id: Option<u64>,
        #[arg(long, help = "write patch to file instead of stdout")]
        output: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Update a pull request (title, description).
    Update {
        id: u64,
        #[arg(long, help = "new title")]
        title: Option<String>,
        #[arg(long, help = "new description body")]
        description: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Cross-repo PR dashboard.
    Dashboard {
        /// Number of repos to scan (default: all).
        #[arg(long)]
        repos: Option<u32>,
        /// Only repos matching this pattern.
        #[arg(long)]
        filter: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Manage stacked PR chains.
    Stack {
        #[command(subcommand)]
        action: StackAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum StackAction {
    /// Start a new stack.
    Init {
        /// Stack name.
        name: String,
        /// Base branch (default: current branch).
        #[arg(long)]
        base: Option<String>,
    },
    /// Add a branch to the stack.
    Add {
        /// Branch to add.
        branch: String,
        /// Parent branch in the stack (default: previous branch or base).
        #[arg(long)]
        parent: Option<String>,
    },
    /// List the current stack status.
    List,
    /// Select which stack subsequent commands operate on.
    Use {
        /// Stack name.
        name: String,
    },
    /// Rebase all stacked branches onto their parents.
    Rebase {
        /// Push branches to origin after rebase.
        #[arg(long)]
        push: bool,
    },
    /// Merge all PRs in the stack bottom-up.
    Land {
        /// Merge strategy (merge_commit|squash|fast_forward).
        #[arg(long, value_parser = ["merge_commit", "squash", "fast_forward"])]
        strategy: Option<String>,
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
    },
    /// Close all stacked PRs and delete local/remote branches.
    Abort {
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
#[command(
    after_help = "Examples:\n  bbr ci watch --logs                 stream logs of the latest pipeline\n  bbr ci tail --all --line-numbers    follow every step with a line gutter\n  bbr ci logs --failed                show the failing step's log\n  bbr ci trigger --var ENV=staging    run with pipeline variables"
)]
pub enum CiAction {
    /// List recent pipelines (default: current branch).
    List {
        #[arg(long, help = "branch name (default: current branch)")]
        branch: Option<String>,
        #[arg(long, help = "max results to return", default_value_t = 10, value_parser = parse_limit)]
        limit: u32,
        /// Skip fetching per-pipeline steps (faster listing).
        #[arg(long)]
        no_steps: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Show the latest pipeline for a branch (default: current branch).
    Status {
        #[arg(long, help = "branch name (default: current branch)")]
        branch: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Live-tail a running pipeline; exit non-zero on failure.
    Watch {
        #[arg(long, help = "branch name (default: current branch)")]
        branch: Option<String>,
        #[arg(long, help = "poll interval in seconds", default_value_t = 5)]
        interval: u64,
        #[arg(long, help = "stream step logs in real-time while watching")]
        logs: bool,
        /// Notify when the pipeline reaches a terminal state.
        /// BACKEND: `bell` (default, no value), `desktop`, or `command=<cmd>`
        /// (`%m` = the message; not on Windows). Write `--notify=<backend>`
        /// when a positional argument follows.
        #[arg(
            long,
            value_name = "BACKEND",
            num_args = 0..=1,
            default_missing_value = "bell"
        )]
        notify: Option<String>,
        /// Prefix streamed log lines with line numbers (with --logs).
        #[arg(long)]
        line_numbers: bool,
        /// Resume streaming from a byte offset (reconnect after a dropped
        /// watch). Line numbers restart at 1 because the skipped prefix is
        /// counted in bytes, not lines.
        #[arg(long, value_name = "BYTES", default_value_t = 0)]
        from_offset: u64,
        /// Give up after this many seconds (0 = no limit). A timeout exits 1
        /// with the pipeline's current state in the receipt.
        #[arg(long, value_name = "SECS", default_value_t = 0)]
        wait_timeout: u64,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Stream logs from a running (or just-finished) step in real time.
    Tail {
        /// Step UUID (with or without braces) or step name. Defaults to the
        /// first in-progress/running step of the latest pipeline on the current branch.
        step: Option<String>,
        #[arg(long, help = "pipeline UUID (defaults to latest on current branch)")]
        pipeline: Option<String>,
        #[arg(long, help = "branch name (default: current branch)")]
        branch: Option<String>,
        #[arg(long, help = "poll interval in seconds", default_value_t = 3)]
        interval: u64,
        /// Follow mode: after the step reaches a terminal state, poll up to 3
        /// more times (stopping at the first poll with no new output) to catch
        /// logs that are still flushing.
        #[arg(long)]
        follow: bool,
        /// Notify when the step reaches a terminal state.
        /// BACKEND: `bell` (default, no value), `desktop`, or `command=<cmd>`
        /// (`%m` = the message; not on Windows). Write `--notify=<backend>`
        /// when a step name follows.
        #[arg(
            long,
            value_name = "BACKEND",
            num_args = 0..=1,
            default_missing_value = "bell"
        )]
        notify: Option<String>,
        /// Auto-advance to the next step when the current one finishes,
        /// following the whole pipeline.
        #[arg(long)]
        all: bool,
        /// Prefix streamed log lines with line numbers.
        #[arg(long)]
        line_numbers: bool,
        /// Resume streaming from a byte offset (reconnect after a dropped
        /// tail). Line numbers restart at 1 because the skipped prefix is
        /// counted in bytes, not lines.
        #[arg(long, value_name = "BYTES", default_value_t = 0)]
        from_offset: u64,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Fetch logs for a pipeline (defaults to latest pipeline on current branch).
    Logs {
        /// Pipeline UUID (with or without braces). Defaults to latest pipeline on current branch.
        uuid: Option<String>,
        /// Specific step UUID or step name. Conflicts with `--failed`/`--latest`.
        #[arg(long, conflicts_with_all = ["failed", "latest"])]
        step: Option<String>,
        /// Select the failing step automatically. Conflicts with `--step`/`--latest`.
        #[arg(long, conflicts_with_all = ["step", "latest"])]
        failed: bool,
        /// Select the latest step automatically. Conflicts with `--step`/`--failed`.
        #[arg(long, conflicts_with_all = ["step", "failed"])]
        latest: bool,
        #[arg(long, help = "write log to file instead of stdout")]
        output: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Show test reports for a pipeline step.
    Tests {
        /// Pipeline UUID (defaults to latest pipeline on current branch).
        uuid: Option<String>,
        #[arg(
            long,
            help = "step UUID or step name (default: first failed or latest)"
        )]
        step: Option<String>,
        /// Select the failing step automatically.
        #[arg(long)]
        failed: bool,
        /// Select the latest step automatically.
        #[arg(long)]
        latest: bool,
        #[arg(long, help = "max test cases to show", default_value_t = 50, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List steps for a pipeline (defaults to latest pipeline on current branch).
    Steps {
        /// Pipeline UUID (defaults to latest pipeline on current branch).
        uuid: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Rerun the latest pipeline for a branch.
    Rerun {
        /// Branch name (default: current branch).
        #[arg(long)]
        branch: Option<String>,
        /// Skip the interactive confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Stop a running pipeline.
    Stop {
        /// Pipeline UUID (defaults to latest pipeline on current branch).
        uuid: Option<String>,
        /// Branch name (default: current branch).
        #[arg(long)]
        branch: Option<String>,
        /// Skip the interactive confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Compare two pipeline runs.
    Compare {
        /// First pipeline reference (UUID, build number, or "last").
        a: String,
        /// Second pipeline reference (UUID, build number, or "last").
        b: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Trigger a new pipeline for a branch.
    Trigger {
        #[arg(long, help = "branch name (default: current branch)")]
        branch: Option<String>,
        /// Set a pipeline variable (repeatable). Format: KEY=VALUE.
        #[arg(
            long = "var",
            help = "set a pipeline variable (repeatable, format: KEY=VALUE)"
        )]
        vars: Vec<String>,
        /// Mark a variable as secured/encrypted (repeatable).
        #[arg(
            long = "secured",
            help = "mark variable as secured/encrypted (repeatable)"
        )]
        secured: Vec<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Manage pipeline-level repository variables.
    Vars {
        #[command(subcommand)]
        action: CiVarsAction,
    },
    /// Manage pipeline schedules.
    Schedules {
        #[command(subcommand)]
        action: CiSchedulesAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum RepoAction {
    /// Print the workspace/slug for the current directory.
    Info {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List remote branches.
    Branches {
        #[arg(long, help = "max results", default_value_t = 20, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List remote tags.
    Tags {
        #[arg(long, help = "max results", default_value_t = 20, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List recent commits.
    Commits {
        #[arg(
            long,
            help = "branch name (default: the checked-out git branch when it can be \
                    determined, otherwise commits from all branches)"
        )]
        branch: Option<String>,
        #[arg(long, help = "max results", default_value_t = 20, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Create a new repository (private unless --public is given).
    Create {
        /// Repository slug (name).
        slug: String,
        /// Create a private repository (the default; accepted for explicitness).
        #[arg(long, conflicts_with = "public")]
        private: bool,
        /// Create a public repository (repositories are private by default).
        #[arg(long)]
        public: bool,
        /// Repository description.
        #[arg(long)]
        description: Option<String>,
        /// Primary language.
        #[arg(long)]
        language: Option<String>,
        /// Removed: the Bitbucket issue tracker no longer exists (always an error).
        #[arg(long, hide = true)]
        enable_issues: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Audit repository compliance settings.
    Audit {
        /// Specific repo slug to audit (default: all repos in workspace).
        slug: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Delete a repository (permanent).
    Delete {
        /// Repository slug to delete.
        slug: String,
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Fork a repository.
    Fork {
        /// Repository to fork (default: current repo from git remote).
        slug: Option<String>,
        /// Fork name (default: original slug).
        #[arg(long)]
        name: Option<String>,
        /// Target workspace for the fork.
        #[arg(long = "target-workspace")]
        target_workspace: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Create a remote branch.
    CreateBranch {
        /// Branch name to create.
        name: String,
        /// Commit hash or branch to create from (default: current HEAD).
        #[arg(long)]
        from: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Create a remote tag.
    CreateTag {
        /// Tag name to create.
        name: String,
        /// Commit hash to tag (default: current HEAD).
        #[arg(long)]
        target: Option<String>,
        /// Tag message (for annotated tags).
        #[arg(long)]
        message: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List user and group permissions for the repository.
    Permissions {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Manage repository default reviewers.
    #[command(subcommand)]
    DefaultReviewers(DefaultReviewersAction),
}

#[derive(Debug, Subcommand)]
pub enum DefaultReviewersAction {
    /// List default reviewers.
    List {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Add a default reviewer (account UUID or Atlassian account id).
    Add {
        /// Account UUID ({...}) or Atlassian account id. Usernames are not accepted.
        user: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Remove a default reviewer (account UUID or Atlassian account id).
    Remove {
        /// Account UUID ({...}) or Atlassian account id. Usernames are not accepted.
        user: String,
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
#[command(
    after_help = "Examples:\n  bbr batch merge-approved --dry-run             preview the merge plan\n  bbr batch merge-approved --min-approvals 2     require two approvals\n  bbr batch rerun-failed --branch main --yes     retry tonight's red builds\n  bbr batch cleanup-merged-branches --dry-run    see what would be deleted"
)]
pub enum BatchAction {
    /// Merge all approved pull requests.
    MergeApproved {
        /// Limit to this repository slug.
        #[arg(long)]
        repo: Option<String>,
        /// Only show what would be done, don't execute.
        #[arg(long)]
        dry_run: bool,
        /// Merge strategy (merge_commit|squash|fast_forward).
        #[arg(long, value_parser = ["merge_commit", "squash", "fast_forward"])]
        strategy: Option<String>,
        /// Close the source branch after merging (off by default).
        #[arg(long)]
        close_source_branch: bool,
        /// Skip confirmation.
        #[arg(long, short)]
        yes: bool,
        /// Maximum number of items to process (safety cap).
        #[arg(long)]
        max: Option<usize>,
        /// Minimum approvals required before a PR qualifies for auto-merge
        /// (default 1). Counts distinct approving reviewers and participants;
        /// the author's own approval does not count.
        #[arg(long, default_value_t = 1)]
        min_approvals: u32,
    },
    /// Rerun all failed pipelines.
    RerunFailed {
        /// Branch filter (default: all branches).
        #[arg(long)]
        branch: Option<String>,
        /// Limit to this repository slug.
        #[arg(long)]
        repo: Option<String>,
        /// Only show what would be done, don't execute.
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation.
        #[arg(long, short)]
        yes: bool,
        /// Maximum number of items to process (safety cap).
        #[arg(long)]
        max: Option<usize>,
    },
    /// Delete branches that have been merged to their target.
    CleanupMergedBranches {
        /// Limit to this repository slug.
        #[arg(long)]
        repo: Option<String>,
        /// Delete remote branches too.
        #[arg(long)]
        remote: bool,
        /// Only show what would be done, don't execute.
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation.
        #[arg(long, short)]
        yes: bool,
        /// Maximum number of items to process (safety cap).
        #[arg(long)]
        max: Option<usize>,
    },
}

#[derive(Debug, Subcommand)]
pub enum CommitAction {
    /// Commit build-status operations.
    Status {
        #[command(subcommand)]
        action: CommitStatusAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum CommitStatusAction {
    /// Create or update a build status on a commit.
    Set {
        /// Commit hash (defaults to current HEAD).
        commit: Option<String>,
        #[arg(long, help = "status key, unique per integration")]
        key: String,
        #[arg(long, help = "state: successful|failed|inprogress|stopped")]
        state: String,
        #[arg(long, help = "display name")]
        name: Option<String>,
        #[arg(long, help = "target URL")]
        url: Option<String>,
        #[arg(long, help = "short status description")]
        description: Option<String>,
        #[arg(long, help = "branch/ref name to associate with pull requests")]
        refname: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum OpenAction {
    /// Open the repository page.
    Repo,
    /// Open the pull request list for the repo.
    PrList,
    /// Open a pull request (defaults to current branch's open PR).
    Pr { id: Option<u64> },
    /// Open the pipelines list for the repo.
    Pipelines,
    /// Open the latest pipeline for the current branch.
    Ci {
        #[arg(long)]
        branch: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AuthAction {
    /// Store credentials interactively or from explicit inputs (use auth test to verify).
    Setup {
        /// Username (email) for non-interactive setup.
        #[arg(long)]
        username: Option<String>,
        /// API token (visible in shell history/process arguments; prefer --token-stdin).
        #[arg(long, conflicts_with = "token_stdin")]
        token: Option<String>,
        /// Read the API token from piped stdin (up to 64 KiB); requires --username.
        #[arg(long, requires = "username")]
        token_stdin: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Show current credential status.
    Status {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Remove stored credentials.
    Logout {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Validate credentials by calling the API.
    Test {
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Print the config file path.
    Path {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Print the current config as JSON.
    Show {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Set a config value (key value).
    Set {
        /// Config key (e.g. workspace).
        key: String,
        /// Config value.
        value: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum ContextAction {
    /// Create a new context.
    Create {
        /// Context name.
        name: String,
        /// Workspace for the context.
        #[arg(long = "set-workspace", id = "ctx_workspace")]
        workspace: String,
        /// Repository slug for the context (optional).
        #[arg(long = "set-slug", id = "ctx_slug")]
        slug: Option<String>,
        /// Set as active context immediately.
        #[arg(long)]
        set_active: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List all contexts.
    List {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Switch to a context (set it as active).
    Use {
        /// Context name to activate.
        name: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Delete a context.
    Delete {
        /// Context name to delete.
        name: String,
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum WebhookAction {
    /// List webhooks for the current repository.
    List {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// View a specific webhook.
    View {
        /// Webhook UUID.
        uid: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Create a new webhook.
    Create {
        /// Target URL for the webhook.
        #[arg(long)]
        url: String,
        /// Comma-separated list of events (e.g. repo:push,pullrequest:created).
        #[arg(long)]
        events: String,
        /// Human-readable description.
        #[arg(long)]
        description: Option<String>,
        /// Activate the webhook immediately. Pass `--active=false` to create
        /// it disabled (default: true).
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        active: bool,
        /// Shared secret for payload signing.
        #[arg(long, conflicts_with = "secret_stdin")]
        secret: Option<String>,
        /// Read the webhook secret from stdin instead of the command line
        /// (keeps it out of `ps` output and shell history).
        #[arg(long)]
        secret_stdin: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Update an existing webhook.
    Update {
        /// Webhook UUID.
        uid: String,
        /// New target URL.
        #[arg(long)]
        url: Option<String>,
        /// New comma-separated event list.
        #[arg(long)]
        events: Option<String>,
        /// New description.
        #[arg(long)]
        description: Option<String>,
        /// Enable or disable the webhook.
        #[arg(long)]
        active: Option<bool>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Delete a webhook.
    Delete {
        /// Webhook UUID.
        uid: String,
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum SrcAction {
    /// Print raw file content from the remote repository.
    Cat {
        /// File path within the repository.
        path: String,
        /// Git ref (branch, tag, or commit hash; defaults to current branch).
        #[arg(long, short = 'r')]
        git_ref: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List directory contents in the remote repository.
    Ls {
        /// Directory path (default: repo root).
        path: Option<String>,
        /// Git ref (branch, tag, or commit hash; defaults to current branch).
        #[arg(long, short = 'r')]
        git_ref: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum DeployAction {
    /// List deployments in the current repository.
    List {
        /// Limit the number of results.
        #[arg(long, default_value_t = 25, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Show a single deployment (by UUID).
    View {
        /// Deployment UUID.
        deployment_uuid: String,
        /// Poll until the deployment reaches a terminal state (or timeout).
        #[arg(long)]
        wait: bool,
        /// Poll interval in seconds (with --wait).
        #[arg(long, default_value_t = 5)]
        interval: u64,
        /// Give up after this many seconds, 0 for no limit (with --wait). A
        /// timeout exits 1.
        #[arg(long, default_value_t = 600)]
        wait_timeout: u64,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Not available: Bitbucket's API cannot start a deployment (use
    /// `bbr ci trigger`). Kept so scripts get an explanation.
    #[command(hide = true)]
    Trigger {
        /// The environment UUID.
        env_uuid: String,
        /// The commit hash to deploy.
        #[arg(long)]
        commit: String,
        /// Wait for the deployment to reach a terminal state (or timeout).
        #[arg(long)]
        wait: bool,
        /// Poll interval in seconds (with --wait).
        #[arg(long, default_value_t = 5)]
        interval: u64,
        /// Give up after this many seconds (with --wait).
        #[arg(long, default_value_t = 600)]
        wait_timeout: u64,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Not available: Bitbucket's API cannot start a deployment (use
    /// `bbr ci trigger`). Kept so scripts get an explanation.
    #[command(hide = true)]
    Rollback {
        /// The environment UUID.
        env_uuid: String,
        /// Deployment UUID to restore (default: the one before the current top).
        target: Option<String>,
        /// Wait for the new deployment to reach a terminal state (or timeout).
        #[arg(long)]
        wait: bool,
        /// Poll interval in seconds (with --wait).
        #[arg(long, default_value_t = 5)]
        interval: u64,
        /// Give up after this many seconds (with --wait).
        #[arg(long, default_value_t = 600)]
        wait_timeout: u64,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Manage environments.
    Env {
        #[command(subcommand)]
        action: DeployEnvAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum DeployEnvAction {
    /// List environments.
    List {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Create a new environment.
    Create {
        /// Environment name.
        name: String,
        /// Environment type (test|staging|production).
        #[arg(long, value_parser = ["test", "staging", "production"], default_value = "test")]
        env_type: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Manage environment variables.
    Vars {
        #[command(subcommand)]
        action: DeployEnvVarsAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum DeployEnvVarsAction {
    /// List variables for an environment.
    List {
        /// The environment UUID.
        env_uuid: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Set an environment variable (creates or updates).
    Set {
        /// The environment UUID.
        env_uuid: String,
        /// Variable key name.
        key: String,
        /// Variable value (omit when using `--stdin`).
        value: Option<String>,
        /// Read the value from stdin instead of the command line (keeps it
        /// out of `ps` output and shell history).
        #[arg(long, conflicts_with = "value")]
        stdin: bool,
        /// Mark variable as secured/encrypted. Omit on update to preserve
        /// the current setting; pass `--secured=false` to downgrade.
        #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
        secured: Option<bool>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Delete an environment variable.
    Delete {
        /// The environment UUID.
        env_uuid: String,
        /// Variable key name.
        key: String,
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum CiVarsAction {
    /// List pipeline variables.
    List {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Set a pipeline variable (creates or updates).
    Set {
        /// Variable key name.
        key: String,
        /// Variable value. Conflicts with `--stdin`.
        #[arg(long, conflicts_with = "stdin")]
        value: Option<String>,
        /// Read the value from stdin instead of the command line (keeps it
        /// out of `ps` output and shell history).
        #[arg(long)]
        stdin: bool,
        /// Mark variable as secured/encrypted. Omit on update to preserve
        /// the current setting; pass `--secured=false` to downgrade.
        #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
        secured: Option<bool>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Delete a pipeline variable.
    Delete {
        key: String,
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum CiSchedulesAction {
    /// List pipeline schedules.
    List {
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Create a pipeline schedule.
    Create {
        /// Quartz cron expression with 7 fields (second minute hour
        /// day-of-month month day-of-week year), e.g. "0 0 12 * * ? *" for
        /// every day at 12:00 UTC.
        #[arg(long)]
        cron: String,
        /// Branch to run the schedule on.
        #[arg(long)]
        branch: String,
        /// Name of a custom pipeline to run (default: the branch's own pipeline).
        #[arg(long)]
        pipeline: Option<String>,
        /// Whether the schedule is enabled. Pass `--enabled=false` to create
        /// it disabled (default: true).
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        enabled: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// View a pipeline schedule.
    View {
        /// Schedule UUID.
        uuid: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Enable or disable a pipeline schedule.
    Update {
        /// Schedule UUID.
        uuid: String,
        /// Not supported: Bitbucket only lets a schedule be enabled or
        /// disabled. Delete and recreate it to change the cron expression.
        #[arg(long, hide = true)]
        cron: Option<String>,
        /// Enable or disable the schedule.
        #[arg(long)]
        enabled: Option<bool>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Delete a pipeline schedule.
    Delete {
        /// Schedule UUID.
        uuid: String,
        /// Skip confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List executions for a pipeline schedule.
    Executions {
        /// Schedule UUID.
        uuid: String,
        /// Max results to return.
        #[arg(long, default_value_t = 25, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

/// Parsed only so `bbr issue ...` fails with an explanation instead of a usage
/// error: the issue tracker no longer exists, so every subcommand is rejected
/// before any request is made.
#[derive(Debug, Subcommand)]
pub enum IssueAction {
    /// List issues in the repository.
    List {
        /// Limit the number of results.
        #[arg(long, default_value_t = 25, value_parser = parse_limit)]
        limit: u32,
        /// Filter by state (new|open|resolved|on hold|invalid|duplicate|wontfix|closed).
        #[arg(long)]
        status: Option<String>,
        /// Filter by kind (bug|enhancement|proposal|task).
        #[arg(long, value_parser = ["bug", "enhancement", "proposal", "task"])]
        kind: Option<String>,
        /// Filter by priority (trivial|minor|major|critical|blocker).
        #[arg(long, value_parser = ["trivial", "minor", "major", "critical", "blocker"])]
        priority: Option<String>,
        /// Filter by assignee nickname.
        #[arg(long)]
        assignee: Option<String>,
        /// Custom BBQL query.
        #[arg(long)]
        query: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// View a specific issue.
    View {
        /// Issue ID.
        id: u64,
        /// Show comments inline.
        #[arg(long)]
        comments: bool,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Create a new issue.
    Create {
        /// Issue title.
        #[arg(long)]
        title: String,
        /// Issue description body.
        #[arg(long)]
        body: String,
        /// Issue kind (bug|enhancement|proposal|task).
        #[arg(
            long,
            value_parser = ["bug", "enhancement", "proposal", "task"],
            default_value = "bug"
        )]
        kind: String,
        /// Issue priority (trivial|minor|major|critical|blocker).
        #[arg(
            long,
            value_parser = ["trivial", "minor", "major", "critical", "blocker"],
            default_value = "major"
        )]
        priority: String,
        /// Assignee nickname.
        #[arg(long)]
        assignee: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Update an existing issue.
    Update {
        /// Issue ID.
        id: u64,
        /// New title.
        #[arg(long)]
        title: Option<String>,
        /// New description body.
        #[arg(long)]
        body: Option<String>,
        /// New state.
        #[arg(long)]
        status: Option<String>,
        /// New kind.
        #[arg(long, value_parser = ["bug", "enhancement", "proposal", "task"])]
        kind: Option<String>,
        /// New priority.
        #[arg(long, value_parser = ["trivial", "minor", "major", "critical", "blocker"])]
        priority: Option<String>,
        /// New assignee nickname.
        #[arg(long)]
        assignee: Option<String>,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// Post a comment on an issue.
    Comment {
        /// Issue ID.
        id: u64,
        /// Comment body.
        #[arg(long)]
        body: String,
        #[command(flatten)]
        g: GlobalArgs,
    },
    /// List comments on an issue.
    Comments {
        /// Issue ID.
        id: u64,
        /// Limit the number of results.
        #[arg(long, default_value_t = 25, value_parser = parse_limit)]
        limit: u32,
        #[command(flatten)]
        g: GlobalArgs,
    },
}

/// Resolve the API base URL (flag > env > default).
pub fn resolve_api_base(g: &GlobalArgs) -> &str {
    g.api_base.as_deref().unwrap_or(DEFAULT_API_BASE)
}

/// Largest value accepted for any `--limit` flag.
///
/// Unbounded `u32` limits let a typo (or a malicious script) turn
/// `bbr api --paginate` into billions of requests and unbounded memory.
pub const MAX_LIMIT: u32 = 10_000;

/// clap `value_parser` for every `--limit` flag: `1..=MAX_LIMIT`.
/// Longest accepted per-request HTTP timeout (one hour).
pub const MAX_TIMEOUT_SECS: u64 = 3600;

/// Parse `--timeout` / `BBR_TIMEOUT`.
///
/// `0` would make every request time out immediately (a zero `Duration` is a
/// real deadline), so it is rejected rather than silently breaking the CLI.
pub fn parse_timeout_secs(s: &str) -> std::result::Result<u64, String> {
    let n: u64 = s
        .trim()
        .parse()
        .map_err(|_| format!("'{s}' is not a whole number of seconds"))?;
    if n == 0 {
        return Err("must be at least 1 second".to_string());
    }
    if n > MAX_TIMEOUT_SECS {
        return Err(format!("must be <= {MAX_TIMEOUT_SECS} seconds"));
    }
    Ok(n)
}

pub fn parse_limit(s: &str) -> std::result::Result<u32, String> {
    let n: u32 = s
        .trim()
        .parse()
        .map_err(|_| format!("'{s}' is not a whole number"))?;
    if n == 0 {
        return Err("must be at least 1".to_string());
    }
    if n > MAX_LIMIT {
        return Err(format!("must be <= {MAX_LIMIT}"));
    }
    Ok(n)
}

/// Parse the command line, without touching the async runtime.
///
/// Returns `Err(exit_code)` when clap handled the invocation itself (help,
/// version, or a usage error) and `main` should exit with that code. Doing
/// this before building a Tokio runtime keeps `bbr --help` and `bbr --version`
/// free of thread setup.
pub fn parse_args() -> std::result::Result<Cli, ExitCode> {
    match Cli::try_parse() {
        Ok(c) => Ok(c),
        Err(e) => {
            use clap::error::ErrorKind as K;
            match e.kind() {
                // Help/version are successful usage paths (exit 0).
                K::DisplayHelp | K::DisplayVersion => {
                    e.print().ok();
                    if matches!(e.kind(), K::DisplayHelp) {
                        println!();
                    }
                    Err(ExitCode::SUCCESS)
                }
                // Everything else is a usage error. Use a distinct code so
                // scripts can tell bad input from operation failure.
                _ => {
                    let _ = e.print();
                    Err(ExitCode::from(USAGE_ERROR_EXIT))
                }
            }
        }
    }
}

/// Run the parsed command. `rt` is the runtime `main` built (also used by the
/// few call sites that need to block on an async helper).
pub fn run(cli: Cli, rt: &tokio::runtime::Runtime) -> ExitCode {
    let _guard = rt.enter();
    init_tracing(cli.global.verbose, cli.global.quiet);

    // Set color override before any Theme access.
    // --no-color takes precedence over --color.
    if cli.global.no_color || cli.global.color == ColorChoice::Never {
        crate::output::theme::Theme::set_color_override(false);
    } else if cli.global.color == ColorChoice::Always {
        crate::output::theme::Theme::set_color_override(true);
    }
    // ColorChoice::Auto: let Theme decide based on NO_COLOR + TTY detection.

    // Set unicode override before any Theme access
    if cli.global.no_unicode {
        crate::output::theme::Theme::set_unicode_override(false);
    }

    // Point the `colored` crate at the decision made above (flags, then
    // CLICOLOR_FORCE / NO_COLOR / CLICOLOR, then TTY). It keeps its own global
    // switch, which would otherwise ignore `--color always` on a pipe.
    crate::output::theme::Theme::apply_color_policy();

    // Remember the JSON flag before `cli` is moved into dispatch().
    let json = cli.global.json;
    let result: Result<()> = rt.block_on(crate::dispatch::dispatch(cli));

    match result {
        Ok(()) => AppExitCode::Success.as_process(),
        // Downstream consumers closing the pipe early (`bbr status | head`,
        // a pager quit with `q`) is normal; exit quietly like standard tools.
        Err(crate::error::BitbucketError::Io(e)) if e.kind() == std::io::ErrorKind::BrokenPipe => {
            AppExitCode::Success.as_process()
        }
        Err(e) if json => report_json(&e),
        Err(e) => report(&e),
    }
}

fn init_tracing(verbose: u8, quiet: bool) {
    crate::logging::init(verbose);
    if quiet {
        crate::logging::silence();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_error_exit_is_distinct_from_generic() {
        assert_ne!(USAGE_ERROR_EXIT, AppExitCode::Generic as u8);
        assert_ne!(USAGE_ERROR_EXIT, AppExitCode::Auth as u8);
        assert_eq!(USAGE_ERROR_EXIT, 64);
    }

    #[test]
    fn timeout_must_be_a_positive_bounded_number_of_seconds() {
        assert_eq!(parse_timeout_secs("30"), Ok(30));
        assert_eq!(parse_timeout_secs(" 1 "), Ok(1));
        assert_eq!(parse_timeout_secs("3600"), Ok(3600));
        for bad in ["0", "3601", "-5", "1.5", "", "abc"] {
            assert!(parse_timeout_secs(bad).is_err(), "{bad:?}");
        }
    }
}

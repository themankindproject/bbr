//! Pull request endpoints and types.

use serde::{Deserialize, Serialize};

use super::BitbucketClient;
use crate::error::{BitbucketError, Result};

/// Filter for listing pull requests. Matches Bitbucket's `q=state="..."` filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    Open,
    Merged,
    Declined,
    All,
}

impl PrState {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "open" | "" => PrState::Open,
            "merged" => PrState::Merged,
            "declined" => PrState::Declined,
            "all" => PrState::All,
            other => {
                return Err(BitbucketError::Usage(format!(
                    "invalid --state '{other}' (expected open|merged|declined|all)"
                )))
            }
        })
    }

    pub fn as_query(&self) -> Option<&'static str> {
        match self {
            PrState::Open => Some("OPEN"),
            PrState::Merged => Some("MERGED"),
            PrState::Declined => Some("DECLINED"),
            PrState::All => None,
        }
    }
}

/// A single pull request as returned by the Bitbucket API.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PullRequest {
    pub id: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub comment_count: u64,
    #[serde(default)]
    pub task_count: u64,
    #[serde(default)]
    pub close_source_branch: bool,
    #[serde(default)]
    pub created_on: Option<String>,
    #[serde(default)]
    pub updated_on: Option<String>,
    pub source: BranchRef,
    pub destination: BranchRef,
    #[serde(default)]
    pub links: Links,
    #[serde(default)]
    pub author: Option<Participant>,
    #[serde(default)]
    pub participants: Vec<Participant>,
    #[serde(default)]
    pub reviewers: Vec<Participant>,
    #[serde(default)]
    pub summary: Option<Markdown>,
    #[serde(default)]
    pub draft: bool,
}

impl PullRequest {
    pub fn web_url(&self) -> Option<&str> {
        self.links.html.href.as_deref()
    }

    pub fn source_branch(&self) -> &str {
        self.source
            .branch
            .as_ref()
            .map(|b| b.name.as_str())
            .unwrap_or_default()
    }

    pub fn destination_branch(&self) -> &str {
        self.destination
            .branch
            .as_ref()
            .map(|b| b.name.as_str())
            .unwrap_or_default()
    }
}

/// `{branch_name} -> {branch_name}` plus repo metadata.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BranchRef {
    #[serde(default)]
    pub branch: Option<Named>,
    #[serde(default)]
    pub repository: Option<RepoRef>,
    #[serde(default)]
    pub commit: Option<CommitRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Named {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoRef {
    #[serde(default)]
    pub full_name: String,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub uuid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitRef {
    pub hash: String,
    #[serde(default)]
    pub links: Option<Links>,
}

/// Hypermedia links bag (`{ html: { href }, self: { href } }`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Links {
    #[serde(default)]
    pub html: Link,
    #[serde(default, rename = "self")]
    pub self_: Option<Link>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Link {
    pub href: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Participant {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub approved: bool,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub state: Option<String>,
}

/// A reviewer's effective state after merging the `reviewers` and
/// `participants` arrays. Bitbucket puts approval state on participants; the
/// `reviewers` array is the requested-reviewer list and may not carry it.
#[derive(Debug, Clone, Serialize)]
pub struct ReviewerSummary {
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    pub role: String,
    pub approved: bool,
    pub changes_requested: bool,
    pub pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

impl PullRequest {
    /// Merge the requested reviewers with the participant records so approval
    /// and changes-requested decisions are taken from the authoritative
    /// `participants` array.
    pub fn reviewer_summaries(&self) -> Vec<ReviewerSummary> {
        struct Entry {
            participant: Participant,
            requested: bool,
        }

        let mut entries: Vec<Entry> = Vec::new();
        let mut merge = |p: &Participant, requested: bool| {
            let p = &p.with_hoisted_identity();
            if let Some(entry) = entries.iter_mut().find(|e| e.participant.same_person(p)) {
                entry.requested |= requested;
                entry.participant.approved |= p.approved;
                if p.state.is_some() {
                    entry.participant.state = p.state.clone();
                }
                if entry.participant.display_name.is_empty() {
                    entry.participant.display_name = p.display_name.clone();
                }
                if entry.participant.uuid.is_none() {
                    entry.participant.uuid = p.uuid.clone();
                }
                if entry.participant.nickname.is_none() {
                    entry.participant.nickname = p.nickname.clone();
                }
                if !p.role.is_empty() {
                    entry.participant.role = p.role.clone();
                }
            } else {
                entries.push(Entry {
                    participant: p.clone(),
                    requested,
                });
            }
        };

        for r in &self.reviewers {
            merge(r, true);
        }
        for p in &self.participants {
            let matters = p.role.eq_ignore_ascii_case("REVIEWER")
                || p.is_approved()
                || p.is_changes_requested();
            if matters {
                merge(p, false);
            }
        }

        entries
            .into_iter()
            .map(|entry| {
                let p = entry.participant;
                let approved = p.is_approved();
                let changes_requested = p.is_changes_requested();
                let name = if !p.display_name.is_empty() {
                    p.display_name
                } else if let Some(user) = &p.user {
                    user.display_name.clone()
                } else {
                    p.nickname
                        .clone()
                        .unwrap_or_else(|| "(reviewer)".to_string())
                };
                ReviewerSummary {
                    display_name: name,
                    uuid: p.uuid,
                    role: if p.role.is_empty() {
                        "REVIEWER".to_string()
                    } else {
                        p.role
                    },
                    approved,
                    changes_requested,
                    pending: !approved && !changes_requested,
                    state: p.state,
                }
            })
            .collect()
    }
}

impl Participant {
    /// True when the participant has approved (bool flag or Bitbucket `state`).
    pub fn is_approved(&self) -> bool {
        self.approved
            || self
                .state
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("approved"))
    }

    pub fn is_changes_requested(&self) -> bool {
        self.state
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("changes_requested"))
    }

    /// Identity fields live at the top level for accounts (`author`,
    /// `reviewers`) but under `user` for `participants` entries
    /// (`{user, role, approved, state}`). These accessors read either shape.
    pub fn effective_uuid(&self) -> Option<&str> {
        self.uuid
            .as_deref()
            .or_else(|| self.user.as_ref()?.uuid.as_deref())
            .filter(|s| !s.is_empty())
    }

    pub fn effective_nickname(&self) -> Option<&str> {
        self.nickname
            .as_deref()
            .or_else(|| self.user.as_ref()?.nickname.as_deref())
            .filter(|s| !s.is_empty())
    }

    pub fn effective_display_name(&self) -> &str {
        if !self.display_name.is_empty() {
            return &self.display_name;
        }
        self.user
            .as_ref()
            .map(|u| u.display_name.as_str())
            .unwrap_or_default()
    }

    /// Identity match across `reviewers` and `participants` entries, which
    /// Bitbucket returns in different shapes for the same user: prefer UUID,
    /// fall back to nickname, then display name. When both sides carry a
    /// UUID it is decisive: two different people can share a display name.
    pub fn same_person(&self, other: &Participant) -> bool {
        if let (Some(a), Some(b)) = (self.effective_uuid(), other.effective_uuid()) {
            return crate::api::pipeline::normalize_uuid(a)
                .eq_ignore_ascii_case(&crate::api::pipeline::normalize_uuid(b));
        }
        if let (Some(a), Some(b)) = (self.effective_nickname(), other.effective_nickname()) {
            return a == b;
        }
        let name = self.effective_display_name();
        !name.is_empty() && name == other.effective_display_name()
    }

    /// A copy with `user.*` identity hoisted to the top-level fields.
    fn with_hoisted_identity(&self) -> Participant {
        let mut p = self.clone();
        if p.display_name.is_empty() {
            p.display_name = self.effective_display_name().to_string();
        }
        if p.uuid.is_none() {
            p.uuid = self.effective_uuid().map(str::to_string);
        }
        if p.nickname.is_none() {
            p.nickname = self.effective_nickname().map(str::to_string);
        }
        p
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    // `fields=` filters can omit it; a missing name must not fail the decode.
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub links: Option<Links>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Markdown {
    #[serde(default)]
    pub raw: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommentParentRef {
    #[serde(default)]
    pub id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullRequestComment {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub content: Option<Markdown>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub parent: Option<CommentParentRef>,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub created_on: Option<String>,
    #[serde(default)]
    pub updated_on: Option<String>,
    #[serde(default)]
    pub links: Links,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullRequestTask {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub content: Option<Markdown>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub creator: Option<User>,
    #[serde(default)]
    pub assignee: Option<User>,
    #[serde(default)]
    pub created_on: Option<String>,
    #[serde(default)]
    pub updated_on: Option<String>,
    #[serde(default)]
    pub links: Links,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullRequestConflict {
    #[serde(default)]
    pub path: String,
    /// The API calls this `scenario` (`content`, `delete_modify`, ...).
    #[serde(default, alias = "scenario")]
    pub conflict_type: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

/// Body for `POST /repositories/{ws}/{slug}/pullrequests`.
#[derive(Debug, Serialize)]
pub struct CreatePrRequest {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub source: CreateBranchRef,
    pub destination: CreateBranchRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close_source_branch: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<ReviewerRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct CreateBranchRef {
    pub branch: CreateNamed,
}

#[derive(Debug, Serialize)]
pub struct CreateNamed {
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct ReviewerRef {
    pub uuid: String,
}

/// Body for `POST /repositories/{ws}/{slug}/pullrequests/{id}/comments`.
#[derive(Debug, Serialize)]
pub struct CreateCommentRequest {
    pub content: CommentContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<CommentParent>,
}

#[derive(Debug, Serialize)]
pub struct CommentParent {
    pub id: u64,
}

#[derive(Debug, Serialize)]
pub struct CommentContent {
    pub raw: String,
}

/// Body for `PUT /repositories/{ws}/{slug}/pullrequests/{id}`.
#[derive(Debug, Default, Serialize)]
pub struct UpdatePrRequest {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close_source_branch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Vec<ReviewerRef>>,
    /// New destination branch (retargets an open pull request).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<CreateBranchRef>,
}

impl CreateBranchRef {
    /// Reference a branch by name.
    pub fn named(name: &str) -> Self {
        CreateBranchRef {
            branch: CreateNamed {
                name: name.to_string(),
            },
        }
    }
}

/// Body for `POST /repositories/{ws}/{slug}/pullrequests/{id}/merge`.
#[derive(Debug, Serialize)]
pub struct MergePrRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close_source_branch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_strategy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// How long [`BitbucketClient::merge_pr`] waits for an accepted (202) merge.
const MERGE_POLL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
const MERGE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// Largest `pagelen` the pull-request list endpoint accepts.
const MAX_PR_PAGELEN: u32 = 50;

/// Upper bound on open pull requests examined for one source branch.
const MAX_BRANCH_PR_SCAN: usize = 1000;

/// Upper bound on pull requests examined for a client-side name filter.
const MAX_NAME_FILTER_SCAN: usize = 1000;

/// Participant identity is nested under `user` (the API has no top-level
/// identity on participant entries).
const PARTICIPANT_FIELDS: &str = "participants.user.display_name,participants.user.uuid,\
     participants.user.nickname,participants.role,participants.approved,participants.state";

/// Reviewers are plain accounts.
const REVIEWER_FIELDS: &str = "reviewers.display_name,reviewers.uuid,reviewers.nickname";

const PR_LIST_FIELDS: &str = "values.id,values.state,values.title,values.draft,\
     values.source.branch.name,values.source.commit.hash,values.destination.branch.name,\
     values.author.display_name,values.author.uuid,values.author.nickname,values.links.html.href,\
     values.comment_count,values.task_count,values.close_source_branch,values.updated_on,\
     values.reviewers.display_name,values.reviewers.uuid,values.reviewers.nickname,\
     values.participants.user.display_name,values.participants.user.uuid,\
     values.participants.user.nickname,values.participants.role,values.participants.approved,\
     values.participants.state";

/// A pull request whose source lives in `full_name` (`ws/slug`). A missing
/// source repository is kept: field-filtered or legacy payloads omit it.
fn is_from_repository(pr: &PullRequest, full_name: &str) -> bool {
    pr.source
        .repository
        .as_ref()
        .map(|r| r.full_name.trim())
        .filter(|name| !name.is_empty())
        .is_none_or(|name| name.eq_ignore_ascii_case(full_name))
}

/// How an `--author`/`--reviewer` value identifies a user.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UserFilter {
    /// Braced account UUID: filtered server-side.
    Uuid(String),
    /// Atlassian account id: filtered server-side.
    AccountId(String),
    /// Display name or nickname: matched client-side.
    Name(String),
}

impl UserFilter {
    fn parse(flag: &str, raw: &str) -> Result<Self> {
        let value = raw.trim();
        if value.is_empty() || value.contains('"') {
            return Err(BitbucketError::Usage(format!(
                "invalid {flag} value: it must be non-empty and contain no double-quotes"
            )));
        }
        if is_uuid(value) {
            return Ok(UserFilter::Uuid(super::pipeline::ensure_uuid_braces(value)));
        }
        if is_account_id(value) {
            return Ok(UserFilter::AccountId(value.to_string()));
        }
        Ok(UserFilter::Name(value.to_string()))
    }

    fn is_name(&self) -> bool {
        matches!(self, UserFilter::Name(_))
    }

    fn server_clause(&self, field: &str) -> Option<String> {
        match self {
            UserFilter::Uuid(uuid) => {
                Some(format!("{field}.uuid%3D%22{}%22", super::url_encode(uuid)))
            }
            UserFilter::AccountId(id) => Some(format!(
                "{field}.account_id%3D%22{}%22",
                super::url_encode(id)
            )),
            UserFilter::Name(_) => None,
        }
    }

    fn matches(&self, p: &Participant) -> bool {
        match self {
            UserFilter::Name(name) => {
                p.effective_display_name().eq_ignore_ascii_case(name)
                    || p.effective_nickname()
                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
            }
            UserFilter::Uuid(uuid) => p.effective_uuid().is_some_and(|u| {
                super::pipeline::normalize_uuid(u)
                    .eq_ignore_ascii_case(&super::pipeline::normalize_uuid(uuid))
            }),
            UserFilter::AccountId(_) => true,
        }
    }
}

/// A UUID in 8-4-4-4-12 hex form, braced or not.
fn is_uuid(value: &str) -> bool {
    let inner = value
        .strip_prefix('{')
        .and_then(|v| v.strip_suffix('}'))
        .unwrap_or(value);
    let groups: Vec<&str> = inner.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Atlassian account ids: `<number>:<uuid>` or a legacy 24-hex-digit id.
fn is_account_id(value: &str) -> bool {
    match value.split_once(':') {
        Some((prefix, rest)) => {
            !prefix.is_empty()
                && prefix.bytes().all(|b| b.is_ascii_digit())
                && !rest.is_empty()
                && rest.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        }
        None => value.len() == 24 && value.bytes().all(|b| b.is_ascii_hexdigit()),
    }
}

impl BitbucketClient {
    /// `GET /repositories/{ws}/{slug}/pullrequests`
    ///
    /// Follows `next` links until `limit` pull requests are collected (the
    /// endpoint caps `pagelen` at 50 and rejects larger values).
    ///
    /// `author`/`reviewer` accept an account UUID or an Atlassian account id
    /// (filtered server-side) or a display name/nickname. The API cannot
    /// filter on names (`author.display_name` is not a filterable field), so
    /// names are matched client-side over at most [`MAX_NAME_FILTER_SCAN`]
    /// pull requests.
    #[allow(clippy::too_many_arguments)]
    pub async fn list_prs(
        &self,
        workspace: &str,
        slug: &str,
        state: PrState,
        limit: u32,
        author: Option<&str>,
        source_branch: Option<&str>,
        reviewer: Option<&str>,
        sort: Option<&str>,
        order: Option<&str>,
    ) -> Result<Vec<PullRequest>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let pagelen = limit.min(MAX_PR_PAGELEN);
        let sort_field = match sort.unwrap_or("updated_on") {
            field @ ("updated_on" | "created_on" | "title" | "id") => field,
            other => {
                return Err(BitbucketError::Usage(format!(
                    "invalid --sort '{other}' (expected updated_on|created_on|title|id)"
                )))
            }
        };
        let sort_prefix = if order == Some("asc") { "" } else { "-" };

        let mut q_parts: Vec<String> = Vec::new();
        if let Some(s) = state.as_query() {
            q_parts.push(format!("state%3D%22{s}%22"));
        }
        let author = author
            .map(|a| UserFilter::parse("--author", a))
            .transpose()?;
        let reviewer = reviewer
            .map(|r| UserFilter::parse("--reviewer", r))
            .transpose()?;
        if let Some(clause) = author.as_ref().and_then(|f| f.server_clause("author")) {
            q_parts.push(clause);
        }
        if let Some(clause) = reviewer.as_ref().and_then(|f| f.server_clause("reviewers")) {
            q_parts.push(clause);
        }
        if let Some(b) = source_branch {
            if b.contains('"') {
                return Err(BitbucketError::Usage(
                    "invalid --source-branch filter value: double-quotes are not allowed"
                        .to_string(),
                ));
            }
            q_parts.push(format!(
                "source.branch.name%3D%22{}%22",
                super::url_encode(b)
            ));
        }

        let q_param = if q_parts.is_empty() {
            String::new()
        } else {
            format!("&q={}", q_parts.join("+AND+"))
        };
        // Without a state filter the API returns only OPEN pull requests.
        // `state` may be repeated, which keeps "all" sorted and paginated
        // server-side.
        let state_param = if state == PrState::All {
            "&state=OPEN&state=MERGED&state=DECLINED&state=SUPERSEDED"
        } else {
            ""
        };

        // Include next/size/pagelen so pagination metadata survives the fields
        // filter. uuid fields are required by the dashboard's identity matching
        // and by reviewer add/remove round-trips; participant identity lives
        // under `participants.user`.
        let fields = format!(
            "{PR_LIST_FIELDS},values.created_on,values.source.repository.full_name,\
             size,page,pagelen,next,previous"
        );
        let path = format!(
            "/repositories/{workspace}/{slug}/pullrequests?\
             fields={fields}&pagelen={pagelen}&sort={sort_prefix}{sort_field}{state_param}{q_param}"
        );

        let client_side = |pr: &PullRequest| {
            author
                .as_ref()
                .is_none_or(|f| !f.is_name() || pr.author.as_ref().is_some_and(|a| f.matches(a)))
                && reviewer.as_ref().is_none_or(|f| {
                    !f.is_name()
                        || pr.reviewers.iter().any(|r| f.matches(r))
                        || pr
                            .participants
                            .iter()
                            .any(|p| p.role.eq_ignore_ascii_case("REVIEWER") && f.matches(p))
                })
        };
        let needs_scan = author.as_ref().is_some_and(UserFilter::is_name)
            || reviewer.as_ref().is_some_and(UserFilter::is_name);
        if !needs_scan {
            return self.fetch_paginated(&path, limit as usize).await;
        }
        let (prs, exhausted) = self
            .fetch_filtered(&path, limit as usize, MAX_NAME_FILTER_SCAN, client_side)
            .await?;
        if exhausted {
            crate::log_warn!(
                "stopped after scanning {MAX_NAME_FILTER_SCAN} pull requests for a name filter; \
                 pass an account UUID ({{...}}) to filter server-side"
            );
        }
        Ok(prs)
    }

    /// `GET /repositories/{ws}/{slug}/pullrequests/{id}`
    ///
    /// `reviewers.uuid` is included deliberately: add/remove reviewer
    /// round-trips rebuild the reviewer list from this response, and
    /// without the UUIDs every existing reviewer would be dropped.
    pub async fn get_pr(&self, workspace: &str, slug: &str, id: u64) -> Result<PullRequest> {
        let path = format!(
            "/repositories/{workspace}/{slug}/pullrequests/{id}?\
             fields=id,state,title,description,draft,created_on,updated_on,\
             source.branch.name,source.commit.hash,source.repository.full_name,source.repository.type,\
             destination.branch.name,destination.commit.hash,\
             author.display_name,author.uuid,author.nickname,links.html.href,\
             comment_count,task_count,close_source_branch,\
             {PARTICIPANT_FIELDS},{REVIEWER_FIELDS}"
        );
        self.send(reqwest::Method::GET, &path, None).await
    }

    /// Look up open PRs whose source branch is `branch`.
    /// Like [`prs_for_branch`] but omits `participants`/`reviewers` fields —
    /// lighter and faster when you only need PR identity.
    pub async fn pr_for_branch_light(
        &self,
        workspace: &str,
        slug: &str,
        branch: &str,
    ) -> Result<Option<PullRequest>> {
        Ok(self
            .prs_for_branch_inner(workspace, slug, branch, false, Some(1))
            .await?
            .into_iter()
            .next())
    }

    /// Look up all open PRs whose source branch is `branch` in this
    /// repository (pull requests from forks that reuse the branch name are
    /// excluded).
    pub async fn prs_for_branch(
        &self,
        workspace: &str,
        slug: &str,
        branch: &str,
    ) -> Result<Vec<PullRequest>> {
        self.prs_for_branch_inner(workspace, slug, branch, true, None)
            .await
    }

    async fn prs_for_branch_inner(
        &self,
        workspace: &str,
        slug: &str,
        branch: &str,
        include_reviewers: bool,
        limit: Option<usize>,
    ) -> Result<Vec<PullRequest>> {
        // A single-PR lookup asks for one PR per page: one request in the
        // common case, a few more only when fork PRs share the branch name.
        let pagelen = limit.map_or(MAX_PR_PAGELEN as usize, |l| {
            l.clamp(1, MAX_PR_PAGELEN as usize)
        });
        let reviewer_fields = if include_reviewers {
            format!(
                ",values.{},values.{}",
                PARTICIPANT_FIELDS.replace(',', ",values."),
                REVIEWER_FIELDS.replace(',', ",values.")
            )
        } else {
            String::new()
        };
        let path = format!(
            "/repositories/{workspace}/{slug}/pullrequests?\
             fields=values.id,values.state,values.title,values.draft,\
             values.source.branch.name,values.source.commit.hash,values.source.repository.full_name,\
             values.destination.branch.name,\
             values.author.display_name,values.author.uuid,values.links.html.href,\
             values.comment_count,values.task_count,values.close_source_branch,\
             values.updated_on,values.created_on,values.description,\
             size,page,pagelen,next{reviewer_fields}&\
             pagelen={pagelen}&sort=-updated_on&\
             q=source.branch.name%3D%22{}%22+AND+state%3D%22OPEN%22",
            super::url_encode(branch),
        );
        let full_name = format!("{workspace}/{slug}");
        let (prs, _) = self
            .fetch_filtered(
                &path,
                limit.unwrap_or(usize::MAX),
                MAX_BRANCH_PR_SCAN,
                |pr: &PullRequest| is_from_repository(pr, &full_name),
            )
            .await?;
        Ok(prs)
    }

    /// `POST /repositories/{ws}/{slug}/pullrequests`
    pub async fn create_pr(
        &self,
        workspace: &str,
        slug: &str,
        body: &CreatePrRequest,
    ) -> Result<PullRequest> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests");
        self.post(&path, body).await
    }

    /// `POST /repositories/{ws}/{slug}/pullrequests/{id}/comments`
    pub async fn comment_pr(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        text: &str,
        reply_to: Option<u64>,
    ) -> Result<()> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}/comments");
        let body = CreateCommentRequest {
            content: CommentContent {
                raw: text.to_string(),
            },
            parent: reply_to.map(|p| CommentParent { id: p }),
        };
        let _: serde_json::Value = self.post(&path, &body).await?;
        Ok(())
    }

    /// `DELETE /repositories/{ws}/{slug}/pullrequests/{id}/comments/{comment_id}`
    ///
    /// Deleting a comment that has visible replies marks it as deleted rather
    /// than removing it, to preserve the comment tree (Bitbucket behavior).
    pub async fn delete_pr_comment(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        comment_id: u64,
    ) -> Result<()> {
        let path =
            format!("/repositories/{workspace}/{slug}/pullrequests/{id}/comments/{comment_id}");
        self.send_empty(reqwest::Method::DELETE, &path, None).await
    }

    /// `PUT /repositories/{ws}/{slug}/pullrequests/{id}`
    pub async fn update_pr(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        body: &UpdatePrRequest,
    ) -> Result<PullRequest> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}");
        let raw = serde_json::to_string(body)?;
        self.send(reqwest::Method::PUT, &path, Some(&raw)).await
    }

    /// Add a reviewer (by UUID) to an existing pull request.
    pub async fn add_pr_reviewer(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        uuid: &str,
    ) -> Result<PullRequest> {
        let uuid = super::pipeline::ensure_uuid_braces(uuid);
        let pr = self.get_pr(workspace, slug, id).await?;
        let mut reviewers: Vec<ReviewerRef> = pr
            .reviewers
            .iter()
            .filter_map(|r| r.uuid.as_ref().map(|u| ReviewerRef { uuid: u.clone() }))
            .collect();
        if !reviewers.iter().any(|r| {
            super::pipeline::normalize_uuid(&r.uuid) == super::pipeline::normalize_uuid(&uuid)
        }) {
            reviewers.push(ReviewerRef { uuid });
        }
        let body = UpdatePrRequest {
            title: pr.title,
            description: None,
            close_source_branch: None,
            reviewers: Some(reviewers),
            destination: None,
        };
        self.update_pr(workspace, slug, id, &body).await
    }

    /// Remove a reviewer (by UUID) from an existing pull request.
    pub async fn remove_pr_reviewer(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        uuid: &str,
    ) -> Result<PullRequest> {
        let want = super::pipeline::normalize_uuid(uuid);
        let pr = self.get_pr(workspace, slug, id).await?;
        let reviewers: Vec<ReviewerRef> = pr
            .reviewers
            .iter()
            .filter_map(|r| {
                let u = r.uuid.as_ref()?;
                if super::pipeline::normalize_uuid(u) == want {
                    None
                } else {
                    Some(ReviewerRef { uuid: u.clone() })
                }
            })
            .collect();
        let body = UpdatePrRequest {
            title: pr.title,
            description: None,
            close_source_branch: None,
            reviewers: Some(reviewers),
            destination: None,
        };
        self.update_pr(workspace, slug, id, &body).await
    }

    /// `POST /repositories/{ws}/{slug}/pullrequests/{id}/merge`
    ///
    /// A synchronous merge answers with the merged pull request. A merge
    /// queue, or a merge that outlives the server's synchronous window,
    /// answers `202 Accepted` with no pull request in the body; the pull
    /// request is then polled until it leaves `OPEN` or
    /// [`MERGE_POLL_TIMEOUT`] elapses. Callers must check the returned
    /// `state`: `OPEN` means the merge is accepted but still queued.
    pub async fn merge_pr(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        body: Option<&MergePrRequest>,
    ) -> Result<PullRequest> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}/merge");
        let raw = body
            .map(|b| {
                serde_json::to_string(b).map_err(|e| {
                    BitbucketError::Other(format!("failed to serialize merge request: {e}"))
                })
            })
            .transpose()?;
        let response: serde_json::Value = self
            .send(reqwest::Method::POST, &path, raw.as_deref())
            .await?;
        if response.get("id").is_some() {
            return Ok(serde_json::from_value(response)?);
        }
        let deadline = tokio::time::Instant::now() + MERGE_POLL_TIMEOUT;
        loop {
            let pr = self.get_pr(workspace, slug, id).await?;
            if !pr.state.eq_ignore_ascii_case("OPEN") || tokio::time::Instant::now() >= deadline {
                return Ok(pr);
            }
            tokio::time::sleep(MERGE_POLL_INTERVAL).await;
        }
    }

    /// `POST /repositories/{ws}/{slug}/pullrequests/{id}/approve`
    pub async fn approve_pr(&self, workspace: &str, slug: &str, id: u64) -> Result<()> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}/approve");
        let _: serde_json::Value = self.send(reqwest::Method::POST, &path, Some("{}")).await?;
        Ok(())
    }

    /// `DELETE /repositories/{ws}/{slug}/pullrequests/{id}/approve`
    pub async fn unapprove_pr(&self, workspace: &str, slug: &str, id: u64) -> Result<()> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}/approve");
        let _: serde_json::Value = self.send(reqwest::Method::DELETE, &path, None).await?;
        Ok(())
    }

    /// `POST /repositories/{ws}/{slug}/pullrequests/{id}/decline`
    pub async fn decline_pr(&self, workspace: &str, slug: &str, id: u64) -> Result<PullRequest> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}/decline");
        self.send(reqwest::Method::POST, &path, Some("{}")).await
    }

    /// `GET /repositories/{ws}/{slug}/pullrequests/{id}/diff`
    ///
    /// Raw bytes: a diff embeds file contents in whatever encoding the files
    /// use, so it is not necessarily UTF-8 (see [`crate::diff::decode_raw`]).
    pub async fn pr_diff(&self, workspace: &str, slug: &str, id: u64) -> Result<Vec<u8>> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}/diff");
        self.send_raw_bytes(&path, "application/x-diff, text/plain")
            .await
    }

    /// `GET /repositories/{ws}/{slug}/pullrequests/{id}/diffstat`
    ///
    /// The endpoint redirects to the repository diffstat and is paginated;
    /// fetching only the first page silently undercounted large PRs.
    pub async fn pr_diffstat(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
    ) -> Result<serde_json::Value> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}/diffstat");
        let page: super::Paginated<serde_json::Value> =
            self.send(reqwest::Method::GET, &path, None).await?;
        let total = page.size;
        let values = self.paginate_from(page, &path, usize::MAX).await?;
        Ok(serde_json::json!({
            "size": if total == 0 { values.len() as u64 } else { total },
            "values": values,
        }))
    }

    /// `GET /repositories/{ws}/{slug}/pullrequests/{id}/patch`
    ///
    /// Raw bytes, like [`Self::pr_diff`]: `git am` needs them unchanged.
    pub async fn pr_patch(&self, workspace: &str, slug: &str, id: u64) -> Result<Vec<u8>> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}/patch");
        self.send_raw_bytes(&path, "application/x-patch, text/plain")
            .await
    }

    /// `POST /repositories/{ws}/{slug}/pullrequests/{id}/approve` plus a comment.
    ///
    /// Approves first: the approval is the primary action, and posting the
    /// comment first left an orphan comment (duplicated on every retry)
    /// whenever the approval was then refused.
    pub async fn approve_pr_with_comment(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        message: &str,
    ) -> Result<()> {
        self.approve_pr(workspace, slug, id).await?;
        self.comment_pr(workspace, slug, id, message, None)
            .await
            .map_err(|e| {
                BitbucketError::Other(format!(
                    "PR #{id} was approved, but posting the comment failed: {e}"
                ))
            })
    }

    /// `GET /repositories/{ws}/{slug}/pullrequests/{id}/comments`
    pub async fn pr_comments(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        limit: u32,
    ) -> Result<Vec<PullRequestComment>> {
        let pagelen = limit.min(100);
        let path = format!(
            "/repositories/{workspace}/{slug}/pullrequests/{id}/comments?pagelen={pagelen}"
        );
        self.fetch_paginated(&path, limit as usize).await
    }

    /// `GET /repositories/{ws}/{slug}/pullrequests/{id}/tasks`
    pub async fn pr_tasks(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        limit: u32,
    ) -> Result<Vec<PullRequestTask>> {
        let pagelen = limit.min(100);
        let path =
            format!("/repositories/{workspace}/{slug}/pullrequests/{id}/tasks?pagelen={pagelen}");
        self.fetch_paginated(&path, limit as usize).await
    }

    /// `GET /repositories/{ws}/{slug}/pullrequests/{id}/commits`
    pub async fn pr_commits(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        limit: u32,
    ) -> Result<Vec<super::repo::Commit>> {
        let pagelen = limit.min(100);
        let path =
            format!("/repositories/{workspace}/{slug}/pullrequests/{id}/commits?pagelen={pagelen}");
        self.fetch_paginated(&path, limit as usize).await
    }

    /// `GET /repositories/{ws}/{slug}/pullrequests/{id}/statuses`
    pub async fn pr_statuses(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        limit: u32,
    ) -> Result<Vec<super::status::BuildStatus>> {
        let pagelen = limit.min(100);
        let path = format!(
            "/repositories/{workspace}/{slug}/pullrequests/{id}/statuses?pagelen={pagelen}"
        );
        self.fetch_paginated(&path, limit as usize).await
    }

    /// `GET /repositories/{ws}/{slug}/pullrequests/{id}/conflicts`
    pub async fn pr_conflicts(
        &self,
        workspace: &str,
        slug: &str,
        id: u64,
        limit: u32,
    ) -> Result<Vec<PullRequestConflict>> {
        let pagelen = limit.min(100);
        let path = format!(
            "/repositories/{workspace}/{slug}/pullrequests/{id}/conflicts?pagelen={pagelen}"
        );
        self.fetch_paginated(&path, limit as usize).await
    }

    /// `POST /repositories/{ws}/{slug}/pullrequests/{id}/request-changes`
    pub async fn request_pr_changes(&self, workspace: &str, slug: &str, id: u64) -> Result<()> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}/request-changes");
        let _: serde_json::Value = self.send(reqwest::Method::POST, &path, Some("{}")).await?;
        Ok(())
    }

    /// `DELETE /repositories/{ws}/{slug}/pullrequests/{id}/request-changes`
    pub async fn unrequest_pr_changes(&self, workspace: &str, slug: &str, id: u64) -> Result<()> {
        let path = format!("/repositories/{workspace}/{slug}/pullrequests/{id}/request-changes");
        let _: serde_json::Value = self.send(reqwest::Method::DELETE, &path, None).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real API shape: reviewers are accounts, participants nest the
    /// account under `user`.
    fn real_shape_pr() -> PullRequest {
        serde_json::from_value(serde_json::json!({
            "id": 7,
            "source": {"branch": {"name": "feat"}},
            "destination": {"branch": {"name": "main"}},
            "author": {"display_name": "Alice", "uuid": "{aaaaaaaa-0000-0000-0000-000000000001}"},
            "reviewers": [
                {"display_name": "Bob", "uuid": "{bbbbbbbb-0000-0000-0000-000000000002}"},
                {"display_name": "Carol", "uuid": "{cccccccc-0000-0000-0000-000000000003}"}
            ],
            "participants": [
                {"user": {"display_name": "Bob", "uuid": "{bbbbbbbb-0000-0000-0000-000000000002}"},
                 "role": "REVIEWER", "approved": true, "state": "approved"},
                {"user": {"display_name": "Carol", "uuid": "{cccccccc-0000-0000-0000-000000000003}"},
                 "role": "REVIEWER", "approved": false, "state": null},
                {"user": {"uuid": "{dddddddd-0000-0000-0000-000000000004}"},
                 "role": "PARTICIPANT", "approved": false, "state": "changes_requested"}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn reviewer_summaries_merge_nested_participant_identity() {
        let summaries = real_shape_pr().reviewer_summaries();
        assert_eq!(summaries.len(), 3, "{summaries:?}");
        let bob = summaries.iter().find(|r| r.display_name == "Bob").unwrap();
        assert!(bob.approved && !bob.pending);
        let carol = summaries
            .iter()
            .find(|r| r.display_name == "Carol")
            .unwrap();
        assert!(carol.pending && !carol.approved);
        // A participant whose user object lacks a name keeps its identity.
        let dave = summaries
            .iter()
            .find(|r| r.uuid.as_deref() == Some("{dddddddd-0000-0000-0000-000000000004}"))
            .unwrap();
        assert!(dave.changes_requested);
        assert!(summaries
            .iter()
            .all(|r| r.display_name != "(reviewer)" || r.uuid.is_some()));
    }

    #[test]
    fn same_person_uuid_is_decisive_over_equal_names() {
        let a = Participant {
            display_name: "John Smith".into(),
            uuid: Some("{11111111-0000-0000-0000-000000000000}".into()),
            ..Default::default()
        };
        let b = Participant {
            display_name: "John Smith".into(),
            uuid: Some("{22222222-0000-0000-0000-000000000000}".into()),
            ..Default::default()
        };
        assert!(!a.same_person(&b));
        let unbraced = Participant {
            uuid: Some("11111111-0000-0000-0000-000000000000".into()),
            ..Default::default()
        };
        assert!(a.same_person(&unbraced));
    }

    #[test]
    fn user_filters_choose_server_or_client_side() {
        let uuid = UserFilter::parse("--author", "11111111-2222-3333-4444-555555555555").unwrap();
        assert_eq!(
            uuid.server_clause("author").unwrap(),
            "author.uuid%3D%22%7B11111111-2222-3333-4444-555555555555%7D%22"
        );
        let account =
            UserFilter::parse("--author", "557058:0e3a1b2c-1111-2222-3333-444455556666").unwrap();
        assert!(account
            .server_clause("author")
            .unwrap()
            .starts_with("author.account_id"));
        assert!(matches!(
            UserFilter::parse("--author", "5b10ac8d82e05b22cc7d4ef5").unwrap(),
            UserFilter::AccountId(_)
        ));
        let name = UserFilter::parse("--reviewer", "Bob").unwrap();
        assert!(name.is_name() && name.server_clause("reviewers").is_none());
        let pr = real_shape_pr();
        assert!(
            pr.participants.iter().any(|p| name.matches(p)),
            "nested user name matches"
        );
        assert!(UserFilter::parse("--author", "a\"b").is_err());
        assert!(UserFilter::parse("--author", "  ").is_err());
    }

    #[test]
    fn fork_prs_are_not_from_this_repository() {
        let mut pr = real_shape_pr();
        assert!(
            is_from_repository(&pr, "ws/repo"),
            "missing source repo is kept"
        );
        pr.source.repository = Some(RepoRef {
            full_name: "someone/fork".into(),
            name: "fork".into(),
            kind: "repository".into(),
            uuid: None,
        });
        assert!(!is_from_repository(&pr, "ws/repo"));
        pr.source.repository.as_mut().unwrap().full_name = "WS/Repo".into();
        assert!(is_from_repository(&pr, "ws/repo"));
    }

    #[test]
    fn links_self_and_conflict_scenario_deserialize() {
        let links: Links = serde_json::from_value(serde_json::json!({
            "html": {"href": "h"}, "self": {"href": "s"}
        }))
        .unwrap();
        assert_eq!(links.self_.unwrap().href.as_deref(), Some("s"));
        let conflict: PullRequestConflict = serde_json::from_value(serde_json::json!({
            "type": "pullrequest_file_conflict", "path": "a.rs",
            "scenario": "content", "message": "both modified"
        }))
        .unwrap();
        assert_eq!(conflict.conflict_type.as_deref(), Some("content"));
        assert_eq!(conflict.message.as_deref(), Some("both modified"));
    }

    #[test]
    fn pr_state_parse_valid() {
        assert_eq!(PrState::parse("open").unwrap(), PrState::Open);
        assert_eq!(PrState::parse("").unwrap(), PrState::Open);
        assert_eq!(PrState::parse("merged").unwrap(), PrState::Merged);
        assert_eq!(PrState::parse("declined").unwrap(), PrState::Declined);
        assert_eq!(PrState::parse("all").unwrap(), PrState::All);
    }

    #[test]
    fn pr_state_parse_case_insensitive() {
        assert_eq!(PrState::parse("OPEN").unwrap(), PrState::Open);
        assert_eq!(PrState::parse("Merged").unwrap(), PrState::Merged);
        assert_eq!(PrState::parse("DECLINED").unwrap(), PrState::Declined);
    }

    #[test]
    fn pr_state_parse_invalid() {
        let err = PrState::parse("invalid").unwrap_err();
        assert!(format!("{err}").contains("invalid --state"));
    }

    #[test]
    fn pr_state_as_query() {
        assert_eq!(PrState::Open.as_query(), Some("OPEN"));
        assert_eq!(PrState::Merged.as_query(), Some("MERGED"));
        assert_eq!(PrState::Declined.as_query(), Some("DECLINED"));
        assert_eq!(PrState::All.as_query(), None);
    }

    #[test]
    fn url_encode_does_not_change_alphanumeric() {
        assert_eq!(crate::api::url_encode("hello123"), "hello123");
    }

    #[test]
    fn url_encode_encodes_special_chars() {
        assert_eq!(crate::api::url_encode("a b"), "a%20b");
        assert_eq!(crate::api::url_encode("feature/test"), "feature%2Ftest");
        assert_eq!(crate::api::url_encode("a.b"), "a.b");
        assert_eq!(crate::api::url_encode("a~b"), "a~b");
    }

    #[test]
    fn url_encode_encodes_quotes() {
        assert_eq!(crate::api::url_encode("a\"b"), "a%22b");
    }

    #[test]
    fn pull_request_source_branch() {
        let pr = PullRequest {
            id: 1,
            title: "Test".into(),
            state: "OPEN".into(),
            source: BranchRef {
                branch: Some(Named {
                    name: "feature".into(),
                }),
                ..Default::default()
            },
            destination: BranchRef::default(),
            ..Default::default()
        };
        assert_eq!(pr.source_branch(), "feature");
    }

    #[test]
    fn pull_request_destination_branch() {
        let pr = PullRequest {
            id: 1,
            title: "Test".into(),
            state: "OPEN".into(),
            source: BranchRef::default(),
            destination: BranchRef {
                branch: Some(Named {
                    name: "main".into(),
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(pr.destination_branch(), "main");
    }

    #[test]
    fn pull_request_branch_fallback_empty() {
        let pr = PullRequest {
            id: 1,
            title: "Test".into(),
            state: "OPEN".into(),
            source: BranchRef::default(),
            destination: BranchRef::default(),
            ..Default::default()
        };
        assert_eq!(pr.source_branch(), "");
        assert_eq!(pr.destination_branch(), "");
    }

    #[test]
    fn web_url_returns_none_when_no_html_link() {
        let pr = PullRequest::default();
        assert!(pr.web_url().is_none());
    }

    #[test]
    fn create_pr_request_serializes_correctly() {
        let req = CreatePrRequest {
            title: "My PR".into(),
            description: Some("desc".into()),
            source: CreateBranchRef {
                branch: CreateNamed {
                    name: "feature".into(),
                },
            },
            destination: CreateBranchRef {
                branch: CreateNamed {
                    name: "main".into(),
                },
            },
            close_source_branch: Some(true),
            reviewers: vec![ReviewerRef { uuid: "r1".into() }],
            draft: Some(true),
        };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["title"], "My PR");
        assert_eq!(json["description"], "desc");
        assert!(json
            .get("close_source_branch")
            .and_then(|v| v.as_bool())
            .unwrap());
        assert_eq!(json["reviewers"][0]["uuid"], "r1");
    }

    #[test]
    fn create_pr_request_skips_optional_fields() {
        let req = CreatePrRequest {
            title: "Minimal".into(),
            description: None,
            source: CreateBranchRef {
                branch: CreateNamed { name: "f".into() },
            },
            destination: CreateBranchRef {
                branch: CreateNamed { name: "m".into() },
            },
            close_source_branch: None,
            reviewers: vec![],
            draft: None,
        };
        let json = serde_json::to_value(&req).unwrap();
        assert!(json.get("description").is_none());
        assert!(json.get("close_source_branch").is_none());
        assert!(json.get("reviewers").is_none());
    }

    #[test]
    fn participant_is_approved_from_bool_or_state() {
        let via_bool = Participant {
            approved: true,
            state: None,
            ..Default::default()
        };
        assert!(via_bool.is_approved());

        let via_state = Participant {
            approved: false,
            state: Some("approved".into()),
            ..Default::default()
        };
        assert!(via_state.is_approved());

        let pending = Participant {
            approved: false,
            state: Some("changes_requested".into()),
            ..Default::default()
        };
        assert!(!pending.is_approved());
        assert!(pending.is_changes_requested());
    }

    #[test]
    fn update_pr_request_serializes() {
        let req = UpdatePrRequest {
            title: "New Title".into(),
            description: Some("New desc".into()),
            close_source_branch: None,
            reviewers: None,
            destination: None,
        };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["title"], "New Title");
        assert_eq!(json["description"], "New desc");
        assert!(json.get("close_source_branch").is_none());
        assert!(json.get("reviewers").is_none());
    }

    #[test]
    fn merge_pr_request_serializes() {
        let req = MergePrRequest {
            close_source_branch: Some(true),
            merge_strategy: Some("squash".into()),
            message: Some("merge msg".into()),
        };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["merge_strategy"], "squash");
        assert_eq!(json["message"], "merge msg");
    }

    #[test]
    fn pull_request_comment_deserializes() {
        let json =
            r#"{"id":1,"content":{"raw":"nice"},"user":{"display_name":"Alice"},"deleted":false}"#;
        let comment: PullRequestComment = serde_json::from_str(json).unwrap();
        assert_eq!(comment.id, 1);
        assert_eq!(comment.content.as_ref().unwrap().raw, "nice");
        assert_eq!(comment.user.as_ref().unwrap().display_name, "Alice");
    }

    #[test]
    fn pull_request_task_deserializes() {
        let json = r#"{"id":1,"content":{"raw":"todo"},"state":"UNRESOLVED"}"#;
        let task: PullRequestTask = serde_json::from_str(json).unwrap();
        assert_eq!(task.id, 1);
        assert_eq!(task.state, "UNRESOLVED");
    }

    #[test]
    fn pull_request_conflict_deserializes() {
        let json = r#"{"path":"src/main.rs","conflict_type":"merge"}"#;
        let conflict: PullRequestConflict = serde_json::from_str(json).unwrap();
        assert_eq!(conflict.path, "src/main.rs");
    }

    fn pr_with_reviewers(value: serde_json::Value) -> PullRequest {
        let mut base = serde_json::json!({
            "id": 1,
            "source": {"branch": {"name": "feature"}},
            "destination": {"branch": {"name": "main"}}
        });
        base.as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn reviewer_summaries_take_approval_from_participants() {
        let pr = pr_with_reviewers(serde_json::json!({
            "reviewers": [{"display_name": "Alice", "uuid": "{alice}", "role": "REVIEWER"}],
            "participants": [{
                "display_name": "Alice", "uuid": "{alice}", "role": "REVIEWER",
                "approved": true, "state": "approved"
            }]
        }));
        let summaries = pr.reviewer_summaries();
        assert_eq!(summaries.len(), 1, "same person must not be duplicated");
        assert!(summaries[0].approved);
        assert!(!summaries[0].pending);
    }

    #[test]
    fn reviewer_summaries_surface_changes_requested_participants() {
        let pr = pr_with_reviewers(serde_json::json!({
            "reviewers": [],
            "participants": [{
                "display_name": "Bob", "uuid": "{bob}", "role": "PARTICIPANT",
                "approved": false, "state": "changes_requested"
            }]
        }));
        let summaries = pr.reviewer_summaries();
        assert_eq!(summaries.len(), 1);
        assert!(summaries[0].changes_requested);
        assert!(!summaries[0].pending);
    }

    #[test]
    fn reviewer_summaries_mark_unanswered_requested_reviewers_pending() {
        let pr = pr_with_reviewers(serde_json::json!({
            "reviewers": [{"display_name": "Carol", "uuid": "{carol}", "role": "REVIEWER"}],
            "participants": []
        }));
        let summaries = pr.reviewer_summaries();
        assert_eq!(summaries.len(), 1);
        assert!(summaries[0].pending);
        assert!(!summaries[0].approved);
        assert!(!summaries[0].changes_requested);
    }
}

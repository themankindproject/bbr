use serde::{Deserialize, Serialize};

use super::BitbucketClient;
use crate::error::{BitbucketError, Result};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Pipeline {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub build_number: u64,
    #[serde(default)]
    pub state: PipelineState,
    #[serde(default)]
    pub result: Option<PipelineResult>,
    #[serde(default)]
    pub created_on: Option<String>,
    #[serde(default)]
    pub completed_on: Option<String>,
    #[serde(default)]
    pub duration_in_seconds: u64,
    #[serde(default)]
    pub target: PipelineTarget,
    #[serde(default)]
    pub links: super::pr::Links,
}

impl Pipeline {
    /// Whether the pipeline has finished. Any `COMPLETED` state counts, so a
    /// result Bitbucket adds later (like `EXPIRED`) can never make
    /// `ci watch` poll forever.
    pub fn is_terminal(&self) -> bool {
        if self.state.name.eq_ignore_ascii_case("COMPLETED") {
            return true;
        }
        let name = self.effective_result_name();
        matches!(
            name.map(str::to_ascii_uppercase).as_deref(),
            Some("SUCCESSFUL" | "FAILED" | "STOPPED" | "ERROR" | "EXPIRED")
        )
    }

    /// Whether the pipeline is in progress but halted at a manual step
    /// (`state.name == IN_PROGRESS`, `state.stage.name == PAUSED`).
    pub fn is_paused(&self) -> bool {
        !self.is_terminal()
            && (self
                .state
                .stage
                .as_ref()
                .is_some_and(|s| s.name.eq_ignore_ascii_case("PAUSED"))
                || self.state.name.eq_ignore_ascii_case("PAUSED")
                || self.state.name.eq_ignore_ascii_case("HALTED"))
    }

    pub fn state_name(&self) -> &str {
        if let Some(r) = self.effective_result_name() {
            if !r.is_empty() {
                return r;
            }
        }
        if let Some(stage) = &self.state.stage {
            if stage.name.eq_ignore_ascii_case("PAUSED") {
                return &stage.name;
            }
        }
        &self.state.name
    }

    fn effective_result_name(&self) -> Option<&str> {
        self.result
            .as_ref()
            .filter(|r| !r.name.is_empty())
            .map(|r| r.name.as_str())
            .or_else(|| {
                self.state
                    .result
                    .as_ref()
                    .filter(|r| !r.name.is_empty())
                    .map(|r| r.name.as_str())
            })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelineState {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub result: Option<PipelineResult>,
    /// Sub-state of `IN_PROGRESS` (`RUNNING` or `PAUSED` at a manual step).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<PipelineResult>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelineResult {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PipelineTarget {
    #[serde(default)]
    pub ref_name: Option<String>,
    #[serde(default)]
    pub commit: Option<CommitRef>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CommitRef {
    #[serde(default)]
    pub hash: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PipelineStep {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub state: PipelineState,
    #[serde(default)]
    pub duration_in_seconds: u64,
    #[serde(default)]
    pub started_on: Option<String>,
    #[serde(default)]
    pub completed_on: Option<String>,
    #[serde(default)]
    pub links: super::pr::Links,
}

impl PipelineStep {
    pub fn state_name(&self) -> &str {
        if let Some(r) = &self.state.result {
            if !r.name.is_empty() {
                return &r.name;
            }
        }
        &self.state.name
    }

    pub fn is_failed(&self) -> bool {
        matches!(
            self.state_name().to_ascii_uppercase().as_str(),
            "FAILED" | "ERROR" | "STOPPED"
        )
    }

    pub fn is_terminal(&self) -> bool {
        self.state.name.eq_ignore_ascii_case("COMPLETED")
            || matches!(
                self.state_name().to_ascii_uppercase().as_str(),
                "SUCCESSFUL" | "FAILED" | "ERROR" | "STOPPED" | "EXPIRED" | "NOT_RUN"
            )
    }
}

/// Shared step summary used by both `status` and `ci` commands.
#[derive(Debug, Clone, Serialize)]
pub struct StepSummary {
    pub uuid: String,
    pub name: String,
    pub state: String,
    pub duration_seconds: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TestReport {
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub successful: u64,
    #[serde(default)]
    pub failed: u64,
    #[serde(default)]
    pub skipped: u64,
    #[serde(default)]
    pub errors: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TestCase {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub test_key: Option<String>,
    #[serde(default)]
    pub test_name: Option<String>,
    #[serde(default)]
    pub test_type: Option<String>,
    #[serde(default)]
    pub duration_in_seconds: Option<f64>,
    #[serde(default)]
    pub error_details: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
}

/// A pipeline-level repository variable.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelineVariable {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub secured: bool,
}

/// Strip braces for comparison (use in `select_step`).
pub fn normalize_uuid(s: &str) -> String {
    s.trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .to_string()
}

/// Ensure braces are present for API URLs (Bitbucket requires `%7B`/`%7D`).
pub fn ensure_uuid_braces(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') && trimmed.len() >= 2 {
        trimmed.to_string()
    } else {
        let inner = trimmed.trim_matches(|c| c == '{' || c == '}');
        format!("{{{inner}}}")
    }
}

/// A UUID normalized for use as a path segment: braces added and
/// percent-encoded. UUIDs come from user input; interpolating them raw let a
/// value such as `../variables` change the endpoint.
pub fn uuid_path(s: &str) -> String {
    // Accept already-encoded braces so re-normalizing a path is idempotent.
    // Braces are not added: some endpoints accept plain UUIDs, and tests /
    // callers may pass an opaque identifier. Encoding still prevents path
    // traversal and query injection.
    let normalized = s
        .replace("%7B", "{")
        .replace("%7b", "{")
        .replace("%7D", "}")
        .replace("%7d", "}");
    crate::api::url_encode(normalized.trim())
}

/// Like [`uuid_path`], but adds braces first (endpoints such as
/// `GET /deployments/{uuid}` require them).
pub fn uuid_path_braced(s: &str) -> String {
    let normalized = s
        .replace("%7B", "{")
        .replace("%7b", "{")
        .replace("%7D", "}")
        .replace("%7d", "}");
    crate::api::url_encode(&ensure_uuid_braces(&normalized))
}

/// Filter a pipelines listing to one branch.
///
/// The endpoint ignores BBQL (`q=target.ref_name="x"` returns the newest
/// pipelines of *any* branch); the filter is the plain, documented
/// `target.ref_name` query parameter.
fn push_branch_filter(path: &mut String, branch: Option<&str>) {
    if let Some(b) = branch {
        path.push_str(&format!("&target.ref_name={}", super::url_encode(b)));
    }
}

/// The `target` for a new pipeline that re-runs `original` (a pipeline
/// resource): same ref, same commit, same pipeline definition.
fn rerun_target(original: &serde_json::Value) -> Result<serde_json::Value> {
    let t = &original["target"];
    let text = |v: &serde_json::Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let ref_name = text(&t["ref_name"]);
    let commit = text(&t["commit"]["hash"]);
    let mut target = serde_json::Map::new();
    if let Some(ref_name) = ref_name {
        target.insert("type".into(), "pipeline_ref_target".into());
        target.insert(
            "ref_type".into(),
            text(&t["ref_type"])
                .unwrap_or_else(|| "branch".into())
                .into(),
        );
        target.insert("ref_name".into(), ref_name.into());
    } else if commit.is_some() {
        target.insert("type".into(), "pipeline_commit_target".into());
    } else {
        return Err(BitbucketError::Other(format!(
            "pipeline #{} has no ref or commit to re-run from",
            original["build_number"].as_u64().unwrap_or_default()
        )));
    }
    if let Some(hash) = commit {
        target.insert(
            "commit".into(),
            serde_json::json!({ "type": "commit", "hash": hash }),
        );
    }
    if let Some(selector_type) = text(&t["selector"]["type"]) {
        let mut selector = serde_json::json!({ "type": selector_type });
        if let Some(pattern) = text(&t["selector"]["pattern"]) {
            selector["pattern"] = pattern.into();
        }
        target.insert("selector".into(), selector);
    }
    Ok(serde_json::Value::Object(target))
}

fn steps_path(workspace: &str, slug: &str, uuid: &str) -> String {
    let uuid = uuid_path(uuid);
    format!(
        "/repositories/{workspace}/{slug}/pipelines/{uuid}/steps/?\
         fields=values.uuid,values.name,values.state,values.duration_in_seconds,\
         next,size,page,pagelen&pagelen=100"
    )
}

impl BitbucketClient {
    /// `GET /repositories/{ws}/{slug}/pipelines/` with optional branch filter.
    pub async fn list_pipelines(
        &self,
        workspace: &str,
        slug: &str,
        branch: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Pipeline>> {
        let pagelen = limit.min(100);
        let mut path = format!(
            "/repositories/{workspace}/{slug}/pipelines/?\
             fields=values.uuid,values.build_number,values.state,values.result,\
             values.created_on,values.duration_in_seconds,values.target.ref_name,\
             values.target.commit.hash,next,size,page,pagelen&\
             pagelen={pagelen}&sort=-created_on"
        );
        push_branch_filter(&mut path, branch);
        self.fetch_paginated(&path, limit as usize).await
    }

    pub async fn latest_pipeline(
        &self,
        workspace: &str,
        slug: &str,
        branch: Option<&str>,
    ) -> Result<Option<Pipeline>> {
        let mut path = format!(
            "/repositories/{workspace}/{slug}/pipelines/?\
             fields=values.uuid,values.build_number,values.state,values.result,\
             values.created_on,values.duration_in_seconds,values.target.ref_name,\
             values.target.commit.hash&\
             pagelen=1&sort=-created_on"
        );
        push_branch_filter(&mut path, branch);
        let page: super::Paginated<Pipeline> = self.send(reqwest::Method::GET, &path, None).await?;
        Ok(page.values.into_iter().next())
    }

    pub async fn get_pipeline(&self, workspace: &str, slug: &str, uuid: &str) -> Result<Pipeline> {
        let uuid = uuid_path(uuid);
        let path = format!(
            "/repositories/{workspace}/{slug}/pipelines/{uuid}?\
             fields=uuid,build_number,state,result,created_on,duration_in_seconds,\
             target.ref_name,target.commit.hash,links.html.href"
        );
        self.send(reqwest::Method::GET, &path, None).await
    }

    /// Look up a single pipeline by build number.
    ///
    /// `GET /pipelines/{pipeline_uuid}` accepts a build number in place of the
    /// UUID. (The list endpoint ignores a `build_number` query, so filtering
    /// there silently returns build #1.) The returned build number is checked,
    /// so a server that ignores the path value cannot hand back another run.
    pub async fn get_pipeline_by_build_number(
        &self,
        workspace: &str,
        slug: &str,
        build_number: u64,
    ) -> Result<Pipeline> {
        let pipeline = self
            .get_pipeline(workspace, slug, &build_number.to_string())
            .await?;
        if pipeline.build_number != build_number {
            return Err(BitbucketError::NotFound(format!(
                "no pipeline with build number {build_number}"
            )));
        }
        Ok(pipeline)
    }

    /// Fetch one step page with continuation metadata intact.
    pub async fn list_steps(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
    ) -> Result<super::Paginated<PipelineStep>> {
        let path = steps_path(workspace, slug, uuid);
        self.send(reqwest::Method::GET, &path, None).await
    }

    /// Fetch every step for CLI selectors, summaries, and watch loops.
    pub async fn list_all_steps(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
    ) -> Result<Vec<PipelineStep>> {
        self.fetch_all_pages(&steps_path(workspace, slug, uuid), usize::MAX)
            .await
    }

    // Step logs are arbitrary bytes (build tools emit Latin-1, truncated
    // multi-byte sequences, ...), so every log accessor is byte-exact; callers
    // decode lossily for display. A UTF-8 validating accessor would make one
    // bad byte fail `ci logs` or stall `ci tail` at a fixed offset forever.

    fn step_log_path(workspace: &str, slug: &str, uuid: &str, step: &str) -> String {
        let (uuid, step) = (uuid_path(uuid), uuid_path(step));
        format!("/repositories/{workspace}/{slug}/pipelines/{uuid}/steps/{step}/log")
    }

    /// The complete log of a step, byte for byte.
    pub async fn step_log_bytes(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
        step: &str,
    ) -> Result<Vec<u8>> {
        let path = Self::step_log_path(workspace, slug, uuid, step);
        self.send_raw_bytes(&path, "*/*").await
    }

    /// Fetch a byte-range of a step log starting at `start_byte`, and report
    /// whether the server honored the range. When `honored` is `false` the
    /// body is the *entire* log (the server ignored `Range`), so streaming
    /// callers must discard the already-emitted prefix before printing new
    /// content. An empty body with `honored` means nothing new (416).
    pub async fn step_log_range_bytes(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
        step: &str,
        start_byte: u64,
    ) -> Result<(Vec<u8>, bool)> {
        let path = Self::step_log_path(workspace, slug, uuid, step);
        self.send_raw_range_bytes(&path, start_byte).await
    }

    /// Fetch the last `suffix_len` bytes of a step log (`Range: bytes=-N`).
    /// When `honored` is `false` the body is the whole log and the caller
    /// must keep only its tail.
    pub async fn step_log_suffix_bytes(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
        step: &str,
        suffix_len: u64,
    ) -> Result<(Vec<u8>, bool)> {
        let path = Self::step_log_path(workspace, slug, uuid, step);
        self.send_raw_suffix_bytes(&path, suffix_len).await
    }

    /// `POST /repositories/{ws}/{slug}/pipelines/` — trigger a new pipeline with optional variables.
    pub async fn trigger_pipeline_with_variables(
        &self,
        workspace: &str,
        slug: &str,
        branch: &str,
        variables: Option<&[serde_json::Value]>,
    ) -> Result<Pipeline> {
        let path = format!("/repositories/{workspace}/{slug}/pipelines/");
        let mut body = serde_json::json!({
            "target": {
                "ref_type": "branch",
                "type": "pipeline_ref_target",
                "ref_name": branch,
            }
        });
        if let Some(vars) = variables {
            if !vars.is_empty() {
                body["variables"] = serde_json::json!(vars);
            }
        }
        self.send::<Pipeline>(reqwest::Method::POST, &path, Some(&body.to_string()))
            .await
    }

    /// Re-run a pipeline.
    ///
    /// Bitbucket has no `.../rerun` endpoint (it 404s). A re-run is a *new*
    /// pipeline on the original's target, so the original is fetched and its
    /// ref / commit / pipeline selector are posted to `POST .../pipelines/`.
    /// The original's variables are not carried over (secured values cannot
    /// be read back).
    pub async fn rerun_pipeline(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
    ) -> Result<Pipeline> {
        let uuid = uuid_path(uuid);
        let path = format!(
            "/repositories/{workspace}/{slug}/pipelines/{uuid}?\
             fields=build_number,target.ref_type,target.ref_name,target.commit.hash,\
             target.selector.type,target.selector.pattern"
        );
        let original: serde_json::Value = self.send(reqwest::Method::GET, &path, None).await?;
        let body = serde_json::json!({ "target": rerun_target(&original)? });
        let path = format!("/repositories/{workspace}/{slug}/pipelines/");
        self.send::<Pipeline>(reqwest::Method::POST, &path, Some(&body.to_string()))
            .await
    }

    pub async fn stop_pipeline(&self, workspace: &str, slug: &str, uuid: &str) -> Result<()> {
        let uuid = uuid_path(uuid);
        let path = format!("/repositories/{workspace}/{slug}/pipelines/{uuid}/stopPipeline");
        let _: serde_json::Value = self
            .send(reqwest::Method::POST, &path, Some("null"))
            .await?;
        Ok(())
    }

    /// `GET /repositories/{ws}/{slug}/pipelines/{uuid}/steps/{step}/test_reports`
    pub async fn test_report(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
        step: &str,
    ) -> Result<TestReport> {
        let (uuid, step) = (uuid_path(uuid), uuid_path(step));
        let path =
            format!("/repositories/{workspace}/{slug}/pipelines/{uuid}/steps/{step}/test_reports");
        self.send(reqwest::Method::GET, &path, None).await
    }

    /// `GET /repositories/{ws}/{slug}/pipelines/{uuid}/steps/{step}/test_reports/test_cases`
    pub async fn test_cases(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
        step: &str,
        limit: u32,
    ) -> Result<Vec<TestCase>> {
        let (uuid, step) = (uuid_path(uuid), uuid_path(step));
        let pagelen = limit.min(100);
        let path = format!(
            "/repositories/{workspace}/{slug}/pipelines/{uuid}/steps/{step}/test_reports/test_cases?\
             pagelen={pagelen}"
        );
        self.fetch_paginated(&path, limit as usize).await
    }

    pub async fn list_pipeline_variables(
        &self,
        workspace: &str,
        slug: &str,
    ) -> Result<Vec<PipelineVariable>> {
        let path =
            format!("/repositories/{workspace}/{slug}/pipelines_config/variables/?pagelen=100");
        self.fetch_all_pages(&path, usize::MAX).await
    }

    pub async fn create_pipeline_variable(
        &self,
        workspace: &str,
        slug: &str,
        key: &str,
        value: &str,
        secured: bool,
    ) -> Result<PipelineVariable> {
        let path = format!("/repositories/{workspace}/{slug}/pipelines_config/variables/");
        let body = serde_json::json!({"key": key, "value": value, "secured": secured});
        self.post(&path, &body).await
    }

    pub async fn update_pipeline_variable(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
        key: &str,
        value: &str,
        secured: bool,
    ) -> Result<PipelineVariable> {
        let uuid = uuid_path(uuid);
        let path = format!("/repositories/{workspace}/{slug}/pipelines_config/variables/{uuid}");
        let body = serde_json::json!({"key": key, "value": value, "secured": secured});
        let raw = serde_json::to_string(&body)?;
        self.send(reqwest::Method::PUT, &path, Some(&raw)).await
    }

    pub async fn delete_pipeline_variable(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
    ) -> Result<()> {
        let uuid = uuid_path(uuid);
        let path = format!("/repositories/{workspace}/{slug}/pipelines_config/variables/{uuid}");
        self.send_empty(reqwest::Method::DELETE, &path, None).await
    }

    // ---- Pipeline schedules ------------------------------------------------

    /// `GET /repositories/{ws}/{slug}/pipelines_config/schedules`
    pub async fn list_schedules(
        &self,
        workspace: &str,
        slug: &str,
    ) -> Result<Vec<PipelineSchedule>> {
        let path =
            format!("/repositories/{workspace}/{slug}/pipelines_config/schedules/?pagelen=100");
        self.fetch_all_pages(&path, usize::MAX).await
    }

    /// `POST /repositories/{ws}/{slug}/pipelines_config/schedules`
    pub async fn create_schedule(
        &self,
        workspace: &str,
        slug: &str,
        cron: &str,
        branch: &str,
        pipeline_name: Option<&str>,
        enabled: bool,
    ) -> Result<PipelineSchedule> {
        let path = format!("/repositories/{workspace}/{slug}/pipelines_config/schedules/");
        // The selector `type` is an enum (branches/tags/bookmarks/default/
        // custom); the pipeline name belongs in `pattern` with type `custom`.
        // Putting the name in `type` made every `--pipeline` schedule invalid.
        // Without a name the schedule runs the branch's own pipeline
        // definition; `pattern` is "the name of the matching pipeline
        // definition", so a bare `{type: branches}` selector named nothing.
        let selector = match pipeline_name {
            Some(name) => serde_json::json!({ "type": "custom", "pattern": name }),
            None => serde_json::json!({ "type": "branches", "pattern": branch }),
        };
        let target = serde_json::json!({
            "ref_name": branch,
            "ref_type": "branch",
            "selector": selector,
        });
        let body = serde_json::json!({
            "target": target,
            "enabled": enabled,
            "cron_pattern": cron,
        });
        self.post(&path, &body).await
    }

    /// `GET /repositories/{ws}/{slug}/pipelines_config/schedules/{uuid}`
    pub async fn get_schedule(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
    ) -> Result<PipelineSchedule> {
        let uuid = uuid_path(uuid);
        let path = format!("/repositories/{workspace}/{slug}/pipelines_config/schedules/{uuid}");
        self.send(reqwest::Method::GET, &path, None).await
    }

    /// `PUT /repositories/{ws}/{slug}/pipelines_config/schedules/{uuid}`
    ///
    /// The request body only has `enabled`: a schedule's cron pattern and
    /// target cannot be changed in place.
    pub async fn update_schedule(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
        enabled: bool,
    ) -> Result<PipelineSchedule> {
        let uuid = uuid_path(uuid);
        let path = format!("/repositories/{workspace}/{slug}/pipelines_config/schedules/{uuid}");
        let raw = serde_json::to_string(&serde_json::json!({ "enabled": enabled }))?;
        self.send(reqwest::Method::PUT, &path, Some(&raw)).await
    }

    /// `DELETE /repositories/{ws}/{slug}/pipelines_config/schedules/{uuid}`
    pub async fn delete_schedule(&self, workspace: &str, slug: &str, uuid: &str) -> Result<()> {
        let uuid = uuid_path(uuid);
        let path = format!("/repositories/{workspace}/{slug}/pipelines_config/schedules/{uuid}");
        self.send_empty(reqwest::Method::DELETE, &path, None).await
    }

    /// `GET /repositories/{ws}/{slug}/pipelines_config/schedules/{uuid}/executions`
    pub async fn schedule_executions(
        &self,
        workspace: &str,
        slug: &str,
        uuid: &str,
        limit: u32,
    ) -> Result<Vec<ScheduleExecution>> {
        let uuid = uuid_path(uuid);
        let pagelen = limit.min(100);
        let path = format!(
            "/repositories/{workspace}/{slug}/pipelines_config/schedules/{uuid}/executions?\
             pagelen={pagelen}"
        );
        self.fetch_paginated(&path, limit as usize).await
    }
}

// ---- Schedule types --------------------------------------------------------

/// A pipeline schedule configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelineSchedule {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub cron_pattern: String,
    #[serde(default)]
    pub target: Option<ScheduleTarget>,
    #[serde(default)]
    pub created_on: Option<String>,
    #[serde(default)]
    pub updated_on: Option<String>,
}

/// Target of a pipeline schedule (branch + optional selector).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduleTarget {
    #[serde(default)]
    pub ref_name: Option<String>,
    #[serde(default)]
    pub ref_type: Option<String>,
    #[serde(default)]
    pub selector: Option<ScheduleSelector>,
}

/// Selector within a schedule target.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduleSelector {
    #[serde(rename = "type", default)]
    pub selector_type: String,
    #[serde(default)]
    pub pattern: Option<String>,
}

/// A single execution of a pipeline schedule.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduleExecution {
    #[serde(rename = "type", default)]
    pub execution_type: String,
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub state: Option<PipelineState>,
    #[serde(default)]
    pub created_on: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pipeline_with_result(result_name: &str) -> Pipeline {
        Pipeline {
            uuid: "{uuid}".into(),
            state: PipelineState {
                name: "IN_PROGRESS".into(),
                result: None,
                stage: None,
            },
            result: Some(PipelineResult {
                name: result_name.into(),
            }),
            ..Default::default()
        }
    }

    fn pipeline_with_state_result(state_result: &str) -> Pipeline {
        Pipeline {
            uuid: "{uuid}".into(),
            state: PipelineState {
                name: "COMPLETED".into(),
                result: Some(PipelineResult {
                    name: state_result.into(),
                }),
                stage: None,
            },
            result: None,
            ..Default::default()
        }
    }

    #[test]
    fn pipeline_is_terminal_when_result_is_terminal() {
        assert!(pipeline_with_result("SUCCESSFUL").is_terminal());
        assert!(pipeline_with_result("FAILED").is_terminal());
        assert!(pipeline_with_result("STOPPED").is_terminal());
        assert!(pipeline_with_result("ERROR").is_terminal());
    }

    #[test]
    fn pipeline_is_not_terminal_when_in_progress() {
        assert!(!pipeline_with_result("IN_PROGRESS").is_terminal());
    }

    #[test]
    fn expired_and_any_completed_pipeline_is_terminal() {
        assert!(pipeline_with_state_result("EXPIRED").is_terminal());
        assert!(pipeline_with_result("expired").is_terminal());
        // A COMPLETED state with a result name bbr does not know yet.
        assert!(pipeline_with_state_result("SOMETHING_NEW").is_terminal());
    }

    #[test]
    fn paused_stage_is_reported_and_not_terminal() {
        let p: Pipeline = serde_json::from_value(serde_json::json!({
            "uuid": "{p}",
            "state": {"name": "IN_PROGRESS", "stage": {"name": "PAUSED"}}
        }))
        .unwrap();
        assert!(!p.is_terminal());
        assert!(p.is_paused());
        assert_eq!(p.state_name(), "PAUSED");
        let running: Pipeline = serde_json::from_value(serde_json::json!({
            "state": {"name": "IN_PROGRESS", "stage": {"name": "RUNNING"}}
        }))
        .unwrap();
        assert!(!running.is_paused());
        assert_eq!(running.state_name(), "IN_PROGRESS");
    }

    #[test]
    fn not_run_and_expired_steps_are_terminal_but_not_failed() {
        for result in ["NOT_RUN", "EXPIRED"] {
            let step: PipelineStep = serde_json::from_value(serde_json::json!({
                "uuid": "{s}",
                "state": {"name": "COMPLETED", "result": {"name": result}}
            }))
            .unwrap();
            assert!(step.is_terminal(), "{result}");
            assert!(!step.is_failed(), "{result}");
        }
    }

    #[test]
    fn pipeline_state_name_returns_result_name_when_present() {
        let p = pipeline_with_result("SUCCESSFUL");
        assert_eq!(p.state_name(), "SUCCESSFUL");
    }

    #[test]
    fn pipeline_state_name_falls_back_to_state_name() {
        let p = Pipeline {
            uuid: "{u}".into(),
            state: PipelineState {
                name: "PENDING".into(),
                result: None,
                stage: None,
            },
            result: None,
            ..Default::default()
        };
        assert_eq!(p.state_name(), "PENDING");
    }

    #[test]
    fn pipeline_state_name_uses_nested_result() {
        let p = pipeline_with_state_result("FAILED");
        assert_eq!(p.state_name(), "FAILED");
    }

    #[test]
    fn pipeline_step_is_failed_for_failure_states() {
        for state in &["FAILED", "ERROR", "STOPPED", "failed", "Error", "Stopped"] {
            let step = PipelineStep {
                uuid: "{s}".into(),
                name: "test".into(),
                state: PipelineState {
                    name: state.to_string(),
                    result: None,
                    stage: None,
                },
                ..Default::default()
            };
            assert!(step.is_failed(), "expected {state} to be failed");
        }
    }

    #[test]
    fn pipeline_step_is_not_failed_for_success() {
        let step = PipelineStep {
            uuid: "{s}".into(),
            name: "test".into(),
            state: PipelineState {
                name: "SUCCESSFUL".into(),
                result: None,
                stage: None,
            },
            ..Default::default()
        };
        assert!(!step.is_failed());
    }

    #[test]
    fn step_state_name_uses_result_when_present() {
        let step = PipelineStep {
            uuid: "{s}".into(),
            name: "test".into(),
            state: PipelineState {
                name: "COMPLETED".into(),
                result: Some(PipelineResult {
                    name: "FAILED".into(),
                }),
                stage: None,
            },
            ..Default::default()
        };
        assert_eq!(step.state_name(), "FAILED");
    }

    #[test]
    fn step_state_name_falls_back_to_state() {
        let step = PipelineStep {
            uuid: "{s}".into(),
            name: "test".into(),
            state: PipelineState {
                name: "RUNNING".into(),
                result: None,
                stage: None,
            },
            ..Default::default()
        };
        assert_eq!(step.state_name(), "RUNNING");
    }

    #[test]
    fn normalize_uuid_strips_braces() {
        assert_eq!(normalize_uuid("{abc-123}"), "abc-123");
    }

    #[test]
    fn normalize_uuid_handles_no_braces() {
        assert_eq!(normalize_uuid("abc-123"), "abc-123");
    }

    #[test]
    fn normalize_uuid_trims_whitespace() {
        assert_eq!(normalize_uuid("  {abc-123}  "), "abc-123");
    }

    #[test]
    fn uuid_path_encodes_braces_and_is_idempotent() {
        assert_eq!(uuid_path("abc"), "abc");
        assert_eq!(uuid_path("{abc}"), "%7Babc%7D");
        assert_eq!(uuid_path("%7Babc%7D"), "%7Babc%7D");
        assert_eq!(uuid_path("  {abc}  "), "%7Babc%7D");
        assert_eq!(uuid_path("../../variables"), "..%2F..%2Fvariables");
        assert_eq!(uuid_path_braced("abc"), "%7Babc%7D");
    }

    #[test]
    fn ensure_uuid_braces_adds_when_missing() {
        assert_eq!(ensure_uuid_braces("abc-123"), "{abc-123}");
    }

    #[test]
    fn ensure_uuid_braces_preserves_existing() {
        assert_eq!(ensure_uuid_braces("{abc-123}"), "{abc-123}");
    }

    #[test]
    fn ensure_uuid_braces_trims_whitespace() {
        assert_eq!(ensure_uuid_braces("  {abc-123}  "), "{abc-123}");
    }

    #[test]
    fn ensure_uuid_braces_fixes_partial_braces() {
        assert_eq!(ensure_uuid_braces("{abc-123"), "{abc-123}");
        assert_eq!(ensure_uuid_braces("abc-123}"), "{abc-123}");
    }

    #[test]
    fn test_report_deserializes() {
        let json = r#"{"total":10,"successful":8,"failed":1,"skipped":1,"errors":0}"#;
        let report: TestReport = serde_json::from_str(json).unwrap();
        assert_eq!(report.total, 10);
        assert_eq!(report.failed, 1);
    }

    #[test]
    fn test_case_deserializes() {
        let json = r#"{"status":"SUCCESS","test_name":"should work","duration_in_seconds":1.5}"#;
        let case: TestCase = serde_json::from_str(json).unwrap();
        assert_eq!(case.status, "SUCCESS");
        assert_eq!(case.test_name.as_deref(), Some("should work"));
    }
}

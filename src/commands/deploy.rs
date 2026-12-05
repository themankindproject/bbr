//! `bbr deploy` — deployment and environment management.
use std::time::Duration;

use crate::api::pipeline::ensure_uuid_braces;
use crate::cli::GlobalArgs;
use crate::commands::ci::{deadline_after, poll_failed};
use crate::commands::{
    aborted, client, confirm_destructive, ensure_confirmable, make_formatter, make_spinner,
    resolve_repo, table_or_empty, truncate, SpinnerGuard,
};
use crate::error::{BitbucketError, Result};
use crate::output::table::Table;
use serde::Serialize;
use tokio::time;

/// Terminal deployment states (per the Bitbucket deployment state enum:
/// `IN_PROGRESS`, `UNDEPLOYED`, and `COMPLETED` with a `SUCCESSFUL`, `FAILED`
/// or `STOPPED` status). Takes the *effective* state, see
/// [`crate::api::deploy::DeploymentState::effective_state`]. A bare
/// `COMPLETED` (no status reported) is terminal too: waiting on it forever
/// would never see a change.
fn is_terminal_state(state: &str) -> bool {
    matches!(
        state.to_uppercase().as_str(),
        "SUCCESSFUL" | "FAILED" | "STOPPED" | "UNDEPLOYED" | "COMPLETED"
    )
}

/// Extract (pipeline build, commit hash) from a deployment, reading from
/// `deployable` first and falling back to `release` (the API surfaces the
/// same data in one or the other depending on response version).
fn deployment_deployable(d: &crate::api::deploy::Deployment) -> (Option<u64>, Option<String>) {
    let deployable = d.deployable.as_ref();
    let release = d.release.as_ref();
    let build = deployable
        .and_then(|x| x.pipeline.as_ref())
        .map(|p| p.build_number);
    let commit = deployable
        .and_then(|x| x.commit.as_ref())
        .map(|c| c.hash.clone())
        .or_else(|| {
            release
                .and_then(|r| r.commit.as_ref())
                .map(|c| c.hash.clone())
        });
    (build, commit)
}

#[derive(Debug, Serialize)]
pub struct DeploymentOut {
    pub uuid: String,
    pub environment: Option<String>,
    pub state: String,
    pub pipeline_build: Option<u64>,
    pub commit_hash: Option<String>,
    pub last_update: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EnvironmentOut {
    pub uuid: String,
    pub name: String,
    pub env_type: String,
    pub rank: u32,
}

#[derive(Debug, Serialize)]
pub struct EnvVarOut {
    pub uuid: String,
    pub key: String,
    pub secured: bool,
    pub value: Option<String>,
}

pub async fn list_deployments(g: &GlobalArgs, limit: u32) -> Result<()> {
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching deployments...");
    let deployments = api
        .list_deployments(&repo.workspace, &repo.slug, limit)
        .await?;
    spinner.finish();

    let out: Vec<DeploymentOut> = deployments
        .into_iter()
        .map(|d| {
            let (pipeline_build, commit_hash) = deployment_deployable(&d);
            DeploymentOut {
                uuid: d.uuid,
                environment: d.environment.map(|e| e.name),
                state: d.state.effective_state().to_string(),
                pipeline_build,
                commit_hash,
                last_update: d.last_update_time,
            }
        })
        .collect();

    let fmt = make_formatter(g);
    let mut table =
        Table::new().headers(["UUID", "Environment", "State", "Build#", "Commit", "Date"]);
    for d in &out {
        table = table.add_row([
            d.uuid.clone(),
            d.environment.as_deref().unwrap_or("-").to_string(),
            d.state.clone(),
            d.pipeline_build
                .map(|n| n.to_string())
                .unwrap_or_else(|| "-".into()),
            d.commit_hash
                .as_deref()
                .map(|h| truncate(h, 10))
                .unwrap_or_else(|| "-".into()),
            d.last_update
                .as_deref()
                .map(short_date)
                .unwrap_or_else(|| "-".into()),
        ]);
    }
    let human = table_or_empty(out.len(), "No deployments found.", table.render());
    fmt.print(&out, &human)
}

pub async fn list_environments(g: &GlobalArgs) -> Result<()> {
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching environments...");
    let mut envs = api.list_environments(&repo.workspace, &repo.slug).await?;
    spinner.finish();

    // Sort by rank ascending
    envs.sort_by_key(|e| e.rank);

    let out: Vec<EnvironmentOut> = envs
        .into_iter()
        .map(|e| EnvironmentOut {
            uuid: e.uuid,
            name: e.name,
            env_type: e.environment_type.name,
            rank: e.rank,
        })
        .collect();

    let fmt = make_formatter(g);
    let mut table = Table::new().headers(["Name", "Type", "Rank", "UUID"]);
    for e in &out {
        table = table.add_row([
            e.name.clone(),
            e.env_type.clone(),
            e.rank.to_string(),
            e.uuid.clone(),
        ]);
    }
    let human = table_or_empty(out.len(), "No environments found.", table.render());
    fmt.print(&out, &human)
}

pub async fn create_environment(g: &GlobalArgs, name: &str, env_type: &str) -> Result<()> {
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message(format!("Creating environment '{name}'..."));
    let env = api
        .create_environment(&repo.workspace, &repo.slug, name, env_type)
        .await?;
    spinner.finish();

    let out = EnvironmentOut {
        uuid: env.uuid,
        name: env.name,
        env_type: env.environment_type.name,
        rank: env.rank,
    };
    let fmt = make_formatter(g);
    let human = format!(
        "Created environment '{}' (type: {}, rank: {})",
        out.name, out.env_type, out.rank
    );
    fmt.print(&out, &human)
}

pub async fn list_env_vars(g: &GlobalArgs, env_uuid: &str) -> Result<()> {
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching environment variables...");
    let vars = api
        .list_env_variables(&repo.workspace, &repo.slug, env_uuid)
        .await?;
    spinner.finish();

    let out: Vec<EnvVarOut> = vars
        .into_iter()
        .map(|v| EnvVarOut {
            uuid: v.uuid,
            key: v.key,
            secured: v.secured,
            value: v.value,
        })
        .collect();

    let fmt = make_formatter(g);
    let mut table = Table::new().headers(["Key", "Secured", "Value"]);
    for v in &out {
        let display_value = if v.secured {
            "***".to_string()
        } else {
            v.value.as_deref().unwrap_or("-").to_string()
        };
        table = table.add_row([v.key.clone(), v.secured.to_string(), display_value]);
    }
    let human = table_or_empty(out.len(), "No environment variables found.", table.render());
    fmt.print(&out, &human)
}

pub async fn set_env_var(
    g: &GlobalArgs,
    env_uuid: &str,
    key: &str,
    value: &str,
    secured: Option<bool>,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Checking existing variables...");
    let vars = api
        .list_env_variables(&repo.workspace, &repo.slug, env_uuid)
        .await?;
    spinner.finish();

    let fmt = make_formatter(g);
    if let Some(existing) = vars.iter().find(|v| v.key == key) {
        // Preserve the current secured flag unless explicitly overridden.
        let secured = crate::commands::preserved_secured(secured, existing.secured);
        let spinner2 = SpinnerGuard::new(make_spinner(g.json, g.quiet));
        spinner2.set_message(format!("Updating {key}..."));
        api.update_env_variable(
            &repo.workspace,
            &repo.slug,
            env_uuid,
            &existing.uuid,
            key,
            value,
            secured,
        )
        .await?;
        spinner2.finish();
        let out = serde_json::json!({"action": "updated", "key": key});
        let human = format!("Updated {key}");
        fmt.print(&out, &human)?;
    } else {
        let spinner2 = SpinnerGuard::new(make_spinner(g.json, g.quiet));
        spinner2.set_message(format!("Creating {key}..."));
        api.create_env_variable(
            &repo.workspace,
            &repo.slug,
            env_uuid,
            key,
            value,
            secured.unwrap_or(false),
        )
        .await?;
        spinner2.finish();
        let out = serde_json::json!({"action": "created", "key": key});
        let human = format!("Created {key}");
        fmt.print(&out, &human)?;
    }

    Ok(())
}

pub async fn delete_env_var(g: &GlobalArgs, env_uuid: &str, key: &str, yes: bool) -> Result<()> {
    ensure_confirmable(yes, &format!("Delete environment variable {key}"))?;
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching variables...");
    let vars = api
        .list_env_variables(&repo.workspace, &repo.slug, env_uuid)
        .await?;
    spinner.finish();

    let var = vars
        .into_iter()
        .find(|v| v.key == key)
        .ok_or_else(|| BitbucketError::NotFound(format!("variable '{}' not found", key)))?;

    if !confirm_destructive(
        g,
        yes,
        &format!("Delete environment variable {key} from environment {env_uuid}"),
    )
    .await?
    {
        return aborted();
    }

    let spinner2 = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner2.set_message(format!("Deleting {key}..."));
    api.delete_env_variable(&repo.workspace, &repo.slug, env_uuid, &var.uuid)
        .await?;
    spinner2.finish();

    let fmt = make_formatter(g);
    let out = serde_json::json!({"action": "deleted", "key": key});
    let human = format!("Deleted {key}");
    fmt.print(&out, &human)
}

fn deployment_to_out(d: &crate::api::deploy::Deployment) -> DeploymentOut {
    let (pipeline_build, commit_hash) = deployment_deployable(d);
    DeploymentOut {
        uuid: d.uuid.clone(),
        environment: d.environment.as_ref().map(|e| e.name.clone()),
        state: d.state.effective_state().to_string(),
        pipeline_build,
        commit_hash,
        last_update: d.last_update_time.clone(),
    }
}

/// The date part of an ISO-8601 timestamp, for table cells. JSON keeps the
/// full timestamp.
fn short_date(ts: &str) -> String {
    ts.chars().take(10).collect()
}

fn is_failed_state(state: &str) -> bool {
    state.eq_ignore_ascii_case("FAILED") || state.eq_ignore_ascii_case("STOPPED")
}

/// Bitbucket's public REST API has no call that starts a deployment:
/// deployments only run as steps of a pipeline (the
/// `.../deployments_config/environments/{env}/changes` endpoint the old
/// implementation used does not exist and 404s). Failing before any request
/// beats a guaranteed 404 and tells the caller what to do instead.
fn cannot_start_deployment(command: &str, advice: &str) -> BitbucketError {
    BitbucketError::Other(format!(
        "`bbr deploy {command}` is not available: Bitbucket's public API cannot start a \
         deployment (deployments only run as steps of a pipeline). {advice} \
         bbr can only start a branch's default pipeline: `bbr ci trigger --branch <branch>` \
         (with `--var KEY=VALUE` for pipeline variables, `--secured KEY` to mark one secured); \
         it cannot pick a custom pipeline or a commit, so start those from the Bitbucket UI \
         (Pipelines > Run pipeline). Follow the resulting deployment with `bbr deploy list` or \
         `bbr deploy view <deployment-uuid> --wait`."
    ))
}

/// Always fails, before any network call; see [`cannot_start_deployment`].
/// The arguments are still parsed so scripts that call this get the message
/// rather than a usage error.
pub async fn trigger_deployment(
    _g: &GlobalArgs,
    _env_uuid: &str,
    _commit: &str,
    _wait: bool,
    _interval: u64,
    _timeout_secs: u64,
) -> Result<()> {
    Err(cannot_start_deployment(
        "trigger",
        "Run the pipeline that contains the deployment step instead.",
    ))
}

/// Show one deployment; with `--wait`, poll it until terminal (or timeout).
pub async fn view_deployment(
    g: &GlobalArgs,
    deployment_uuid: &str,
    wait: bool,
    interval: u64,
    timeout_secs: u64,
) -> Result<()> {
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let uuid = ensure_uuid_braces(deployment_uuid);

    let (deployment, timed_out) = if wait {
        wait_for_deployment(
            g,
            &api,
            &repo.workspace,
            &repo.slug,
            &uuid,
            interval,
            timeout_secs,
        )
        .await?
    } else {
        let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
        spinner.set_message("Fetching deployment...");
        let d = api
            .get_deployment(&repo.workspace, &repo.slug, &uuid)
            .await?;
        spinner.finish();
        (d, false)
    };

    let fmt = make_formatter(g);
    let out = deployment_to_out(&deployment);
    let (pipeline_build, commit_hash) = deployment_deployable(&deployment);
    let release_name = deployment
        .release
        .as_ref()
        .and_then(|r| r.name.as_deref())
        .map(str::to_string);
    let release_url = deployment
        .release
        .as_ref()
        .and_then(|r| r.url.as_deref())
        .map(str::to_string);

    let json_out = serde_json::json!({
        "deployment": out,
        "pipeline_build": pipeline_build,
        "commit_hash": commit_hash,
        "release_name": deployment.release.as_ref().and_then(|r| r.name.clone()),
        "release_url": deployment.release.as_ref().and_then(|r| r.url.clone()),
        "state_url": deployment.state.url.clone(),
    });

    let mut human = format!("Deployment {} — {}", truncate(&out.uuid, 12), out.state);
    if let Some(env) = &out.environment {
        human.push_str(&format!("  [env: {env}]"));
    }
    if let Some(b) = pipeline_build {
        human.push_str(&format!("  build #{b}"));
    }
    if let Some(c) = &commit_hash {
        human.push_str(&format!("  commit {}", truncate(c, 10)));
    }
    if let Some(name) = release_name {
        human.push_str(&format!("  release {name}"));
    }
    if let Some(ts) = &out.last_update {
        human.push_str(&format!("  updated {}", short_date(ts)));
    }
    if let Some(url) = &release_url {
        human.push_str(&format!("\n  {url}"));
    }

    if g.json {
        fmt.print(&json_out, &json_out.to_string())
    } else {
        fmt.print(&out, &human)
    }?;

    // With --wait the exit code carries the outcome (mirrors `ci watch`):
    // a failed deployment exits 5, and one still running when the timeout
    // hit exits 1, so `deploy view --wait && next-step` never proceeds on a
    // deployment that has not succeeded.
    if wait {
        if is_failed_state(&out.state) {
            return Err(BitbucketError::DeployFailed {
                deployment: deployment.uuid.clone(),
                state: out.state.clone(),
                environment: out.environment.clone(),
            });
        }
        if timed_out {
            return Err(BitbucketError::Other(format!(
                "deployment {} is still {} after --wait-timeout {timeout_secs}s",
                truncate(&deployment.uuid, 12),
                out.state
            )));
        }
    }

    Ok(())
}

/// Always fails, before any network call; see [`cannot_start_deployment`].
pub async fn rollback_deployment(
    _g: &GlobalArgs,
    _env_uuid: &str,
    _target: Option<&str>,
    _wait: bool,
    _interval: u64,
    _timeout_secs: u64,
    _yes: bool,
) -> Result<()> {
    Err(cannot_start_deployment(
        "rollback",
        "To roll back, run the deployment pipeline on the commit you want live.",
    ))
}

/// Poll a deployment until it reaches a terminal state or `timeout_secs`
/// elapses (`0` waits indefinitely, like `ci watch --wait-timeout 0`).
/// Returns the last observed deployment and whether the wait timed out; the
/// caller reports the outcome and picks the exit code.
///
/// A failed poll is transient (network blip, 5xx, rate limit): it is warned
/// about and retried on the next tick. Auth and not-found failures cannot
/// heal by retrying and abort, as does a run of
/// `ci::MAX_CONSECUTIVE_POLL_FAILURES` failures in a row.
async fn wait_for_deployment(
    g: &GlobalArgs,
    api: &crate::api::BitbucketClient,
    workspace: &str,
    slug: &str,
    deployment_uuid: &str,
    interval: u64,
    timeout_secs: u64,
) -> Result<(crate::api::deploy::Deployment, bool)> {
    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    let limit = if timeout_secs == 0 {
        "no timeout".to_string()
    } else {
        format!("timeout {timeout_secs}s")
    };
    spinner.println(format!(
        "Waiting for deployment {} ({limit})...",
        truncate(deployment_uuid, 8)
    ));

    let started = std::time::Instant::now();
    let deadline = deadline_after(started, timeout_secs);
    let mut current = api.get_deployment(workspace, slug, deployment_uuid).await?;
    let mut consecutive_failures = 0u32;
    let mut timed_out = false;
    while !is_terminal_state(current.state.effective_state()) {
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            timed_out = true;
            break;
        }
        let elapsed = started.elapsed().as_secs();
        let remaining = if timeout_secs == 0 {
            String::new()
        } else {
            format!(", {}s remaining", timeout_secs.saturating_sub(elapsed))
        };
        spinner.set_message(format!(
            "{} {} — {}s elapsed{}",
            truncate(deployment_uuid, 8),
            current.state.effective_state(),
            elapsed,
            remaining
        ));
        let mut pause = Duration::from_secs(interval.max(1));
        if let Some(d) = deadline {
            pause = pause.min(d.saturating_duration_since(std::time::Instant::now()));
        }
        time::sleep(pause).await;
        match api.get_deployment(workspace, slug, deployment_uuid).await {
            Ok(d) => {
                current = d;
                consecutive_failures = 0;
            }
            Err(e) => {
                let reason = poll_failed(e, &mut consecutive_failures)?;
                if !g.json {
                    spinner.println_visible(format!(
                        "warning: poll failed ({reason}), retrying next tick"
                    ));
                }
            }
        }
    }
    spinner.finish();
    Ok((current, timed_out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::deploy::{
        DeployableCommit, DeployablePipeline, Deployment, DeploymentDeployable, DeploymentRelease,
        DeploymentState, DeploymentStatus,
    };

    #[test]
    fn terminal_states_are_terminal() {
        assert!(is_terminal_state("SUCCESSFUL"));
        assert!(is_terminal_state("FAILED"));
        assert!(is_terminal_state("STOPPED"));
        assert!(is_terminal_state("UNDEPLOYED"));
        // A COMPLETED deployment that reports no status still ended.
        assert!(is_terminal_state("COMPLETED"));
        // Case-insensitive.
        assert!(is_terminal_state("successful"));
    }

    #[test]
    fn in_progress_is_not_terminal() {
        assert!(!is_terminal_state("IN_PROGRESS"));
        assert!(!is_terminal_state(""));
    }

    #[test]
    fn failed_states_cover_failed_and_stopped() {
        assert!(is_failed_state("FAILED"));
        assert!(is_failed_state("STOPPED"));
        assert!(is_failed_state("failed"));
        assert!(!is_failed_state("SUCCESSFUL"));
        assert!(!is_failed_state("IN_PROGRESS"));
    }

    fn state(name: &str, status: Option<&str>) -> DeploymentState {
        DeploymentState {
            name: name.into(),
            url: None,
            status: status.map(|s| DeploymentStatus { name: s.into() }),
        }
    }

    /// The documented shape: `COMPLETED` carries the outcome in `status`.
    #[test]
    fn completed_deployment_outcome_comes_from_status() {
        let ok = state("COMPLETED", Some("SUCCESSFUL"));
        let bad = state("COMPLETED", Some("FAILED"));
        let stopped = state("COMPLETED", Some("STOPPED"));
        assert_eq!(ok.effective_state(), "SUCCESSFUL");
        assert!(is_terminal_state(ok.effective_state()));
        assert!(!is_failed_state(ok.effective_state()));
        assert_eq!(bad.effective_state(), "FAILED");
        assert!(is_failed_state(bad.effective_state()));
        assert!(is_failed_state(stopped.effective_state()));
        // Without the effective state both look like "COMPLETED" and a
        // failed deployment passes for a good one.
        assert_eq!(bad.name, ok.name);
    }

    #[test]
    fn legacy_flat_and_in_progress_states_pass_through() {
        assert_eq!(state("SUCCESSFUL", None).effective_state(), "SUCCESSFUL");
        assert_eq!(state("IN_PROGRESS", None).effective_state(), "IN_PROGRESS");
        assert_eq!(state("UNDEPLOYED", None).effective_state(), "UNDEPLOYED");
        // COMPLETED with no (or an empty) status stays COMPLETED.
        assert_eq!(state("COMPLETED", None).effective_state(), "COMPLETED");
        assert_eq!(state("COMPLETED", Some("")).effective_state(), "COMPLETED");
        // A status on a deployment that is not COMPLETED is ignored.
        assert_eq!(
            state("IN_PROGRESS", Some("FAILED")).effective_state(),
            "IN_PROGRESS"
        );
    }

    #[test]
    fn deployment_state_deserializes_the_documented_shape() {
        let d: Deployment = serde_json::from_value(serde_json::json!({
            "uuid": "{d}",
            "state": {
                "type": "deployment_state_completed",
                "name": "COMPLETED",
                "status": {"type": "deployment_state_completed_status_failed", "name": "FAILED"},
                "start_date": "2026-08-30T10:00:00Z",
                "completion_date": "2026-08-30T10:05:00Z"
            }
        }))
        .unwrap();
        assert_eq!(d.state.effective_state(), "FAILED");
        assert_eq!(deployment_to_out(&d).state, "FAILED");
    }

    #[test]
    fn deployment_deployable_reads_deployable_first() {
        let d = Deployment {
            deployable: Some(DeploymentDeployable {
                pipeline: Some(DeployablePipeline {
                    uuid: "{p}".into(),
                    build_number: 9,
                }),
                commit: Some(DeployableCommit { hash: "aaa".into() }),
            }),
            release: Some(DeploymentRelease {
                uuid: "{r}".into(),
                commit: Some(DeployableCommit { hash: "bbb".into() }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (build, commit) = deployment_deployable(&d);
        assert_eq!(build, Some(9));
        // deployable.commit wins over release.commit
        assert_eq!(commit.as_deref(), Some("aaa"));
    }

    #[test]
    fn deployment_deployable_falls_back_to_release() {
        let d = Deployment {
            release: Some(DeploymentRelease {
                uuid: "{r}".into(),
                commit: Some(DeployableCommit { hash: "bbb".into() }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (build, commit) = deployment_deployable(&d);
        assert_eq!(build, None);
        assert_eq!(commit.as_deref(), Some("bbb"));
    }

    #[test]
    fn deployment_deployable_empty() {
        let d = Deployment::default();
        let (build, commit) = deployment_deployable(&d);
        assert_eq!(build, None);
        assert_eq!(commit, None);
    }

    #[test]
    fn deployment_to_out_maps_fields_and_keeps_the_full_timestamp() {
        let d = Deployment {
            uuid: "{d1234567890}".into(),
            state: state("IN_PROGRESS", None),
            environment: Some(crate::api::deploy::DeploymentEnvironment {
                uuid: "{e}".into(),
                name: "staging".into(),
                ..Default::default()
            }),
            deployable: Some(DeploymentDeployable {
                pipeline: Some(DeployablePipeline {
                    uuid: "{p}".into(),
                    build_number: 3,
                }),
                commit: Some(DeployableCommit {
                    hash: "abcdef1234567890".into(),
                }),
            }),
            release: None,
            last_update_time: Some("2026-08-30T10:00:00.000+00:00".into()),
        };
        let out = deployment_to_out(&d);
        assert_eq!(out.uuid, "{d1234567890}");
        assert_eq!(out.environment.as_deref(), Some("staging"));
        assert_eq!(out.state, "IN_PROGRESS");
        assert_eq!(out.pipeline_build, Some(3));
        assert_eq!(out.commit_hash.as_deref(), Some("abcdef1234567890"));
        // JSON keeps the full timestamp; only table cells are shortened.
        assert_eq!(
            out.last_update.as_deref(),
            Some("2026-08-30T10:00:00.000+00:00")
        );
        assert_eq!(
            short_date(out.last_update.as_deref().unwrap()),
            "2026-08-30"
        );
    }
}

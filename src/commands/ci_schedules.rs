//! `bbr ci schedules` — pipeline schedule management.

use crate::api::pipeline::PipelineSchedule;
use crate::cli::GlobalArgs;
use crate::commands::{
    aborted, client, confirm_destructive, make_formatter, make_spinner, resolve_repo,
    table_or_empty, SpinnerGuard,
};
use crate::error::{BitbucketError, Result};
use crate::output::table::Table;
use serde::Serialize;

#[derive(Debug, Serialize)]
struct ScheduleOut {
    uuid: String,
    enabled: bool,
    cron_pattern: String,
    branch: Option<String>,
    pipeline: Option<String>,
    created_on: Option<String>,
    updated_on: Option<String>,
}

impl From<PipelineSchedule> for ScheduleOut {
    fn from(s: PipelineSchedule) -> Self {
        let (branch, pipeline) = match &s.target {
            Some(t) => (
                t.ref_name.clone(),
                t.selector.as_ref().and_then(|sel| sel.pattern.clone()),
            ),
            None => (None, None),
        };
        Self {
            uuid: s.uuid,
            enabled: s.enabled,
            cron_pattern: s.cron_pattern,
            branch,
            pipeline,
            created_on: s.created_on,
            updated_on: s.updated_on,
        }
    }
}

pub async fn list(g: &GlobalArgs) -> Result<()> {
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching schedules...");
    let schedules = api.list_schedules(&repo.workspace, &repo.slug).await?;
    spinner.finish();

    let out: Vec<ScheduleOut> = schedules.into_iter().map(ScheduleOut::from).collect();

    let fmt = make_formatter(g);
    let mut table = Table::new().headers(["UUID", "Branch", "Cron", "Enabled", "Updated"]);
    for s in &out {
        table = table.add_row([
            s.uuid.clone(),
            s.branch.as_deref().unwrap_or("-").to_string(),
            s.cron_pattern.clone(),
            s.enabled.to_string(),
            s.updated_on.as_deref().unwrap_or("-").to_string(),
        ]);
    }
    let human = table_or_empty(out.len(), "No schedules found.", table.render());
    fmt.print(&out, &human)
}

/// Bitbucket schedules take a Quartz cron expression with *seven*
/// space-separated fields (second, minute, hour, day-of-month, month,
/// day-of-week, year), e.g. `0 0 12 * * ? *` for every day at 12:00 UTC. A
/// classic five-field crontab line (`0 2 * * *`) is a different dialect and
/// would be rejected by the API with an opaque error, so say so up front.
fn validate_cron(cron: &str) -> Result<()> {
    let fields = cron.split_whitespace().count();
    if fields == 7 {
        return Ok(());
    }
    Err(BitbucketError::Usage(format!(
        "invalid --cron {cron:?}: expected a Quartz cron expression with 7 fields \
         (second minute hour day-of-month month day-of-week year), found {fields}; \
         e.g. \"0 0 12 * * ? *\" runs every day at 12:00 UTC"
    )))
}

pub async fn create(
    g: &GlobalArgs,
    cron: &str,
    branch: &str,
    pipeline: Option<&str>,
    enabled: bool,
) -> Result<()> {
    validate_cron(cron)?;
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Creating schedule...");
    // `enabled` is part of the create body, so `--enabled=false` never leaves
    // a live schedule behind if a follow-up request fails.
    let schedule = api
        .create_schedule(&repo.workspace, &repo.slug, cron, branch, pipeline, enabled)
        .await?;
    spinner.finish();

    let out = ScheduleOut::from(schedule);
    let fmt = make_formatter(g);
    let human = format!(
        "Created schedule {} (cron: {}, branch: {}, enabled: {})",
        out.uuid, out.cron_pattern, branch, out.enabled
    );
    fmt.print(&out, &human)
}

pub async fn view(g: &GlobalArgs, uuid: &str) -> Result<()> {
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching schedule...");
    let schedule = api.get_schedule(&repo.workspace, &repo.slug, uuid).await?;
    spinner.finish();

    let out = ScheduleOut::from(schedule);
    let fmt = make_formatter(g);
    let human = format!(
        "Schedule {}\n  Cron:    {}\n  Branch:  {}\n  Enabled: {}\n  Created: {}\n  Updated: {}",
        out.uuid,
        out.cron_pattern,
        out.branch.as_deref().unwrap_or("-"),
        out.enabled,
        out.created_on.as_deref().unwrap_or("-"),
        out.updated_on.as_deref().unwrap_or("-"),
    );
    fmt.print(&out, &human)
}

/// What `schedules update` is allowed to send. The API's PUT body only has
/// `enabled`; a `cron_pattern` in it was silently ignored, so `--cron` would
/// report success while changing nothing.
fn update_enabled(cron: Option<&str>, enabled: Option<bool>) -> Result<bool> {
    if cron.is_some() {
        return Err(BitbucketError::Usage(
            "--cron cannot be changed on an existing schedule (Bitbucket only lets a schedule be \
             enabled or disabled): delete it and create a new one with `bbr ci schedules create \
             --cron ...`"
                .into(),
        ));
    }
    enabled.ok_or_else(|| {
        BitbucketError::Usage(
            "nothing to update: pass --enabled true|false (--cron is not supported on update)"
                .into(),
        )
    })
}

pub async fn update(
    g: &GlobalArgs,
    uuid: &str,
    cron: Option<&str>,
    enabled: Option<bool>,
) -> Result<()> {
    let enabled = update_enabled(cron, enabled)?;
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Updating schedule...");
    let schedule = api
        .update_schedule(&repo.workspace, &repo.slug, uuid, enabled)
        .await?;
    spinner.finish();

    let out = ScheduleOut::from(schedule);
    let fmt = make_formatter(g);
    let human = format!(
        "Updated schedule {} (cron: {}, enabled: {})",
        out.uuid, out.cron_pattern, out.enabled
    );
    fmt.print(&out, &human)
}

pub async fn delete(g: &GlobalArgs, uuid: &str, yes: bool) -> Result<()> {
    if !confirm_destructive(g, yes, &format!("Delete schedule {uuid}?")).await? {
        return aborted();
    }

    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Deleting schedule...");
    api.delete_schedule(&repo.workspace, &repo.slug, uuid)
        .await?;
    spinner.finish();

    let fmt = make_formatter(g);
    let out = serde_json::json!({"action": "deleted", "uuid": uuid});
    let human = format!("Deleted schedule {uuid}");
    fmt.print(&out, &human)
}

pub async fn executions(g: &GlobalArgs, uuid: &str, limit: u32) -> Result<()> {
    let repo = resolve_repo(g)?;
    let api = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching executions...");
    let execs = api
        .schedule_executions(&repo.workspace, &repo.slug, uuid, limit)
        .await?;
    spinner.finish();

    let fmt = make_formatter(g);
    let mut table = Table::new().headers(["UUID", "State", "Created"]);
    for e in &execs {
        let state = e
            .state
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "-".to_string());
        table = table.add_row([
            e.uuid.as_deref().unwrap_or("-").to_string(),
            state,
            e.created_on.as_deref().unwrap_or("-").to_string(),
        ]);
    }
    let human = table.render();
    fmt.print(&execs, &human)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_needs_seven_quartz_fields() {
        assert!(validate_cron("0 0 12 * * ? *").is_ok());
        assert!(validate_cron("  0 30 9 ? * MON-FRI *  ").is_ok());
        for bad in ["0 2 * * *", "0 0 2 * * ?", "0 0 12 * * ? * *", "", "daily"] {
            let err = validate_cron(bad).unwrap_err();
            assert!(matches!(err, BitbucketError::Usage(_)), "{bad:?}: {err:?}");
            assert!(err.to_string().contains("7 fields"), "{err}");
        }
    }

    #[test]
    fn update_only_toggles_enabled() {
        assert!(update_enabled(None, Some(false)).is_ok_and(|e| !e));
        assert!(update_enabled(None, Some(true)).unwrap());
        let err = update_enabled(Some("0 0 12 * * ? *"), Some(true)).unwrap_err();
        assert!(matches!(err, BitbucketError::Usage(_)), "{err:?}");
        assert!(err.to_string().contains("delete it and create"), "{err}");
        let err = update_enabled(None, None).unwrap_err();
        assert!(matches!(err, BitbucketError::Usage(_)), "{err:?}");
    }
}

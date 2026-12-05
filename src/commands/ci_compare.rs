//! Pipeline / CI comparison (`bbr ci compare`).

use crate::api::pipeline::{Pipeline, PipelineStep, TestCase};
use crate::cli::GlobalArgs;
use crate::commands::{
    client, current_head, human_duration, make_formatter, make_spinner, resolve_repo, SpinnerGuard,
};
use crate::error::{BitbucketError, Result};
use crate::output::theme::Theme;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as FmtWrite;

#[derive(Debug, Serialize)]
pub struct CiCompareOut {
    pub a: ComparedPipeline,
    pub b: ComparedPipeline,
    pub step_deltas: Vec<StepDelta>,
    pub test_deltas: Option<TestDelta>,
}

#[derive(Debug, Serialize)]
pub struct ComparedPipeline {
    pub uuid: String,
    pub build_number: u64,
    pub state: String,
    pub duration_seconds: u64,
    pub branch: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct StepDelta {
    pub name: String,
    pub duration_a: Option<u64>,
    pub duration_b: Option<u64>,
    pub duration_delta: Option<i64>,
    pub state_a: String,
    pub state_b: String,
}

#[derive(Debug, Serialize)]
pub struct TestDelta {
    pub total_a: u64,
    pub total_b: u64,
    pub passed_a: u64,
    pub passed_b: u64,
    pub failed_a: u64,
    pub failed_b: u64,
    pub skipped_a: u64,
    pub skipped_b: u64,
    pub new_failures: Vec<String>,
    pub fixed: Vec<String>,
}

async fn resolve_pipeline_ref(
    client: &crate::api::BitbucketClient,
    workspace: &str,
    slug: &str,
    ref_str: &str,
    current_branch: &str,
) -> Result<Pipeline> {
    if ref_str.eq_ignore_ascii_case("last") || ref_str.eq_ignore_ascii_case("latest") {
        let p = client
            .latest_pipeline(workspace, slug, Some(current_branch))
            .await?;
        p.ok_or_else(|| {
            BitbucketError::Other(format!("No pipeline found on branch {current_branch}"))
        })
    } else if let Ok(build_num) = ref_str.parse::<u64>() {
        client
            .get_pipeline_by_build_number(workspace, slug, build_num)
            .await
    } else {
        // Treat as UUID
        let uuid = crate::api::pipeline::ensure_uuid_braces(ref_str);
        client.get_pipeline(workspace, slug, &uuid).await
    }
}

pub async fn compare(g: &GlobalArgs, a_ref: &str, b_ref: &str) -> Result<()> {
    let client = client(g)?;
    let repo = resolve_repo(g)?;
    let head = current_head().ok();
    let current_branch = head.map_or_else(|| "main".to_string(), |h| h.branch);

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Resolving pipelines...");

    let pipe_a =
        resolve_pipeline_ref(&client, &repo.workspace, &repo.slug, a_ref, &current_branch).await?;
    let pipe_b =
        resolve_pipeline_ref(&client, &repo.workspace, &repo.slug, b_ref, &current_branch).await?;

    spinner.set_message("Fetching pipeline steps...");
    let (steps_a_res, steps_b_res) = tokio::join!(
        client.list_all_steps(&repo.workspace, &repo.slug, &pipe_a.uuid),
        client.list_all_steps(&repo.workspace, &repo.slug, &pipe_b.uuid)
    );
    let steps_a = steps_a_res?;
    let steps_b = steps_b_res?;

    spinner.set_message("Fetching test reports...");
    // Fetch test reports concurrently
    let test_deltas = compute_test_deltas(
        &client,
        &repo.workspace,
        &repo.slug,
        &pipe_a,
        &pipe_b,
        &steps_a,
        &steps_b,
    )
    .await?;

    spinner.finish();

    let step_deltas = compute_step_deltas(&steps_a, &steps_b);

    let out = CiCompareOut {
        a: ComparedPipeline {
            uuid: pipe_a.uuid.clone(),
            build_number: pipe_a.build_number,
            state: pipe_a.state_name().to_string(),
            duration_seconds: pipe_a.duration_in_seconds,
            branch: pipe_a.target.ref_name.clone(),
        },
        b: ComparedPipeline {
            uuid: pipe_b.uuid.clone(),
            build_number: pipe_b.build_number,
            state: pipe_b.state_name().to_string(),
            duration_seconds: pipe_b.duration_in_seconds,
            branch: pipe_b.target.ref_name.clone(),
        },
        step_deltas,
        test_deltas,
    };

    let human = render_compare(&out);
    make_formatter(g).print(&out, &human)
}

/// Identify each step by its name and, when a name repeats within a pipeline
/// (matrix-style pipelines, a repeated "deploy"), by which occurrence of that
/// name it is. Pairing by name alone matched every duplicate to the first.
fn occurrence_keys(steps: &[PipelineStep]) -> Vec<(&str, usize)> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    steps
        .iter()
        .map(|s| {
            let n = seen.entry(s.name.as_str()).or_insert(0);
            let key = (s.name.as_str(), *n);
            *n += 1;
            key
        })
        .collect()
}

fn compute_step_deltas(steps_a: &[PipelineStep], steps_b: &[PipelineStep]) -> Vec<StepDelta> {
    let keys_a = occurrence_keys(steps_a);
    let keys_b = occurrence_keys(steps_b);
    let in_a: HashSet<&(&str, usize)> = keys_a.iter().collect();
    let mut deltas = Vec::new();
    for (sa, key_a) in steps_a.iter().zip(&keys_a) {
        if let Some(j) = keys_b.iter().position(|k| k == key_a) {
            let sb = &steps_b[j];
            let duration_a = sa.duration_in_seconds;
            let duration_b = sb.duration_in_seconds;
            let delta = (duration_b as i64) - (duration_a as i64);
            deltas.push(StepDelta {
                name: sa.name.clone(),
                duration_a: Some(duration_a),
                duration_b: Some(duration_b),
                duration_delta: Some(delta),
                state_a: sa.state_name().to_string(),
                state_b: sb.state_name().to_string(),
            });
        } else {
            deltas.push(StepDelta {
                name: sa.name.clone(),
                duration_a: Some(sa.duration_in_seconds),
                duration_b: None,
                duration_delta: None,
                state_a: sa.state_name().to_string(),
                state_b: "ABSENT".to_string(),
            });
        }
    }
    for (sb, key_b) in steps_b.iter().zip(&keys_b) {
        if !in_a.contains(key_b) {
            deltas.push(StepDelta {
                name: sb.name.clone(),
                duration_a: None,
                duration_b: Some(sb.duration_in_seconds),
                duration_delta: None,
                state_a: "ABSENT".to_string(),
                state_b: sb.state_name().to_string(),
            });
        }
    }
    deltas
}

/// A fetch that found nothing (the step has no test report) is "no data";
/// any other failure (rate limit, 5xx, auth) must surface. Swallowing every
/// error made a throttled request look like "no new failures".
fn skip_not_found<T>(fetched: Result<T>) -> Result<Option<T>> {
    match fetched {
        Ok(value) => Ok(Some(value)),
        Err(BitbucketError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn is_failed_status(status: &str) -> bool {
    matches!(
        status.to_ascii_uppercase().as_str(),
        "FAILED" | "ERROR" | "FAILURE"
    )
}

/// Names of the failed test cases. A case without a `test_name` is identified
/// by its `test_key` (as `ci tests` does) instead of being dropped.
fn failed_test_names(cases: &[TestCase]) -> Vec<String> {
    cases
        .iter()
        .filter(|c| is_failed_status(&c.status))
        .filter_map(|c| {
            c.test_name
                .as_deref()
                .filter(|n| !n.is_empty())
                .or(c.test_key.as_deref().filter(|k| !k.is_empty()))
                .map(str::to_string)
        })
        .collect()
}

async fn compute_test_deltas(
    client: &crate::api::BitbucketClient,
    workspace: &str,
    slug: &str,
    pipe_a: &Pipeline,
    pipe_b: &Pipeline,
    steps_a: &[PipelineStep],
    steps_b: &[PipelineStep],
) -> Result<Option<TestDelta>> {
    // Fetch test reports for both pipelines concurrently.
    // Bounded concurrency: pipelines can have many steps and unbounded
    // fan-out risks rate-limit spikes.
    use futures::StreamExt;
    let reports_a_futs: Vec<_> = steps_a
        .iter()
        .map(|step| client.test_report(workspace, slug, &pipe_a.uuid, &step.uuid))
        .collect();
    let reports_b_futs: Vec<_> = steps_b
        .iter()
        .map(|step| client.test_report(workspace, slug, &pipe_b.uuid, &step.uuid))
        .collect();

    let (reports_a, reports_b): (Vec<_>, Vec<_>) = tokio::join!(
        futures::stream::iter(reports_a_futs)
            .buffer_unordered(8)
            .collect::<Vec<_>>(),
        futures::stream::iter(reports_b_futs)
            .buffer_unordered(8)
            .collect::<Vec<_>>()
    );

    let mut total_a = 0u64;
    let mut passed_a = 0u64;
    let mut failed_a = 0u64;
    let mut skipped_a = 0u64;
    let mut has_tests_a = false;

    for report in reports_a {
        let Some(report) = skip_not_found(report)? else {
            continue;
        };
        total_a += report.total;
        passed_a += report.successful;
        failed_a += report.failed + report.errors;
        skipped_a += report.skipped;
        has_tests_a = true;
    }

    let mut total_b = 0u64;
    let mut passed_b = 0u64;
    let mut failed_b = 0u64;
    let mut skipped_b = 0u64;
    let mut has_tests_b = false;

    for report in reports_b {
        let Some(report) = skip_not_found(report)? else {
            continue;
        };
        total_b += report.total;
        passed_b += report.successful;
        failed_b += report.failed + report.errors;
        skipped_b += report.skipped;
        has_tests_b = true;
    }

    if !has_tests_a && !has_tests_b {
        return Ok(None);
    }

    // Fetch test cases for both pipelines concurrently
    let cases_a_futs: Vec<_> = steps_a
        .iter()
        .map(|step| client.test_cases(workspace, slug, &pipe_a.uuid, &step.uuid, 1000))
        .collect();
    let cases_b_futs: Vec<_> = steps_b
        .iter()
        .map(|step| client.test_cases(workspace, slug, &pipe_b.uuid, &step.uuid, 1000))
        .collect();

    let (cases_a, cases_b): (Vec<_>, Vec<_>) = tokio::join!(
        futures::stream::iter(cases_a_futs)
            .buffer_unordered(8)
            .collect::<Vec<_>>(),
        futures::stream::iter(cases_b_futs)
            .buffer_unordered(8)
            .collect::<Vec<_>>()
    );

    let mut failed_cases_a = Vec::new();
    for cases in cases_a {
        if let Some(cases) = skip_not_found(cases)? {
            failed_cases_a.extend(failed_test_names(&cases));
        }
    }

    let mut failed_cases_b = Vec::new();
    for cases in cases_b {
        if let Some(cases) = skip_not_found(cases)? {
            failed_cases_b.extend(failed_test_names(&cases));
        }
    }

    let new_failures: Vec<String> = failed_cases_b
        .iter()
        .filter(|name| !failed_cases_a.contains(name))
        .cloned()
        .collect();

    let fixed: Vec<String> = failed_cases_a
        .iter()
        .filter(|name| !failed_cases_b.contains(name))
        .cloned()
        .collect();

    Ok(Some(TestDelta {
        total_a,
        total_b,
        passed_a,
        passed_b,
        failed_a,
        failed_b,
        skipped_a,
        skipped_b,
        new_failures,
        fixed,
    }))
}

fn render_compare(out: &CiCompareOut) -> String {
    let theme = Theme::current();
    let (dash, delta_sym, rule, arrow) = if theme.unicode_enabled() {
        ("—", "Δ", "─", "←")
    } else {
        ("-", "d", "-", "<-")
    };
    let mut s = String::new();

    let _ = writeln!(s, "{}", theme.bold("Pipeline Comparison"));
    let _ = writeln!(
        s,
        "  A: #{} ({}) {} {} {} {}",
        out.a.build_number,
        out.a.branch.as_deref().unwrap_or("unknown"),
        dash,
        theme.status_glyph(&out.a.state),
        dash,
        human_duration(out.a.duration_seconds)
    );
    let _ = writeln!(
        s,
        "  B: #{} ({}) {} {} {} {}",
        out.b.build_number,
        out.b.branch.as_deref().unwrap_or("unknown"),
        dash,
        theme.status_glyph(&out.b.state),
        dash,
        human_duration(out.b.duration_seconds)
    );

    let _ = writeln!(s, "{}", theme.bold("Step Duration Deltas"));
    let _ = writeln!(s, "  Step              A       B       {delta_sym}");
    let _ = writeln!(s, "  {}", rule.repeat(50));

    let mut max_abs_delta = 0;
    let mut highlight_index = None;
    for (i, delta) in out.step_deltas.iter().enumerate() {
        if let Some(d) = delta.duration_delta {
            let abs_d = d.abs();
            if abs_d > max_abs_delta {
                max_abs_delta = abs_d;
                highlight_index = Some(i);
            }
        }
    }

    for (i, delta) in out.step_deltas.iter().enumerate() {
        let a_str = delta
            .duration_a
            .map(|d| format!("{}s", d))
            .unwrap_or_else(|| dash.to_string());
        let b_str = delta
            .duration_b
            .map(|d| format!("{}s", d))
            .unwrap_or_else(|| dash.to_string());
        let delta_str = match delta.duration_delta {
            Some(d) => {
                if d > 0 {
                    format!("+{}s", d)
                } else {
                    format!("{}s", d)
                }
            }
            None => dash.to_string(),
        };

        let highlight = if Some(i) == highlight_index {
            format!("  {arrow}")
        } else {
            String::new()
        };

        let _ = writeln!(
            s,
            "  {:<17} {:<7} {:<7} {}{}",
            delta.name, a_str, b_str, delta_str, highlight
        );
    }

    if let Some(td) = &out.test_deltas {
        let _ = writeln!(s);
        let _ = writeln!(s, "{}", theme.bold("Test Results"));
        let _ = writeln!(s, "              A         B");
        let _ = writeln!(s, "  Passed      {:<9} {}", td.passed_a, td.passed_b);
        let _ = writeln!(s, "  Failed      {:<9} {}", td.failed_a, td.failed_b);
        if !td.new_failures.is_empty() {
            let _ = writeln!(s, "  New failures: {}", td.new_failures.join(", "));
        }
        if !td.fixed.is_empty() {
            let _ = writeln!(s, "  Fixed:        {}", td.fixed.join(", "));
        }
    }

    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::pipeline::{PipelineState, PipelineStep};

    fn make_step(name: &str, duration: u64, state_name: &str) -> PipelineStep {
        PipelineStep {
            uuid: format!("step-{name}"),
            name: name.to_string(),
            state: PipelineState {
                name: state_name.to_string(),
                ..Default::default()
            },
            duration_in_seconds: duration,
            ..Default::default()
        }
    }

    #[test]
    fn compute_step_deltas_matching_steps() {
        let steps_a = vec![
            make_step("build", 30, "SUCCESSFUL"),
            make_step("test", 60, "SUCCESSFUL"),
        ];
        let steps_b = vec![
            make_step("build", 25, "SUCCESSFUL"),
            make_step("test", 80, "SUCCESSFUL"),
        ];
        let deltas = compute_step_deltas(&steps_a, &steps_b);
        assert_eq!(deltas.len(), 2);
        assert_eq!(deltas[0].duration_delta, Some(-5));
        assert_eq!(deltas[1].duration_delta, Some(20));
    }

    #[test]
    fn compute_step_deltas_missing_step_in_b() {
        let steps_a = vec![
            make_step("build", 30, "SUCCESSFUL"),
            make_step("lint", 10, "SUCCESSFUL"),
        ];
        let steps_b = vec![make_step("build", 30, "SUCCESSFUL")];
        let deltas = compute_step_deltas(&steps_a, &steps_b);
        assert_eq!(deltas.len(), 2);
        assert_eq!(deltas[0].state_b, "SUCCESSFUL");
        assert_eq!(deltas[1].state_b, "ABSENT");
        assert_eq!(deltas[1].duration_b, None);
    }

    #[test]
    fn compute_step_deltas_new_step_in_b() {
        let steps_a = vec![make_step("build", 30, "SUCCESSFUL")];
        let steps_b = vec![
            make_step("build", 30, "SUCCESSFUL"),
            make_step("deploy", 45, "SUCCESSFUL"),
        ];
        let deltas = compute_step_deltas(&steps_a, &steps_b);
        assert_eq!(deltas.len(), 2);
        assert_eq!(deltas[1].name, "deploy");
        assert_eq!(deltas[1].state_a, "ABSENT");
        assert_eq!(deltas[1].duration_a, None);
    }

    #[test]
    fn duplicate_step_names_pair_by_occurrence() {
        let steps_a = vec![
            make_step("deploy", 10, "SUCCESSFUL"),
            make_step("deploy", 20, "SUCCESSFUL"),
        ];
        let steps_b = vec![
            make_step("deploy", 11, "SUCCESSFUL"),
            make_step("deploy", 25, "FAILED"),
            make_step("deploy", 30, "SUCCESSFUL"),
        ];
        let deltas = compute_step_deltas(&steps_a, &steps_b);
        assert_eq!(deltas.len(), 3);
        // First with first, second with second (not both with the first).
        assert_eq!(
            (deltas[0].duration_a, deltas[0].duration_b),
            (Some(10), Some(11))
        );
        assert_eq!(
            (deltas[1].duration_a, deltas[1].duration_b),
            (Some(20), Some(25))
        );
        assert_eq!(deltas[1].state_b, "FAILED");
        // The extra third occurrence only exists in B.
        assert_eq!(deltas[2].state_a, "ABSENT");
        assert_eq!(deltas[2].duration_b, Some(30));
    }

    #[test]
    fn failed_test_names_fall_back_to_the_key_and_ignore_status_case() {
        let case = |status: &str, name: Option<&str>, key: Option<&str>| TestCase {
            status: status.into(),
            test_name: name.map(str::to_string),
            test_key: key.map(str::to_string),
            ..Default::default()
        };
        let cases = vec![
            case("FAILED", Some("named"), Some("k1")),
            case("failed", None, Some("only.key")),
            case("Error", Some(""), Some("empty.name.key")),
            case("FAILURE", None, None),
            case("SUCCESSFUL", Some("fine"), None),
            case("skipped", Some("skipped"), None),
        ];
        assert_eq!(
            failed_test_names(&cases),
            vec!["named", "only.key", "empty.name.key"]
        );
    }

    #[test]
    fn only_not_found_counts_as_no_data() {
        assert_eq!(skip_not_found::<u8>(Ok(1)).unwrap(), Some(1));
        assert_eq!(
            skip_not_found::<u8>(Err(BitbucketError::NotFound("no report".into()))).unwrap(),
            None
        );
        for err in [
            BitbucketError::RateLimit("slow down".into()),
            BitbucketError::AuthFailed("nope".into()),
            BitbucketError::Other("boom".into()),
        ] {
            assert!(skip_not_found::<u8>(Err(err)).is_err());
        }
    }

    #[test]
    fn compute_step_deltas_empty() {
        let deltas = compute_step_deltas(&[], &[]);
        assert!(deltas.is_empty());
    }

    #[test]
    fn render_compare_includes_pipeline_info() {
        let out = CiCompareOut {
            a: ComparedPipeline {
                uuid: "a-uuid".into(),
                build_number: 10,
                state: "SUCCESSFUL".into(),
                duration_seconds: 60,
                branch: Some("main".into()),
            },
            b: ComparedPipeline {
                uuid: "b-uuid".into(),
                build_number: 11,
                state: "FAILED".into(),
                duration_seconds: 90,
                branch: Some("main".into()),
            },
            step_deltas: vec![],
            test_deltas: None,
        };
        let rendered = render_compare(&out);
        assert!(rendered.contains("#10"));
        assert!(rendered.contains("#11"));
        assert!(rendered.contains("Pipeline Comparison"));
    }
}

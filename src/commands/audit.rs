//! Repo Audit command (`bbr repo audit`).

use crate::api::repo::{BranchRestriction, DefaultReviewer};
use crate::cli::GlobalArgs;
use crate::commands::{client, make_formatter, make_spinner, resolve_workspace, SpinnerGuard};
use crate::error::Result;
use crate::output::theme::Theme;
use futures::future::join_all;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct AuditOut {
    pub workspace: String,
    pub total_repos: usize,
    pub repos: Vec<RepoAuditEntry>,
    pub summary: AuditSummary,
}

#[derive(Debug, Serialize)]
pub struct AuditSummary {
    pub total_issues: usize,
    pub errors: usize,
    pub warnings: usize,
    pub info: usize,
}

/// One repository's audit result.
///
/// The counts and flags are `null` (`None`) when the underlying API call
/// failed: "unknown" must never be reported as "0 restrictions" / "no
/// reviewers". The failure itself is listed in `issues`.
#[derive(Debug, Serialize, Clone)]
pub struct RepoAuditEntry {
    pub slug: String,
    pub branch_restrictions_count: Option<usize>,
    pub has_approval_requirement: Option<bool>,
    pub required_approvals: Option<u32>,
    pub has_default_reviewers: Option<bool>,
    pub default_reviewer_count: Option<usize>,
    pub issues: Vec<AuditIssue>,
}

#[derive(Debug, Serialize, Clone)]
pub struct AuditIssue {
    pub severity: String, // "error" | "warning" | "info"
    pub message: String,
}

pub async fn run_audit(g: &GlobalArgs, slug_arg: Option<&str>) -> Result<()> {
    let client = client(g)?;
    // The audit covers a workspace (or one repo named by the positional
    // argument), so only the workspace is resolved: `--slug`/`BB_SLUG` and the
    // current git repository are not consulted.
    let workspace = resolve_workspace(g)?;
    let ws = &workspace;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));

    let repos = if let Some(s) = slug_arg {
        crate::git::validate_repo_segment("repository slug", s)?;
        spinner.set_message(format!("Fetching repository {}...", s));
        vec![client.get_repo(ws, s).await?]
    } else {
        spinner.set_message("Scanning workspace repositories...");
        // Every repository, not just the first page: a silent cap would make
        // the audit report a clean bill of health for repos it never looked at.
        client.list_repos(ws, u32::MAX).await?
    };

    spinner.set_message(format!(
        "Auditing {} repositories concurrently...",
        repos.len()
    ));

    // Fetch branch restrictions and default reviewers for all repos concurrently
    let audit_futures: Vec<_> = repos
        .iter()
        .map(|r| {
            let ws = ws.clone();
            let slug = r.slug.clone();
            let client = &client;
            async move {
                let (restrictions_res, reviewers_res) = tokio::join!(
                    client.list_branch_restrictions(&ws, &slug),
                    client.list_default_reviewers(&ws, &slug)
                );

                // A failed fetch must not look like "no restrictions / no
                // reviewers": the unknown half is reported as unknown (null)
                // and its findings are skipped; the error is added below.
                let mut audit = audit_repo(
                    &slug,
                    restrictions_res.as_deref().ok(),
                    reviewers_res.as_deref().ok(),
                );
                if let Err(e) = &restrictions_res {
                    audit.issues.push(AuditIssue {
                        severity: "error".into(),
                        message: format!("could not fetch branch restrictions: {e}"),
                    });
                }
                if let Err(e) = &reviewers_res {
                    audit.issues.push(AuditIssue {
                        severity: "error".into(),
                        message: format!("could not fetch default reviewers: {e}"),
                    });
                }
                audit
            }
        })
        .collect();

    let audits = join_all(audit_futures).await;

    spinner.finish();

    let mut total_issues = 0;
    let mut errors = 0;
    let mut warnings = 0;
    let mut info = 0;

    for audit in &audits {
        for issue in &audit.issues {
            total_issues += 1;
            match issue.severity.as_str() {
                "error" => errors += 1,
                "warning" => warnings += 1,
                "info" => info += 1,
                _ => {}
            }
        }
    }

    let out = AuditOut {
        workspace: ws.clone(),
        total_repos: repos.len(),
        repos: audits,
        summary: AuditSummary {
            total_issues,
            errors,
            warnings,
            info,
        },
    };

    let human = render_audit(&out);
    make_formatter(g).print(&out, &human)
}

/// Whether a restriction covers the main line of development.
fn matches_main(r: &BranchRestriction) -> bool {
    if r.branch_match_kind == "branching_model" {
        // Branching-model restrictions carry an empty `pattern`; the branch
        // they cover is named by `branch_type`. Production and development
        // are the long-lived branches (the `main`/`develop` of the model).
        return match r.branch_type.as_deref() {
            Some(kind) => matches!(kind, "production" | "development"),
            // Older payloads without the field: a model-based rule is
            // assumed to cover the main branch, as before.
            None => true,
        };
    }
    match r.pattern.as_deref() {
        Some(p) => matches!(p, "main" | "master" | "*" | "development"),
        None => false,
    }
}

/// Audit one repository. `None` means that half of the data could not be
/// fetched: the related fields stay `None` and no finding is raised for it.
fn audit_repo(
    slug: &str,
    restrictions: Option<&[BranchRestriction]>,
    default_reviewers: Option<&[DefaultReviewer]>,
) -> RepoAuditEntry {
    let mut has_approval_requirement = false;
    let mut required_approvals = None;
    let mut issues = Vec::new();

    if let Some(restrictions) = restrictions {
        let mut push_restricted_main = false;
        let mut force_restricted = false;
        let mut delete_restricted = false;

        for r in restrictions {
            let is_main = matches_main(r);
            if r.kind == "require_approvals_to_merge" {
                has_approval_requirement = true;
                if let Some(val) = &r.value {
                    if let Some(num) = val.as_u64() {
                        required_approvals = Some(num as u32);
                    }
                }
            }
            if r.kind == "push" && is_main {
                push_restricted_main = true;
            }
            if r.kind == "force" || r.kind == "rewrite_history" {
                force_restricted = true;
            }
            if r.kind == "delete" {
                delete_restricted = true;
            }
        }

        if restrictions.is_empty() {
            issues.push(AuditIssue {
                severity: "warning".to_string(),
                message: "No branch restrictions configured".to_string(),
            });
        } else {
            if !has_approval_requirement {
                issues.push(AuditIssue {
                    severity: "warning".to_string(),
                    message: "No approval requirement for pull requests".to_string(),
                });
            } else if let Some(app) = required_approvals {
                if app < 2 {
                    issues.push(AuditIssue {
                        severity: "error".to_string(),
                        message: format!("Only {} required approver (recommend ≥ 2)", app),
                    });
                }
            }
            if !push_restricted_main {
                issues.push(AuditIssue {
                    severity: "error".to_string(),
                    message: "Direct pushes allowed to main/master branch".to_string(),
                });
            }
            if !force_restricted {
                issues.push(AuditIssue {
                    severity: "warning".to_string(),
                    message: "Force pushing/rewriting history allowed".to_string(),
                });
            }
            if !delete_restricted {
                issues.push(AuditIssue {
                    severity: "info".to_string(),
                    message: "Branch deletion allowed".to_string(),
                });
            }
        }
    }
    if let Some(reviewers) = default_reviewers {
        if reviewers.is_empty() {
            issues.push(AuditIssue {
                severity: "info".to_string(),
                message: "No default reviewers configured".to_string(),
            });
        }
    }

    RepoAuditEntry {
        slug: slug.to_string(),
        branch_restrictions_count: restrictions.map(<[_]>::len),
        has_approval_requirement: restrictions.map(|_| has_approval_requirement),
        required_approvals,
        has_default_reviewers: default_reviewers.map(|r| !r.is_empty()),
        default_reviewer_count: default_reviewers.map(<[_]>::len),
        issues,
    }
}

fn render_audit(out: &AuditOut) -> String {
    let theme = Theme::current();
    let mut s = String::new();

    s.push_str(&format!(
        "{} Audit — {} — {} repos\n",
        theme.bullet(),
        out.workspace,
        out.total_repos
    ));
    s.push_str(&format!("{}\n\n", theme.separator()));

    for repo in &out.repos {
        if repo.issues.is_empty() {
            let mark = if theme.unicode_enabled() { "✓" } else { "OK" };
            s.push_str(&format!(
                "{} {} {}\n",
                repo.slug,
                theme.success(mark),
                theme.success("(0 issues)")
            ));
        } else {
            s.push_str(&format!("{} ({} issues)\n", repo.slug, repo.issues.len()));
            for issue in &repo.issues {
                let prefix = match issue.severity.as_str() {
                    "error" => theme.error("  X"),
                    "warning" => theme.warn(if theme.unicode_enabled() {
                        "  ⚠"
                    } else {
                        "  !"
                    }),
                    "info" => theme.dim(if theme.unicode_enabled() {
                        "  ℹ"
                    } else {
                        "  i"
                    }),
                    _ => "  ?".into(),
                };
                s.push_str(&format!("{} {}\n", prefix, issue.message));
            }
        }
        s.push('\n');
    }

    s.push_str(&format!(
        "Summary: {} issues ({} errors, {} warnings, {} info)",
        out.summary.total_issues, out.summary.errors, out.summary.warnings, out.summary.info
    ));

    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn restriction(
        kind: &str,
        match_kind: &str,
        pattern: &str,
        branch_type: Option<&str>,
    ) -> BranchRestriction {
        BranchRestriction {
            id: 1,
            kind: kind.into(),
            value: None,
            branch_match_kind: match_kind.into(),
            pattern: Some(pattern.into()),
            branch_type: branch_type.map(str::to_string),
        }
    }

    fn messages(entry: &RepoAuditEntry) -> Vec<&str> {
        entry.issues.iter().map(|i| i.message.as_str()).collect()
    }

    #[test]
    fn branching_model_production_restriction_counts_as_main() {
        // The API sends an empty pattern for branching-model rules; the branch
        // is named by `branch_type`.
        let push = restriction("push", "branching_model", "", Some("production"));
        assert!(matches_main(&push));
        let dev = restriction("push", "branching_model", "", Some("development"));
        assert!(matches_main(&dev));
        let feature = restriction("push", "branching_model", "", Some("feature"));
        assert!(!matches_main(&feature));
        // Glob rules still match on the pattern.
        assert!(matches_main(&restriction("push", "glob", "main", None)));
        assert!(!matches_main(&restriction(
            "push",
            "glob",
            "feature/*",
            None
        )));
    }

    #[test]
    fn repo_protected_via_the_branching_model_is_not_flagged_for_direct_pushes() {
        let restrictions = [
            restriction("push", "branching_model", "", Some("production")),
            restriction("force", "branching_model", "", Some("production")),
            restriction("delete", "branching_model", "", Some("production")),
        ];
        let entry = audit_repo("r", Some(&restrictions), Some(&[]));
        assert!(
            !messages(&entry).iter().any(|m| m.contains("Direct pushes")),
            "{:?}",
            entry.issues
        );
    }

    #[test]
    fn unknown_restrictions_are_reported_as_unknown_not_empty() {
        let entry = audit_repo("r", None, Some(&[]));
        assert_eq!(entry.branch_restrictions_count, None);
        assert_eq!(entry.has_approval_requirement, None);
        assert!(
            !messages(&entry)
                .iter()
                .any(|m| m.contains("No branch restrictions")),
            "{:?}",
            entry.issues
        );
        // Reviewers were fetched (and are empty), so that finding stays.
        assert_eq!(entry.has_default_reviewers, Some(false));
        assert!(messages(&entry).contains(&"No default reviewers configured"));
    }

    #[test]
    fn unknown_reviewers_are_reported_as_unknown_not_empty() {
        let entry = audit_repo("r", Some(&[]), None);
        assert_eq!(entry.has_default_reviewers, None);
        assert_eq!(entry.default_reviewer_count, None);
        assert!(
            !messages(&entry)
                .iter()
                .any(|m| m.contains("No default reviewers")),
            "{:?}",
            entry.issues
        );
        assert_eq!(entry.branch_restrictions_count, Some(0));
        assert!(messages(&entry).contains(&"No branch restrictions configured"));
    }

    #[test]
    fn unknown_values_serialize_as_null() {
        let entry = audit_repo("r", None, None);
        let json = serde_json::to_value(&entry).unwrap();
        assert!(json["branch_restrictions_count"].is_null());
        assert!(json["has_approval_requirement"].is_null());
        assert!(json["has_default_reviewers"].is_null());
        assert!(json["default_reviewer_count"].is_null());
        assert_eq!(json["issues"].as_array().unwrap().len(), 0);
    }
}

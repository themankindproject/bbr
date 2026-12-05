//! Export formatters for status and overview data (Slack mrkdwn, Markdown).

use crate::commands::status::StatusOut;

/// ASCII-safe bullet for Slack exports (Slack mrkdwn renders `•` fine, but
/// keep `-` for terminal purity when unicode is disabled).
fn bullet() -> &'static str {
    if crate::output::theme::Theme::current().unicode_enabled() {
        "•"
    } else {
        "-"
    }
}

/// ASCII-safe arrow for exports.
fn arrow() -> &'static str {
    if crate::output::theme::Theme::current().unicode_enabled() {
        "→"
    } else {
        "->"
    }
}

/// Escape remote text for Slack mrkdwn.
///
/// Slack parses `<...>` as a control sequence (`<!channel>`, `<!here>`,
/// `<@U123>`, `<https://x|label>`), so a PR title containing `<!channel>`
/// would ping the whole channel. Slack's documented rule is to send `&`, `<`
/// and `>` as HTML entities and nothing else.
fn slack_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn format_slack(out: &StatusOut) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "*Status for `{}` (`{}`)*\n",
        slack_escape(&out.branch),
        slack_escape(&out.repo.full_name)
    ));
    match &out.pr {
        Some(pr) => {
            s.push_str(&format!(
                "{} PR #{} \"{}\" — *{}*\n",
                bullet(),
                pr.id,
                slack_escape(&pr.title),
                slack_escape(&pr.state.to_ascii_uppercase())
            ));
            s.push_str(&format!(
                "  {} {} | by @{}",
                arrow(),
                slack_escape(&pr.destination),
                slack_escape(pr.author.as_deref().unwrap_or("unknown"))
            ));
            s.push_str(&format!(
                " | {} comments, {} tasks\n",
                pr.comment_count, pr.task_count
            ));
            if !pr.reviewers.is_empty() {
                let revs: Vec<String> = pr
                    .reviewers
                    .iter()
                    .map(|r| {
                        let name = slack_escape(&r.display_name);
                        if r.approved {
                            format!("@{name} (approved)")
                        } else {
                            format!("@{name}")
                        }
                    })
                    .collect();
                s.push_str(&format!("  Reviewers: {}\n", revs.join(", ")));
            }
        }
        None => {
            s.push_str(&format!("{} PR: None\n", bullet()));
        }
    }
    match &out.pipeline {
        Some(p) => {
            s.push_str(&format!(
                "{} Pipeline — *{}*\n",
                bullet(),
                slack_escape(&p.state.to_ascii_uppercase())
            ));
            if !p.failing_steps.is_empty() {
                s.push_str(&format!(
                    "  {} Build step \"{}\" failed\n",
                    arrow(),
                    slack_escape(&p.failing_steps.join(", "))
                ));
            }
            s.push_str(&format!(
                "  Duration: {}\n",
                crate::commands::human_duration(p.duration_seconds)
            ));
        }
        None => {
            s.push_str(&format!("{} Pipeline: None\n", bullet()));
        }
    }
    if !out.commit_statuses.is_empty() {
        let checks: Vec<String> = out
            .commit_statuses
            .iter()
            .map(|c| {
                let glyph = if c.state.eq_ignore_ascii_case("SUCCESSFUL") {
                    "[ok]"
                } else if c.state.eq_ignore_ascii_case("FAILED") {
                    "[X]"
                } else {
                    "[~]"
                };
                format!("{} {}", glyph, slack_escape(&c.key))
            })
            .collect();
        s.push_str(&format!(
            "{} Status checks: {}\n",
            bullet(),
            checks.join(", ")
        ));
    }
    s
}

pub fn format_markdown(out: &StatusOut) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "## Status for `{}` (`{}`)\n\n",
        out.branch, out.repo.full_name
    ));
    s.push_str("### Pull Request\n");
    match &out.pr {
        Some(pr) => {
            s.push_str(&format!(
                "- **#{}** \"{}\" — {} {} {} (by @{})\n",
                pr.id,
                pr.title,
                pr.state.to_ascii_uppercase(),
                arrow(),
                pr.destination,
                pr.author.as_deref().unwrap_or("unknown")
            ));
            s.push_str(&format!(
                "  - Comments: {} | Tasks: {}\n",
                pr.comment_count, pr.task_count
            ));
            if !pr.reviewers.is_empty() {
                let revs: Vec<String> = pr
                    .reviewers
                    .iter()
                    .map(|r| {
                        if r.approved {
                            format!("@{} ✅", r.display_name)
                        } else {
                            format!("@{}", r.display_name)
                        }
                    })
                    .collect();
                s.push_str(&format!("  - Reviewers: {}\n", revs.join(", ")));
            }
        }
        None => {
            s.push_str("- None\n");
        }
    }
    s.push_str("\n### Pipeline\n");
    match &out.pipeline {
        Some(p) => {
            s.push_str(&format!(
                "- **{}** — Duration: {}\n",
                p.state.to_ascii_uppercase(),
                crate::commands::human_duration(p.duration_seconds)
            ));
            if !p.failing_steps.is_empty() {
                s.push_str(&format!(
                    "  - Failing steps: {}\n",
                    p.failing_steps.join(", ")
                ));
            }
        }
        None => {
            s.push_str("- None\n");
        }
    }
    if !out.commit_statuses.is_empty() {
        s.push_str("\n### Commit Statuses\n");
        for c in &out.commit_statuses {
            let emoji = if c.state.eq_ignore_ascii_case("SUCCESSFUL") {
                "✅"
            } else if c.state.eq_ignore_ascii_case("FAILED") {
                "❌"
            } else {
                "⚠️"
            };
            s.push_str(&format!("- {} {}\n", emoji, c.key));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::status::*;

    fn minimal_status() -> StatusOut {
        StatusOut {
            repo: RepoSummary {
                workspace: "ws".into(),
                slug: "repo".into(),
                full_name: "ws/repo".into(),
            },
            branch: "main".into(),
            commit: "abc123".into(),
            pr: None,
            open_prs: vec![],
            pipeline: None,
            commit_statuses: vec![],
            suggested_commands: vec![],
            rate_limit_remaining: None,
        }
    }

    #[test]
    fn format_slack_with_no_pr_or_pipeline() {
        let out = minimal_status();
        let s = format_slack(&out);
        assert!(s.contains("main"));
        assert!(s.contains("ws/repo"));
        assert!(s.contains("PR: None"));
        assert!(s.contains("Pipeline: None"));
    }

    #[test]
    fn format_slack_with_pr() {
        let mut out = minimal_status();
        out.pr = Some(BranchPrSummary {
            id: 42,
            state: "OPEN".into(),
            title: "Fix bug".into(),
            source: "fix".into(),
            destination: "main".into(),
            url: None,
            author: Some("alice".into()),
            comment_count: 3,
            task_count: 1,
            reviewers: vec![],
            lines_added: None,
            lines_removed: None,
            created_on: None,
            description: None,
            conflicts: None,
        });
        let s = format_slack(&out);
        assert!(s.contains("#42"));
        assert!(s.contains("Fix bug"));
        assert!(s.contains("OPEN"));
        assert!(s.contains("@alice"));
    }

    #[test]
    fn slack_export_escapes_mentions_and_markup_in_remote_text() {
        let mut out = minimal_status();
        out.branch = "feat/<!here>".into();
        out.pr = Some(BranchPrSummary {
            id: 7,
            state: "OPEN".into(),
            title: "Ship <!channel> & <@U123> <https://evil.example|click>".into(),
            source: "feat".into(),
            destination: "main".into(),
            url: None,
            author: Some("mal<lory".into()),
            comment_count: 0,
            task_count: 0,
            reviewers: vec![],
            lines_added: None,
            lines_removed: None,
            created_on: None,
            description: None,
            conflicts: None,
        });
        out.pipeline = Some(PipelineSummary {
            uuid: "u".into(),
            state: "FAILED".into(),
            duration_seconds: 1,
            branch: None,
            commit: None,
            url: None,
            failing_steps: vec!["build <!everyone>".into()],
            steps: vec![],
        });
        let s = format_slack(&out);
        assert!(!s.contains("<!"), "a Slack control sequence survived: {s}");
        assert!(!s.contains("<@"), "{s}");
        assert!(!s.contains("<https"), "{s}");
        assert!(
            s.contains("Ship &lt;!channel&gt; &amp; &lt;@U123&gt;"),
            "{s}"
        );
        assert!(s.contains("feat/&lt;!here&gt;"), "{s}");
        assert!(s.contains("@mal&lt;lory"), "{s}");
        assert!(s.contains("build &lt;!everyone&gt;"), "{s}");
    }

    #[test]
    fn format_markdown_with_no_pr_or_pipeline() {
        let out = minimal_status();
        let s = format_markdown(&out);
        assert!(s.contains("## Status"));
        assert!(s.contains("main"));
        assert!(s.contains("None"));
    }

    #[test]
    fn format_markdown_with_pipeline() {
        let mut out = minimal_status();
        out.pipeline = Some(PipelineSummary {
            uuid: "pipe-uuid".into(),
            state: "SUCCESSFUL".into(),
            duration_seconds: 45,
            branch: Some("main".into()),
            commit: Some("abc123".into()),
            url: None,
            failing_steps: vec![],
            steps: vec![],
        });
        let s = format_markdown(&out);
        assert!(s.contains("SUCCESSFUL"));
        assert!(s.contains("45s"));
    }
}

//! Workspace operations (`bbr workspace`).

use crate::cli::GlobalArgs;
use crate::commands::{client, make_formatter, make_spinner, SpinnerGuard};
use crate::error::{BitbucketError, Result};
use crate::output::theme::Theme;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkspaceOut {
    pub slug: String,
    /// The workspace name when the API provides one, otherwise the slug.
    pub name: String,
    pub uuid: String,
    /// Whether the caller is an administrator of the workspace.
    #[serde(default)]
    pub administrator: bool,
}

#[derive(Debug, Deserialize)]
struct WorkspaceMembership {
    workspace: Workspace,
    #[serde(default)]
    administrator: bool,
}

#[derive(Debug, Deserialize)]
struct Workspace {
    slug: String,
    name: Option<String>,
    uuid: String,
}

/// Request path for `GET /user/workspaces`.
///
/// The endpoint filters only on `administrator` (plus `sort`); it has no
/// per-role query. `admin` maps to `administrator=true`. Other roles cannot be
/// derived from the response (it only says whether the caller is an
/// administrator), so they are rejected instead of being sent as a `q` filter
/// the endpoint ignores.
fn workspaces_path(role: Option<&str>, limit: u32) -> Result<String> {
    let mut path = format!("/user/workspaces?pagelen={}", limit.min(100));
    match role {
        None => {}
        Some("admin") => path.push_str("&administrator=true"),
        Some(other) => {
            return Err(BitbucketError::Usage(format!(
                "--role {other} is not supported: Bitbucket only reports whether you are an \
                 administrator of each workspace. Use --role admin, or omit --role."
            )));
        }
    }
    Ok(path)
}

pub async fn list(g: &GlobalArgs, role: Option<&str>, limit: u32) -> Result<()> {
    let path = workspaces_path(role, limit)?;
    let client = client(g)?;

    let spinner = SpinnerGuard::new(make_spinner(g.json, g.quiet));
    spinner.set_message("Fetching workspaces...");

    let memberships: Vec<WorkspaceMembership> =
        client.fetch_paginated(&path, limit as usize).await?;

    spinner.finish();

    let workspaces: Vec<WorkspaceOut> = memberships
        .into_iter()
        .map(|m| WorkspaceOut {
            slug: m.workspace.slug.clone(),
            name: m.workspace.name.unwrap_or_else(|| m.workspace.slug.clone()),
            uuid: m.workspace.uuid,
            administrator: m.administrator,
        })
        .collect();

    let out = serde_json::json!({
        "workspaces": workspaces,
    });

    let theme = Theme::current();
    let mut human = String::new();
    human.push_str(&format!("{}\n", theme.bold("Workspaces")));
    human.push_str(&format!("{}\n", theme.separator()));

    if workspaces.is_empty() {
        human.push_str("No workspaces found.\n");
    } else {
        for ws in &workspaces {
            human.push_str(&render_row(ws));
            human.push('\n');
        }
    }

    make_formatter(g).print(&out, &human)
}

/// One human-readable row: slug, the name only when it adds information, and
/// an `admin` marker.
fn render_row(ws: &WorkspaceOut) -> String {
    let mut row = format!("  {:<20}", ws.slug);
    if ws.name != ws.slug {
        row.push(' ');
        row.push_str(&ws.name);
    }
    if ws.administrator {
        row.push_str("  [admin]");
    }
    row.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_role_maps_to_the_administrator_filter() {
        assert_eq!(
            workspaces_path(Some("admin"), 25).unwrap(),
            "/user/workspaces?pagelen=25&administrator=true"
        );
        assert_eq!(
            workspaces_path(None, 500).unwrap(),
            "/user/workspaces?pagelen=100"
        );
    }

    #[test]
    fn other_roles_are_usage_errors_not_unsupported_queries() {
        for role in ["member", "contributor", "owner"] {
            let err = workspaces_path(Some(role), 25).unwrap_err();
            assert!(matches!(err, BitbucketError::Usage(_)), "{role}");
            assert!(err.to_string().contains("--role admin"), "{role}");
        }
    }

    #[test]
    fn membership_exposes_the_administrator_flag() {
        let m: WorkspaceMembership = serde_json::from_value(serde_json::json!({
            "type": "workspace_access",
            "administrator": true,
            "workspace": {"slug": "team", "uuid": "{u}", "type": "workspace_base"}
        }))
        .unwrap();
        assert!(m.administrator);
        assert!(m.workspace.name.is_none());
    }

    #[test]
    fn rows_do_not_repeat_the_slug_as_a_name() {
        let ws = |name: &str, administrator| WorkspaceOut {
            slug: "team".into(),
            name: name.into(),
            uuid: "{u}".into(),
            administrator,
        };
        assert_eq!(render_row(&ws("team", false)), "  team");
        assert_eq!(
            render_row(&ws("team", true)),
            format!("  {:<20}  [admin]", "team")
        );
        assert_eq!(
            render_row(&ws("The Team", false)),
            format!("  {:<20} The Team", "team")
        );
    }
}

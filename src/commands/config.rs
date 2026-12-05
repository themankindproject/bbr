//! `bbr config` — view and manage configuration.

use serde::Serialize;

use crate::cli::GlobalArgs;
use crate::commands::make_formatter;
use crate::config;
use crate::error::{BitbucketError, Result};

/// `bbr config path --json`: only the two file locations, which is all that
/// command knows.
#[derive(Debug, Serialize)]
pub struct ConfigPathsOut {
    pub config_path: Option<String>,
    pub credentials_path: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ConfigOut {
    pub config_path: Option<String>,
    pub credentials_path: Option<String>,
    pub workspace: Option<String>,
    pub username: Option<String>,
    pub has_token: bool,
}

pub fn run_path(g: &GlobalArgs) -> Result<()> {
    let cfg_path = config::config_path();
    let creds_path = config::credentials_path();
    let out = ConfigPathsOut {
        config_path: cfg_path.as_ref().map(|p| p.display().to_string()),
        credentials_path: creds_path.as_ref().map(|p| p.display().to_string()),
    };
    let human = format!(
        "config:      {}\ncredentials: {}",
        out.config_path.as_deref().unwrap_or("(unavailable)"),
        out.credentials_path.as_deref().unwrap_or("(unavailable)"),
    );
    make_formatter(g).print(&out, &human)
}

pub fn run_show(g: &GlobalArgs) -> Result<()> {
    let creds = config::load_credentials()?;
    let cfg_path = config::config_path();
    let creds_path = config::credentials_path();

    let out = ConfigOut {
        config_path: cfg_path.as_ref().map(|p| p.display().to_string()),
        credentials_path: creds_path.as_ref().map(|p| p.display().to_string()),
        // A credentials file written by `config set workspace` has no login yet.
        username: creds
            .as_ref()
            .map(|c| c.default.username.trim())
            .filter(|u| !u.is_empty())
            .map(str::to_string),
        workspace: creds.as_ref().and_then(|c| c.default.workspace.clone()),
        has_token: creds.as_ref().and_then(|c| c.default.secret()).is_some(),
    };

    let human = format!(
        "config_path:      {}\n\
         credentials_path: {}\n\
         workspace:        {}\n\
         username:         {}\n\
         has_token:        {}",
        out.config_path.as_deref().unwrap_or("(unavailable)"),
        out.credentials_path.as_deref().unwrap_or("(unavailable)"),
        out.workspace.as_deref().unwrap_or("(not set)"),
        out.username.as_deref().unwrap_or("(not set)"),
        out.has_token,
    );
    make_formatter(g).print(&out, &human)
}

pub fn run_set(g: &GlobalArgs, key: &str, value: &str) -> Result<()> {
    match key {
        "workspace" => {
            if !value.is_empty() {
                crate::git::validate_repo_segment("workspace", value)?;
            }
            let mut creds = config::load_credentials()?.unwrap_or_default();
            creds.default.workspace = if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            };
            let path = config::save_credentials(&creds)?;
            let human = format!("Set workspace = \"{value}\" in {}", path.display());
            let out = serde_json::json!({ "key": key, "value": value, "path": path.display().to_string() });
            make_formatter(g).print(&out, &human)
        }
        "ui.theme" => {
            let mut cfg = config::load_config()?;
            if value.is_empty() {
                // Empty resets the preference; validation used to reject ""
                // before this branch could run. Keep the [ui] table so
                // unrelated UI keys survive.
                if let Some(ui) = cfg.ui.as_mut() {
                    ui.theme = None;
                }
            } else {
                const VALID: &[&str] = &["dark", "light", "auto"];
                if !VALID.contains(&value) {
                    return Err(BitbucketError::Usage(format!(
                        "invalid theme '{value}' (valid: {}, or empty to reset)",
                        VALID.join(", ")
                    )));
                }
                cfg.ui.get_or_insert_with(config::UiSection::default).theme =
                    Some(value.to_string());
            }
            let path = config::save_config(&cfg)?;
            let human = if value.is_empty() {
                format!("Cleared ui.theme in {}", path.display())
            } else {
                format!(
                    "Set ui.theme = \"{value}\" in {}\nTakes effect on the next bbr run.",
                    path.display()
                )
            };
            let out = serde_json::json!({ "key": key, "value": value, "path": path.display().to_string() });
            make_formatter(g).print(&out, &human)
        }
        _ => Err(BitbucketError::Usage(format!(
            "unknown config key: {key} (valid: workspace, ui.theme)"
        ))),
    }
}

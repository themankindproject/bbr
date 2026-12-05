//! Filesystem paths and credential/config file parsing.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use crate::error::{BitbucketError, Result};

/// Application / config directory name.
pub const APP_NAME: &str = "bbr";

/// Filename for stored credentials.
pub const CREDENTIALS_FILE: &str = "credentials.toml";

/// Filename for general config (v0.3+; reserved now).
pub const CONFIG_FILE: &str = "config.toml";

/// Returns the platform-appropriate config directory for `bbr`.
///
/// - Linux and macOS: `$XDG_CONFIG_HOME/bbr` or `$HOME/.config/bbr` (macOS does
///   not use `~/Library/Application Support`)
/// - Windows: `$XDG_CONFIG_HOME\bbr` when set to an absolute path, else `%APPDATA%\bbr`
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    if let Ok(xdg) = xdg::BaseDirectories::with_prefix(APP_NAME) {
        return Some(xdg.get_config_home());
    }
    #[cfg(not(unix))]
    if let Ok(val) = std::env::var("XDG_CONFIG_HOME") {
        let p = PathBuf::from(val);
        if p.is_absolute() {
            return Some(p.join(APP_NAME));
        }
    }
    dirs::config_dir().map(|d| d.join(APP_NAME))
}

/// Full path to the credentials file, if a config dir is resolvable.
pub fn credentials_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join(CREDENTIALS_FILE))
}

/// Full path to the general config file, if a config dir is resolvable.
pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join(CONFIG_FILE))
}

/// On-disk shape of `credentials.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CredentialsFile {
    #[serde(default)]
    pub default: CredentialProfile,
    /// Unknown top-level keys are preserved across reads and writes.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// A single credential profile (only `default` is used in v0.1).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CredentialProfile {
    /// Empty when the file only holds a default workspace (`bbr config set
    /// workspace`) and no login has been stored yet.
    #[serde(default)]
    pub username: String,
    /// Atlassian API token (from id.atlassian.com). Held as a `SecretString`
    /// so the token is zeroized when the profile is dropped instead of
    /// lingering in freed heap memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<SecretString>,
    /// Optional workspace override; otherwise inferred from git remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Unknown profile keys (e.g. future auth methods) are preserved.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl CredentialProfile {
    pub fn secret(&self) -> Option<&str> {
        self.token
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty())
    }
}

/// Serializable shadow of [`CredentialProfile`] used only when writing
/// `credentials.toml` to disk. `secrecy::SecretString` deliberately has no
/// `Serialize` impl (exfiltration guard); this type is the one explicit,
/// audited boundary where the secret must hit the 0600-mode file.
#[derive(Serialize)]
struct SerializableCredentialProfile<'a> {
    #[serde(skip_serializing_if = "is_blank")]
    username: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<&'a str>,
    #[serde(flatten)]
    extra: &'a BTreeMap<String, toml::Value>,
}

fn is_blank(s: &&str) -> bool {
    s.trim().is_empty()
}

impl CredentialProfile {
    fn to_serializable(&self) -> SerializableCredentialProfile<'_> {
        SerializableCredentialProfile {
            username: &self.username,
            token: self.secret(),
            workspace: self.workspace.as_deref(),
            extra: &self.extra,
        }
    }
}

/// Read and parse the credentials file. Returns `Ok(None)` if no file exists.
pub fn load_credentials() -> Result<Option<CredentialsFile>> {
    let path = match credentials_path() {
        Some(p) => p,
        None => return Ok(None),
    };
    if !path.exists() {
        return Ok(None);
    }
    let creds = read_credentials_file(&path)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(&path)?;
        let mode = meta.permissions().mode();
        if mode & 0o077 != 0 {
            eprintln!(
                "bbr: warning: {} has overly permissive file mode {:o}; fixing to 0600",
                path.display(),
                mode & 0o777
            );
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            if let Err(e) = fs::set_permissions(&path, perms) {
                eprintln!(
                    "bbr: warning: failed to fix permissions on {}: {e}",
                    path.display()
                );
            }
        }
    }

    Ok(Some(creds))
}

fn read_credentials_file(path: &Path) -> Result<CredentialsFile> {
    let raw = fs::read_to_string(path)
        .map_err(|e| BitbucketError::Config(format!("reading {}: {e}", path.display())))?;
    let parsed: CredentialsFile = toml::from_str(&raw).map_err(|e: toml::de::Error| {
        // Both Display and message() may contain credential values or keys.
        // Report only a numeric location; never attach the parser error as a source.
        let location = e.span().map_or_else(String::new, |span| {
            let line = raw.as_bytes()[..span.start.min(raw.len())]
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count()
                + 1;
            format!(" at line {line}")
        });
        BitbucketError::Config(format!(
            "parsing {}: invalid credentials TOML{location}; check the file format or run `bbr auth setup` to replace it",
            path.display()
        ))
    })?;
    Ok(parsed)
}

/// Serializable shadow of [`CredentialsFile`] for the disk-write boundary.
#[derive(Serialize)]
struct SerializableCredentialsFile<'a> {
    default: SerializableCredentialProfile<'a>,
    #[serde(flatten)]
    extra: &'a BTreeMap<String, toml::Value>,
}

impl CredentialsFile {
    fn to_serializable(&self) -> SerializableCredentialsFile<'_> {
        SerializableCredentialsFile {
            default: self.default.to_serializable(),
            extra: &self.extra,
        }
    }
}

/// Write the credentials file with mode 0600 on unix. Creates the parent dir.
pub fn save_credentials(creds: &CredentialsFile) -> Result<PathBuf> {
    let path = credentials_path()
        .ok_or_else(|| BitbucketError::Config("no writable config directory".into()))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| BitbucketError::Config(format!("creating {}: {e}", parent.display())))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

    // Serialize via the explicit shadow type — the only place the token is
    // exposed, and it lands in a 0600 file.
    let serialized = toml::to_string_pretty(&creds.to_serializable())
        .map_err(|e| BitbucketError::Config(format!("serializing credentials: {e}")))?;

    write_private(&path, &serialized)
        .map_err(|e| BitbucketError::Config(format!("writing {}: {e}", path.display())))?;

    Ok(path)
}

/// Write `contents` to `path` with mode 0600 on Unix, atomically.
///
/// The content lands in a temp file in the same directory (created 0600 and
/// with `O_EXCL`, so it is never readable by others and a pre-planted symlink
/// at the temp path cannot redirect the write) and is then renamed over the
/// target. A crash or SIGKILL mid-write therefore leaves either the old file
/// or the new file intact — never a truncated credential file.
///
/// If `path` is a symlink (dotfile managers link `config.toml` into a
/// repository), the *link target* is replaced and the link itself is kept:
/// renaming a temp file over the link would silently swap it for a regular
/// file and leave the managed copy stale. The temp file is created next to the
/// real target so the rename stays on one filesystem.
pub(crate) fn write_private(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;

    let target = resolve_symlinks(path)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    // `NamedTempFile` opens with `O_CREAT|O_EXCL` (via `O_TMPFILE`/mkstemp) and
    // randomizes the name, which is strictly safer than a predictable
    // `credentials.toml.tmp.<pid>`.
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Narrow the mode before any secret bytes are written, so the token is
        // never briefly world-readable.
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }

    tmp.write_all(contents.as_bytes())?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;

    // Rename is atomic on POSIX and on Windows when source/dest are on the
    // same volume (guaranteed: same directory).
    tmp.persist(&target).map_err(|e| e.error)?;
    Ok(())
}

/// Follow a chain of symlinks (dangling ones included) to the path a write
/// should replace. A non-link — or a path that does not exist yet — is
/// returned unchanged.
fn resolve_symlinks(path: &Path) -> std::io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = fs::read_link(&current)?;
                current = match current.parent() {
                    Some(parent) if link.is_relative() => parent.join(link),
                    _ => link,
                };
            }
            _ => return Ok(current),
        }
    }
    Err(std::io::Error::other(format!(
        "too many levels of symbolic links: {}",
        path.display()
    )))
}

/// Delete the credentials file, if present. Returns `true` if a file was removed.
pub fn delete_credentials() -> Result<bool> {
    let Some(path) = credentials_path() else {
        return Ok(false);
    };
    if !path.exists() {
        return Ok(false);
    }
    fs::remove_file(&path)
        .map_err(|e| BitbucketError::Config(format!("removing {}: {e}", path.display())))?;
    Ok(true)
}

/// On-disk shape of `config.toml` (contexts, active context, etc.).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_context: Option<String>,
    /// A `BTreeMap` so `config.toml` is written in a stable (sorted) order.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contexts: BTreeMap<String, ContextEntry>,
    /// UI preferences (theme, …). Optional so pre-existing configs parse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<UiSection>,
    /// Unknown top-level keys are preserved across writes.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// `[ui]` table in `config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UiSection {
    /// Theme preset: `"dark"`, `"light"`, or `"auto"` (default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl ConfigFile {
    /// Resolved `ui.theme` value, if set. Unvalidated — callers decide
    /// how to treat unknown values (treated as `auto`).
    pub fn ui_theme(&self) -> Option<&str> {
        self.ui.as_ref().and_then(|u| u.theme.as_deref())
    }
}
/// A named workspace/slug profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextEntry {
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// Cache for the parsed `config.toml`.
///
/// Theme initialization and repository/context resolution can load configuration
/// repeatedly in one invocation. Reuse the parsed document to avoid redundant
/// filesystem reads and TOML parsing.
///
/// The entry is cleared by [`save_config`], which is the only writer in the
/// process, so within a run the cache can never serve data that the same
/// process just replaced. `bbr context use` therefore observes its own write.
static CONFIG_CACHE: std::sync::RwLock<Option<(PathBuf, ConfigFile)>> =
    std::sync::RwLock::new(None);

/// Load `config.toml`. Returns a default (empty) config if the file does not exist.
pub fn load_config() -> Result<ConfigFile> {
    let path = match config_path() {
        Some(p) => p,
        None => return Ok(ConfigFile::default()),
    };

    if let Ok(guard) = CONFIG_CACHE.read() {
        if let Some((cached_path, cfg)) = guard.as_ref() {
            if cached_path == &path {
                return Ok(cfg.clone());
            }
        }
    }

    let cfg = if !path.exists() {
        ConfigFile::default()
    } else {
        let raw = fs::read_to_string(&path)
            .map_err(|e| BitbucketError::Config(format!("reading {}: {e}", path.display())))?;
        toml::from_str(&raw)
            .map_err(|e| BitbucketError::Config(format!("parsing {}: {e}", path.display())))?
    };

    // A poisoned lock means another thread panicked while holding it; the
    // value is still structurally valid, so recover rather than propagate.
    match CONFIG_CACHE.write() {
        Ok(mut guard) => *guard = Some((path, cfg.clone())),
        Err(poisoned) => *poisoned.into_inner() = Some((path, cfg.clone())),
    }
    Ok(cfg)
}

/// Atomically replace `config.toml` with a private file, creating its parent if needed.
/// Existing readers keep the old complete file; later readers see the new one.
pub fn save_config(cfg: &ConfigFile) -> Result<PathBuf> {
    let path = config_path()
        .ok_or_else(|| BitbucketError::Config("no writable config directory".into()))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| BitbucketError::Config(format!("creating {}: {e}", parent.display())))?;
    }
    let serialized = toml::to_string_pretty(cfg)
        .map_err(|e| BitbucketError::Config(format!("serializing config: {e}")))?;
    write_private(&path, &serialized)
        .map_err(|e| BitbucketError::Config(format!("writing {}: {e}", path.display())))?;
    // Invalidate the read cache so later loads in this same process see the
    // value just written.
    match CONFIG_CACHE.write() {
        Ok(mut guard) => *guard = None,
        Err(poisoned) => *poisoned.into_inner() = None,
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env_lock;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn private_write_failure_removes_temporary_file() {
        let dir = tempdir().unwrap();
        let destination = dir.path().join("config.toml");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("keep"), "unchanged").unwrap();

        assert!(write_private(&destination, "replacement").is_err());
        assert_eq!(
            fs::read_to_string(destination.join("keep")).unwrap(),
            "unchanged"
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn private_write_replaces_existing_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "old contents").unwrap();

        write_private(&path, "new contents").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "new contents");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn private_write_goes_through_a_symlink_and_keeps_it() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir = tempdir().unwrap();
        let real_dir = dir.path().join("dotfiles");
        let link_dir = dir.path().join("config");
        fs::create_dir(&real_dir).unwrap();
        fs::create_dir(&link_dir).unwrap();
        let real = real_dir.join("config.toml");
        fs::write(&real, "old").unwrap();
        let link = link_dir.join("config.toml");
        symlink("../dotfiles/config.toml", &link).unwrap();

        write_private(&link, "new contents").unwrap();

        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the symlink must survive a save"
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), "new contents");
        assert_eq!(
            fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // No temp file left in either directory.
        assert_eq!(fs::read_dir(&real_dir).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&link_dir).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn private_write_creates_the_target_of_a_dangling_symlink() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let real = dir.path().join("real.toml");
        let link = dir.path().join("config.toml");
        symlink(&real, &link).unwrap();

        write_private(&link, "fresh").unwrap();

        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "fresh");
    }

    #[cfg(unix)]
    #[test]
    fn private_write_rejects_a_symlink_loop() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        symlink(&b, &a).unwrap();
        symlink(&a, &b).unwrap();
        assert!(write_private(&a, "x").is_err());
    }

    #[test]
    fn contexts_serialize_in_sorted_order() {
        let mut cfg = ConfigFile::default();
        for name in ["zeta", "alpha", "mid"] {
            cfg.contexts.insert(
                name.into(),
                ContextEntry {
                    workspace: "w".into(),
                    slug: None,
                    extra: Default::default(),
                },
            );
        }
        let text = toml::to_string_pretty(&cfg).unwrap();
        let alpha = text.find("[contexts.alpha]").unwrap();
        let mid = text.find("[contexts.mid]").unwrap();
        let zeta = text.find("[contexts.zeta]").unwrap();
        assert!(alpha < mid && mid < zeta, "{text}");
    }

    #[test]
    fn credentials_without_a_username_roundtrip_without_writing_one() {
        let creds: CredentialsFile = toml::from_str("[default]\nworkspace = \"ws\"\n").unwrap();
        assert_eq!(creds.default.username, "");
        assert_eq!(creds.default.workspace.as_deref(), Some("ws"));
        let text = toml::to_string_pretty(&creds.to_serializable()).unwrap();
        assert!(!text.contains("username"), "{text}");
        assert!(text.contains("workspace = \"ws\""), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn save_credentials_uses_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = env_lock();
        let tmp = tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", tmp.path());
        let creds = CredentialsFile {
            default: CredentialProfile {
                username: "u".into(),
                token: Some(SecretString::from("t")),
                workspace: None,
                extra: Default::default(),
            },
            extra: Default::default(),
        };
        let path = save_credentials(&creds).unwrap();
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn parses_token_profile() {
        let _guard = env_lock();
        let tmp = tempdir().unwrap();
        let bb_dir = tmp.path().join(APP_NAME);
        fs::create_dir_all(&bb_dir).unwrap();
        let f = bb_dir.join(CREDENTIALS_FILE);
        let mut fh = fs::File::create(&f).unwrap();
        writeln!(fh, "[default]").unwrap();
        writeln!(fh, r#"username = "u""#).unwrap();
        writeln!(fh, r#"token = "t""#).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", tmp.path());
        let creds = load_credentials().unwrap().unwrap();
        assert_eq!(creds.default.username, "u");
        assert_eq!(creds.default.secret(), Some("t"));
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn config_file_roundtrip() {
        let _guard = env_lock();
        let tmp = tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", tmp.path());

        let mut cfg = ConfigFile {
            active_context: Some("work".into()),
            contexts: BTreeMap::new(),
            ui: None,
            extra: Default::default(),
        };
        cfg.contexts.insert(
            "work".into(),
            ContextEntry {
                workspace: "mycompany".into(),
                slug: Some("main-repo".into()),
                extra: Default::default(),
            },
        );
        cfg.contexts.insert(
            "personal".into(),
            ContextEntry {
                workspace: "myuser".into(),
                slug: None,
                extra: Default::default(),
            },
        );

        save_config(&cfg).unwrap();
        let loaded = load_config().unwrap();
        assert_eq!(loaded.active_context, Some("work".into()));
        assert_eq!(loaded.contexts.len(), 2);
        assert_eq!(loaded.contexts["work"].workspace, "mycompany");
        assert_eq!(loaded.contexts["work"].slug, Some("main-repo".into()));
        assert_eq!(loaded.contexts["personal"].workspace, "myuser");
        assert_eq!(loaded.contexts["personal"].slug, None);

        // A later save must invalidate the cached value in this process too.
        cfg.active_context = Some("personal".into());
        save_config(&cfg).unwrap();
        assert_eq!(
            load_config().unwrap().active_context.as_deref(),
            Some("personal")
        );

        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn load_config_returns_default_when_missing() {
        let _guard = env_lock();
        let tmp = tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", tmp.path());

        let cfg = load_config().unwrap();
        assert!(cfg.active_context.is_none());
        assert!(cfg.contexts.is_empty());

        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn config_file_parses_toml_with_contexts() {
        let toml_str = r#"
active_context = "dev"

[contexts.dev]
workspace = "devteam"
slug = "api"

[contexts.staging]
workspace = "devteam"
"#;
        let cfg: ConfigFile = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.active_context, Some("dev".into()));
        assert_eq!(cfg.contexts.len(), 2);
        assert_eq!(cfg.contexts["dev"].slug, Some("api".into()));
        assert_eq!(cfg.contexts["staging"].slug, None);
    }

    #[test]
    fn config_file_parses_ui_theme() {
        let cfg: ConfigFile = toml::from_str("[ui]\ntheme = \"light\"\n").unwrap();
        assert_eq!(cfg.ui_theme(), Some("light"));
    }

    #[test]
    fn ui_theme_defaults_to_none() {
        let cfg = ConfigFile::default();
        assert_eq!(cfg.ui_theme(), None);
    }

    #[test]
    fn unknown_config_keys_survive_a_save() {
        let _guard = env_lock();
        let tmp = tempdir().unwrap();
        let bb_dir = tmp.path().join(APP_NAME);
        fs::create_dir_all(&bb_dir).unwrap();
        let f = bb_dir.join(CONFIG_FILE);
        std::fs::write(
            &f,
            r#"
active_context = "work"

[future]
flag = true

[ui]
theme = "light"
font = "mono"

[contexts.work]
workspace = "w"
slug = "s"
retention_days = 30
"#,
        )
        .unwrap();
        std::env::set_var("XDG_CONFIG_HOME", tmp.path());

        let mut cfg = load_config().unwrap();
        cfg.active_context = Some("work".into());
        save_config(&cfg).unwrap();

        let raw = std::fs::read_to_string(&f).unwrap();
        let saved: toml::Value = toml::from_str(&raw).unwrap();
        assert_eq!(saved["future"]["flag"].as_bool(), Some(true));
        assert_eq!(saved["ui"]["font"].as_str(), Some("mono"));
        assert_eq!(
            saved["contexts"]["work"]["retention_days"].as_integer(),
            Some(30)
        );
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn unknown_credential_keys_survive_a_save() {
        let _guard = env_lock();
        let tmp = tempdir().unwrap();
        let bb_dir = tmp.path().join(APP_NAME);
        fs::create_dir_all(&bb_dir).unwrap();
        let f = bb_dir.join(CREDENTIALS_FILE);
        std::fs::write(
            &f,
            r#"
[default]
username = "u"
token = "t"

[future]
mode = "sso"
"#,
        )
        .unwrap();
        std::env::set_var("XDG_CONFIG_HOME", tmp.path());

        let mut creds = load_credentials().unwrap().unwrap();
        creds.default.username = "new-user".into();
        save_credentials(&creds).unwrap();

        let raw = std::fs::read_to_string(&f).unwrap();
        let saved: toml::Value = toml::from_str(&raw).unwrap();
        assert_eq!(saved["default"]["username"].as_str(), Some("new-user"));
        assert_eq!(saved["future"]["mode"].as_str(), Some("sso"));
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn ui_section_survives_roundtrip() {
        let cfg = ConfigFile {
            ui: Some(UiSection {
                theme: Some("light".into()),
                extra: Default::default(),
            }),
            ..ConfigFile::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("[ui]"));
        let parsed: ConfigFile = toml::from_str(&text).unwrap();
        assert_eq!(parsed.ui_theme(), Some("light"));
    }
}

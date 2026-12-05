//! Credential resolution for `bbr`.
//!
//! Order of precedence:
//! 1. Environment variables (`BITBUCKET_USERNAME`, `BITBUCKET_TOKEN`).
//! 2. Config file at [`crate::config::credentials_path`].
//!
//! All credentials use Atlassian API tokens (from id.atlassian.com) with
//! HTTP Basic authentication — no legacy PAT or AppPassword support.

use secrecy::SecretString;

use crate::config::load_credentials;
use crate::error::{BitbucketError, Result};

/// Environment variable names.
pub const ENV_USERNAME: &str = "BITBUCKET_USERNAME";
pub const ENV_TOKEN: &str = "BITBUCKET_TOKEN";

/// Where resolved credentials came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CredentialSource {
    /// `BITBUCKET_USERNAME` + `BITBUCKET_TOKEN`.
    #[default]
    Environment,
    /// The credentials file written by `bbr auth setup`.
    ConfigFile,
}

impl CredentialSource {
    /// Stable machine-readable name (`auth status --json` `source` field).
    pub fn as_str(self) -> &'static str {
        match self {
            CredentialSource::Environment => "environment",
            CredentialSource::ConfigFile => "config-file",
        }
    }
}

/// Resolved credentials ready to attach to HTTP requests.
/// The `secret` field is zeroized on drop to prevent credential leakage
/// in memory dumps or core files.
#[derive(Clone)]
pub struct Credentials {
    pub username: String,
    pub secret: SecretString,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

/// Resolve credentials from the environment first, then the config file.
pub fn resolve() -> Result<Credentials> {
    resolve_with_source().map(|(creds, _)| creds)
}

/// Like [`resolve`], also reporting which source supplied the credentials.
///
/// `auth status` and `doctor` report this instead of re-inspecting the
/// environment: a set-but-unusable `BITBUCKET_TOKEN` (no username, or blank)
/// falls back to the credentials file, which must not be described as
/// "environment".
pub fn resolve_with_source() -> Result<(Credentials, CredentialSource)> {
    if let Some(c) = from_env() {
        return Ok((c, CredentialSource::Environment));
    }
    if let Some(c) = from_config()? {
        return Ok((c, CredentialSource::ConfigFile));
    }
    Err(BitbucketError::NoCredentials)
}

fn from_env() -> Option<Credentials> {
    let (username, token) = match (std::env::var(ENV_USERNAME), std::env::var(ENV_TOKEN)) {
        (Ok(username), Ok(token)) => (username, token),
        (Err(_), Err(_)) => return None,
        // Half-configured env auth silently using a different identity from
        // the credentials file is confusing; say why the env is ignored.
        (Ok(_), Err(_)) => {
            crate::log_warn!(
                "{ENV_USERNAME} is set but {ENV_TOKEN} is not; ignoring environment credentials. \
                 Set both for env-based auth."
            );
            return None;
        }
        (Err(_), Ok(_)) => {
            crate::log_warn!(
                "{ENV_TOKEN} is set but {ENV_USERNAME} is not; ignoring environment credentials. \
                 Set both for env-based auth."
            );
            return None;
        }
    };
    let username = username.trim().to_string();
    let token_trimmed = token.trim().to_string();
    if token_trimmed.is_empty() {
        crate::log_warn!(
            "{ENV_TOKEN} is set but empty or whitespace-only; ignoring environment credentials. \
             Set a valid Atlassian API token from https://id.atlassian.com/manage-profile/security/api-tokens"
        );
        return None;
    }
    if username.is_empty() {
        crate::log_warn!(
            "{ENV_USERNAME} is set but empty or whitespace-only; ignoring environment credentials. \
             Set both {ENV_USERNAME} and {ENV_TOKEN} for env-based auth."
        );
        return None;
    }
    Some(Credentials {
        username,
        secret: SecretString::from(token_trimmed),
    })
}

fn from_config() -> Result<Option<Credentials>> {
    let Some(file) = load_credentials()? else {
        return Ok(None);
    };
    let p = &file.default;
    let Some(secret) = p.secret() else {
        return Ok(None);
    };
    let username = p.username.trim();
    if username.is_empty() {
        // A token is present but unusable without a username. Warn instead
        // of failing silently with "no credentials" — the env path already
        // warns for the same condition.
        crate::log_warn!(
            "credentials file has a token but an empty username; ignoring it. \
             Re-run `bbr auth setup` to fix."
        );
        return Ok(None);
    }
    Ok(Some(Credentials {
        username: username.to_string(),
        secret: SecretString::from(secret.to_string()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env_lock;

    #[test]
    fn env_token_resolves_to_api_token() {
        let _guard = env_lock();
        std::env::set_var(ENV_USERNAME, "u@example.com");
        std::env::set_var(ENV_TOKEN, "ATATT-example");
        let c = from_env().unwrap();
        assert_eq!(c.username, "u@example.com");
        std::env::remove_var(ENV_TOKEN);
        std::env::remove_var(ENV_USERNAME);
    }

    #[test]
    fn credential_source_names_are_stable() {
        assert_eq!(CredentialSource::Environment.as_str(), "environment");
        assert_eq!(CredentialSource::ConfigFile.as_str(), "config-file");
    }

    #[test]
    fn env_returns_none_without_username() {
        let _guard = env_lock();
        std::env::remove_var(ENV_USERNAME);
        std::env::set_var(ENV_TOKEN, "tok");
        assert!(from_env().is_none());
        std::env::remove_var(ENV_TOKEN);
    }

    #[test]
    fn env_returns_none_with_empty_token() {
        let _guard = env_lock();
        std::env::set_var(ENV_USERNAME, "u");
        std::env::set_var(ENV_TOKEN, "");
        assert!(from_env().is_none());
        std::env::remove_var(ENV_USERNAME);
        std::env::remove_var(ENV_TOKEN);
    }
}

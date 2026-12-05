//! Deployment, environment, and deploy-key endpoints.
use super::BitbucketClient;
use crate::error::Result;
use serde::{Deserialize, Serialize};

// ---- Deploy Keys ----------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeployKey {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub created_on: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub last_used: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeploymentEnvironment {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub environment_type: EnvironmentType,
    #[serde(default)]
    pub rank: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EnvironmentType {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub rank: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Deployment {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub state: DeploymentState,
    #[serde(default)]
    pub environment: Option<DeploymentEnvironment>,
    #[serde(default)]
    pub deployable: Option<DeploymentDeployable>,
    #[serde(default)]
    pub release: Option<DeploymentRelease>,
    #[serde(default)]
    pub last_update_time: Option<String>,
}

/// A deployment release — the pipeline-produced artifact a deployment ran.
///
/// Newer API responses surface this in `Deployment::release`; older ones
/// (and the `POST .../changes` response) put the same data in
/// `Deployment::deployable`. `commit_hash`/`pipeline_build` read both.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeploymentRelease {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub commit: Option<DeployableCommit>,
    #[serde(default)]
    pub created_on: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeploymentState {
    /// `IN_PROGRESS`, `UNDEPLOYED` or `COMPLETED`. (Older/legacy payloads put
    /// the outcome straight here, e.g. `SUCCESSFUL`.)
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    /// The outcome of a `COMPLETED` deployment: `SUCCESSFUL`, `FAILED` or
    /// `STOPPED`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<DeploymentStatus>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeploymentStatus {
    #[serde(default)]
    pub name: String,
}

impl DeploymentState {
    /// The state a user cares about. Bitbucket reports a finished deployment
    /// as `{"name": "COMPLETED", "status": {"name": "SUCCESSFUL"}}`, so the
    /// bare `name` cannot tell a good deploy from a failed one; the status is
    /// used when present. The legacy flat shape (`name` already holds the
    /// outcome) passes through unchanged.
    pub fn effective_state(&self) -> &str {
        if self.name.eq_ignore_ascii_case("COMPLETED") {
            if let Some(status) = self.status.as_ref().filter(|s| !s.name.is_empty()) {
                return &status.name;
            }
        }
        &self.name
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeploymentDeployable {
    #[serde(default)]
    pub pipeline: Option<DeployablePipeline>,
    #[serde(default)]
    pub commit: Option<DeployableCommit>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeployablePipeline {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub build_number: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeployableCommit {
    #[serde(default)]
    pub hash: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EnvVariable {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub secured: bool,
}

impl BitbucketClient {
    /// `GET /repositories/{ws}/{slug}/deployments` — the public deployment
    /// list (the swagger documents no query parameters for it).
    pub async fn list_deployments(
        &self,
        workspace: &str,
        slug: &str,
        limit: u32,
    ) -> Result<Vec<Deployment>> {
        let pagelen = limit.min(100);
        let path = format!("/repositories/{workspace}/{slug}/deployments?pagelen={pagelen}");
        let all = self
            .fetch_all_pages::<Deployment>(&path, limit as usize)
            .await?;
        Ok(all)
    }

    pub async fn list_environments(
        &self,
        workspace: &str,
        slug: &str,
    ) -> Result<Vec<DeploymentEnvironment>> {
        let path = format!("/repositories/{workspace}/{slug}/environments?pagelen=100");
        let all = self
            .fetch_all_pages::<DeploymentEnvironment>(&path, usize::MAX)
            .await?;
        Ok(all)
    }

    pub async fn create_environment(
        &self,
        workspace: &str,
        slug: &str,
        name: &str,
        env_type: &str,
    ) -> Result<DeploymentEnvironment> {
        let path = format!("/repositories/{workspace}/{slug}/environments");
        let body = serde_json::json!({
            "name": name,
            "environment_type": {"name": env_type},
        });
        let raw = serde_json::to_string(&body)?;
        self.send(reqwest::Method::POST, &path, Some(&raw)).await
    }

    pub async fn list_env_variables(
        &self,
        workspace: &str,
        slug: &str,
        env_uuid: &str,
    ) -> Result<Vec<EnvVariable>> {
        let env_uuid = crate::api::pipeline::uuid_path(env_uuid);
        let path = format!("/repositories/{workspace}/{slug}/deployments_config/environments/{env_uuid}/variables?pagelen=100");
        self.fetch_all_pages(&path, usize::MAX).await
    }

    pub async fn create_env_variable(
        &self,
        workspace: &str,
        slug: &str,
        env_uuid: &str,
        key: &str,
        value: &str,
        secured: bool,
    ) -> Result<EnvVariable> {
        let env_uuid = crate::api::pipeline::uuid_path(env_uuid);
        let path = format!(
            "/repositories/{workspace}/{slug}/deployments_config/environments/{env_uuid}/variables"
        );
        let body = serde_json::json!({"key": key, "value": value, "secured": secured});
        self.post(&path, &body).await
    }

    pub async fn update_env_variable(
        &self,
        workspace: &str,
        slug: &str,
        env_uuid: &str,
        var_uuid: &str,
        key: &str,
        value: &str,
        secured: bool,
    ) -> Result<EnvVariable> {
        let env_uuid = crate::api::pipeline::uuid_path(env_uuid);
        let var_uuid = crate::api::pipeline::uuid_path(var_uuid);
        let path = format!("/repositories/{workspace}/{slug}/deployments_config/environments/{env_uuid}/variables/{var_uuid}");
        let body = serde_json::json!({"key": key, "value": value, "secured": secured});
        let raw = serde_json::to_string(&body)?;
        self.send(reqwest::Method::PUT, &path, Some(&raw)).await
    }

    pub async fn delete_env_variable(
        &self,
        workspace: &str,
        slug: &str,
        env_uuid: &str,
        var_uuid: &str,
    ) -> Result<()> {
        let env_uuid = crate::api::pipeline::uuid_path(env_uuid);
        let var_uuid = crate::api::pipeline::uuid_path(var_uuid);
        let path = format!("/repositories/{workspace}/{slug}/deployments_config/environments/{env_uuid}/variables/{var_uuid}");
        self.send_empty(reqwest::Method::DELETE, &path, None).await
    }

    /// Fetch a single deployment by UUID (`GET /deployments/{uuid}`).
    ///
    /// Accepts the UUID with or without braces (braces are required in the
    /// URL and `ensure_uuid_braces` adds them when missing).
    pub async fn get_deployment(
        &self,
        workspace: &str,
        slug: &str,
        deployment_uuid: &str,
    ) -> Result<Deployment> {
        let uuid = crate::api::pipeline::uuid_path_braced(deployment_uuid);
        let path = format!("/repositories/{workspace}/{slug}/deployments/{uuid}");
        self.send(reqwest::Method::GET, &path, None).await
    }

    // ---- Deploy Keys ------------------------------------------------------

    pub async fn list_deploy_keys(&self, workspace: &str, slug: &str) -> Result<Vec<DeployKey>> {
        let path = format!("/repositories/{workspace}/{slug}/deploy-keys?pagelen=100");
        let all = self.fetch_all_pages::<DeployKey>(&path, usize::MAX).await?;
        Ok(all)
    }

    pub async fn add_deploy_key(
        &self,
        workspace: &str,
        slug: &str,
        key: &str,
        label: &str,
    ) -> Result<DeployKey> {
        let path = format!("/repositories/{workspace}/{slug}/deploy-keys");
        let body = serde_json::json!({ "key": key, "label": label });
        self.post(&path, &body).await
    }

    pub async fn get_deploy_key(
        &self,
        workspace: &str,
        slug: &str,
        key_id: u64,
    ) -> Result<DeployKey> {
        let path = format!("/repositories/{workspace}/{slug}/deploy-keys/{key_id}");
        self.send(reqwest::Method::GET, &path, None).await
    }

    pub async fn delete_deploy_key(&self, workspace: &str, slug: &str, key_id: u64) -> Result<()> {
        let path = format!("/repositories/{workspace}/{slug}/deploy-keys/{key_id}");
        self.send_empty(reqwest::Method::DELETE, &path, None).await
    }
}

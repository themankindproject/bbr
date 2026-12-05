//! Integration tests for the deployment fetch / list endpoints and the
//! deployment state shape.

use serde_json::json;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use bbr::api::BitbucketClient;
use bbr::auth::Credentials;

async fn client(base: &str) -> BitbucketClient {
    let creds = Credentials {
        username: "u@example.com".into(),
        secret: "tok".into(),
    };
    BitbucketClient::new(base, creds).unwrap()
}

#[tokio::test]
async fn get_deployment_adds_braces_and_parses() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/slug/deployments/%7Bdep-1%7D"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uuid": "{dep-1}",
            "state": {"name": "SUCCESSFUL"},
            "environment": {"uuid": "{env-1}", "name": "production"},
            "deployable": {
                "pipeline": {"uuid": "{pipe-1}", "build_number": 7},
                "commit": {"hash": "cafe1234abcd"}
            }
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    // Pass the UUID without braces — the client must add them.
    let d = c.get_deployment("ws", "slug", "dep-1").await.unwrap();
    assert_eq!(d.uuid, "{dep-1}");
    assert_eq!(d.state.name, "SUCCESSFUL");
    assert_eq!(
        d.deployable
            .as_ref()
            .unwrap()
            .pipeline
            .as_ref()
            .unwrap()
            .build_number,
        7
    );
    assert_eq!(
        d.deployable.as_ref().unwrap().commit.as_ref().unwrap().hash,
        "cafe1234abcd"
    );
}

#[tokio::test]
async fn get_deployment_404_maps_to_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex("^/repositories/ws/slug/deployments/"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({"error": {"message": "Resource not found"}})),
        )
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let err = c
        .get_deployment("ws", "slug", "{missing}")
        .await
        .unwrap_err();
    assert!(
        matches!(err, bbr::error::BitbucketError::NotFound(_)),
        "expected NotFound, got {err:?}"
    );
}

/// The documented shape of a finished deployment: the state is `COMPLETED`
/// and the outcome lives in `state.status`.
#[tokio::test]
async fn completed_deployment_reports_its_outcome_from_state_status() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/slug/deployments/%7Bdep-ok%7D"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uuid": "{dep-ok}",
            "state": {
                "type": "deployment_state_completed",
                "name": "COMPLETED",
                "status": {"type": "deployment_state_completed_status_successful", "name": "SUCCESSFUL"},
                "url": "https://bitbucket.org/ws/slug/pipelines/results/7"
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/slug/deployments/%7Bdep-bad%7D"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uuid": "{dep-bad}",
            "state": {
                "name": "COMPLETED",
                "status": {"name": "FAILED"}
            }
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let ok = c.get_deployment("ws", "slug", "{dep-ok}").await.unwrap();
    let bad = c.get_deployment("ws", "slug", "{dep-bad}").await.unwrap();
    assert_eq!(ok.state.name, "COMPLETED");
    assert_eq!(ok.state.effective_state(), "SUCCESSFUL");
    assert_eq!(bad.state.name, "COMPLETED");
    assert_eq!(bad.state.effective_state(), "FAILED");
}

#[tokio::test]
async fn list_deployments_accepts_both_the_documented_and_the_legacy_state_shape() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/slug/deployments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [
                {
                    "uuid": "{documented}",
                    "state": {"name": "COMPLETED", "status": {"name": "STOPPED"}},
                    "environment": {"uuid": "{env-1}", "name": "production"}
                },
                {
                    "uuid": "{legacy}",
                    "state": {"name": "SUCCESSFUL"},
                    "environment": {"uuid": "{env-1}", "name": "production"}
                },
                {
                    "uuid": "{running}",
                    "state": {"name": "IN_PROGRESS"}
                }
            ]
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let deps = c.list_deployments("ws", "slug", 25).await.unwrap();
    let states: Vec<&str> = deps.iter().map(|d| d.state.effective_state()).collect();
    assert_eq!(states, ["STOPPED", "SUCCESSFUL", "IN_PROGRESS"]);
}

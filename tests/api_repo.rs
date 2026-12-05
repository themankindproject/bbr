use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use bbr::api::BitbucketClient;
use bbr::auth::Credentials;

const AUTH_BASIC: &str = "Basic dUBleGFtcGxlLmNvbTp0b2s=";

async fn client(base: &str) -> BitbucketClient {
    let creds = Credentials {
        username: "u@example.com".into(),
        secret: "tok".into(),
    };
    BitbucketClient::new(base, creds).unwrap()
}

#[tokio::test]
async fn lists_repository_tags() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/sdadev/bvrm/refs/tags"))
        .and(header("authorization", AUTH_BASIC))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [{
                "name": "v1.0.0",
                "target": { "hash": "abc123" },
                "date": "2026-01-01T00:00:00Z"
            }]
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let tags = c.list_tags("sdadev", "bvrm", 20).await.unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].name, "v1.0.0");
    assert_eq!(
        tags[0].target.as_ref().map(|t| t.hash.as_str()),
        Some("abc123")
    );
}

#[tokio::test]
async fn branches_are_requested_newest_commit_first() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/sdadev/bvrm/refs/branches"))
        .and(query_param("sort", "-target.date"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [{"name": "newest"}, {"name": "oldest"}]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let branches = c.list_branches("sdadev", "bvrm", 20).await.unwrap();
    assert_eq!(branches[0].name, "newest");
    server.verify().await;
}

#[tokio::test]
async fn commits_filter_by_branch_only_when_one_is_given() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/sdadev/bvrm/commits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": []})))
        .mount(&server)
        .await;
    let c = client(&server.uri()).await;
    c.list_commits("sdadev", "bvrm", None, 20).await.unwrap();
    c.list_commits("sdadev", "bvrm", Some("feat/x"), 20)
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    let include = |i: usize| {
        requests[i]
            .url
            .query_pairs()
            .find(|(k, _)| k == "include")
            .map(|(_, v)| v.into_owned())
    };
    assert_eq!(include(0), None);
    assert_eq!(include(1).as_deref(), Some("feat/x"));
}

#[tokio::test]
async fn create_repo_sends_is_private_explicitly_and_no_issue_tracker_flag() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repositories/sdadev/newrepo"))
        .and(body_json(json!({
            "scm": "git",
            "is_private": true,
            "description": "d",
            "language": "rust"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "slug": "newrepo", "is_private": true
        })))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let repo = c
        .create_repo("sdadev", "newrepo", true, Some("d"), Some("rust"))
        .await
        .unwrap();
    assert!(repo.is_private);
    server.verify().await;
}

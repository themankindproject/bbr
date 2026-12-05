use serde_json::json;
use wiremock::matchers::{
    body_json, method, path, query_param, query_param_contains, query_param_is_missing,
};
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
async fn fetches_latest_pipeline_and_steps() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/repositories/sdadev/bvrm/pipelines/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "size": 1, "pagelen": 1,
            "values": [{
                "uuid": "{abc-123}",
                "build_number": 42,
                "state": { "name": "COMPLETED", "result": { "name": "SUCCESSFUL" } },
                "result": { "name": "SUCCESSFUL" },
                "duration_in_seconds": 172,
                "target": {
                    "ref_name": "test-ci",
                    "ref_type": "branch",
                    "commit": { "hash": "4644ec4b" }
                }
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path(
            "/repositories/sdadev/bvrm/pipelines/%7Babc-123%7D/steps/",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [{
                "uuid": "{step-1}",
                "name": "Run Tests",
                "state": { "name": "COMPLETED", "result": { "name": "SUCCESSFUL" } },
                "duration_in_seconds": 172
            }]
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let pipeline = c
        .latest_pipeline("sdadev", "bvrm", Some("test-ci"))
        .await
        .unwrap()
        .expect("a pipeline");
    assert_eq!(pipeline.state_name(), "SUCCESSFUL");
    assert_eq!(pipeline.duration_in_seconds, 172);
    assert_eq!(
        pipeline.target.commit.as_ref().map(|c| c.hash.as_str()),
        Some("4644ec4b")
    );

    let steps = c
        .list_steps("sdadev", "bvrm", &pipeline.uuid)
        .await
        .unwrap();
    assert_eq!(steps.values.len(), 1);
    assert_eq!(steps.values[0].name, "Run Tests");
}

#[tokio::test]
async fn no_pipeline_yields_not_found_exit_code() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/sdadev/bvrm/pipelines/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [], "pagelen": 1
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let result = c.latest_pipeline("sdadev", "bvrm", None).await.unwrap();
    assert!(result.is_none());
}

/// The pipelines list endpoint ignores BBQL: `q=target.ref_name="x"` returns
/// the newest pipelines of any branch, so `ci status` / `watch` / `rerun`
/// acted on the wrong pipeline. The documented plain `target.ref_name`
/// parameter filters. These mocks only match that exact query, so the old
/// request would get a 404 and fail.
#[tokio::test]
async fn latest_pipeline_filters_with_the_plain_ref_name_parameter() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .and(query_param("target.ref_name", "feat/x y"))
        .and(query_param_is_missing("q"))
        .and(query_param_contains("fields", "values.created_on"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [{
                "uuid": "{p}", "build_number": 9,
                "state": {"name": "IN_PROGRESS"},
                "created_on": "2026-01-01T00:00:00Z",
                "target": {"ref_name": "feat/x y"}
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let p = c
        .latest_pipeline("ws", "repo", Some("feat/x y"))
        .await
        .unwrap()
        .expect("a pipeline");
    assert_eq!(p.build_number, 9);
    // created_on is requested, so the watch spinner can anchor its elapsed
    // time to the pipeline instead of to when the watch started.
    assert_eq!(p.created_on.as_deref(), Some("2026-01-01T00:00:00Z"));
}

#[tokio::test]
async fn list_pipelines_filters_with_the_plain_ref_name_parameter() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .and(query_param("target.ref_name", "main"))
        .and(query_param_is_missing("q"))
        .and(query_param_contains("fields", "values.created_on"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [
                {"uuid": "{a}", "build_number": 2, "state": {"name": "COMPLETED"}},
                {"uuid": "{b}", "build_number": 1, "state": {"name": "COMPLETED"}}
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let ps = c
        .list_pipelines("ws", "repo", Some("main"), 10)
        .await
        .unwrap();
    assert_eq!(ps.len(), 2);

    // Without a branch there is no filter at all.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .and(query_param_is_missing("target.ref_name"))
        .and(query_param_is_missing("q"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": []})))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server.uri()).await;
    c.list_pipelines("ws", "repo", None, 10).await.unwrap();
}

/// `q=build_number=N` on the list endpoint returns build #1. The pipeline
/// resource itself accepts a build number in place of its UUID.
#[tokio::test]
async fn pipeline_by_build_number_is_fetched_directly() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/42"))
        .and(query_param_is_missing("q"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uuid": "{p42}", "build_number": 42, "state": {"name": "COMPLETED"}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let p = c
        .get_pipeline_by_build_number("ws", "repo", 42)
        .await
        .unwrap();
    assert_eq!(p.uuid, "{p42}");
}

#[tokio::test]
async fn pipeline_by_build_number_rejects_a_different_build() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uuid": "{p1}", "build_number": 1, "state": {"name": "COMPLETED"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/8"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"message": "No pipeline"}
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    for build in [7, 8] {
        let err = c
            .get_pipeline_by_build_number("ws", "repo", build)
            .await
            .unwrap_err();
        assert!(
            matches!(err, bbr::error::BitbucketError::NotFound(_)),
            "build {build}: {err:?}"
        );
    }
}

/// There is no `.../rerun` endpoint (it 404s): a re-run is a new pipeline on
/// the original's target.
#[tokio::test]
async fn rerun_posts_a_new_pipeline_with_the_original_target() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/%7Borig%7D"))
        .and(query_param_contains("fields", "target.selector.pattern"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "build_number": 41,
            "target": {
                "type": "pipeline_ref_target",
                "ref_type": "branch",
                "ref_name": "release/1.2",
                "commit": {"type": "commit", "hash": "abc123"},
                "selector": {"type": "custom", "pattern": "deploy-prod"}
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .and(body_json(json!({
            "target": {
                "type": "pipeline_ref_target",
                "ref_type": "branch",
                "ref_name": "release/1.2",
                "commit": {"type": "commit", "hash": "abc123"},
                "selector": {"type": "custom", "pattern": "deploy-prod"}
            }
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "uuid": "{new}", "build_number": 42, "state": {"name": "PENDING"}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let p = c.rerun_pipeline("ws", "repo", "{orig}").await.unwrap();
    assert_eq!(p.build_number, 42);
    assert_eq!(p.uuid, "{new}");
}

#[tokio::test]
async fn rerun_of_a_commit_only_target_and_of_an_empty_target() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/%7Bcommit-only%7D"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "build_number": 5,
            "target": {"commit": {"hash": "feedbeef"}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pipelines/%7Bempty%7D"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "build_number": 6, "target": {}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repositories/ws/repo/pipelines/"))
        .and(body_json(json!({
            "target": {
                "type": "pipeline_commit_target",
                "commit": {"type": "commit", "hash": "feedbeef"}
            }
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "uuid": "{n}", "build_number": 7
        })))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    c.rerun_pipeline("ws", "repo", "{commit-only}")
        .await
        .unwrap();
    let err = c.rerun_pipeline("ws", "repo", "{empty}").await.unwrap_err();
    assert!(err.to_string().contains("no ref or commit"), "{err}");
}

/// The test cases live under `test_reports/test_cases`; the old path
/// (`.../steps/{step}/test_cases`) 404s.
#[tokio::test]
async fn test_cases_are_fetched_from_the_test_reports_path() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(
            "/repositories/ws/repo/pipelines/%7Bp%7D/steps/%7Bs%7D/test_reports/test_cases",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [{"status": "FAILED", "test_name": "t1"}]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri()).await;
    let cases = c.test_cases("ws", "repo", "{p}", "{s}", 50).await.unwrap();
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].status, "FAILED");
}

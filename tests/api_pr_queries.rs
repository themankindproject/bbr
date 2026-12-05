//! Pull-request queries and mutations match the real API's contract:
//! pagelen caps, filterable fields, repeated `state`, async merges.

use serde_json::{json, Value};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use bbr::api::pr::PrState;
use bbr::api::BitbucketClient;
use bbr::auth::Credentials;

fn client(server: &MockServer) -> BitbucketClient {
    BitbucketClient::from_credentials(
        &server.uri(),
        Credentials {
            username: "u@example.com".into(),
            secret: "tok".into(),
        },
    )
    .unwrap()
}

fn pr(id: u64, author: &str, source_repo: &str) -> Value {
    json!({
        "id": id,
        "title": format!("PR {id}"),
        "state": "OPEN",
        "source": {"branch": {"name": "feat"}, "repository": {"full_name": source_repo, "name": "r", "type": "repository"}},
        "destination": {"branch": {"name": "main"}},
        "author": {"display_name": author, "uuid": format!("{{{author}}}")},
        "participants": [
            {"user": {"display_name": "Rev", "uuid": "{rev}"}, "role": "REVIEWER", "approved": true, "state": "approved"}
        ]
    })
}

const PRS: &str = "/repositories/ws/repo/pullrequests";

#[tokio::test]
async fn list_never_requests_more_than_fifty_per_page_and_asks_for_participant_identity() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PRS))
        .and(query_param("pagelen", "50"))
        .respond_with(|req: &Request| {
            let fields = req
                .url
                .query_pairs()
                .find(|(k, _)| k == "fields")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            assert!(
                fields.contains("values.participants.user.uuid"),
                "participant identity lives under user: {fields}"
            );
            assert!(!fields.contains("values.participants.uuid"), "{fields}");
            ResponseTemplate::new(200).set_body_json(json!({"values": [pr(1, "Alice", "ws/repo")]}))
        })
        .expect(1)
        .mount(&server)
        .await;
    let prs = client(&server)
        .list_prs(
            "ws",
            "repo",
            PrState::Open,
            100,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(prs.len(), 1);
    assert_eq!(prs[0].reviewer_summaries()[0].display_name, "Rev");
}

#[tokio::test]
async fn state_all_repeats_the_state_parameter_instead_of_dropping_it() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PRS))
        .and(query_param("state", "OPEN"))
        .and(query_param("state", "MERGED"))
        .and(query_param("state", "DECLINED"))
        .and(query_param("sort", "-created_on"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"values": [pr(2, "A", "ws/repo")]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let prs = client(&server)
        .list_prs(
            "ws",
            "repo",
            PrState::All,
            10,
            None,
            None,
            None,
            Some("created_on"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(prs.len(), 1);
}

#[tokio::test]
async fn author_names_are_matched_client_side_not_with_an_unfilterable_field() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PRS))
        // Only the state clause: no unfilterable author.display_name.
        .and(query_param("q", "state=\"OPEN\""))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [pr(1, "Alice", "ws/repo"), pr(2, "Bob", "ws/repo"), pr(3, "bob", "ws/repo")]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let prs = client(&server)
        .list_prs(
            "ws",
            "repo",
            PrState::Open,
            10,
            Some("BOB"),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(prs.iter().map(|p| p.id).collect::<Vec<_>>(), vec![2, 3]);
}

#[tokio::test]
async fn author_uuids_are_filtered_server_side() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PRS))
        .and(query_param(
            "q",
            "state=\"OPEN\" AND author.uuid=\"{11111111-2222-3333-4444-555555555555}\"",
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"values": [pr(9, "X", "ws/repo")]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let prs = client(&server)
        .list_prs(
            "ws",
            "repo",
            PrState::Open,
            10,
            Some("{11111111-2222-3333-4444-555555555555}"),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(prs.len(), 1);
}

#[tokio::test]
async fn branch_lookup_ignores_fork_prs_that_reuse_the_branch_name() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PRS))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [pr(1, "A", "someone/fork"), pr(2, "B", "ws/repo")]
        })))
        .mount(&server)
        .await;
    let prs = client(&server)
        .prs_for_branch("ws", "repo", "feat")
        .await
        .unwrap();
    assert_eq!(prs.iter().map(|p| p.id).collect::<Vec<_>>(), vec![2]);
}

#[tokio::test]
async fn an_accepted_async_merge_is_polled_until_it_completes() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("{PRS}/5/merge")))
        .respond_with(ResponseTemplate::new(202).insert_header(
            "location",
            "/repositories/ws/repo/pullrequests/5/merge/task-status/t1",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let mut merged = pr(5, "A", "ws/repo");
    merged["state"] = json!("MERGED");
    // First poll still OPEN, then MERGED.
    Mock::given(method("GET"))
        .and(path(format!("{PRS}/5")))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr(5, "A", "ws/repo")))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{PRS}/5")))
        .respond_with(ResponseTemplate::new(200).set_body_json(merged))
        .mount(&server)
        .await;
    let result = client(&server)
        .merge_pr("ws", "repo", 5, None)
        .await
        .unwrap();
    assert_eq!(result.state, "MERGED");
}

#[tokio::test]
async fn approve_with_comment_does_not_post_a_comment_when_approval_fails() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("{PRS}/5/approve")))
        .respond_with(
            ResponseTemplate::new(403).set_body_json(json!({"error": {"message": "nope"}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{PRS}/5/comments")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
        .expect(0)
        .mount(&server)
        .await;
    assert!(client(&server)
        .approve_pr_with_comment("ws", "repo", 5, "LGTM")
        .await
        .is_err());
}

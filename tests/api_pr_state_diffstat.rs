//! Regression tests for `--state all` and paginated diffstat.

use bbr::api::pr::PrState;
use bbr::api::BitbucketClient;
use bbr::auth::Credentials;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn client(base: &str) -> BitbucketClient {
    BitbucketClient::new(
        base,
        Credentials {
            username: "test".into(),
            secret: "fake".into(),
        },
    )
    .unwrap()
}

#[tokio::test]
async fn state_all_asks_the_server_for_every_state() {
    // Without a state filter the API returns OPEN only; `state` is
    // repeatable, so "all" is one server-sorted, paginated listing.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pullrequests"))
        .respond_with(|req: &Request| {
            let states: Vec<String> = req
                .url
                .query_pairs()
                .filter(|(k, _)| k == "state")
                .map(|(_, v)| v.into_owned())
                .collect();
            for state in ["OPEN", "MERGED", "DECLINED"] {
                assert!(states.iter().any(|s| s == state), "{states:?}");
            }
            assert!(
                !req.url.query_pairs().any(|(k, _)| k == "q"),
                "no state clause narrows the listing"
            );
            let values: Vec<serde_json::Value> = [3u64, 2, 1]
                .iter()
                .map(|&id| {
                    let state = ["", "OPEN", "MERGED", "DECLINED"][id as usize];
                    json!({
                        "id": id,
                        "state": state,
                        "source": {"branch": {"name": "feature"}},
                        "destination": {"branch": {"name": "main"}}
                    })
                })
                .collect();
            ResponseTemplate::new(200).set_body_json(json!({ "values": values }))
        })
        .expect(1)
        .mount(&server)
        .await;

    let prs = client(&server.uri())
        .list_prs("ws", "repo", PrState::All, 10, None, None, None, None, None)
        .await
        .unwrap();

    let ids: Vec<u64> = prs.iter().map(|p| p.id).collect();
    assert_eq!(ids, vec![3, 2, 1], "server order is kept");
}

#[tokio::test]
async fn diffstat_follows_next_links() {
    let server = MockServer::start().await;
    let next = format!("{}/more-diffstat", server.uri());
    Mock::given(method("GET"))
        .and(path("/repositories/ws/repo/pullrequests/7/diffstat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "size": 2,
            "values": [{"status": "modified", "new": {"path": "a.rs"}}],
            "next": next
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/more-diffstat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "size": 2,
            "values": [{"status": "added", "new": {"path": "b.rs"}}]
        })))
        .mount(&server)
        .await;

    let stat = client(&server.uri())
        .pr_diffstat("ws", "repo", 7)
        .await
        .unwrap();
    assert_eq!(stat["size"], 2);
    assert_eq!(stat["values"].as_array().unwrap().len(), 2);
    assert_eq!(stat["values"][1]["new"]["path"], "b.rs");
}

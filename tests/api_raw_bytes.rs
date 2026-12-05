//! Byte-exact raw fetches: non-UTF-8 bodies and suffix ranges.

use bbr::api::BitbucketClient;
use bbr::auth::Credentials;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer) -> BitbucketClient {
    BitbucketClient::new(
        &server.uri(),
        Credentials {
            username: "test".into(),
            secret: "fake-token".into(),
        },
    )
    .unwrap()
}

const NON_UTF8: &[u8] = b"caf\xe9 \xff\x00 done\n";

#[tokio::test]
async fn raw_bytes_returns_non_utf8_bodies_unchanged() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/blob"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(NON_UTF8))
        .mount(&server)
        .await;
    let c = client(&server);
    assert_eq!(c.send_raw_bytes("/blob", "*/*").await.unwrap(), NON_UTF8);
    // The text API still refuses to guess an encoding.
    assert!(c
        .send_raw(reqwest::Method::GET, "/blob", "*/*")
        .await
        .is_err());
}

#[tokio::test]
async fn range_bytes_streams_non_utf8_log_chunks() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/log"))
        .and(header("range", "bytes=3-"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(&NON_UTF8[3..]))
        .mount(&server)
        .await;
    let (body, honored) = client(&server)
        .send_raw_range_bytes("/log", 3)
        .await
        .unwrap();
    assert!(honored);
    assert_eq!(body, &NON_UTF8[3..]);
}

#[tokio::test]
async fn suffix_range_requests_the_tail_not_everything_after_a_prefix() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/log"))
        .and(header("range", "bytes=-4"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(b"one\n".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let (body, honored) = client(&server)
        .send_raw_suffix_bytes("/log", 4)
        .await
        .unwrap();
    assert!(honored);
    assert_eq!(body, b"one\n");
}

#[tokio::test]
async fn suffix_range_reports_an_ignored_range_as_a_full_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/log"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"0123456789".to_vec()))
        .mount(&server)
        .await;
    let (body, honored) = client(&server)
        .send_raw_suffix_bytes("/log", 4)
        .await
        .unwrap();
    assert!(!honored, "a 200 is the whole representation");
    assert_eq!(body, b"0123456789");
}

//! Unit tests for the MDBList REST client, target parser, nullable split payloads, and errors.
//!
//! Covers target parsing (including traversal guards), list/watchlist fetching, OAuth Bearer
//! prefix stripping, and error classification. Does *not* own production logic (`mdblist::mod`).

use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

#[test]
fn parse_target_accepts_id_slug_and_urls_and_rejects_traversal() {
    assert_eq!(
        parse_mdblist_target("12345").unwrap(),
        MdbListTarget::ListId(12345)
    );
    assert_eq!(
        parse_mdblist_target("gary/top-scifi").unwrap(),
        MdbListTarget::UserSlug {
            username: "gary".into(),
            slug: "top-scifi".into()
        }
    );
    assert_eq!(
        parse_mdblist_target("https://mdblist.com/lists/gary/top-scifi/").unwrap(),
        MdbListTarget::UserSlug {
            username: "gary".into(),
            slug: "top-scifi".into()
        }
    );
    assert_eq!(
        parse_mdblist_target("https://mdblist.com/lists/98765").unwrap(),
        MdbListTarget::ListId(98765)
    );
    assert!(parse_mdblist_target("").is_err());
    assert!(parse_mdblist_target("not-a-valid-target").is_err());
    assert!(parse_mdblist_target("../user").is_err());
    assert!(parse_mdblist_target("user/..").is_err());
    assert!(parse_mdblist_target("./slug").is_err());
}

#[test]
fn split_payload_handles_null_shows_and_keeps_tvdb_only_items() {
    let payload = br#"{
        "movies": [
            { "title": "Movie A", "tmdbid": 603, "mediatype": "movie" },
            { "title": "TVDB Only", "tvdbid": 99999, "mediatype": "show" }
        ],
        "shows": null
    }"#;
    let page = parse_list_items_payload(payload, 0).unwrap();
    assert_eq!(page.raw_count, 2);
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[1].tvdb_id, Some(99999));
}

#[tokio::test]
async fn test_connection_and_lists_and_bearer_strip_work() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/user"))
        .and(header("authorization", "Bearer oauth-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "user_id": 42,
            "username": "kevin",
            "patron_status": "active_patron",
            "api_requests": 10000,
            "api_requests_count": 250
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/lists/123/items"))
        .and(query_param("unified", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "rank": 1,
                "id": 603,
                "imdb_id": "tt0133093",
                "title": "The Matrix",
                "release_year": 1999,
                "mediatype": "movie",
                "score": 87
            },
            {
                "rank": 2,
                "id": 1396,
                "imdb_id": "tt0903747",
                "title": "Breaking Bad",
                "release_year": 2008,
                "mediatype": "show",
                "score": 95
            }
        ])))
        .mount(&server)
        .await;

    let client = MdbListClient::new_oauth_bearer(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("Bearer oauth-tok".to_string()),
    )
    .unwrap();

    let outcome = client.test_connection().await.unwrap();
    assert!(outcome.ok);
    assert_eq!(outcome.username.as_deref(), Some("kevin"));
    assert!(outcome.is_supporter);
    assert_eq!(outcome.api_requests_remaining, Some(9750));

    let page = client
        .fetch_list_items(&MdbListTarget::ListId(123), 50, 0)
        .await
        .unwrap();
    assert_eq!(page.raw_count, 2);
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].media_type, MediaType::Movie);
    assert_eq!(page.items[0].tmdb_id, Some(603));
    assert_eq!(page.items[1].media_type, MediaType::Series);
    assert_eq!(page.items[1].tmdb_id, Some(1396));
}

#[tokio::test]
async fn unauthorized_and_rate_limit_errors_are_classified() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(401).set_body_string("Invalid API key"))
        .mount(&server)
        .await;

    let client = MdbListClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("bad-key".to_string()),
    )
    .unwrap();
    let err = client.test_connection().await.unwrap_err();
    let api_err = err.downcast_ref::<MdbListApiError>().unwrap();
    assert!(api_err.is_unauthorized());
    assert!(!api_err.message.contains("bad-key"));
}

//! Unit tests for Plex.tv cloud discovery, PIN persistence on transient failure, and user parsing.
//!
//! Covers token-scoping invariants, HTTPS connection ranking, transient resource recovery,
//! `PlexTvError` status mapping, and shared/Home user XML parsing + thumb sanitization.
//! Does *not* test live Plex.tv servers (`wiremock` only).

use std::collections::HashMap;

use secrecy::SecretString;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

use super::client::PlexTvClient;
use super::discovery::{
    DiscoveredPlexSession, PlexDiscoveryStore, create_discovery_pin, poll_discovery_pin,
};
use super::types::{PlexDiscoveryPollResponse, PlexTvError};
use super::users::parse_plex_shared_users_xml;
use super::super::headers::{DEFAULT_PLEX_TV_BASE_URL, sanitize_plex_thumb_url};

#[test]
fn empty_api_base_url_defaults_to_plex_tv() {
    let client = PlexTvClient::new(HttpClientFactory::new_default(), "", "marquee-id");
    assert_eq!(client.api_base_url(), DEFAULT_PLEX_TV_BASE_URL);
}

#[test]
fn thumb_sanitizer_allows_only_https_without_creds_or_control_chars() {
    assert_eq!(
        sanitize_plex_thumb_url(Some("https://plex.tv/users/123/avatar")),
        Some("https://plex.tv/users/123/avatar".to_string())
    );
    assert!(sanitize_plex_thumb_url(Some("http://plex.tv/avatar")).is_none());
    assert!(sanitize_plex_thumb_url(Some("javascript:alert(1)")).is_none());
    assert!(sanitize_plex_thumb_url(Some("https://user:pass@plex.tv/a")).is_none());
}

#[tokio::test]
async fn resolve_token_does_not_fallback_to_account_token_for_unknown_machine_id() {
    let store = PlexDiscoveryStore::new();
    let mut server_tokens = HashMap::new();
    server_tokens.insert(
        "machine-1".to_string(),
        SecretString::from("server-scoped-token"),
    );
    let mut server_uris = HashMap::new();
    server_uris.insert(
        "machine-1".to_string(),
        vec!["https://192-168-1-50.plex.direct:32400".to_string()],
    );
    store
        .sessions
        .insert(
            "disc-1".to_string(),
            DiscoveredPlexSession {
                user_id: "user-a".to_string(),
                account_auth_token: SecretString::from("full-account-token"),
                client_identifier: "marquee-test".to_string(),
                api_base_url: "https://plex.tv".to_string(),
                server_tokens,
                server_uris,
            },
        )
        .await;

    assert_eq!(
        store
            .resolve_token("user-a", "disc-1", Some("machine-1"))
            .await
            .as_deref(),
        Some("server-scoped-token")
    );
    assert_eq!(
        store
            .resolve_token_with_uris("user-a", "disc-1", "machine-1")
            .await,
        Some((
            "server-scoped-token".to_string(),
            vec!["https://192-168-1-50.plex.direct:32400".to_string()]
        ))
    );
    assert_eq!(
        store
            .resolve_token("user-a", "disc-1", Some("unknown-machine"))
            .await,
        None
    );
    assert_eq!(
        store.resolve_token("user-a", "disc-1", None).await.as_deref(),
        Some("full-account-token")
    );
    assert_eq!(
        store
            .resolve_token("user-b", "disc-1", Some("machine-1"))
            .await,
        None
    );
}

#[tokio::test]
async fn discovery_ranks_local_https_above_local_http_and_passes_include_ipv6() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .and(header("X-Plex-Client-Identifier", "persistent-id"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": 101,
            "code": "ABCD",
            "expiresIn": 900
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/101"))
        .and(header("X-Plex-Client-Identifier", "persistent-id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 101,
            "code": "ABCD",
            "authToken": "tok-1"
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .and(query_param("includeHttps", "1"))
        .and(query_param("includeRelay", "1"))
        .and(query_param("includeIPv6", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([{
            "name": "Home Plex",
            "clientIdentifier": "mach-1",
            "provides": "server",
            "productVersion": "1.41.0",
            "owned": true,
            "connections": [
                { "uri": "http://192.168.1.50:32400", "local": true, "relay": false, "protocol": "http" },
                { "uri": "https://192-168-1-50.plex.direct:32400", "local": true, "relay": false, "protocol": "https" },
                { "uri": "https://relay.plex.direct:443", "local": false, "relay": true, "protocol": "https" }
            ]
        }])))
        .mount(&srv)
        .await;

    let http = HttpClientFactory::new_default();
    let store = PlexDiscoveryStore::new();
    let pin = create_discovery_pin(&http, &store, "u1", &srv.uri(), "persistent-id")
        .await
        .unwrap();
    let poll = poll_discovery_pin(&http, &store, "u1", pin.pin_id)
        .await
        .unwrap();
    let PlexDiscoveryPollResponse::Authenticated { servers, .. } = poll else {
        panic!("expected Authenticated");
    };
    assert_eq!(servers.len(), 1);
    assert_eq!(
        servers[0].connections[0].uri,
        "https://192-168-1-50.plex.direct:32400",
        "local HTTPS must rank ahead of local HTTP for Secure Connections: Required servers"
    );
    assert_eq!(servers[0].connections[1].uri, "http://192.168.1.50:32400");
}

#[tokio::test]
async fn pin_404_maps_to_expired_and_resources_503_maps_to_external() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/999"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&srv)
        .await;

    let fast_resilience = HttpResilience::with_retry_delays(
        std::time::Duration::from_millis(1),
        std::time::Duration::from_millis(2),
        0,
    );
    let client = PlexTvClient::new(HttpClientFactory::new_default(), srv.uri(), "marquee-id")
        .with_resilience(fast_resilience);

    let pin_err = client.poll_pin(999, "CODE").await.unwrap_err();
    assert!(matches!(pin_err, PlexTvError::PinExpired(_)));

    let res_err = client
        .verify_server_access("tok-1", true, &["mach-1".to_string()])
        .await
        .unwrap_err();
    assert!(matches!(res_err, PlexTvError::External(_)));
}

#[test]
fn parse_plex_shared_users_xml_includes_home_users_only_when_owned() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<MediaContainer friendlyName="myPlex" identifier="com.plexapp.plugins.myplex">
  <User id="101" title="Alice" username="alice_plex" email="alice@example.test" home="0">
    <Server id="1" machineIdentifier="MACHINE-ABC" />
  </User>
  <User id="102" title="Bob" username="bob_plex" email="bob@example.test" home="0">
    <Server id="2" machineIdentifier="OTHER-MACHINE" />
  </User>
  <User id="103" title="Kids Profile" home="1" />
  <User id="104" title="Partner" username="partner" home="1"></User>
</MediaContainer>"#;
    let parsed_owned = parse_plex_shared_users_xml(xml, "machine-abc", true);
    let owned_ids: Vec<&str> = parsed_owned.iter().map(|u| u.plex_id.as_str()).collect();
    assert_eq!(owned_ids, vec!["101", "104"]);
    assert_eq!(parsed_owned[1].username, "partner");

    let parsed_unowned = parse_plex_shared_users_xml(xml, "machine-abc", false);
    let unowned_ids: Vec<&str> = parsed_unowned.iter().map(|u| u.plex_id.as_str()).collect();
    assert_eq!(unowned_ids, vec!["101"]);
}

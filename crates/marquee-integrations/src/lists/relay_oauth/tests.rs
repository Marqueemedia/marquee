//! Unit tests for [`RelayOAuthClient`] covering discovery, TMDB v4, Simkl PIN (`client_id`
//! handling), MAL callback/poll, unconfigured MDBList errors, and `Debug` secret redaction.

use super::*;
use serde_json::json;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn relay_oauth_client_covers_discovery_device_pin_tmdb_callback_and_redaction() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/oauth/providers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "trakt": true,
            "tmdb": true,
            "simkl": true,
            "anilist": true,
            "mal": true,
            "mdblist": false
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/oauth/tmdb/start"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "request_token": "req-tok-secret",
            "authorize_url": "https://www.themoviedb.org/auth/access?request_token=req-tok-secret",
            "expires_in": 900,
            "interval": 3
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/oauth/tmdb/poll"))
        .and(body_json(json!({ "request_token": "req-tok-secret" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "authorized",
            "access_token": "tmdb-v4-super-secret",
            "account_id": "acct-42"
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/oauth/simkl/pin/start"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user_code": "AB12C",
            "verification_url": "https://simkl.com/pin",
            "expires_in": 900,
            "interval": 5
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/oauth/simkl/pin/poll"))
        .and(body_json(json!({ "user_code": "AB12C" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "authorized",
            "access_token": "simkl-secret-tok",
            "client_id": "simkl-app-cid"
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/oauth/simkl/pin/poll"))
        .and(body_json(json!({ "user_code": "NO_CID" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "authorized",
            "access_token": "simkl-secret-tok-2"
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/oauth/mal/start"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "state": "st-mal-1",
            "poll_secret": "poll-secret-mal",
            "authorize_url": "https://myanimelist.net/v1/oauth2/authorize?state=st-mal-1",
            "expires_in": 300,
            "interval": 3
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/oauth/mal/poll"))
        .and(body_json(json!({ "state": "st-mal-1", "poll_secret": "wrong" })))
        .respond_with(
            ResponseTemplate::new(403).set_body_json(json!({ "error": "invalid_poll_secret" })),
        )
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/oauth/mal/poll"))
        .and(body_json(json!({ "state": "st-mal-1", "poll_secret": "poll-secret-mal" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "authorized",
            "access_token": "mal-access-secret",
            "refresh_token": "mal-refresh-secret",
            "expires_in": 2678400,
            "token_type": "Bearer"
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/oauth/mdblist/device/code"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_json(json!({ "error": "provider_not_configured" })),
        )
        .mount(&server)
        .await;

    let client = RelayOAuthClient::new(HttpClientFactory::new_default(), &server.uri(), None)
        .expect("client");

    let providers = client.fetch_providers().await.expect("providers");
    assert!(
        providers.trakt && providers.tmdb && providers.simkl && providers.anilist && providers.mal
    );
    assert!(!providers.mdblist);

    let tmdb_start = client.tmdb_start().await.expect("tmdb start");
    assert!(!format!("{tmdb_start:?}").contains("req-tok-secret"));
    match client
        .tmdb_poll(tmdb_start.request_token.expose_secret())
        .await
        .expect("tmdb poll")
    {
        RelayTmdbPollResult::Authorized {
            access_token,
            account_id,
        } => {
            assert_eq!(access_token.expose_secret(), "tmdb-v4-super-secret");
            assert_eq!(account_id, "acct-42");
        }
        other => panic!("unexpected TMDB poll: {other:?}"),
    }

    let simkl_start = client.simkl_start_pin().await.expect("simkl start");
    assert_eq!(simkl_start.user_code, "AB12C");
    match client.simkl_poll_pin("AB12C").await.expect("simkl poll") {
        RelaySimklPollResult::Authorized {
            access_token,
            client_id,
        } => {
            assert_eq!(access_token.expose_secret(), "simkl-secret-tok");
            assert_eq!(client_id.as_deref(), Some("simkl-app-cid"));
        }
        other => panic!("unexpected Simkl poll: {other:?}"),
    }
    match client
        .simkl_poll_pin("NO_CID")
        .await
        .expect("simkl poll without cid")
    {
        RelaySimklPollResult::Authorized {
            access_token,
            client_id,
        } => {
            assert_eq!(access_token.expose_secret(), "simkl-secret-tok-2");
            assert_eq!(client_id, None);
        }
        other => panic!("unexpected Simkl poll: {other:?}"),
    }

    let mal_start = client.callback_start("mal").await.expect("mal start");
    assert!(!format!("{mal_start:?}").contains("poll-secret-mal"));
    assert!(client.callback_poll("mal", "st-mal-1", "wrong").await.is_err());
    match client
        .callback_poll("mal", "st-mal-1", mal_start.poll_secret.expose_secret())
        .await
        .expect("mal poll")
    {
        RelayOAuthPollResult::Authorized(tok) => {
            assert_eq!(tok.access_token.expose_secret(), "mal-access-secret");
            assert_eq!(
                tok.refresh_token.as_ref().map(|s| s.expose_secret()),
                Some("mal-refresh-secret")
            );
            assert!(!format!("{tok:?}").contains("mal-access-secret"));
            assert!(!format!("{tok:?}").contains("mal-refresh-secret"));
        }
        other => panic!("unexpected MAL poll: {other:?}"),
    }

    let mdb_err = client
        .mdblist_start_device()
        .await
        .expect_err("unconfigured mdblist must return error");
    assert!(mdb_err.to_string().contains("not configured"));

    assert!(
        !format!("{mal_start:?}").contains("st-mal-1"),
        "RelayCallbackStart Debug must redact query string ?state="
    );
    Mock::given(method("POST"))
        .and(path("/oauth/anilist/start"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "state": "s1",
            "poll_secret": "p1",
            "authorize_url": "http://insecure.example/auth"
        })))
        .mount(&server)
        .await;
    assert!(
        client.callback_start("anilist").await.is_err(),
        "non-https authorize_url must be rejected"
    );
    Mock::given(method("POST"))
        .and(path("/oauth/mal/refresh"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "   "
        })))
        .mount(&server)
        .await;
    assert!(
        client.mal_refresh("rt").await.is_err(),
        "blank refreshed access_token must be rejected"
    );
}

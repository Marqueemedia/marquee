//! Unit tests for `HttpResilience` retry, rate-limit, cancellation, and circuit-breaker behavior.
//!
//! Covers `Retry-After` / `X-RateLimit-Reset-After` parsing, atomic single-probe half-open circuit
//! breaker transitions, `408` failure tracking, non-retryable `POST`, and cancellation.

use super::*;
use reqwest::header::HeaderValue;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn parse_retry_after_handles_int_float_and_http_date() {
    let mut headers = HeaderMap::new();
    headers.insert(reqwest::header::RETRY_AFTER, HeaderValue::from_static("3"));
    assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(3)));

    headers.insert(
        reqwest::header::RETRY_AFTER,
        HeaderValue::from_static("1.5"),
    );
    assert_eq!(
        parse_retry_after(&headers),
        Some(Duration::from_secs_f64(1.5))
    );

    let future_date = (Utc::now() + chrono::Duration::seconds(10)).to_rfc2822();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        HeaderValue::from_str(&future_date).unwrap(),
    );
    let parsed = parse_retry_after(&headers).unwrap();
    assert!(parsed >= Duration::from_secs(7) && parsed <= Duration::from_secs(11));

    let past_date = (Utc::now() - chrono::Duration::seconds(10)).to_rfc2822();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        HeaderValue::from_str(&past_date).unwrap(),
    );
    assert_eq!(parse_retry_after(&headers), Some(Duration::ZERO));
}

#[test]
fn permanent_http_status_and_discord_rate_limit_headers() {
    assert!(is_permanent_http_status(StatusCode::BAD_REQUEST));
    assert!(is_permanent_http_status(StatusCode::UNAUTHORIZED));
    assert!(is_permanent_http_status(StatusCode::FORBIDDEN));
    assert!(is_permanent_http_status(StatusCode::NOT_FOUND));
    assert!(is_permanent_http_status(StatusCode::UNPROCESSABLE_ENTITY));
    assert!(!is_permanent_http_status(StatusCode::TOO_MANY_REQUESTS));
    assert!(!is_permanent_http_status(StatusCode::REQUEST_TIMEOUT));
    assert!(!is_permanent_http_status(StatusCode::INTERNAL_SERVER_ERROR));
    assert!(!is_permanent_http_status(StatusCode::SERVICE_UNAVAILABLE));

    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::HeaderName::from_static("x-ratelimit-reset-after"),
        HeaderValue::from_static("2.5"),
    );
    assert_eq!(
        parse_rate_limit_retry_after(&headers),
        Some(Duration::from_secs_f64(2.5))
    );
}

#[tokio::test]
async fn circuit_breaker_opens_admits_single_half_open_probe_and_recovers() {
    let resilience = HttpResilience::with_retry_delays(
        Duration::from_millis(1),
        Duration::from_millis(5),
        0,
    )
    .with_circuit_breaker(5, Duration::from_millis(80));
    let origin = "https://unstable.example.test";

    for _ in 0..4 {
        resilience.record_circuit_failure(origin).await;
        assert!(
            resilience.check_circuit(origin).await.is_ok(),
            "circuit must remain closed below threshold"
        );
    }

    resilience.record_circuit_failure(origin).await;
    let open_err = resilience
        .check_circuit(origin)
        .await
        .expect_err("circuit must open on 5th consecutive failure");
    assert!(open_err.downcast_ref::<CircuitBreakerOpenError>().is_some());

    // Wait past open_duration -> exactly ONE concurrent caller wins the half-open probe lease.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut handles = Vec::new();
    for _ in 0..8 {
        let r = resilience.clone();
        handles.push(tokio::spawn(async move { r.check_circuit(origin).await.is_ok() }));
    }
    let mut allowed = 0;
    for h in handles {
        if h.await.unwrap() {
            allowed += 1;
        }
    }
    assert_eq!(allowed, 1, "exactly one half-open probe should be admitted");

    // Failed half-open probe re-opens circuit immediately.
    resilience.record_circuit_failure(origin).await;
    assert!(resilience.check_circuit(origin).await.is_err());

    // Wait again, then successful probe closes circuit.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(resilience.check_circuit(origin).await.is_ok());
    resilience.record_circuit_success(origin).await;
    assert!(resilience.check_circuit(origin).await.is_ok());
    resilience.record_circuit_failure(origin).await;
    assert!(resilience.check_circuit(origin).await.is_ok());
}

#[tokio::test]
async fn send_with_retry_handles_408_circuit_failure_post_no_retry_and_cancel() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/timeout"))
        .respond_with(wiremock::ResponseTemplate::new(408))
        .mount(&server)
        .await;

    let post_hits = Arc::new(AtomicUsize::new(0));
    let post_hits_c = post_hits.clone();
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/mutate"))
        .respond_with(move |_: &wiremock::Request| {
            post_hits_c.fetch_add(1, Ordering::SeqCst);
            wiremock::ResponseTemplate::new(503)
        })
        .mount(&server)
        .await;

    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/rl-reset"))
        .respond_with(
            wiremock::ResponseTemplate::new(429)
                .insert_header("x-ratelimit-reset-after", "30"),
        )
        .mount(&server)
        .await;

    let resilience = HttpResilience::with_retry_delays(
        Duration::from_millis(10),
        Duration::from_secs(1),
        2,
    )
    .with_circuit_breaker(2, Duration::from_secs(30));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 408 must record circuit failures and open the circuit (not reset it to healthy).
    let _ = resilience
        .send_with_retry("t408", || client.get(format!("{}/timeout", server.uri())))
        .await;
    let _ = resilience
        .send_with_retry("t408", || client.get(format!("{}/timeout", server.uri())))
        .await;
    let cb_err = resilience
        .send_with_retry("t408", || client.get(format!("{}/timeout", server.uri())))
        .await
        .expect_err("408 failures must open circuit");
    assert!(cb_err.downcast_ref::<CircuitBreakerOpenError>().is_some());

    // Non-idempotent POST must NOT auto-retry on 503.
    let res = resilience
        .send_with_retry("post_once", || {
            client.post(format!("{}/mutate", server.uri()))
        })
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(post_hits.load(Ordering::SeqCst), 1);

    // X-RateLimit-Reset-After > inline cap returns immediately instead of sleeping.
    let start = Instant::now();
    let rl_res = resilience
        .send_with_retry("rl_reset", || {
            client.get(format!("{}/rl-reset", server.uri()))
        })
        .await
        .unwrap();
    assert_eq!(rl_res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(start.elapsed() < Duration::from_millis(500));

    // Cancellation interrupts backoff sleep promptly.
    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel_clone.cancel();
    });
    let slow_r = HttpResilience::with_retry_delays(
        Duration::from_secs(10),
        Duration::from_secs(10),
        2,
    );
    let start = Instant::now();
    let err = slow_r
        .send_with_retry_gated_cancellable(
            "cancel_test",
            || async { Ok::<(), std::convert::Infallible>(()) },
            || client.get(format!("{}/timeout", server.uri())),
            Some(&cancel),
        )
        .await
        .expect_err("cancelled retry must return Err");
    assert!(matches!(err, GatedRetryError::Http(_)));
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn circuit_breaker_isolates_distinct_provider_labels_on_shared_origin() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/3/movie/1"))
        .respond_with(wiremock::ResponseTemplate::new(503))
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/v4/languages"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let resilience = HttpResilience::with_retry_delays(
        Duration::from_millis(1),
        Duration::from_millis(2),
        0,
    )
    .with_circuit_breaker(2, Duration::from_secs(30));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let tmdb_url = format!("{}/3/movie/1", server.uri());
    let tvdb_url = format!("{}/v4/languages", server.uri());

    for _ in 0..2 {
        let _ = resilience
            .send_with_retry("tmdb_relay", || client.get(&tmdb_url))
            .await;
    }
    let open_err = resilience
        .send_with_retry("tmdb_relay", || client.get(&tmdb_url))
        .await
        .expect_err("tmdb_relay circuit must be open");
    assert!(open_err.downcast_ref::<CircuitBreakerOpenError>().is_some());

    let resp = resilience
        .send_with_retry("tvdb_relay", || client.get(&tvdb_url))
        .await
        .expect("tvdb_relay circuit must stay isolated from tmdb_relay");
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn half_open_probe_handles_429_retry_gate_error_and_cancellation_without_lockout() {
    let server = wiremock::MockServer::start().await;
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_c = hits.clone();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/probe-429"))
        .respond_with(move |_req: &wiremock::Request| {
            let n = hits_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                wiremock::ResponseTemplate::new(503)
            } else if n == 1 {
                wiremock::ResponseTemplate::new(429).insert_header("Retry-After", "0")
            } else {
                wiremock::ResponseTemplate::new(200)
            }
        })
        .mount(&server)
        .await;

    let resilience = HttpResilience::with_retry_delays(
        Duration::from_millis(5),
        Duration::from_millis(20),
        2,
    )
    .with_circuit_breaker(1, Duration::from_millis(40));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{}/probe-429", server.uri());

    // Attempt 1 hits 503 and opens the circuit.
    let res = resilience
        .send_with_retry("test429", || client.get(&url))
        .await
        .expect("first request returns 503");
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Wait for open_duration so the next call enters HalfOpen.
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Gate error MUST NOT claim/leak the half-open probe lease.
    let gate_err = resilience
        .send_with_retry_gated("test429", || async { Err::<(), &str>("rpm limit") }, || client.get(&url))
        .await
        .expect_err("gate error expected");
    assert!(matches!(gate_err, GatedRetryError::Gate("rpm limit")));

    // Immediately afterward, the real probe gets 429 (Retry-After: 0) and succeeds on retry.
    let ok_resp = resilience
        .send_with_retry("test429", || client.get(&url))
        .await
        .expect("half-open probe retry after 429 must not self-deadlock");
    assert_eq!(ok_resp.status(), StatusCode::OK);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 3);

    // Cancelled in-flight half-open probe releases its lease immediately.
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/slow-probe"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/fast-probe"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let slow_origin = format!("cancel_test:{}", url::Url::parse(&server.uri()).unwrap().origin().ascii_serialization());
    resilience.record_circuit_failure(&slow_origin).await;
    tokio::time::sleep(Duration::from_millis(60)).await;

    let cancel = CancellationToken::new();
    let cancel_c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        cancel_c.cancel();
    });
    let slow_url = format!("{}/slow-probe", server.uri());
    let fast_url = format!("{}/fast-probe", server.uri());
    let cancel_err = resilience
        .send_with_retry_gated_cancellable(
            "cancel_test",
            || async { Ok::<(), std::convert::Infallible>(()) },
            || client.get(&slow_url),
            Some(&cancel),
        )
        .await
        .expect_err("cancelled probe must error");
    assert!(matches!(cancel_err, GatedRetryError::Http(_)));

    // Immediate next request succeeds without waiting for the 30s probe lease.
    let recovered = resilience
        .send_with_retry("cancel_test", || client.get(&fast_url))
        .await
        .expect("released probe lease must allow immediate retry");
    assert_eq!(recovered.status(), StatusCode::OK);
}

#[test]
fn with_retry_delays_normalizes_inverted_bounds() {
    let r = HttpResilience::with_retry_delays(
        Duration::from_millis(500),
        Duration::from_millis(10),
        2,
    );
    let d = r.backoff_delay(0);
    assert_eq!(d, Duration::from_millis(500));
}

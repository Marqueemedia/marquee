//! Outbound HTTP rate limiting, exponential-backoff retries, circuit breakers, and response caching.
//!
//! Owns `HttpResilience`, `ClassifiedHttpError`, `TransientError`, `GatedRetryError`,
//! `CircuitBreakerOpenError`, and `Retry-After` parsing. Does *not* build `reqwest::Client`
//! instances or enforce DNS SSRF rules (`http.rs`).
//! Invariants: instance-owned state (zero globals), never retries permanent 4xx/SSRF blocks, and caps response cache at 64 MiB.

use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::bail;
use backon::{ExponentialBuilder, Retryable};
use chrono::{DateTime, Utc};
use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use moka::future::Cache;
use moka::ops::compute::Op;
use reqwest::{StatusCode, header::HeaderMap};

use crate::http::is_ssrf_blocked_error;

const MAX_RESPONSE_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RETRY_AFTER_SECS: u64 = 60;
const MAX_OUTBOX_RETRY_AFTER_SECS: u64 = 1800;
const DEFAULT_CIRCUIT_FAILURE_THRESHOLD: u32 = 5;
const DEFAULT_CIRCUIT_OPEN_SECS: u64 = 30;

#[derive(Debug)]
pub enum GatedRetryError<E> {
    Gate(E),
    Http(anyhow::Error),
}

#[derive(Debug)]
pub enum TransientError<E> {
    Transient(E),
    Permanent(E),
}

impl<E> TransientError<E> {
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Transient(_))
    }

    pub fn into_inner(self) -> E {
        match self {
            Self::Transient(e) | Self::Permanent(e) => e,
        }
    }
}

pub fn is_transient_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS
            | StatusCode::REQUEST_TIMEOUT
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

/// Returns `true` for permanent 4xx client errors (400/401/403/404/422, etc.) that should not
/// be retried. Excludes `408 Request Timeout` and `429 Too Many Requests`.
pub fn is_permanent_http_status(status: StatusCode) -> bool {
    status.is_client_error()
        && !matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        )
}

/// Typed outbound HTTP error carrying permanent vs. transient classification and optional
/// upstream rate-limit retry delay (`Retry-After` / `X-RateLimit-Reset-After`).
#[derive(Debug, Clone)]
pub struct ClassifiedHttpError {
    pub message: String,
    pub status: Option<u16>,
    pub permanent: bool,
    pub retry_after: Option<Duration>,
}

impl ClassifiedHttpError {
    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            status: None,
            permanent: true,
            retry_after: None,
        }
    }

    pub fn transient(message: impl Into<String>, retry_after: Option<Duration>) -> Self {
        Self {
            message: message.into(),
            status: None,
            permanent: false,
            retry_after,
        }
    }

    pub fn from_status_and_retry(
        status: StatusCode,
        retry_after: Option<Duration>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            message: message.into(),
            status: Some(status.as_u16()),
            // Outbound adapters disable automatic redirects (`Policy::none()`); treat 3xx as permanent.
            permanent: status.is_redirection() || is_permanent_http_status(status),
            retry_after,
        }
    }

    pub fn from_status_and_headers(
        status: StatusCode,
        headers: &HeaderMap,
        message: impl Into<String>,
    ) -> Self {
        let retry_after = matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
        )
        .then(|| parse_rate_limit_retry_after(headers))
        .flatten();
        Self::from_status_and_retry(status, retry_after, message)
    }
}

impl fmt::Display for ClassifiedHttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ClassifiedHttpError {}

/// Error returned when an origin's per-origin circuit breaker is open.
#[derive(Debug, Clone)]
pub struct CircuitBreakerOpenError {
    pub origin: String,
    pub remaining: Duration,
}

impl fmt::Display for CircuitBreakerOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Circuit breaker open for {} ({}s remaining)",
            self.origin,
            self.remaining.as_secs().max(1)
        )
    }
}

impl std::error::Error for CircuitBreakerOpenError {}

#[derive(Debug, Clone)]
struct CircuitBreakerState {
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

fn parse_retry_after_bounded(headers: &HeaderMap, max_secs: u64) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs.min(max_secs)));
    }
    if let Ok(secs_f) = raw.parse::<f64>()
        && secs_f.is_finite()
        && secs_f >= 0.0
    {
        let clamped = secs_f.min(max_secs as f64);
        return Some(Duration::from_secs_f64(clamped));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(raw) {
        let delta = dt.with_timezone(&Utc) - Utc::now();
        let secs = delta.num_seconds().clamp(0, max_secs as i64) as u64;
        return Some(Duration::from_secs(secs));
    }
    None
}

/// Extract a bounded `Retry-After` duration (integer/decimal seconds or RFC 2822 HTTP-date).
pub fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    parse_retry_after_bounded(headers, MAX_RETRY_AFTER_SECS)
}

/// Extract a rate-limit retry delay from `Retry-After` or `X-RateLimit-Reset-After` (e.g. Discord),
/// bounded to 30 minutes for outbox/background retry scheduling.
pub fn parse_rate_limit_retry_after(headers: &HeaderMap) -> Option<Duration> {
    if let Some(d) = parse_retry_after_bounded(headers, MAX_OUTBOX_RETRY_AFTER_SECS) {
        return Some(d);
    }
    let raw = headers
        .get("x-ratelimit-reset-after")?
        .to_str()
        .ok()?
        .trim();
    if let Ok(secs_f) = raw.parse::<f64>()
        && secs_f.is_finite()
        && secs_f >= 0.0
    {
        let clamped = secs_f.min(MAX_OUTBOX_RETRY_AFTER_SECS as f64);
        return Some(Duration::from_secs_f64(clamped));
    }
    None
}

/// Instance-owned outbound rate limiting, circuit breakers, exponential backoff, and short-lived
/// response caching.
///
/// Replaces v1's process-global `OnceLock<Mutex<...>>` rate limiters.
#[derive(Clone)]
pub struct HttpResilience {
    rate_limiters: Cache<String, Arc<DefaultDirectRateLimiter>>,
    response_cache: Cache<String, String>,
    circuit_breakers: Cache<String, CircuitBreakerState>,
    circuit_failure_threshold: u32,
    circuit_open_duration: Duration,
    retry_min_delay: Duration,
    retry_max_delay: Duration,
    retry_max_times: usize,
}

impl Default for HttpResilience {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpResilience {
    pub fn new() -> Self {
        Self::with_config(
            Duration::from_secs(300),
            Duration::from_millis(250),
            Duration::from_secs(4),
            3,
        )
    }

    pub fn with_retry_delays(
        retry_min_delay: Duration,
        retry_max_delay: Duration,
        retry_max_times: usize,
    ) -> Self {
        Self::with_config(
            Duration::from_secs(300),
            retry_min_delay,
            retry_max_delay,
            retry_max_times,
        )
    }

    pub fn with_config(
        cache_ttl: Duration,
        retry_min_delay: Duration,
        retry_max_delay: Duration,
        retry_max_times: usize,
    ) -> Self {
        let rate_limiters = Cache::builder()
            .max_capacity(2048)
            .time_to_idle(Duration::from_secs(1800))
            .build();
        let response_cache = Cache::builder()
            .max_capacity(MAX_RESPONSE_CACHE_BYTES)
            .weigher(|k: &String, v: &String| -> u32 {
                k.len().saturating_add(v.len()).clamp(1, u32::MAX as usize) as u32
            })
            .time_to_live(cache_ttl)
            .build();
        let circuit_breakers = Cache::builder()
            .max_capacity(1024)
            .time_to_idle(Duration::from_secs(600))
            .build();
        Self {
            rate_limiters,
            response_cache,
            circuit_breakers,
            circuit_failure_threshold: DEFAULT_CIRCUIT_FAILURE_THRESHOLD,
            circuit_open_duration: Duration::from_secs(DEFAULT_CIRCUIT_OPEN_SECS),
            retry_min_delay,
            retry_max_delay,
            retry_max_times,
        }
    }

    /// Customize per-origin circuit breaker thresholds (useful for tests).
    pub fn with_circuit_breaker(
        mut self,
        failure_threshold: u32,
        open_duration: Duration,
    ) -> Self {
        self.circuit_failure_threshold = failure_threshold.max(1);
        self.circuit_open_duration = open_duration;
        self
    }

    /// Check whether the circuit breaker for `origin` currently allows a request.
    /// When `open_until` has elapsed, allows a half-open probe request through.
    pub async fn check_circuit(&self, origin: &str) -> anyhow::Result<()> {
        if let Some(state) = self.circuit_breakers.get(origin).await
            && let Some(until) = state.open_until
        {
            let now = Instant::now();
            if now < until {
                return Err(CircuitBreakerOpenError {
                    origin: origin.to_string(),
                    remaining: until.saturating_duration_since(now),
                }
                .into());
            }
        }
        Ok(())
    }

    /// Record a successful response for `origin`, closing/resetting any open or degraded circuit.
    pub async fn record_circuit_success(&self, origin: &str) {
        self.circuit_breakers.invalidate(origin).await;
    }

    /// Record a 5xx/network failure for `origin`, opening the circuit once consecutive failures
    /// reach `circuit_failure_threshold` (or immediately re-opening on a failed half-open probe).
    pub async fn record_circuit_failure(&self, origin: &str) {
        let threshold = self.circuit_failure_threshold;
        let open_dur = self.circuit_open_duration;
        let _ = self
            .circuit_breakers
            .entry(origin.to_string())
            .and_compute_with(|maybe_entry| async move {
                let now = Instant::now();
                let next_failures = maybe_entry
                    .map(|e| e.into_value().consecutive_failures.saturating_add(1))
                    .unwrap_or(1);
                let open_until = if next_failures >= threshold {
                    Some(now + open_dur)
                } else {
                    None
                };
                Op::Put(CircuitBreakerState {
                    consecutive_failures: next_failures,
                    open_until,
                })
            })
            .await;
    }

    /// Non-blocking per-minute quota check (e.g., indexer API limits).
    pub async fn check_rate_limit(&self, key: &str, max_per_min: u32) -> anyhow::Result<()> {
        if max_per_min == 0 {
            return Ok(());
        }
        let Some(quota_n) = NonZeroU32::new(max_per_min) else {
            return Ok(());
        };
        let cache_key = format!("rpm:{max_per_min}:{key}");
        let limiter = self
            .rate_limiters
            .get_with(cache_key, async move {
                Arc::new(RateLimiter::direct(Quota::per_minute(quota_n)))
            })
            .await;

        if limiter.check().is_err() {
            bail!("Rate limit reached ({max_per_min} queries/min)");
        }
        Ok(())
    }

    /// Async token-bucket pacing (waits until one permit is available).
    pub async fn acquire_rate_limit(&self, key: &str, max_per_sec: u32) {
        let Some(quota_n) = NonZeroU32::new(max_per_sec.max(1)) else {
            return;
        };
        let cache_key = format!("rps:{max_per_sec}:{key}");
        let limiter = self
            .rate_limiters
            .get_with(cache_key, async move {
                Arc::new(RateLimiter::direct(Quota::per_second(quota_n)))
            })
            .await;
        limiter.until_ready().await;
    }

    pub async fn get_cached(&self, key: &str) -> Option<String> {
        self.response_cache.get(key).await
    }

    pub async fn put_cached(&self, key: String, value: String) {
        self.response_cache.insert(key, value).await;
    }

    /// Retry an idempotent async operation with exponential backoff when it fails with
    /// [`TransientError::Transient`]. Do not wrap non-idempotent POST mutations unless safe.
    pub async fn retry_transient<F, Fut, T, E>(&self, op: F) -> Result<T, E>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, TransientError<E>>>,
    {
        let backoff = ExponentialBuilder::default()
            .with_min_delay(self.retry_min_delay)
            .with_max_delay(self.retry_max_delay)
            .with_max_times(self.retry_max_times)
            .with_jitter();

        op.retry(backoff)
            .when(TransientError::is_transient)
            .await
            .map_err(TransientError::into_inner)
    }

    /// Execute an HTTP request with bounded retry on HTTP 429 (`Retry-After`), transient 5xx/408,
    /// and non-SSRF transport errors, dropping intermediate responses before sleeping so sockets
    /// are returned to the pool immediately.
    pub async fn send_with_retry<F>(
        &self,
        provider_label: &str,
        make_req: F,
    ) -> anyhow::Result<reqwest::Response>
    where
        F: FnMut() -> reqwest::RequestBuilder,
    {
        match self
            .send_with_retry_gated(
                provider_label,
                || async { Ok::<(), std::convert::Infallible>(()) },
                make_req,
            )
            .await
        {
            Ok(res) => Ok(res),
            Err(GatedRetryError::Http(err)) => Err(err),
            Err(GatedRetryError::Gate(infallible)) => match infallible {},
        }
    }

    /// Execute an HTTP request with a pre-attempt async gate (e.g. per-indexer RPM quota check)
    /// charged before every attempt including retries.
    pub async fn send_with_retry_gated<F, G, Fut, E>(
        &self,
        provider_label: &str,
        mut gate: G,
        mut make_req: F,
    ) -> std::result::Result<reqwest::Response, GatedRetryError<E>>
    where
        F: FnMut() -> reqwest::RequestBuilder,
        G: FnMut() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<(), E>>,
    {
        let total_attempts = self.retry_max_times.saturating_add(1);
        let inline_cap = self.retry_max_delay.max(Duration::from_secs(5));
        for attempt in 0..total_attempts {
            let (client, req_res) = make_req().build_split();
            let req = match req_res {
                Ok(r) => r,
                Err(err) => {
                    let clean = err.without_url();
                    return Err(GatedRetryError::Http(
                        anyhow::Error::new(clean)
                            .context(format!("{provider_label} failed building HTTP request")),
                    ));
                }
            };
            let origin = {
                let serialized = req.url().origin().ascii_serialization();
                if serialized == "null" {
                    provider_label.to_string()
                } else {
                    format!("{provider_label}:{serialized}")
                }
            };

            if let Err(cb_err) = self.check_circuit(&origin).await {
                tracing::warn!(
                    provider = provider_label,
                    origin = %origin,
                    error = %cb_err,
                    "circuit breaker open; failing fast"
                );
                return Err(GatedRetryError::Http(cb_err));
            }

            if let Err(err) = gate().await {
                return Err(GatedRetryError::Gate(err));
            }

            match client.execute(req).await {
                Ok(res) => {
                    let status = res.status();
                    if status.is_server_error() {
                        self.record_circuit_failure(&origin).await;
                    } else if status != StatusCode::TOO_MANY_REQUESTS {
                        self.record_circuit_success(&origin).await;
                    }

                    let respects_retry_after = matches!(
                        status,
                        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
                    );
                    if respects_retry_after
                        && parse_retry_after(res.headers()).is_some_and(|w| w > inline_cap)
                    {
                        tracing::debug!(
                            provider = provider_label,
                            status = status.as_u16(),
                            "upstream Retry-After exceeds inline retry cap; returning immediately"
                        );
                        return Ok(res);
                    }
                    if is_transient_status(status) && attempt + 1 < total_attempts {
                        if status.is_server_error()
                            && self.check_circuit(&origin).await.is_err()
                        {
                            return Ok(res);
                        }
                        let exp_wait = self.backoff_delay(attempt);
                        let wait = if respects_retry_after {
                            parse_retry_after(res.headers())
                                .unwrap_or(exp_wait)
                                .clamp(
                                    self.retry_min_delay.min(Duration::from_secs(1)),
                                    inline_cap,
                                )
                        } else {
                            exp_wait
                        };
                        tracing::warn!(
                            provider = provider_label,
                            status = status.as_u16(),
                            attempt = attempt + 1,
                            wait_ms = wait.as_millis() as u64,
                            "upstream transient HTTP status; backing off"
                        );
                        // Drop response immediately so the HTTP connection is released before sleeping.
                        drop(res);
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    return Ok(res);
                }
                Err(err) => {
                    let clean = err.without_url();
                    if is_ssrf_blocked_error(&clean) {
                        return Err(GatedRetryError::Http(
                            anyhow::Error::new(clean)
                                .context("Blocked outbound request targeting restricted address"),
                        ));
                    }
                    self.record_circuit_failure(&origin).await;
                    if attempt + 1 >= total_attempts || self.check_circuit(&origin).await.is_err() {
                        return Err(GatedRetryError::Http(
                            anyhow::Error::new(clean)
                                .context(format!("{provider_label} HTTP request failed")),
                        ));
                    }
                    let wait = self.backoff_delay(attempt);
                    tracing::warn!(
                        provider = provider_label,
                        attempt = attempt + 1,
                        wait_ms = wait.as_millis() as u64,
                        error = %clean,
                        "upstream transport error; retrying"
                    );
                    tokio::time::sleep(wait).await;
                }
            }
        }
        unreachable!("send_with_retry_gated loop returns on final attempt")
    }

    fn backoff_delay(&self, attempt: usize) -> Duration {
        let shift = attempt.min(10) as u32;
        let base = self
            .retry_min_delay
            .checked_mul(1u32 << shift)
            .unwrap_or(self.retry_max_delay)
            .clamp(self.retry_min_delay, self.retry_max_delay);
        // Add 0..=25% randomized jitter to prevent thundering-herd retry spikes.
        let base_ms = base.as_millis() as u64;
        if base_ms < 4 {
            return base;
        }
        let rand_byte = u64::from(uuid::Uuid::new_v4().as_bytes()[0]);
        let jitter_ms = (base_ms / 4).saturating_mul(rand_byte) / 255;
        Duration::from_millis(base_ms.saturating_add(jitter_ms)).min(self.retry_max_delay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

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
    async fn circuit_breaker_opens_fails_fast_and_recovers_after_half_open_probe() {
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

        // 5th consecutive failure opens the circuit.
        resilience.record_circuit_failure(origin).await;
        let open_err = resilience
            .check_circuit(origin)
            .await
            .expect_err("circuit must open on 5th consecutive failure");
        assert!(open_err.downcast_ref::<CircuitBreakerOpenError>().is_some());

        // Wait past open_duration -> half-open probe is permitted.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            resilience.check_circuit(origin).await.is_ok(),
            "half-open probe should be permitted after open_duration"
        );

        // Failed half-open probe re-opens circuit immediately.
        resilience.record_circuit_failure(origin).await;
        assert!(
            resilience.check_circuit(origin).await.is_err(),
            "failed half-open probe must re-open circuit"
        );

        // Wait again, then successful probe closes circuit.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(resilience.check_circuit(origin).await.is_ok());
        resilience.record_circuit_success(origin).await;
        assert!(resilience.check_circuit(origin).await.is_ok());
        // Fresh failure count starts from 1 again.
        resilience.record_circuit_failure(origin).await;
        assert!(resilience.check_circuit(origin).await.is_ok());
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

        // Trip the circuit breaker for `tmdb_relay` on the shared relay origin.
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

        // `tvdb_relay` sharing the exact same origin must remain closed and succeed.
        let resp = resilience
            .send_with_retry("tvdb_relay", || client.get(&tvdb_url))
            .await
            .expect("tvdb_relay circuit must stay isolated from tmdb_relay");
        assert_eq!(resp.status(), StatusCode::OK);
    }
}

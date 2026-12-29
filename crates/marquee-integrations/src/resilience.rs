//! Outbound HTTP rate limiting, exponential-backoff retries, and per-origin circuit breakers.
//!
//! Owns `HttpResilience`, `ClassifiedHttpError`, `GatedRetryError`, `CircuitBreakerOpenError`,
//! and `Retry-After` parsing. Does *not* build `reqwest::Client` instances or enforce DNS SSRF
//! rules (`http::client`, `http::ssrf`).
//! Invariants: instance-owned state (zero globals), atomic single-probe half-open circuit breaker,
//! never retries permanent 4xx, SSRF blocks, or non-idempotent POST/PATCH mutations unless opted in.

use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::bail;
use chrono::{DateTime, Utc};
use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use moka::future::Cache;
use moka::ops::compute::{CompResult, Op};
use reqwest::{Method, StatusCode, header::HeaderMap};
use tokio_util::sync::CancellationToken;

use crate::http::is_ssrf_blocked_error;

const MAX_RETRY_AFTER_SECS: u64 = 60;
const MAX_OUTBOX_RETRY_AFTER_SECS: u64 = 1800;
const DEFAULT_CIRCUIT_FAILURE_THRESHOLD: u32 = 5;
const DEFAULT_CIRCUIT_OPEN_SECS: u64 = 30;
const HALF_OPEN_PROBE_LEASE_SECS: u64 = 30;

#[derive(Debug)]
pub enum GatedRetryError<E> {
    Gate(E),
    Http(anyhow::Error),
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

/// Error returned when an origin's per-origin circuit breaker is open (or a half-open probe is in flight).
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
enum CircuitBreakerState {
    Closed { consecutive_failures: u32 },
    Open { open_until: Instant },
    HalfOpen { probe_lease_until: Instant },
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
/// bounded to `max_secs`.
fn parse_rate_limit_retry_after_bounded(headers: &HeaderMap, max_secs: u64) -> Option<Duration> {
    if let Some(d) = parse_retry_after_bounded(headers, max_secs) {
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
        let clamped = secs_f.min(max_secs as f64);
        return Some(Duration::from_secs_f64(clamped));
    }
    None
}

/// Extract a rate-limit retry delay from `Retry-After` or `X-RateLimit-Reset-After` (e.g. Discord),
/// bounded to 30 minutes for outbox/background retry scheduling.
pub fn parse_rate_limit_retry_after(headers: &HeaderMap) -> Option<Duration> {
    parse_rate_limit_retry_after_bounded(headers, MAX_OUTBOX_RETRY_AFTER_SECS)
}

/// Instance-owned outbound rate limiting, single-probe half-open circuit breakers, and jittered
/// exponential backoff.
#[derive(Clone)]
pub struct HttpResilience {
    rate_limiters: Cache<String, Arc<DefaultDirectRateLimiter>>,
    circuit_breakers: Cache<String, CircuitBreakerState>,
    circuit_failure_threshold: u32,
    circuit_open_duration: Duration,
    half_open_probe_lease: Duration,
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
        Self::with_retry_delays(Duration::from_millis(250), Duration::from_secs(4), 3)
    }

    pub fn with_retry_delays(
        retry_min_delay: Duration,
        retry_max_delay: Duration,
        retry_max_times: usize,
    ) -> Self {
        let retry_max_delay = retry_max_delay.max(retry_min_delay);
        let rate_limiters = Cache::builder()
            .max_capacity(2048)
            .time_to_idle(Duration::from_secs(1800))
            .build();
        let circuit_breakers = Cache::builder()
            .max_capacity(1024)
            .time_to_idle(Duration::from_secs(600))
            .build();
        Self {
            rate_limiters,
            circuit_breakers,
            circuit_failure_threshold: DEFAULT_CIRCUIT_FAILURE_THRESHOLD,
            circuit_open_duration: Duration::from_secs(DEFAULT_CIRCUIT_OPEN_SECS),
            half_open_probe_lease: Duration::from_secs(HALF_OPEN_PROBE_LEASE_SECS),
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
        self.half_open_probe_lease = open_duration.max(Duration::from_secs(1)).min(Duration::from_secs(HALF_OPEN_PROBE_LEASE_SECS));
        self
    }

    /// Non-mutating check whether `origin`'s circuit breaker is open or has an active probe lease.
    async fn check_circuit_open_peek(&self, origin: &str) -> anyhow::Result<()> {
        let now = Instant::now();
        match self.circuit_breakers.get(origin).await {
            Some(CircuitBreakerState::Open { open_until }) if now < open_until => {
                Err(CircuitBreakerOpenError {
                    origin: origin.to_string(),
                    remaining: open_until.saturating_duration_since(now),
                }
                .into())
            }
            Some(CircuitBreakerState::HalfOpen { probe_lease_until })
                if now < probe_lease_until =>
            {
                Err(CircuitBreakerOpenError {
                    origin: origin.to_string(),
                    remaining: probe_lease_until.saturating_duration_since(now),
                }
                .into())
            }
            _ => Ok(()),
        }
    }

    /// Check whether the circuit breaker for `origin` currently allows a request.
    ///
    /// Atomically transitions `Open -> HalfOpen` when `open_until` expires, admitting exactly
    /// **one** probe request for `half_open_probe_lease` while concurrent peers fail fast with
    /// [`CircuitBreakerOpenError`].
    pub async fn check_circuit(&self, origin: &str) -> anyhow::Result<()> {
        self.try_claim_circuit_attempt(origin).await.map(|_| ())
    }

    /// Same atomic check as [`Self::check_circuit`], returning `Some(probe_lease_until)` when
    /// this caller claimed a `HalfOpen` probe lease so it can release or resolve *only its own*
    /// lease on cancellation/429/SSRF without stomping a newer probe.
    async fn try_claim_circuit_attempt(&self, origin: &str) -> anyhow::Result<Option<Instant>> {
        let now = Instant::now();
        let lease = self.half_open_probe_lease;
        let res = self
            .circuit_breakers
            .entry(origin.to_string())
            .and_compute_with(|maybe_entry| async move {
                match maybe_entry.map(|e| e.into_value()) {
                    None => Op::Nop,
                    Some(CircuitBreakerState::Closed { .. }) => Op::Nop,
                    Some(CircuitBreakerState::Open { open_until }) if now >= open_until => {
                        Op::Put(CircuitBreakerState::HalfOpen {
                            probe_lease_until: now + lease,
                        })
                    }
                    Some(CircuitBreakerState::HalfOpen { probe_lease_until })
                        if now >= probe_lease_until =>
                    {
                        Op::Put(CircuitBreakerState::HalfOpen {
                            probe_lease_until: now + lease,
                        })
                    }
                    Some(CircuitBreakerState::Open { .. })
                    | Some(CircuitBreakerState::HalfOpen { .. }) => Op::Nop,
                }
            })
            .await;

        match res {
            CompResult::Unchanged(entry) => match entry.into_value() {
                CircuitBreakerState::Open { open_until } => Err(CircuitBreakerOpenError {
                    origin: origin.to_string(),
                    remaining: open_until.saturating_duration_since(now),
                }
                .into()),
                CircuitBreakerState::HalfOpen { probe_lease_until } => {
                    Err(CircuitBreakerOpenError {
                        origin: origin.to_string(),
                        remaining: probe_lease_until.saturating_duration_since(now),
                    }
                    .into())
                }
                CircuitBreakerState::Closed { .. } => Ok(None),
            },
            CompResult::ReplacedWith(entry) => match entry.into_value() {
                CircuitBreakerState::HalfOpen { probe_lease_until } => Ok(Some(probe_lease_until)),
                _ => Ok(None),
            },
            CompResult::Inserted(_) | CompResult::StillNone(_) | CompResult::Removed(_) => Ok(None),
        }
    }

    /// Close a `HalfOpen` circuit only if it still holds `claimed_lease`, without disturbing
    /// `Closed` consecutive-failure counts or a newer probe's lease.
    async fn close_circuit_if_half_open(&self, origin: &str, claimed_lease: Instant) {
        let _ = self
            .circuit_breakers
            .entry(origin.to_string())
            .and_compute_with(|maybe_entry| async move {
                match maybe_entry.map(|e| e.into_value()) {
                    Some(CircuitBreakerState::HalfOpen { probe_lease_until })
                        if probe_lease_until == claimed_lease =>
                    {
                        Op::Remove
                    }
                    _ => Op::Nop,
                }
            })
            .await;
    }

    /// Release an aborted/cancelled/SSRF-blocked `HalfOpen` probe lease immediately only if it
    /// still matches `claimed_lease`, so peers do not stall and newer probes are never stomped.
    async fn release_half_open_probe(&self, origin: &str, claimed_lease: Instant) {
        let _ = self
            .circuit_breakers
            .entry(origin.to_string())
            .and_compute_with(|maybe_entry| async move {
                match maybe_entry.map(|e| e.into_value()) {
                    Some(CircuitBreakerState::HalfOpen { probe_lease_until })
                        if probe_lease_until == claimed_lease =>
                    {
                        Op::Put(CircuitBreakerState::Open {
                            open_until: Instant::now(),
                        })
                    }
                    _ => Op::Nop,
                }
            })
            .await;
    }

    /// Record a successful response for `origin`, closing/resetting any open or degraded circuit.
    pub async fn record_circuit_success(&self, origin: &str) {
        self.circuit_breakers.invalidate(origin).await;
    }

    /// Record a failure for `origin`, opening the circuit once consecutive failures reach
    /// `circuit_failure_threshold` (or immediately re-opening on a failed half-open probe).
    pub async fn record_circuit_failure(&self, origin: &str) {
        let threshold = self.circuit_failure_threshold;
        let open_dur = self.circuit_open_duration;
        let _ = self
            .circuit_breakers
            .entry(origin.to_string())
            .and_compute_with(|maybe_entry| async move {
                let now = Instant::now();
                let next = match maybe_entry.map(|e| e.into_value()) {
                    Some(CircuitBreakerState::HalfOpen { .. })
                    | Some(CircuitBreakerState::Open { .. }) => CircuitBreakerState::Open {
                        open_until: now + open_dur,
                    },
                    Some(CircuitBreakerState::Closed {
                        consecutive_failures,
                    }) => {
                        let next_failures = consecutive_failures.saturating_add(1);
                        if next_failures >= threshold {
                            CircuitBreakerState::Open {
                                open_until: now + open_dur,
                            }
                        } else {
                            CircuitBreakerState::Closed {
                                consecutive_failures: next_failures,
                            }
                        }
                    }
                    None => {
                        if threshold <= 1 {
                            CircuitBreakerState::Open {
                                open_until: now + open_dur,
                            }
                        } else {
                            CircuitBreakerState::Closed {
                                consecutive_failures: 1,
                            }
                        }
                    }
                };
                Op::Put(next)
            })
            .await;
    }

    /// Non-blocking per-minute quota check (e.g., indexer API limits). Passing `0` disables limiting.
    pub async fn check_rate_limit(&self, key: &str, max_per_min: u32) -> anyhow::Result<()> {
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

    /// Async token-bucket pacing (waits until one permit is available). Passing `0` disables limiting.
    pub async fn acquire_rate_limit(&self, key: &str, max_per_sec: u32) {
        let _ = self.acquire_rate_limit_cancellable(key, max_per_sec, None).await;
    }

    /// Async token-bucket pacing honoring an optional [`CancellationToken`]. Returns `false` if cancelled.
    pub async fn acquire_rate_limit_cancellable(
        &self,
        key: &str,
        max_per_sec: u32,
        cancel: Option<&CancellationToken>,
    ) -> bool {
        let Some(quota_n) = NonZeroU32::new(max_per_sec) else {
            return true;
        };
        let cache_key = format!("rps:{max_per_sec}:{key}");
        let limiter = self
            .rate_limiters
            .get_with(cache_key, async move {
                Arc::new(RateLimiter::direct(Quota::per_second(quota_n)))
            })
            .await;
        match cancel {
            Some(tok) => tokio::select! {
                _ = tok.cancelled() => false,
                _ = limiter.until_ready() => true,
            },
            None => {
                limiter.until_ready().await;
                true
            }
        }
    }

    /// Execute a safe/idempotent HTTP request with bounded retry on HTTP 429 (`Retry-After` /
    /// `X-RateLimit-Reset-After`), transient 5xx/408, and non-SSRF transport errors.
    /// Non-safe methods (`POST`/`PATCH`) are executed once without auto-retry.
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
    /// charged before every attempt including retries. Non-safe methods (`POST`/`PATCH`) are
    /// executed once unless callers use [`Self::send_with_retry_gated_idempotent`].
    pub async fn send_with_retry_gated<F, G, Fut, E>(
        &self,
        provider_label: &str,
        gate: G,
        make_req: F,
    ) -> std::result::Result<reqwest::Response, GatedRetryError<E>>
    where
        F: FnMut() -> reqwest::RequestBuilder,
        G: FnMut() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<(), E>>,
    {
        self.send_with_retry_gated_inner(provider_label, gate, make_req, false, None)
            .await
    }

    /// Variant of [`Self::send_with_retry_gated`] for read-only/idempotent `POST` APIs (e.g.
    /// GraphQL queries or stateless token logins).
    pub async fn send_with_retry_gated_idempotent<F, G, Fut, E>(
        &self,
        provider_label: &str,
        gate: G,
        make_req: F,
    ) -> std::result::Result<reqwest::Response, GatedRetryError<E>>
    where
        F: FnMut() -> reqwest::RequestBuilder,
        G: FnMut() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<(), E>>,
    {
        self.send_with_retry_gated_inner(provider_label, gate, make_req, true, None)
            .await
    }

    /// Variant of [`Self::send_with_retry_gated`] honoring an optional [`CancellationToken`]
    /// during backoff sleeps.
    pub async fn send_with_retry_gated_cancellable<F, G, Fut, E>(
        &self,
        provider_label: &str,
        gate: G,
        make_req: F,
        cancel: Option<&CancellationToken>,
    ) -> std::result::Result<reqwest::Response, GatedRetryError<E>>
    where
        F: FnMut() -> reqwest::RequestBuilder,
        G: FnMut() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<(), E>>,
    {
        self.send_with_retry_gated_inner(provider_label, gate, make_req, false, cancel)
            .await
    }

    async fn send_with_retry_gated_inner<F, G, Fut, E>(
        &self,
        provider_label: &str,
        mut gate: G,
        mut make_req: F,
        allow_idempotent_post: bool,
        cancel: Option<&CancellationToken>,
    ) -> std::result::Result<reqwest::Response, GatedRetryError<E>>
    where
        F: FnMut() -> reqwest::RequestBuilder,
        G: FnMut() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<(), E>>,
    {
        let total_attempts = self.retry_max_times.saturating_add(1);
        let inline_cap = self.retry_max_delay.max(Duration::from_secs(5));
        let retry_after_cap = inline_cap.as_secs().max(MAX_RETRY_AFTER_SECS);
        for attempt in 0..total_attempts {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(GatedRetryError::Http(anyhow::anyhow!(
                    "{provider_label} HTTP request cancelled"
                )));
            }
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
            let method_retryable = allow_idempotent_post
                || req.method().is_safe()
                || matches!(*req.method(), Method::PUT | Method::DELETE);
            let origin = {
                let serialized = req.url().origin().ascii_serialization();
                if serialized == "null" {
                    provider_label.to_string()
                } else {
                    format!("{provider_label}:{serialized}")
                }
            };

            if let Err(cb_err) = self.check_circuit_open_peek(&origin).await {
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
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(GatedRetryError::Http(anyhow::anyhow!(
                    "{provider_label} HTTP request cancelled"
                )));
            }

            let claimed_half_open = match self.try_claim_circuit_attempt(&origin).await {
                Ok(claimed) => claimed,
                Err(cb_err) => {
                    tracing::warn!(
                        provider = provider_label,
                        origin = %origin,
                        error = %cb_err,
                        "circuit breaker open; failing fast"
                    );
                    return Err(GatedRetryError::Http(cb_err));
                }
            };

            let send_res = match cancel {
                Some(tok) => tokio::select! {
                    _ = tok.cancelled() => {
                        if let Some(lease) = claimed_half_open {
                            self.release_half_open_probe(&origin, lease).await;
                        }
                        return Err(GatedRetryError::Http(anyhow::anyhow!(
                            "{provider_label} HTTP request cancelled"
                        )));
                    }
                    res = client.execute(req) => res,
                },
                None => client.execute(req).await,
            };

            match send_res {
                Ok(res) => {
                    let status = res.status();
                    if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
                        self.record_circuit_failure(&origin).await;
                    } else if status == StatusCode::TOO_MANY_REQUESTS {
                        if let Some(lease) = claimed_half_open {
                            self.close_circuit_if_half_open(&origin, lease).await;
                        }
                    } else {
                        self.record_circuit_success(&origin).await;
                    }

                    let respects_retry_after = matches!(
                        status,
                        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
                    );
                    let parsed_retry_after = respects_retry_after
                        .then(|| parse_rate_limit_retry_after_bounded(res.headers(), retry_after_cap))
                        .flatten();
                    if parsed_retry_after.is_some_and(|w| w > inline_cap) {
                        tracing::debug!(
                            provider = provider_label,
                            status = status.as_u16(),
                            "upstream Retry-After exceeds inline retry cap; returning immediately"
                        );
                        return Ok(res);
                    }
                    if method_retryable
                        && is_transient_status(status)
                        && attempt + 1 < total_attempts
                    {
                        if (status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT)
                            && self.circuit_is_open(&origin).await
                        {
                            return Ok(res);
                        }
                        let exp_wait = self.backoff_delay(attempt);
                        let wait = if respects_retry_after {
                            parsed_retry_after.unwrap_or(exp_wait).clamp(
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
                        drop(res);
                        if !sleep_cancellable(wait, cancel).await {
                            return Err(GatedRetryError::Http(anyhow::anyhow!(
                                "{provider_label} HTTP retry cancelled"
                            )));
                        }
                        continue;
                    }
                    return Ok(res);
                }
                Err(err) => {
                    let clean = err.without_url();
                    if is_ssrf_blocked_error(&clean) {
                        if let Some(lease) = claimed_half_open {
                            self.release_half_open_probe(&origin, lease).await;
                        }
                        return Err(GatedRetryError::Http(
                            anyhow::Error::new(clean)
                                .context("Blocked outbound request targeting restricted address"),
                        ));
                    }
                    self.record_circuit_failure(&origin).await;
                    if !method_retryable
                        || attempt + 1 >= total_attempts
                        || self.circuit_is_open(&origin).await
                    {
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
                    if !sleep_cancellable(wait, cancel).await {
                        return Err(GatedRetryError::Http(anyhow::anyhow!(
                            "{provider_label} HTTP retry cancelled"
                        )));
                    }
                }
            }
        }
        unreachable!("send_with_retry_gated loop returns on final attempt")
    }

    /// Non-mutating check used internally after recording a failure so we don't consume a
    /// half-open probe lease inside the same retry loop.
    async fn circuit_is_open(&self, origin: &str) -> bool {
        matches!(
            self.circuit_breakers.get(origin).await,
            Some(CircuitBreakerState::Open { .. }) | Some(CircuitBreakerState::HalfOpen { .. })
        )
    }

    fn backoff_delay(&self, attempt: usize) -> Duration {
        let shift = attempt.min(10) as u32;
        let base = self
            .retry_min_delay
            .checked_mul(1u32 << shift)
            .unwrap_or(self.retry_max_delay)
            .clamp(self.retry_min_delay, self.retry_max_delay);
        let base_ms = base.as_millis() as u64;
        if base_ms < 4 {
            return base;
        }
        let rand_byte = u64::from(uuid::Uuid::new_v4().as_bytes()[0]);
        let jitter_ms = (base_ms / 4).saturating_mul(rand_byte) / 255;
        Duration::from_millis(base_ms.saturating_add(jitter_ms)).min(self.retry_max_delay)
    }
}

async fn sleep_cancellable(wait: Duration, cancel: Option<&CancellationToken>) -> bool {
    match cancel {
        Some(tok) => tokio::select! {
            _ = tok.cancelled() => false,
            _ = tokio::time::sleep(wait) => true,
        },
        None => {
            tokio::time::sleep(wait).await;
            true
        }
    }
}

#[cfg(test)]
#[path = "resilience_tests.rs"]
mod tests;

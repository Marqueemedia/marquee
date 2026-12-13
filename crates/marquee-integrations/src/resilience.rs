use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use anyhow::bail;
use backon::{ExponentialBuilder, Retryable};
use chrono::{DateTime, Utc};
use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use moka::future::Cache;
use reqwest::{StatusCode, header::HeaderMap};

use crate::http::is_ssrf_blocked_error;

const MAX_RESPONSE_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RETRY_AFTER_SECS: u64 = 60;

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

/// Extract a bounded `Retry-After` duration (integer/decimal seconds or RFC 2822 HTTP-date).
pub fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)));
    }
    if let Ok(secs_f) = raw.parse::<f64>()
        && secs_f.is_finite()
        && secs_f >= 0.0
    {
        let clamped = secs_f.min(MAX_RETRY_AFTER_SECS as f64);
        return Some(Duration::from_secs_f64(clamped));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(raw) {
        let delta = dt.with_timezone(&Utc) - Utc::now();
        let secs = delta.num_seconds().clamp(0, MAX_RETRY_AFTER_SECS as i64) as u64;
        return Some(Duration::from_secs(secs));
    }
    None
}

/// Instance-owned outbound rate limiting, exponential backoff, and short-lived response caching.
///
/// Replaces v1's process-global `OnceLock<Mutex<...>>` rate limiters.
#[derive(Clone)]
pub struct HttpResilience {
    rate_limiters: Cache<String, Arc<DefaultDirectRateLimiter>>,
    response_cache: Cache<String, String>,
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
        Self {
            rate_limiters,
            response_cache,
            retry_min_delay,
            retry_max_delay,
            retry_max_times,
        }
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
            if let Err(err) = gate().await {
                return Err(GatedRetryError::Gate(err));
            }
            match make_req().send().await {
                Ok(res) => {
                    let status = res.status();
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
                    if attempt + 1 >= total_attempts {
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
        let scaled = self
            .retry_min_delay
            .checked_mul(1u32 << shift)
            .unwrap_or(self.retry_max_delay);
        scaled.clamp(self.retry_min_delay, self.retry_max_delay)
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
}

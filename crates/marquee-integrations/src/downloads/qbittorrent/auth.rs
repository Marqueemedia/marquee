//! qBittorrent WebUI session authentication, single-flight login lock, and hash validation.
//!
//! Owns `QbitAuth`, `authenticate`, `send_authed`, `send_authed_read`,
//! `send_authed_preserve_business_403`, and `validate_qbit_hash`.
//! Does *not* own torrent queue/add/relocate/limit operations (`qbittorrent::mod`).
//! Invariants: serializes logins under `HttpClientFactory::session_lock` to prevent concurrent
//! IP bans; rejects empty `SID=` / `QBT_SID_<port>=` cookies; attaches `Referer` on cookie/no-auth
//! requests for CSRF-protected instances; retries read-only calls once on transient non-timeout
//! transport drops (never on mutations); skips cookie eviction on business `403` responses
//! (e.g. `setLocation` filesystem permission errors).

use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::header::{COOKIE, REFERER, SET_COOKIE};

use crate::downloads::{ClientConnection, validate_torrent_hash};
use crate::http::{
    HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, cache_secret_digest, is_ssrf_blocked_error,
    read_limited_text, redact_url_secrets,
};

#[derive(Clone)]
pub(super) enum QbitAuth {
    None,
    Cookie(String),
    Bearer(String),
}

pub(super) fn clean_base(conn: &ClientConnection) -> &str {
    conn.base_url.trim().trim_end_matches('/')
}

pub(super) fn session_cache_key(conn: &ClientConnection) -> String {
    let base = clean_base(conn);
    let user = conn.username.as_deref().unwrap_or("").trim();
    let digest = cache_secret_digest(conn.secret.as_deref().unwrap_or(""));
    format!("qbit:{base}:{user}:{digest}")
}

pub(super) fn apply_auth(req: reqwest::RequestBuilder, auth: &QbitAuth) -> reqwest::RequestBuilder {
    match auth {
        QbitAuth::None => req,
        QbitAuth::Cookie(c) => req.header(COOKIE, c),
        QbitAuth::Bearer(key) => req.bearer_auth(key),
    }
}

fn attach_csrf_referer(
    req: reqwest::RequestBuilder,
    auth: &QbitAuth,
    conn: &ClientConnection,
) -> reqwest::RequestBuilder {
    match auth {
        QbitAuth::Bearer(_) => req,
        QbitAuth::None | QbitAuth::Cookie(_) => req.header(REFERER, clean_base(conn)),
    }
}

fn is_retryable_read_transport_error(err: &reqwest::Error) -> bool {
    !is_ssrf_blocked_error(err) && !err.is_builder() && !err.is_timeout()
}

fn is_stale_socket_login_error(err: &reqwest::Error) -> bool {
    !is_ssrf_blocked_error(err) && !err.is_builder() && !err.is_timeout() && !err.is_connect()
}

async fn send_once_read_retry<F>(
    auth: &QbitAuth,
    conn: &ClientConnection,
    build_req: &mut F,
) -> Result<reqwest::Response>
where
    F: FnMut(&QbitAuth) -> reqwest::RequestBuilder,
{
    match attach_csrf_referer(build_req(auth), auth, conn)
        .send()
        .await
    {
        Ok(res) => Ok(res),
        Err(err) if is_retryable_read_transport_error(&err) => {
            tracing::debug!(
                error = %err.without_url(),
                "qBittorrent read request failed with transient transport error; retrying once"
            );
            tokio::time::sleep(Duration::from_millis(150)).await;
            let res = attach_csrf_referer(build_req(auth), auth, conn)
                .send()
                .await
                .map_err(|e| e.without_url())?;
            Ok(res)
        }
        Err(err) => Err(err.without_url().into()),
    }
}

pub(super) fn validate_qbit_hash(external_id: &str) -> Result<String> {
    validate_torrent_hash(external_id, true, false)
        .map_err(|_| anyhow::anyhow!("Invalid qBittorrent torrent hash; 'all' and multi-hash delimiters are not allowed"))
}

pub(super) fn is_qbit_session_cookie(pair: &str) -> bool {
    let Some((raw_name, val)) = pair.split_once('=') else {
        return false;
    };
    if val.trim().is_empty() {
        return false;
    }
    let name = raw_name.trim();
    let stripped = name
        .strip_prefix("__Host-")
        .or_else(|| name.strip_prefix("__Secure-"))
        .unwrap_or(name);
    stripped == "SID"
        || stripped
            .strip_prefix("QBT_SID_")
            .is_some_and(|suffix| !suffix.is_empty())
}

pub(super) async fn authenticate(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    force_refresh: bool,
) -> Result<QbitAuth> {
    let username = conn.username.as_deref().unwrap_or("").trim();
    let secret = conn.secret.as_deref().unwrap_or("");
    if username.is_empty() && secret.trim().is_empty() {
        return Ok(QbitAuth::None);
    }
    if username.is_empty() {
        return Ok(QbitAuth::Bearer(secret.trim().to_string()));
    }

    let cache_key = session_cache_key(conn);
    if !force_refresh && let Some(cached) = factory.cached_session_get(&cache_key).await {
        return Ok(QbitAuth::Cookie(cached));
    }

    let lock = factory.session_lock(&cache_key).await;
    let _guard = lock.lock().await;
    if !force_refresh && let Some(cached) = factory.cached_session_get(&cache_key).await {
        return Ok(QbitAuth::Cookie(cached));
    }

    let base = clean_base(conn);
    let url = format!("{base}/api/v2/auth/login");
    let send_login = || {
        http.post(&url)
            .header(REFERER, base)
            .form(&[("username", username), ("password", secret)])
            .send()
    };
    let res = match send_login().await {
        Ok(res) => Ok(res),
        Err(e) if is_stale_socket_login_error(&e) => {
            tracing::debug!(
                error = %e.without_url(),
                "qBittorrent login hit stale socket error; retrying once"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
            send_login().await.map_err(|e| e.without_url())
        }
        Err(e) => Err(e.without_url()),
    }
    .with_context(|| {
        format!(
            "qBittorrent login request failed at {}",
            redact_url_secrets(&url)
        )
    })?;

    let status = res.status();
    if !status.is_success() {
        bail!("qBittorrent login returned HTTP {status}");
    }

    let cookie = res
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|s| s.split(';').next())
        .map(str::trim)
        .find(|pair| is_qbit_session_cookie(pair))
        .map(str::to_string);

    let body = read_limited_text(res, SMALL_MAX_RESPONSE_BYTES)
        .await
        .context("Failed to read qBittorrent login response")?;
    let body_trimmed = body.trim();
    if body_trimmed.eq_ignore_ascii_case("Fails.") {
        bail!("qBittorrent rejected credentials");
    }
    if cookie.is_none()
        && status != StatusCode::NO_CONTENT
        && !body_trimmed.eq_ignore_ascii_case("Ok.")
    {
        bail!("qBittorrent login returned unexpected response without session cookie");
    }

    Ok(match cookie {
        Some(c) => {
            factory.cached_session_put(cache_key, c.clone()).await;
            QbitAuth::Cookie(c)
        }
        None => QbitAuth::None,
    })
}

pub(super) async fn send_authed<F>(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    mut build_req: F,
) -> Result<(reqwest::Response, QbitAuth)>
where
    F: FnMut(&QbitAuth) -> reqwest::RequestBuilder,
{
    let auth = authenticate(http, factory, conn, false).await?;
    let res = attach_csrf_referer(build_req(&auth), &auth, conn)
        .send()
        .await
        .map_err(|e| e.without_url())?;
    if matches!(res.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        && let QbitAuth::Cookie(ref failed_cookie) = auth
    {
        let cache_key = session_cache_key(conn);
        let evicted = factory
            .cached_session_invalidate_if_matches(&cache_key, failed_cookie)
            .await;
        let fresh = authenticate(http, factory, conn, evicted).await?;
        let fresh = match fresh {
            QbitAuth::Cookie(ref c) if c == failed_cookie => {
                authenticate(http, factory, conn, true).await?
            }
            other => other,
        };
        let retry_res = attach_csrf_referer(build_req(&fresh), &fresh, conn)
            .send()
            .await
            .map_err(|e| e.without_url())?;
        return Ok((retry_res, fresh));
    }
    Ok((res, auth))
}

/// Variant of `send_authed` for safe/read-only qBittorrent endpoints that retries once on
/// transient non-timeout transport drops (such as closed keep-alive sockets).
pub(super) async fn send_authed_read<F>(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    mut build_req: F,
) -> Result<(reqwest::Response, QbitAuth)>
where
    F: FnMut(&QbitAuth) -> reqwest::RequestBuilder,
{
    let auth = authenticate(http, factory, conn, false).await?;
    let res = send_once_read_retry(&auth, conn, &mut build_req).await?;
    if matches!(res.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        && let QbitAuth::Cookie(ref failed_cookie) = auth
    {
        let cache_key = session_cache_key(conn);
        let evicted = factory
            .cached_session_invalidate_if_matches(&cache_key, failed_cookie)
            .await;
        let fresh = authenticate(http, factory, conn, evicted).await?;
        let fresh = match fresh {
            QbitAuth::Cookie(ref c) if c == failed_cookie => {
                authenticate(http, factory, conn, true).await?
            }
            other => other,
        };
        let retry_res = send_once_read_retry(&fresh, conn, &mut build_req).await?;
        return Ok((retry_res, fresh));
    }
    Ok((res, auth))
}

/// Variant of `send_authed` for endpoints such as `setLocation` where qBittorrent returns
/// `403 Forbidden` with a descriptive filesystem error body instead of an auth expiry (`Forbidden`).
pub(super) async fn send_authed_preserve_business_403<F>(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    mut build_req: F,
) -> Result<(reqwest::Response, Option<String>)>
where
    F: FnMut(&QbitAuth) -> reqwest::RequestBuilder,
{
    let auth = authenticate(http, factory, conn, false).await?;
    let res = attach_csrf_referer(build_req(&auth), &auth, conn)
        .send()
        .await
        .map_err(|e| e.without_url())?;
    if res.status() == StatusCode::FORBIDDEN {
        let body = read_limited_text(res, SMALL_MAX_RESPONSE_BYTES)
            .await
            .context("Failed to read qBittorrent 403 response")?;
        let trimmed = body.trim();
        let is_auth_expiry = trimmed.is_empty() || trimmed.eq_ignore_ascii_case("Forbidden");
        if is_auth_expiry && let QbitAuth::Cookie(ref failed_cookie) = auth {
            let cache_key = session_cache_key(conn);
            let evicted = factory
                .cached_session_invalidate_if_matches(&cache_key, failed_cookie)
                .await;
            let fresh = authenticate(http, factory, conn, evicted).await?;
            let retry_res = attach_csrf_referer(build_req(&fresh), &fresh, conn)
                .send()
                .await
                .map_err(|e| e.without_url())?;
            return Ok((retry_res, None));
        }
        bail!("qBittorrent rejected request (HTTP 403): {}", crate::http::redact_secrets_in_text(trimmed));
    }
    if res.status() == StatusCode::UNAUTHORIZED
        && let QbitAuth::Cookie(ref failed_cookie) = auth
    {
        let cache_key = session_cache_key(conn);
        let evicted = factory
            .cached_session_invalidate_if_matches(&cache_key, failed_cookie)
            .await;
        let fresh = authenticate(http, factory, conn, evicted).await?;
        let retry_res = attach_csrf_referer(build_req(&fresh), &fresh, conn)
            .send()
            .await
            .map_err(|e| e.without_url())?;
        return Ok((retry_res, None));
    }
    Ok((res, None))
}

//! Deluge Web JSON-RPC session login, daemon reconnect, and single-flight RPC transport.
//!
//! Owns `login`, `ensure_daemon_connected`, `rpc_call`, and `rpc_call_read` over `/json`.
//! Does *not* own torrent queue/add/relocate/limit operations (`deluge::mod`).
//! Invariants: serializes login/reconnect under `HttpClientFactory::session_lock`; passes `&Value`
//! to avoid cloning multi-MB base64 `.torrent` payloads; checks host status before `web.connect`;
//! redacts upstream RPC error messages.

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::header::{COOKIE, SET_COOKIE};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::downloads::ClientConnection;
use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, cache_secret_digest, read_limited_json,
    redact_secrets_in_text, redact_url_secrets,
};
use crate::resilience::HttpResilience;

#[derive(Deserialize)]
struct DelugeRpcResponse {
    result: Option<Value>,
    error: Option<Value>,
}

pub(super) fn rpc_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/json") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/json")
    }
}

pub(super) fn session_cache_key(conn: &ClientConnection) -> String {
    let url = rpc_url(&conn.base_url);
    let digest = cache_secret_digest(conn.secret.as_deref().unwrap_or(""));
    format!("deluge:{url}:{digest}")
}

pub(super) enum DelugeRpcError {
    AuthExpired(anyhow::Error),
    DaemonDisconnected(anyhow::Error),
    UnknownMethod(anyhow::Error),
    Other(anyhow::Error),
}

impl DelugeRpcError {
    pub(super) fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::AuthExpired(e)
            | Self::DaemonDisconnected(e)
            | Self::UnknownMethod(e)
            | Self::Other(e) => e,
        }
    }
}

fn is_deluge_unauthenticated_json(err: &Value) -> bool {
    if err.get("code").and_then(Value::as_i64) == Some(1) {
        return true;
    }
    err.get("message")
        .and_then(Value::as_str)
        .or_else(|| err.as_str())
        .is_some_and(|msg| msg.to_ascii_lowercase().contains("not authenticated"))
}

fn is_deluge_unknown_method_json(err: &Value) -> bool {
    err.get("code").and_then(Value::as_i64) == Some(2)
        || err
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err.as_str())
            .is_some_and(|msg| msg.to_ascii_lowercase().contains("unknown method"))
}

fn is_deluge_disconnected_json(err: &Value) -> bool {
    err.get("message")
        .and_then(Value::as_str)
        .or_else(|| err.as_str())
        .is_some_and(|msg| {
            let low = msg.to_ascii_lowercase();
            low.contains("not connected") || low.contains("no daemon")
        })
}

pub(super) async fn login(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    force_refresh: bool,
) -> Result<Option<String>> {
    let cache_key = session_cache_key(conn);
    if !force_refresh && let Some(cached) = factory.cached_session_get(&cache_key).await {
        return Ok(Some(cached));
    }

    let lock = factory.session_lock(&cache_key).await;
    let _guard = lock.lock().await;
    if !force_refresh && let Some(cached) = factory.cached_session_get(&cache_key).await {
        return Ok(Some(cached));
    }

    let url = rpc_url(&conn.base_url);
    let password = conn.secret.as_deref().unwrap_or("");
    let res = http
        .post(&url)
        .json(&json!({
            "id": 1,
            "method": "auth.login",
            "params": [password]
        }))
        .send()
        .await
        .map_err(|e| e.without_url())
        .with_context(|| format!("Deluge auth.login failed at {}", redact_url_secrets(&url)))?;

    if !res.status().is_success() {
        bail!("Deluge auth.login returned HTTP {}", res.status());
    }

    let cookie = res
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|s| s.split(';').next())
        .map(str::trim)
        .find(|pair| {
            pair.strip_prefix("_session_id=")
                .is_some_and(|val| !val.trim().is_empty())
        })
        .map(str::to_string);

    let parsed: DelugeRpcResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid Deluge auth JSON")?;
    if parsed.error.is_some() || parsed.result == Some(Value::Bool(false)) {
        bail!("Deluge rejected password");
    }

    let _ = ensure_daemon_connected(http, conn, cookie.as_deref()).await;

    if let Some(ref c) = cookie {
        factory.cached_session_put(cache_key, c.clone()).await;
    }

    Ok(cookie)
}

async fn ensure_daemon_connected(
    http: &reqwest::Client,
    conn: &ClientConnection,
    cookie: Option<&str>,
) -> bool {
    let connected = match rpc_call_raw(http, conn, cookie, "web.connected", &json!([])).await {
        Ok(Value::Bool(true)) => return true,
        Ok(Value::Bool(false)) => false,
        Err(DelugeRpcError::AuthExpired(_)) => return false,
        _ => return false,
    };
    let _ = connected;
    let hosts = match rpc_call_raw(http, conn, cookie, "web.get_hosts", &json!([])).await {
        Ok(Value::Array(h)) => h,
        _ => return false,
    };
    let is_online = |h: &Value| {
        h.get(3)
            .and_then(Value::as_str)
            .is_none_or(|st| st.eq_ignore_ascii_case("Online") || st.eq_ignore_ascii_case("Connected"))
    };
    let host_id = hosts
        .iter()
        .find(|h| {
            is_online(h)
                && h.get(1)
                    .and_then(Value::as_str)
                    .is_some_and(|addr| addr == "127.0.0.1" || addr == "localhost")
        })
        .or_else(|| hosts.iter().find(|h| is_online(h)))
        .or_else(|| hosts.first())
        .and_then(|h| h.get(0))
        .and_then(Value::as_str);

    if let Some(id) = host_id {
        rpc_call_raw(http, conn, cookie, "web.connect", &json!([id]))
            .await
            .is_ok()
    } else {
        false
    }
}

pub(super) async fn rpc_call_raw(
    http: &reqwest::Client,
    conn: &ClientConnection,
    cookie: Option<&str>,
    method: &str,
    params: &Value,
) -> std::result::Result<Value, DelugeRpcError> {
    let url = rpc_url(&conn.base_url);
    let mut req = http.post(&url).json(&json!({
        "id": 2,
        "method": method,
        "params": params
    }));
    if let Some(c) = cookie {
        req = req.header(COOKIE, c);
    }
    let res = req
        .send()
        .await
        .map_err(|e| e.without_url())
        .with_context(|| format!("Deluge RPC '{method}' failed"))
        .map_err(DelugeRpcError::Other)?;
    let status = res.status();
    if !status.is_success() {
        let err = anyhow::anyhow!("Deluge RPC '{method}' returned HTTP {status}");
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(DelugeRpcError::AuthExpired(err));
        }
        return Err(DelugeRpcError::Other(err));
    }
    let parsed: DelugeRpcResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid Deluge JSON")
        .map_err(DelugeRpcError::Other)?;
    if let Some(err) = parsed.error {
        let redacted = redact_secrets_in_text(&err.to_string());
        let anyhow_err = anyhow::anyhow!("Deluge RPC '{method}' error: {redacted}");
        if is_deluge_unauthenticated_json(&err) {
            return Err(DelugeRpcError::AuthExpired(anyhow_err));
        }
        if is_deluge_unknown_method_json(&err) {
            return Err(DelugeRpcError::UnknownMethod(anyhow_err));
        }
        if is_deluge_disconnected_json(&err) {
            return Err(DelugeRpcError::DaemonDisconnected(anyhow_err));
        }
        return Err(DelugeRpcError::Other(anyhow_err));
    }
    Ok(parsed.result.unwrap_or(Value::Null))
}

pub(super) async fn rpc_call_typed(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: Option<&HttpResilience>,
    method: &str,
    params: &Value,
) -> std::result::Result<Value, DelugeRpcError> {
    let cb_key = format!("deluge:{}", rpc_url(&conn.base_url));
    if let Some(r) = resilience {
        r.check_circuit(&cb_key)
            .await
            .map_err(DelugeRpcError::Other)?;
    }
    let cookie = login(http, factory, conn, false)
        .await
        .map_err(|e| {
            DelugeRpcError::Other(e)
        })?;
    let outcome = match rpc_call_raw(http, conn, cookie.as_deref(), method, params).await {
        Ok(val) => Ok(val),
        Err(DelugeRpcError::AuthExpired(_)) => {
            let cache_key = session_cache_key(conn);
            let evicted = match cookie.as_deref() {
                Some(failed) => {
                    factory
                        .cached_session_invalidate_if_matches(&cache_key, failed)
                        .await
                }
                None => true,
            };
            let fresh = login(http, factory, conn, evicted)
                .await
                .map_err(DelugeRpcError::Other)?;
            let fresh = if let (Some(failed), Some(got)) = (cookie.as_deref(), fresh.as_deref())
                && failed == got
            {
                login(http, factory, conn, true)
                    .await
                    .map_err(DelugeRpcError::Other)?
            } else {
                fresh
            };
            rpc_call_raw(http, conn, fresh.as_deref(), method, params).await
        }
        Err(DelugeRpcError::DaemonDisconnected(err)) => {
            let lock = factory.session_lock(&session_cache_key(conn)).await;
            let _guard = lock.lock().await;
            if ensure_daemon_connected(http, conn, cookie.as_deref()).await {
                rpc_call_raw(http, conn, cookie.as_deref(), method, params).await
            } else {
                Err(DelugeRpcError::DaemonDisconnected(err))
            }
        }
        Err(other) => Err(other),
    };
    if let Some(r) = resilience {
        match &outcome {
            Ok(_) => r.record_circuit_success(&cb_key).await,
            Err(DelugeRpcError::UnknownMethod(_)) => r.record_circuit_success(&cb_key).await,
            Err(_) => r.record_circuit_failure(&cb_key).await,
        }
    }
    outcome
}

pub(super) async fn rpc_call(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    method: &str,
    params: &Value,
) -> Result<Value> {
    rpc_call_typed(http, factory, conn, None, method, params)
        .await
        .map_err(DelugeRpcError::into_anyhow)
}

pub(super) async fn rpc_call_read(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    method: &str,
    params: &Value,
) -> Result<Value> {
    rpc_call_typed(http, factory, conn, Some(resilience), method, params)
        .await
        .map_err(DelugeRpcError::into_anyhow)
}

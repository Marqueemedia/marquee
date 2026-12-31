//! Arr v3 request/scope/auth extractors, pre-body RBAC guards, and error envelope mapping.
//!
//! Owns [`ArrScope`], [`ArrQuery`], [`ArrId`], [`ArrPrincipal`], [`ArrScopeExt`],
//! [`ArrAuditContext`], [`ArrError`], and pre-body RBAC extractors (`ArrRequire*`).
//! Does *not* own authentication middleware (`auth.rs`) or route tables (`router.rs`).
//! Invariants: RBAC extractors reject unauthorized callers *before* JSON body deserialization so
//! `security_audit_middleware` observes `403` rather than `400`/`422`.

use std::collections::{HashMap, HashSet};

use axum::{
    Json,
    extract::{FromRequestParts, Path},
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use url::form_urlencoded;

use marquee_core::{AppRuntime, AuditContext, AuthPrincipal, CoreError};
use marquee_domain::{LibraryId, MediaType};

use crate::auth::ArrClientIp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrScope {
    Unified,
    Radarr,
    Sonarr,
    Library(LibraryId),
}

impl ArrScope {
    pub fn library_id(self) -> Option<LibraryId> {
        match self {
            Self::Library(id) => Some(id),
            _ => None,
        }
    }

    pub fn allows_library_id(self, library_id: LibraryId) -> bool {
        match self {
            Self::Library(id) => id == library_id,
            _ => true,
        }
    }

    pub fn allows_media_type(self, media_type: MediaType) -> bool {
        match self {
            Self::Radarr => media_type == MediaType::Movie,
            Self::Sonarr => matches!(media_type, MediaType::Series | MediaType::Anime),
            Self::Unified | Self::Library(_) => true,
        }
    }

    pub fn allows_library(self, library_id: LibraryId, media_type: MediaType) -> bool {
        match self {
            Self::Library(id) => id == library_id,
            Self::Radarr => media_type == MediaType::Movie,
            Self::Sonarr => matches!(media_type, MediaType::Series | MediaType::Anime),
            Self::Unified => true,
        }
    }

    pub fn scope_tag(self) -> String {
        match self {
            Self::Unified => "unified".to_string(),
            Self::Radarr => "radarr".to_string(),
            Self::Sonarr => "sonarr".to_string(),
            Self::Library(id) => format!("library:{}", id.as_i64()),
        }
    }
}

/// Resolve whether an `ArrScope` speaks Sonarr wire conventions (`ArrScope::Sonarr` or a
/// `Series`/`Anime` library-scoped endpoint) vs Radarr wire conventions.
pub(crate) async fn scope_is_sonarr(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<bool, ArrError> {
    match scope {
        ArrScope::Sonarr => Ok(true),
        ArrScope::Radarr | ArrScope::Unified => Ok(false),
        ArrScope::Library(lib_id) => {
            let lib = runtime.libraries.get(lib_id).await?;
            Ok(matches!(lib.media_type, MediaType::Series | MediaType::Anime))
        }
    }
}

/// Resolve allowed [`MediaType`]s for `scope` once per request (`None` means all types).
pub(crate) async fn resolve_scope_media_types(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<Option<Vec<MediaType>>, ArrError> {
    match scope {
        ArrScope::Unified => Ok(None),
        ArrScope::Radarr => Ok(Some(vec![MediaType::Movie])),
        ArrScope::Sonarr => Ok(Some(vec![MediaType::Series, MediaType::Anime])),
        ArrScope::Library(lib_id) => {
            let lib = runtime.libraries.get(lib_id).await?;
            Ok(Some(vec![lib.media_type]))
        }
    }
}

/// Flexible Arr v3 query parameter extractor built on `url::form_urlencoded::parse`.
/// Supports BOTH repeated array parameters (`?episodeIds=1&episodeIds=2`, `?episodeIds[]=1`)
/// AND comma-separated parameters (`?episodeIds=1,2`) with case-insensitive key matching.
#[derive(Debug, Clone, Default)]
pub struct ArrQuery {
    pairs: Vec<(String, String)>,
}

impl ArrQuery {
    pub fn from_raw_query(raw: Option<&str>) -> Self {
        let pairs = raw
            .map(|q| {
                form_urlencoded::parse(q.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect()
            })
            .unwrap_or_default();
        Self { pairs }
    }

    fn key_matches(actual: &str, expected: &str) -> bool {
        let clean = actual.strip_suffix("[]").unwrap_or(actual);
        clean.eq_ignore_ascii_case(expected)
    }

    pub fn has_key(&self, key: &str) -> bool {
        self.pairs.iter().any(|(k, _)| Self::key_matches(k, key))
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(k, _)| Self::key_matches(k, key))
            .map(|(_, v)| v.as_str())
    }

    pub fn get_non_empty_str(&self, key: &str) -> Option<&str> {
        self.get_str(key).map(str::trim).filter(|s| !s.is_empty())
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get_non_empty_str(key)?.parse::<i64>().ok()
    }

    pub fn get_i32(&self, key: &str) -> Option<i32> {
        self.get_non_empty_str(key)?.parse::<i32>().ok()
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.get_non_empty_str(key)?.parse::<u64>().ok()
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        let raw = self.get_non_empty_str(key)?;
        if raw.eq_ignore_ascii_case("true") || raw == "1" {
            Some(true)
        } else if raw.eq_ignore_ascii_case("false") || raw == "0" {
            Some(false)
        } else {
            None
        }
    }

    pub fn get_strings(&self, key: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (k, v) in &self.pairs {
            if Self::key_matches(k, key) {
                for part in v.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        out.push(trimmed.to_string());
                    }
                }
            }
        }
        out
    }

    pub fn get_i64_set(&self, key: &str) -> Option<HashSet<i64>> {
        let mut set = HashSet::new();
        for (k, v) in &self.pairs {
            if Self::key_matches(k, key) {
                for part in v.split(',') {
                    if let Ok(n) = part.trim().parse::<i64>() {
                        set.insert(n);
                    }
                }
            }
        }
        (!set.is_empty()).then_some(set)
    }

    /// Parses repeated or comma-separated query parameters strictly as positive `i64` IDs.
    /// Returns `Ok(None)` if the key is absent; returns `Err(400)` if present with an empty value,
    /// trailing/empty CSV token, non-integer token, or value `<= 0`. Deduplicates preserving order.
    pub fn get_strict_positive_i64_vec(&self, key: &str) -> Result<Option<Vec<i64>>, ArrError> {
        let mut saw_key = false;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for (k, v) in &self.pairs {
            if !Self::key_matches(k, key) {
                continue;
            }
            saw_key = true;
            for part in v.split(',') {
                let trimmed = part.trim();
                let id = trimmed.parse::<i64>().ok().filter(|&n| n > 0).ok_or_else(|| {
                    ArrError::bad_request(format!(
                        "Query parameter '{key}' must contain positive integers"
                    ))
                })?;
                if seen.insert(id) {
                    out.push(id);
                }
            }
        }
        if !saw_key {
            return Ok(None);
        }
        if out.is_empty() {
            return Err(ArrError::bad_request(format!(
                "Query parameter '{key}' must contain positive integers"
            )));
        }
        Ok(Some(out))
    }

    pub fn page(&self) -> Option<u64> {
        self.get_u64("page")
    }

    pub fn page_size(&self) -> Option<u64> {
        self.get_u64("pageSize")
    }

    pub fn sort_key(&self) -> Option<String> {
        self.get_non_empty_str("sortKey").map(str::to_string)
    }

    pub fn sort_direction(&self) -> Option<String> {
        self.get_non_empty_str("sortDirection").map(str::to_string)
    }
}

impl<S> FromRequestParts<S> for ArrQuery
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self::from_raw_query(parts.uri.query()))
    }
}

/// Audit context extractor (`client_ip`, `User-Agent`) for recording destructive/config Arr v3 mutations.
#[derive(Debug, Clone, Default)]
pub struct ArrAuditContext(pub AuditContext);

impl<S> FromRequestParts<S> for ArrAuditContext
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ip = parts
            .extensions
            .get::<ArrClientIp>()
            .map(|c| c.0.to_canonical().to_string());
        let ua = parts
            .headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(512).collect());
        Ok(Self(AuditContext::new(ip, ua)))
    }
}

/// Extractor for the authenticated `AuthPrincipal` inserted by `arr_v3_auth_middleware`.
pub struct ArrPrincipal(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrPrincipal
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<AuthPrincipal>()
            .cloned()
            .map(Self)
            .ok_or_else(|| ArrError::unauthorized("Unauthorized"))
    }
}

/// Pre-body RBAC extractor requiring `library.view`.
pub struct ArrRequireLibraryView(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireLibraryView
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        principal.require_permission("library.view")?;
        Ok(Self(principal))
    }
}

/// Pre-body RBAC extractor requiring `library.manage`.
pub struct ArrRequireLibraryManage(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireLibraryManage
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        principal.require_permission("library.manage")?;
        Ok(Self(principal))
    }
}

/// Pre-body RBAC extractor requiring `library.delete`.
pub struct ArrRequireLibraryDelete(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireLibraryDelete
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        principal.require_permission("library.delete")?;
        Ok(Self(principal))
    }
}

/// Pre-body RBAC extractor requiring both `library.manage` and `system.settings`.
pub struct ArrRequireLibraryManageAndSystemSettings(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireLibraryManageAndSystemSettings
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        principal.require_permission("library.manage")?;
        principal.require_permission("system.settings")?;
        Ok(Self(principal))
    }
}

/// Pre-body RBAC extractor requiring `queue.manage`.
pub struct ArrRequireQueueManage(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireQueueManage
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        principal.require_permission("queue.manage")?;
        Ok(Self(principal))
    }
}

/// Pre-body RBAC extractor requiring `system.settings`.
pub struct ArrRequireSystemSettings(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireSystemSettings
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        principal.require_permission("system.settings")?;
        Ok(Self(principal))
    }
}

/// Pre-body RBAC extractor requiring `system.settings` and an interactive session
/// ([`marquee_core::AuthMethod::is_interactive_session`]).
///
/// Mirrors `/api/v1` session-only control-plane guards so leaked API keys cannot modify
/// filesystem-mutating settings (e.g., `recycleBin`).
pub struct ArrRequireSessionSystemSettings(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireSessionSystemSettings
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        principal.require_permission("system.settings")?;
        if !principal.auth_method.is_interactive_session() {
            return Err(ArrError::forbidden(
                "Interactive session authentication is required for this endpoint; use the Marquee web UI",
            ));
        }
        Ok(Self(principal))
    }
}

/// Strictly validates a JSON array of positive integer IDs:
/// rejects non-arrays, checks raw length against `max_len` *before* deduplication, rejects any
/// element that is not a positive `i64`, and deduplicates preserving insertion order.
pub(crate) fn parse_strict_positive_i64_array(
    val: &Value,
    field: &str,
    max_len: usize,
) -> Result<Vec<i64>, ArrError> {
    let arr = val
        .as_array()
        .ok_or_else(|| ArrError::bad_request(format!("'{field}' must be a JSON array")))?;
    if arr.len() > max_len {
        return Err(ArrError::bad_request(format!(
            "'{field}' cannot exceed {max_len} entries"
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    let mut seen = HashSet::with_capacity(arr.len());
    for entry in arr {
        let id = entry.as_i64().filter(|&v| v > 0).ok_or_else(|| {
            ArrError::bad_request(format!(
                "Each entry in '{field}' must be a positive integer"
            ))
        })?;
        if seen.insert(id) {
            out.push(id);
        }
    }
    Ok(out)
}

/// Parses an optional JSON object field as a strictly positive `i64`.
/// Returns `Ok(None)` when absent or `null`, and `Err(400)` for non-integers or values `<= 0`.
pub(crate) fn parse_optional_strict_positive_i64(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<i64>, ArrError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .filter(|&id| id > 0)
            .map(Some)
            .ok_or_else(|| ArrError::bad_request(format!("'{key}' must be a positive integer"))),
    }
}

/// Pre-body RBAC extractor for `GET /command*`: requires `library.view`, `queue.view`, or
/// `system.settings` before path parameter extraction.
pub struct ArrRequireCommandRead(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireCommandRead
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        if !principal.has_permission("library.view")
            && !principal.has_permission("queue.view")
            && !principal.has_permission("system.settings")
        {
            return Err(ArrError::forbidden(
                "Missing required permission (library.view, queue.view, or system.settings)",
            ));
        }
        Ok(Self(principal))
    }
}

/// Pre-body RBAC extractor for `POST /command`: rejects callers holding none of the command
/// permissions (`system.settings`, `queue.manage`, `library.manage`) before inspecting the body.
pub struct ArrRequireAnyCommandPermission(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireAnyCommandPermission
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        if !principal.has_permission("system.settings")
            && !principal.has_permission("queue.manage")
            && !principal.has_permission("library.manage")
        {
            return Err(ArrError::forbidden(
                "Missing required permission (system.settings, queue.manage, or library.manage)",
            ));
        }
        Ok(Self(principal))
    }
}

/// Extractor for the active `ArrScope` inserted by scope middleware.
pub struct ArrScopeExt(pub ArrScope);

impl<S> FromRequestParts<S> for ArrScopeExt
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<ArrScope>()
            .copied()
            .map(Self)
            .ok_or_else(|| ArrError::internal("Missing ArrScope extension"))
    }
}

/// Nested-router-safe extractor for `{id}/{filename}` MediaCover routes.
pub struct ArrMediaCoverPath {
    pub id: i64,
    pub filename: String,
}

impl<S> FromRequestParts<S> for ArrMediaCoverPath
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Path(params) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ArrError::bad_request("Invalid path parameters"))?;
        let raw_id = params
            .get("id")
            .ok_or_else(|| ArrError::bad_request("Missing 'id' path parameter"))?;
        let id = raw_id
            .trim()
            .parse::<i64>()
            .map_err(|_| ArrError::bad_request(format!("Invalid integer id '{raw_id}'")))?;
        let filename = params
            .get("filename")
            .cloned()
            .ok_or_else(|| ArrError::bad_request("Missing 'filename' path parameter"))?;
        Ok(Self { id, filename })
    }
}

/// Nested-router-safe extractor for `{token}/{filename}` MediaCoverProxy routes.
pub struct ArrProxyCoverPath {
    pub token: String,
    pub filename: String,
}

impl<S> FromRequestParts<S> for ArrProxyCoverPath
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Path(params) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ArrError::bad_request("Invalid path parameters"))?;
        let token = params
            .get("token")
            .cloned()
            .ok_or_else(|| ArrError::bad_request("Missing 'token' path parameter"))?;
        let filename = params
            .get("filename")
            .cloned()
            .ok_or_else(|| ArrError::bad_request("Missing 'filename' path parameter"))?;
        Ok(Self { token, filename })
    }
}

/// Nested-router-safe extractor for `{filename}` path parameters (e.g. `/log/file/{filename}`).
pub struct ArrFilenamePath(pub String);

impl<S> FromRequestParts<S> for ArrFilenamePath
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Path(params) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ArrError::bad_request("Invalid path parameters"))?;
        let filename = params
            .get("filename")
            .cloned()
            .ok_or_else(|| ArrError::bad_request("Missing 'filename' path parameter"))?;
        Ok(Self(filename))
    }
}

/// Nested-router-safe extractor for the `{id}` integer path parameter.
pub struct ArrId(pub i64);

impl<S> FromRequestParts<S> for ArrId
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Path(params) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ArrError::bad_request("Invalid path parameters"))?;
        let raw = params
            .get("id")
            .ok_or_else(|| ArrError::bad_request("Missing 'id' path parameter"))?;
        let id = raw
            .trim()
            .parse::<i64>()
            .map_err(|_| ArrError::bad_request(format!("Invalid integer id '{raw}'")))?;
        Ok(Self(id))
    }
}

#[derive(Debug)]
pub struct ArrError {
    pub status: StatusCode,
    pub message: String,
}

impl ArrError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: msg.into(),
        }
    }

    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: msg.into(),
        }
    }

    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: msg.into(),
        }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: msg.into(),
        }
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: msg.into(),
        }
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: msg.into(),
        }
    }
}

impl From<CoreError> for ArrError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::Validation { message, .. } | CoreError::BadRequest(message) => {
                Self::bad_request(message)
            }
            CoreError::Unauthorized(msg) => Self::unauthorized(msg),
            CoreError::Forbidden(msg) => Self::forbidden(msg),
            CoreError::NotFound(msg) => Self::not_found(msg),
            CoreError::Conflict(msg) => Self {
                status: StatusCode::CONFLICT,
                message: msg,
            },
            CoreError::TooManyRequests(msg) => Self {
                status: StatusCode::TOO_MANY_REQUESTS,
                message: msg,
            },
            CoreError::External(msg) => Self {
                status: StatusCode::BAD_GATEWAY,
                message: marquee_core::redact_secrets_in_text(&msg),
            },
            CoreError::Internal(err) => {
                let safe = marquee_core::redact_secrets_in_text(&format!("{err:?}"));
                tracing::error!(error = %safe, "arr_v3 internal error");
                Self::internal("Internal server error")
            }
        }
    }
}

impl IntoResponse for ArrError {
    fn into_response(self) -> Response {
        let mut res = (self.status, Json(json!({ "message": self.message }))).into_response();
        if self.status == StatusCode::TOO_MANY_REQUESTS {
            res.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("60"),
            );
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arr_query_parses_repeated_csv_and_bracket_params() {
        let q = ArrQuery::from_raw_query(Some(
            "episodeIds=1&episodeIds=2,3&episodeIds[]=4&includeEpisodeFile=true&page=2&pageSize=50",
        ));
        let set = q.get_i64_set("episodeIds").unwrap();
        assert_eq!(set, HashSet::from([1, 2, 3, 4]));
        assert_eq!(q.get_bool("includeEpisodeFile"), Some(true));
        assert_eq!(q.page(), Some(2));
        assert_eq!(q.page_size(), Some(50));
        assert!(q.has_key("EPISODEIDS"));
    }
}

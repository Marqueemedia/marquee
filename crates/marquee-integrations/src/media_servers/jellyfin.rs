//! Jellyfin and Emby media server & authentication adapter.
//!
//! Owns [`JellyfinMediaServerClient`] (implementing [`MediaServerClient`]) and
//! [`JellyfinAuthClient`] (credential auth, public probe, user directory).
//! Does *not* own DB persistence or IAM provisioning (`marquee-core::media_servers`,
//! `marquee-core::external_auth`).
//! Invariants: sends `Authorization: MediaBrowser ...` (never `?api_key=` or SHA-1 hashes),
//! logs out ephemeral auth sessions best-effort, and validates tokens & URLs strictly.

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::DateTime;
use reqwest::StatusCode;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, redact_url_secrets,
    validate_base_url,
};
use crate::resilience::ClassifiedHttpError;

use super::{
    ActiveSessionItem, MediaServerClient, MediaServerConfig, MediaServerContext, MediaServerEvent,
    MediaServerTestResult, RemoteLibraryInfo, WatchActivityItem, WatchActivityPage,
    apply_path_mappings,
};

fn sanitize_header_param(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .collect()
}

/// Builds a Jellyfin 10.11/12+ & Emby compatible `Authorization: MediaBrowser ...` header value.
pub fn mediabrowser_auth_header(device_id: &str, token: Option<&str>) -> String {
    let clean_device_id = sanitize_header_param(device_id);
    let effective_device_id = if clean_device_id.is_empty() {
        "marquee-server"
    } else {
        clean_device_id.as_str()
    };
    let mut header = format!(
        "MediaBrowser Client=\"Marquee\", Device=\"Server\", DeviceId=\"{effective_device_id}\", Version=\"{}\"",
        env!("CARGO_PKG_VERSION")
    );
    if let Some(tok) = token.map(sanitize_header_param).filter(|s| !s.is_empty()) {
        header.push_str(&format!(", Token=\"{tok}\""));
    }
    header
}

/// Media server adapter handling both Jellyfin and Emby instances.
#[derive(Clone)]
pub struct JellyfinMediaServerClient {
    config: MediaServerConfig,
    ctx: MediaServerContext,
}

impl std::fmt::Debug for JellyfinMediaServerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JellyfinMediaServerClient")
            .field("server_type", &self.config.server_type)
            .field("base_url", &redact_url_secrets(&self.config.base_url))
            .field("api_token", &"[REDACTED]")
            .field("allow_insecure_tls", &self.config.allow_insecure_tls)
            .finish()
    }
}

impl JellyfinMediaServerClient {
    pub fn new(config: MediaServerConfig, ctx: MediaServerContext) -> Self {
        Self { config, ctx }
    }

    fn validated_base_and_token(&self) -> Result<(String, &str)> {
        let token = self.config.api_token.expose_secret().trim();
        if token.is_empty() {
            return Err(ClassifiedHttpError::permanent("API token is required").into());
        }
        if !token
            .bytes()
            .all(|b| (0x21..=0x7E).contains(&b) && b != b'"' && b != b'\\')
        {
            return Err(ClassifiedHttpError::permanent(
                "Jellyfin/Emby API token contains invalid characters",
            )
            .into());
        }
        let base = validate_base_url(self.config.base_url.trim(), "")
            .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;
        Ok((base, token))
    }

    async fn refresh_inner(
        &self,
        mapped_path: Option<&str>,
        event: MediaServerEvent,
    ) -> Result<String> {
        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;
        let auth_header = mediabrowser_auth_header(&self.ctx.instance_client_id, Some(token));

        if let Some(raw_path) = mapped_path.map(str::trim).filter(|s| !s.is_empty()) {
            let update_type = match event {
                MediaServerEvent::Import => "Created",
                MediaServerEvent::Upgrade | MediaServerEvent::Rename => "Modified",
                MediaServerEvent::Delete => "Deleted",
            };
            let payload = json!({
                "Updates": [
                    {
                        "Path": raw_path,
                        "UpdateType": update_type
                    }
                ]
            });

            let res = client
                .post(format!("{base}/Library/Media/Updated"))
                .header("Authorization", &auth_header)
                .json(&payload)
                .send()
                .await
                .map_err(|e| e.without_url())
                .context("Failed to notify Jellyfin/Emby of updated media path")?;

            if !res.status().is_success() {
                return Err(ClassifiedHttpError::from_status_and_headers(
                    res.status(),
                    res.headers(),
                    format!(
                        "Jellyfin/Emby /Library/Media/Updated returned HTTP {}",
                        res.status()
                    ),
                )
                .into());
            }

            return Ok(format!(
                "Notified Jellyfin/Emby ({update_type}) for path {raw_path}"
            ));
        }

        let res = client
            .post(format!("{base}/Library/Refresh"))
            .header("Authorization", &auth_header)
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to trigger Jellyfin/Emby full library refresh")?;

        if !res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                res.status(),
                res.headers(),
                format!("Jellyfin/Emby /Library/Refresh returned HTTP {}", res.status()),
            )
            .into());
        }

        Ok("Triggered full Jellyfin/Emby library refresh".to_string())
    }
}

#[async_trait]
impl MediaServerClient for JellyfinMediaServerClient {
    async fn test(&self) -> Result<MediaServerTestResult> {
        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;
        let auth_header = mediabrowser_auth_header(&self.ctx.instance_client_id, Some(token));

        let info_res = client
            .get(format!("{base}/System/Info"))
            .header("Authorization", &auth_header)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to connect to Jellyfin/Emby server")?;

        if !info_res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                info_res.status(),
                info_res.headers(),
                format!("Jellyfin/Emby /System/Info returned HTTP {}", info_res.status()),
            )
            .into());
        }

        let info: Value = read_limited_json(info_res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid JSON from /System/Info")?;

        let server_name = info
            .get("ServerName")
            .and_then(Value::as_str)
            .unwrap_or("Media Server")
            .to_string();
        let server_version = info
            .get("Version")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let machine_id = info
            .get("Id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let folders_res = client
            .get(format!("{base}/Library/VirtualFolders"))
            .header("Authorization", &auth_header)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to fetch Jellyfin/Emby virtual folders")?;

        if !folders_res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                folders_res.status(),
                folders_res.headers(),
                format!(
                    "Jellyfin/Emby /Library/VirtualFolders returned HTTP {}",
                    folders_res.status()
                ),
            )
            .into());
        }

        let folders: Vec<Value> = read_limited_json(folders_res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid JSON from Jellyfin/Emby /Library/VirtualFolders")?;
        let mut libraries = Vec::with_capacity(folders.len());
        for (idx, f) in folders.into_iter().enumerate() {
            let id = f
                .get("ItemId")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| idx.to_string());
            let name = f
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or("Untitled")
                .to_string();
            let media_type = f
                .get("CollectionType")
                .and_then(Value::as_str)
                .unwrap_or("mixed")
                .to_string();
            let locations = f
                .get("Locations")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();

            libraries.push(RemoteLibraryInfo {
                id,
                name,
                media_type,
                locations,
            });
        }

        Ok(MediaServerTestResult {
            server_name,
            server_version,
            machine_id,
            libraries,
        })
    }

    async fn refresh_path(&self, path: &str, event: MediaServerEvent) -> Result<String> {
        let mapped = apply_path_mappings(path, &self.config.path_mappings);
        self.refresh_inner(Some(mapped.as_str()), event).await
    }

    async fn refresh_all(&self) -> Result<String> {
        self.refresh_inner(None, MediaServerEvent::Import).await
    }

    async fn fetch_active_sessions(&self) -> Result<Vec<ActiveSessionItem>> {
        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;
        let auth_header = mediabrowser_auth_header(&self.ctx.instance_client_id, Some(token));

        let res = client
            .get(format!("{base}/Sessions"))
            .header("Authorization", &auth_header)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to fetch Jellyfin/Emby /Sessions")?;
        if !res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                res.status(),
                res.headers(),
                format!("Jellyfin/Emby /Sessions returned HTTP {}", res.status()),
            )
            .into());
        }
        let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES).await?;
        let Some(rows) = body.as_array() else {
            return Ok(Vec::new());
        };
        let ep_series_ids: Vec<String> = rows
            .iter()
            .filter_map(|row| row.get("NowPlayingItem"))
            .filter(|np| jf_media_type(np) == Some("episode"))
            .filter_map(|np| {
                np.get("SeriesId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty()
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    })
                    .map(str::to_string)
            })
            .collect();
        let series_provider_map =
            jf_fetch_series_provider_ids(&client, &base, &auth_header, &ep_series_ids).await;
        let mut out = Vec::new();
        for row in rows {
            let Some(now_playing) = row.get("NowPlayingItem") else {
                continue;
            };
            let Some(media_type) = jf_media_type(now_playing) else {
                continue;
            };
            let (tmdb_id, tvdb_id, imdb_id) = if media_type == "episode" {
                now_playing
                    .get("SeriesId")
                    .and_then(Value::as_str)
                    .and_then(|sid| series_provider_map.get(sid.trim()).cloned())
                    .unwrap_or_else(|| jf_provider_ids(now_playing))
            } else {
                jf_provider_ids(now_playing)
            };
            out.push(ActiveSessionItem {
                external_account_key: row
                    .get("UserId")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                media_type: media_type.to_string(),
                tmdb_id,
                tvdb_id,
                imdb_id,
                season_number: (media_type == "episode")
                    .then(|| now_playing.get("ParentIndexNumber").and_then(Value::as_i64))
                    .flatten()
                    .and_then(|v| i32::try_from(v).ok()),
                episode_number: (media_type == "episode")
                    .then(|| now_playing.get("IndexNumber").and_then(Value::as_i64))
                    .flatten()
                    .and_then(|v| i32::try_from(v).ok()),
            });
        }
        Ok(out)
    }

    async fn fetch_watch_activity(
        &self,
        watermark_epoch: Option<i64>,
        _include_full_reconcile: bool,
    ) -> Result<WatchActivityPage> {
        const PAGE_LIMIT: usize = 500;
        const MAX_PAGES_PER_USER: usize = 50;

        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;
        let auth_header = mediabrowser_auth_header(&self.ctx.instance_client_id, Some(token));

        let users_res = client
            .get(format!("{base}/Users"))
            .header("Authorization", &auth_header)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to fetch Jellyfin/Emby /Users")?;
        if !users_res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                users_res.status(),
                users_res.headers(),
                format!("Jellyfin/Emby /Users returned HTTP {}", users_res.status()),
            )
            .into());
        }
        let users_val: Value = read_limited_json(users_res, DEFAULT_MAX_RESPONSE_BYTES).await?;
        let user_ids: Vec<String> = users_val
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|u| {
                u.get("Id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty()
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    })
                    .map(str::to_string)
            })
            .collect();

        let mut items = Vec::new();
        let mut max_epoch = watermark_epoch;
        let mut truncated = false;

        for uid in user_ids {
            for (filter_name, force_in_progress) in [("IsPlayed", false), ("IsResumable", true)] {
                let mut start = 0usize;
                for page_idx in 0..MAX_PAGES_PER_USER {
                    let url = format!(
                        "{base}/Users/{uid}/Items?Recursive=true&IncludeItemTypes=Movie,Episode&Filters={filter_name}&Fields=ProviderIds,UserData&StartIndex={start}&Limit={PAGE_LIMIT}"
                    );
                    let res = client
                        .get(&url)
                        .header("Authorization", &auth_header)
                        .header("Accept", "application/json")
                        .send()
                        .await
                        .map_err(|e| e.without_url())
                        .context("Failed to fetch Jellyfin/Emby user watch items")?;
                    if !res.status().is_success() {
                        return Err(ClassifiedHttpError::from_status_and_headers(
                            res.status(),
                            res.headers(),
                            format!(
                                "Jellyfin/Emby /Users/{uid}/Items returned HTTP {}",
                                res.status()
                            ),
                        )
                        .into());
                    }
                    let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES).await?;
                    let rows = body
                        .get("Items")
                        .and_then(Value::as_array)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    if rows.is_empty() {
                        break;
                    }
                    let ep_series_ids: Vec<String> = rows
                        .iter()
                        .filter(|r| jf_media_type(r) == Some("episode"))
                        .filter_map(|r| {
                            r.get("SeriesId")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| {
                                    !s.is_empty()
                                        && s.bytes().all(|b| {
                                            b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
                                        })
                                })
                                .map(str::to_string)
                        })
                        .collect();
                    let series_map =
                        jf_fetch_series_provider_ids(&client, &base, &auth_header, &ep_series_ids)
                            .await;
                    for row in rows {
                        let Some(media_type) = jf_media_type(row) else {
                            continue;
                        };
                        let (tmdb_id, tvdb_id, imdb_id) = if media_type == "episode" {
                            row.get("SeriesId")
                                .and_then(Value::as_str)
                                .and_then(|sid| series_map.get(sid.trim()).cloned())
                                .unwrap_or_else(|| jf_provider_ids(row))
                        } else {
                            jf_provider_ids(row)
                        };
                        let user_data = row.get("UserData");
                        let play_count = user_data
                            .and_then(|u| u.get("PlayCount"))
                            .and_then(Value::as_i64)
                            .and_then(|v| i32::try_from(v).ok())
                            .unwrap_or(if force_in_progress { 0 } else { 1 });
                        let played = user_data
                            .and_then(|u| u.get("Played"))
                            .and_then(Value::as_bool)
                            .unwrap_or(!force_in_progress);
                        let effective_plays = if played && play_count == 0 {
                            1
                        } else {
                            play_count.max(0)
                        };
                        let last_watched_at = user_data
                            .and_then(|u| u.get("LastPlayedDate"))
                            .and_then(Value::as_str)
                            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                            .map(|d| d.to_utc());
                        if let Some(dt) = last_watched_at {
                            let ep = dt.timestamp();
                            max_epoch = Some(max_epoch.map_or(ep, |prev| prev.max(ep)));
                        }
                        let in_progress = force_in_progress
                            || user_data
                                .and_then(|u| u.get("PlaybackPositionTicks"))
                                .and_then(Value::as_i64)
                                .is_some_and(|t| t > 0);
                        items.push(WatchActivityItem {
                            external_account_key: uid.clone(),
                            media_type: media_type.to_string(),
                            tmdb_id,
                            tvdb_id,
                            imdb_id,
                            season_number: (media_type == "episode")
                                .then(|| row.get("ParentIndexNumber").and_then(Value::as_i64))
                                .flatten()
                                .and_then(|v| i32::try_from(v).ok()),
                            episode_number: (media_type == "episode")
                                .then(|| row.get("IndexNumber").and_then(Value::as_i64))
                                .flatten()
                                .and_then(|v| i32::try_from(v).ok()),
                            play_count: effective_plays,
                            in_progress,
                            last_watched_at,
                        });
                    }
                    let total = body
                        .get("TotalRecordCount")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize);
                    start += rows.len();
                    if rows.len() < PAGE_LIMIT || total.is_some_and(|t| start >= t) {
                        break;
                    }
                    if page_idx + 1 == MAX_PAGES_PER_USER {
                        truncated = true;
                    }
                }
            }
        }

        Ok(WatchActivityPage {
            items,
            max_history_epoch: max_epoch,
            did_full_reconcile: true,
            truncated,
        })
    }
}

fn jf_media_type(item: &Value) -> Option<&'static str> {
    match item
        .get("Type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "movie" => Some("movie"),
        "episode" => Some("episode"),
        _ => None,
    }
}

fn jf_provider_ids(item: &Value) -> (Option<i32>, Option<i32>, Option<String>) {
    let Some(map) = item.get("ProviderIds").and_then(Value::as_object) else {
        return (None, None, None);
    };
    let get_ci = |key: &str| -> Option<&str> {
        map.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .and_then(|(_, v)| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let tmdb_id = get_ci("Tmdb").and_then(|s| s.parse::<i32>().ok());
    let tvdb_id = get_ci("Tvdb").and_then(|s| s.parse::<i32>().ok());
    let imdb_id = get_ci("Imdb")
        .filter(|s| s.starts_with("tt"))
        .map(str::to_string);
    (tmdb_id, tvdb_id, imdb_id)
}

async fn jf_fetch_series_provider_ids(
    client: &reqwest::Client,
    base: &str,
    auth_header: &str,
    series_ids: &[String],
) -> std::collections::HashMap<String, (Option<i32>, Option<i32>, Option<String>)> {
    use std::collections::{HashMap, HashSet};
    let mut out = HashMap::new();
    let unique: Vec<String> = series_ids
        .iter()
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    for chunk in unique.chunks(200) {
        let joined = chunk.join(",");
        let url = format!("{base}/Items?Ids={joined}&Fields=ProviderIds");
        let Ok(res) = client
            .get(&url)
            .header("Authorization", auth_header)
            .header("Accept", "application/json")
            .send()
            .await
        else {
            continue;
        };
        if !res.status().is_success() {
            continue;
        }
        let Ok(body) = read_limited_json::<Value>(res, DEFAULT_MAX_RESPONSE_BYTES).await else {
            continue;
        };
        if let Some(items) = body.get("Items").and_then(Value::as_array) {
            for item in items {
                if let Some(id) = item.get("Id").and_then(Value::as_str) {
                    out.insert(id.trim().to_string(), jf_provider_ids(item));
                }
            }
        }
    }
    out
}

// ============================================================================
// Jellyfin / Emby Auth & Directory Client (used by marquee-core::external_auth)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JellyfinPublicInfo {
    pub server_name: String,
    pub version: String,
    pub server_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct JellyfinAuthenticatedUser {
    pub id: String,
    pub name: String,
    pub is_disabled: bool,
}

#[derive(Debug, Clone)]
pub struct JellyfinDirectoryUser {
    pub id: String,
    pub name: String,
    pub is_administrator: bool,
    pub is_disabled: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum JellyfinAuthError {
    #[error("Invalid credentials")]
    InvalidCredentials,
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    External(String),
}

/// Stateless HTTP client for Jellyfin/Emby authentication and user directory calls so
/// `marquee-core` never performs direct `reqwest` HTTP calls.
#[derive(Clone)]
pub struct JellyfinAuthClient {
    http: HttpClientFactory,
}

impl JellyfinAuthClient {
    pub fn new(http: HttpClientFactory) -> Self {
        Self { http }
    }

    /// Calls unauthenticated `GET /System/Info/Public` to verify server reachability.
    pub async fn test_public_info(
        &self,
        server_url: &str,
        allow_insecure_tls: bool,
    ) -> std::result::Result<JellyfinPublicInfo, JellyfinAuthError> {
        let base = server_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Err(JellyfinAuthError::Validation(
                "Jellyfin/Emby server_url is required".to_string(),
            ));
        }
        let validated = validate_base_url(base, "")
            .map_err(|e| JellyfinAuthError::Validation(e.to_string()))?;
        let client = self
            .http
            .get_or_build_no_redirects(allow_insecure_tls, None)
            .await
            .map_err(|e| JellyfinAuthError::External(e.to_string()))?;

        let res = client
            .get(format!("{validated}/System/Info/Public"))
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| {
                JellyfinAuthError::External(format!(
                    "Jellyfin/Emby connection failed: {}",
                    e.without_url()
                ))
            })?;
        if !res.status().is_success() {
            return Err(JellyfinAuthError::External(format!(
                "Jellyfin/Emby server returned HTTP {}",
                res.status()
            )));
        }
        let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| JellyfinAuthError::External(format!("Invalid Jellyfin/Emby response: {e}")))?;
        let server_name = body
            .get("ServerName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Media Server")
            .to_string();
        let version = body
            .get("Version")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .to_string();
        let server_id = body
            .get("Id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok(JellyfinPublicInfo {
            server_name,
            version,
            server_id,
        })
    }

    /// Authenticates a user via `POST /Users/AuthenticateByName` using standard
    /// `Authorization: MediaBrowser ...` header and plaintext `Pw` over TLS.
    pub async fn authenticate_by_name(
        &self,
        server_url: &str,
        allow_insecure_tls: bool,
        device_id: &str,
        username: &str,
        password: &str,
        label: &str,
    ) -> std::result::Result<JellyfinAuthenticatedUser, JellyfinAuthError> {
        let validated_base = validate_base_url(server_url.trim().trim_end_matches('/'), "")
            .map_err(|e| JellyfinAuthError::Validation(e.to_string()))?;
        let client = self
            .http
            .get_or_build_no_redirects(allow_insecure_tls, None)
            .await
            .map_err(|e| JellyfinAuthError::External(e.to_string()))?;

        let auth_header = mediabrowser_auth_header(device_id, None);
        let res = client
            .post(format!("{validated_base}/Users/AuthenticateByName"))
            .header("Authorization", &auth_header)
            .header("Accept", "application/json")
            .json(&json!({
                "Username": username,
                "Pw": password,
            }))
            .send()
            .await
            .map_err(|e| {
                JellyfinAuthError::External(format!("{label} auth failed: {}", e.without_url()))
            })?;

        if res.status() == StatusCode::UNAUTHORIZED || res.status() == StatusCode::FORBIDDEN {
            return Err(JellyfinAuthError::InvalidCredentials);
        }
        if !res.status().is_success() {
            return Err(JellyfinAuthError::External(format!(
                "{label} auth returned HTTP {}",
                res.status()
            )));
        }

        let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| JellyfinAuthError::External(format!("Invalid {label} auth JSON: {e}")))?;
        let jf_user = body.get("User").ok_or_else(|| {
            JellyfinAuthError::External(format!("{label} response missing User object"))
        })?;
        let is_disabled = jf_user
            .pointer("/Policy/IsDisabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let id = jf_user
            .get("Id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| JellyfinAuthError::External(format!("{label} User missing Id")))?
            .to_string();
        let name = jf_user
            .get("Name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(username)
            .to_string();

        // Best-effort logout so credential verification does not leave dangling sessions.
        if let Some(access_token) = body
            .get("AccessToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let logout_header = mediabrowser_auth_header(device_id, Some(access_token));
            let _ = client
                .post(format!("{validated_base}/Sessions/Logout"))
                .header("Authorization", &logout_header)
                .timeout(std::time::Duration::from_secs(5))
                .send()
                .await;
        }

        Ok(JellyfinAuthenticatedUser {
            id,
            name,
            is_disabled,
        })
    }

    /// Lists users from a Jellyfin/Emby server via `GET /Users` using `Authorization: MediaBrowser`.
    pub async fn list_users(
        &self,
        server_url: &str,
        allow_insecure_tls: bool,
        device_id: &str,
        api_token: &str,
    ) -> std::result::Result<Vec<JellyfinDirectoryUser>, JellyfinAuthError> {
        let base = validate_base_url(server_url.trim(), "")
            .map_err(|e| JellyfinAuthError::Validation(e.to_string()))?;
        let client = self
            .http
            .get_or_build_no_redirects(allow_insecure_tls, None)
            .await
            .map_err(|e| JellyfinAuthError::External(e.to_string()))?;
        let auth_header = mediabrowser_auth_header(device_id, Some(api_token));

        let res = client
            .get(format!("{base}/Users"))
            .header("Authorization", &auth_header)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| {
                JellyfinAuthError::External(format!(
                    "Failed to reach Jellyfin/Emby server: {}",
                    e.without_url()
                ))
            })?;
        if !res.status().is_success() {
            return Err(JellyfinAuthError::External(format!(
                "Jellyfin/Emby /Users returned HTTP {}",
                res.status()
            )));
        }

        let raw_users: Vec<Value> = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| {
                JellyfinAuthError::External(format!("Invalid JSON from Jellyfin/Emby /Users: {e}"))
            })?;
        let mut out = Vec::with_capacity(raw_users.len());
        for u in raw_users {
            let Some(id) = u
                .get("Id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(name) = u
                .get("Name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let is_administrator = u
                .pointer("/Policy/IsAdministrator")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_disabled = u
                .pointer("/Policy/IsDisabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            out.push(JellyfinDirectoryUser {
                id: id.to_string(),
                name: name.to_string(),
                is_administrator,
                is_disabled,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[tokio::test]
    async fn authenticate_by_name_logs_out_ephemeral_session_best_effort() {
        use wiremock::Request;

        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/Users/AuthenticateByName"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "AccessToken": "jf-ephemeral-tok",
                "User": { "Id": "u1", "Name": "alice", "Policy": { "IsDisabled": false } }
            })))
            .expect(1)
            .mount(&srv)
            .await;
        let expected_auth = mediabrowser_auth_header("dev-1", Some("jf-ephemeral-tok"));
        Mock::given(method("POST"))
            .and(path("/Sessions/Logout"))
            .and(move |req: &Request| {
                req.headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    == Some(expected_auth.as_str())
            })
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&srv)
            .await;

        let client = JellyfinAuthClient::new(HttpClientFactory::new_default());
        let user = client
            .authenticate_by_name(&srv.uri(), false, "dev-1", "alice", "pw", "Jellyfin")
            .await
            .unwrap();
        assert_eq!(user.id, "u1");
    }

    #[tokio::test]
    async fn jellyfin_watch_activity_and_active_sessions_parse_provider_ids() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/Users"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "Id": "jf-user-1", "Name": "alice" }
            ])))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/Users/jf-user-1/Items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "TotalRecordCount": 1,
                "Items": [{
                    "Type": "Movie",
                    "ProviderIds": { "Tmdb": "550", "Imdb": "tt0137523" },
                    "UserData": {
                        "Played": true,
                        "PlayCount": 1,
                        "LastPlayedDate": "2026-12-20T12:00:00Z"
                    }
                }]
            })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/Sessions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "UserId": "jf-user-1",
                "NowPlayingItem": {
                    "Type": "Episode",
                    "ParentIndexNumber": 2,
                    "IndexNumber": 5,
                    "ProviderIds": { "Tvdb": "81189" }
                }
            }])))
            .mount(&srv)
            .await;

        let ms = JellyfinMediaServerClient::new(
            MediaServerConfig {
                server_type: marquee_domain::MediaServerType::Jellyfin,
                base_url: srv.uri(),
                api_token: secrecy::SecretString::from("jf-token".to_string()),
                allow_insecure_tls: false,
                path_mappings: vec![],
            },
            MediaServerContext::new(HttpClientFactory::new_default(), "marquee-test"),
        );
        let page = ms.fetch_watch_activity(None, true).await.unwrap();
        assert!(!page.truncated);
        assert!(page.items.iter().any(|i| i.tmdb_id == Some(550) && i.play_count == 1));
        let sessions = ms.fetch_active_sessions().await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].tvdb_id, Some(81189));
        assert_eq!(sessions[0].season_number, Some(2));
        assert_eq!(sessions[0].episode_number, Some(5));
    }
}

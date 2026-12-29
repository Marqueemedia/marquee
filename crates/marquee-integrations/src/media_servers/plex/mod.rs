//! Plex Media Server (PMS) adapter plus Plex.tv cloud, headers, and Watchlist submodules.
//!
//! Owns [`PlexMediaServerClient`] (PMS `/`, `/identity`, `/library/sections`, targeted & full
//! refresh) plus `cloud`, `headers`, and `watchlist`. Does *not* own DB persistence
//! (`marquee-core::media_servers`) or watchlist orchestration (`marquee-core::watchlist`).
//! Invariants: sends persistent `X-Plex-Client-Identifier`, steps up to parent directory on
//! `Delete` bounded by section root, never passes `force=1`, and never calls `emptyTrash`.

pub mod cloud;
pub mod headers;
pub mod watch;
pub mod watchlist;

use anyhow::{Context, Result};
use async_trait::async_trait;
use reqwest::StatusCode;
use secrecy::ExposeSecret;
use serde_json::Value;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_url_secrets, validate_base_url,
};
use crate::resilience::ClassifiedHttpError;

use self::headers::{apply_plex_headers, is_valid_header_token};
use super::{
    MediaServerClient, MediaServerConfig, MediaServerContext, MediaServerEvent,
    MediaServerTestResult, RemoteLibraryInfo, apply_path_mappings,
};

/// Plex Media Server (PMS) adapter implementing [`MediaServerClient`].
#[derive(Clone)]
pub struct PlexMediaServerClient {
    config: MediaServerConfig,
    ctx: MediaServerContext,
}

impl std::fmt::Debug for PlexMediaServerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlexMediaServerClient")
            .field("base_url", &redact_url_secrets(&self.config.base_url))
            .field("api_token", &"[REDACTED]")
            .field("allow_insecure_tls", &self.config.allow_insecure_tls)
            .finish()
    }
}

impl PlexMediaServerClient {
    pub fn new(config: MediaServerConfig, ctx: MediaServerContext) -> Self {
        Self { config, ctx }
    }

    fn validated_base_and_token(&self) -> Result<(String, &str)> {
        let token = self.config.api_token.expose_secret().trim();
        if token.is_empty() {
            return Err(ClassifiedHttpError::permanent("API token is required").into());
        }
        if !is_valid_header_token(token) {
            return Err(ClassifiedHttpError::permanent(
                "Plex API token contains invalid HTTP header characters",
            )
            .into());
        }
        let base = validate_base_url(self.config.base_url.trim(), "")
            .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;
        Ok((base, token))
    }

    async fn fetch_sections(
        &self,
        client: &reqwest::Client,
        base: &str,
        token: &str,
    ) -> Result<Vec<RemoteLibraryInfo>> {
        let res = apply_plex_headers(
            client.get(format!("{base}/library/sections")),
            "application/json",
            &self.ctx.instance_client_id,
            Some(token),
        )
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to fetch Plex library sections")?;

        if !res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                res.status(),
                res.headers(),
                format!("Plex /library/sections returned HTTP {}", res.status()),
            )
            .into());
        }

        let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid JSON from Plex /library/sections")?;

        let dirs = body
            .get("MediaContainer")
            .and_then(|mc| mc.get("Directory"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut out = Vec::with_capacity(dirs.len());
        for dir in dirs {
            let id = dir
                .get("key")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            let name = dir
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Untitled")
                .to_string();
            let media_type = dir
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let locations = dir
                .get("Location")
                .and_then(Value::as_array)
                .map(|locs| {
                    locs.iter()
                        .filter_map(|l| l.get("path").and_then(Value::as_str).map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();

            if !id.is_empty() {
                out.push(RemoteLibraryInfo {
                    id,
                    name,
                    media_type,
                    locations,
                });
            }
        }
        Ok(out)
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

        if let Some(raw_path) = mapped_path.map(str::trim).filter(|s| !s.is_empty()) {
            let scan_dir = directory_for_plex_scan(raw_path);
            let scan_dir_lower = scan_dir.replace('\\', "/").to_ascii_lowercase();
            let sections = if let Some(ref cache) = self.ctx.section_cache {
                if let Some(cached) = cache.get_sections(&base).await {
                    cached
                } else {
                    let fetched = self.fetch_sections(&client, &base, token).await?;
                    cache.put_sections(&base, fetched.clone()).await;
                    fetched
                }
            } else {
                self.fetch_sections(&client, &base, token).await?
            };

            let matched: Vec<(&RemoteLibraryInfo, String)> = sections
                .iter()
                .filter_map(|sec| {
                    let matched_loc = sec
                        .locations
                        .iter()
                        .filter_map(|loc| {
                            let norm_loc = loc.replace('\\', "/");
                            let loc_cmp = norm_loc.to_ascii_lowercase();
                            if loc_cmp == "/" {
                                scan_dir_lower.starts_with('/').then_some((loc, 1usize))
                            } else {
                                let loc_trim = loc_cmp.trim_end_matches('/');
                                (!loc_trim.is_empty()
                                    && (scan_dir_lower == loc_trim
                                        || scan_dir_lower.starts_with(&format!("{loc_trim}/"))))
                                .then_some((loc, loc_trim.len()))
                            }
                        })
                        .max_by_key(|(_, len)| *len)
                        .map(|(loc, _)| loc)?;
                    let effective_dir =
                        plex_scan_dir_for_event(&scan_dir, matched_loc, event);
                    Some((sec, effective_dir))
                })
                .collect();

            if !matched.is_empty() {
                let mut refreshed_dirs = Vec::with_capacity(matched.len());
                for (sec, effective_dir) in &matched {
                    if sec.id.is_empty()
                        || !sec
                            .id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    {
                        return Err(ClassifiedHttpError::permanent(format!(
                            "Invalid Plex section ID '{}' returned by server",
                            sec.id
                        ))
                        .into());
                    }
                    let res = apply_plex_headers(
                        client
                            .get(format!("{base}/library/sections/{}/refresh", sec.id))
                            .query(&[("path", effective_dir.as_str())]),
                        "application/json",
                        &self.ctx.instance_client_id,
                        Some(token),
                    )
                    .send()
                    .await
                    .map_err(|e| e.without_url())
                    .with_context(|| {
                        format!("Failed to trigger Plex partial scan for '{}'", sec.name)
                    })?;

                    if !res.status().is_success() {
                        return Err(ClassifiedHttpError::from_status_and_headers(
                            res.status(),
                            res.headers(),
                            format!(
                                "Plex partial scan for '{}' returned HTTP {}",
                                sec.name,
                                res.status()
                            ),
                        )
                        .into());
                    }
                    refreshed_dirs.push(effective_dir.as_str());
                }
                let names: Vec<&str> = matched.iter().map(|(s, _)| s.name.as_str()).collect();
                let target_dir = refreshed_dirs.first().copied().unwrap_or(scan_dir.as_str());
                return Ok(format!(
                    "Triggered targeted Plex scan for [{}] at {}",
                    names.join(", "),
                    target_dir
                ));
            }

            tracing::warn!(
                scan_dir = %scan_dir,
                section_count = sections.len(),
                "Plex path did not match any configured library section location; falling back to rate-limited full scan (check media server path mappings)"
            );
            let mut acquired_fallback = false;
            if let Some(ref cache) = self.ctx.section_cache {
                if !cache.try_acquire_full_scan_fallback(&base).await {
                    tracing::warn!(
                        scan_dir = %scan_dir,
                        "Skipping repeated Plex full-library fallback scan within 5m cooldown window"
                    );
                    return Ok(
                        "Skipped redundant Plex full refresh fallback (rate-limited within 5m window); verify path mappings"
                            .to_string(),
                    );
                }
                acquired_fallback = true;
            }

            let res = apply_plex_headers(
                client.get(format!("{base}/library/sections/all/refresh")),
                "application/json",
                &self.ctx.instance_client_id,
                Some(token),
            )
            .send()
            .await;
            let res = match res {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    if acquired_fallback && let Some(ref cache) = self.ctx.section_cache {
                        cache.clear_full_scan_fallback(&base).await;
                    }
                    return Err(ClassifiedHttpError::from_status_and_headers(
                        r.status(),
                        r.headers(),
                        format!("Plex full refresh returned HTTP {}", r.status()),
                    )
                    .into());
                }
                Err(e) => {
                    if acquired_fallback && let Some(ref cache) = self.ctx.section_cache {
                        cache.clear_full_scan_fallback(&base).await;
                    }
                    return Err(anyhow::Error::new(e.without_url())
                        .context("Failed to trigger full Plex library refresh"));
                }
            };
            let _ = res;
            return Ok("Triggered full Plex library refresh".to_string());
        }

        let res = apply_plex_headers(
            client.get(format!("{base}/library/sections/all/refresh")),
            "application/json",
            &self.ctx.instance_client_id,
            Some(token),
        )
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to trigger full Plex library refresh")?;

        if !res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                res.status(),
                res.headers(),
                format!("Plex full refresh returned HTTP {}", res.status()),
            )
            .into());
        }

        Ok("Triggered full Plex library refresh".to_string())
    }
}

#[async_trait]
impl MediaServerClient for PlexMediaServerClient {
    async fn test(&self) -> Result<MediaServerTestResult> {
        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;

        let info_res = apply_plex_headers(
            client.get(format!("{base}/")),
            "application/json",
            &self.ctx.instance_client_id,
            Some(token),
        )
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to connect to Plex Media Server")?;

        if !info_res.status().is_success() {
            let status = info_res.status();
            let headers = info_res.headers().clone();
            let msg = if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                // Probe unauthenticated `/identity` so users immediately know the server is
                // reachable and only their X-Plex-Token was rejected.
                let reachable = apply_plex_headers(
                    client.get(format!("{base}/identity")),
                    "application/json",
                    &self.ctx.instance_client_id,
                    None,
                )
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
                if reachable {
                    format!(
                        "Plex Media Server is reachable (/identity OK), but rejected the API token (HTTP {status})"
                    )
                } else {
                    format!("Plex returned HTTP {status}")
                }
            } else {
                format!("Plex returned HTTP {status}")
            };
            return Err(ClassifiedHttpError::from_status_and_headers(status, &headers, msg).into());
        }

        let info_json: Value = read_limited_json(info_res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid JSON from Plex root endpoint")?;

        let container = info_json.get("MediaContainer").unwrap_or(&info_json);
        let server_name = container
            .get("friendlyName")
            .and_then(Value::as_str)
            .unwrap_or("Plex Media Server")
            .to_string();
        let server_version = container
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let machine_id = container
            .get("machineIdentifier")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let libraries = self.fetch_sections(&client, &base, token).await?;
        if let Some(ref cache) = self.ctx.section_cache {
            cache.put_sections(&base, libraries.clone()).await;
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

    async fn fetch_watch_activity(
        &self,
        watermark_epoch: Option<i64>,
        include_full_reconcile: bool,
    ) -> Result<super::WatchActivityPage> {
        self.fetch_watch_activity_inner(watermark_epoch, include_full_reconcile)
            .await
    }

    async fn fetch_active_sessions(&self) -> Result<Vec<super::ActiveSessionItem>> {
        self.fetch_active_sessions_inner().await
    }
}

fn is_media_or_sidecar_filename(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mkv"
            | "mp4"
            | "m4v"
            | "avi"
            | "mov"
            | "wmv"
            | "ts"
            | "m2ts"
            | "webm"
            | "flv"
            | "mpg"
            | "mpeg"
            | "srt"
            | "ass"
            | "ssa"
            | "sub"
            | "idx"
            | "vtt"
            | "nfo"
            | "jpg"
            | "jpeg"
            | "png"
            | "webp"
    )
}

pub(crate) fn directory_for_plex_scan(path: &str) -> String {
    let trimmed = path.trim();
    let is_windows = trimmed.starts_with(r"\\")
        || (trimmed.len() >= 2
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':');
    let normalized = trimmed.replace('\\', "/");
    let leaf = normalized.rsplit('/').next().unwrap_or(&normalized);
    // Only strip the filename when it has a real video/sidecar extension so directories with
    // dots in their title (e.g. "Mr. Robot" or "Dr. Strangelove (1964)") stay intact.
    let result = if is_media_or_sidecar_filename(leaf)
        && let Some((parent, _)) = normalized.rsplit_once('/')
        && !parent.is_empty()
    {
        if parent.len() == 2 && parent.as_bytes()[1] == b':' {
            format!("{parent}/")
        } else {
            parent.to_string()
        }
    } else {
        normalized
    };
    if is_windows {
        result.replace('/', "\\")
    } else {
        result
    }
}

/// Adjusts a Plex scan directory for `MediaServerEvent::Delete`: when a movie/series folder itself
/// has been deleted, scanning the deleted leaf path can be ignored by PMS, so step up one level
/// without ever ascending above the matched Plex section root.
fn plex_scan_dir_for_event(scan_dir: &str, section_location: &str, event: MediaServerEvent) -> String {
    if event != MediaServerEvent::Delete {
        return scan_dir.to_string();
    }
    let is_windows = scan_dir.contains('\\');
    let norm_scan = scan_dir.replace('\\', "/");
    let trimmed_scan = norm_scan.trim_end_matches('/');
    let norm_loc = section_location.replace('\\', "/");
    let trimmed_loc = norm_loc.trim_end_matches('/');

    if trimmed_scan.eq_ignore_ascii_case(trimmed_loc) {
        return scan_dir.to_string();
    }
    let Some((parent, _)) = trimmed_scan.rsplit_once('/') else {
        return scan_dir.to_string();
    };
    if parent.is_empty() {
        return scan_dir.to_string();
    }
    let parent_lower = parent.to_ascii_lowercase();
    let loc_lower = trimmed_loc.to_ascii_lowercase();
    let within_section = parent_lower == loc_lower
        || parent_lower.starts_with(&format!("{loc_lower}/"));
    let chosen = if within_section { parent } else { trimmed_loc };
    if is_windows {
        chosen.replace('/', "\\")
    } else {
        chosen.to_string()
    }
}

#[cfg(test)]
mod tests {
    use marquee_domain::MediaServerType;
    use secrecy::SecretString;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::http::HttpClientFactory;
    use crate::media_servers::MediaServerSectionCache;

    use super::*;

    #[test]
    fn directory_for_plex_scan_strips_all_video_and_sidecar_extensions() {
        assert_eq!(
            directory_for_plex_scan("/media/Movies/Dune (2024)/sample.mkv"),
            "/media/Movies/Dune (2024)"
        );
        assert_eq!(
            directory_for_plex_scan("/media/Anime/Frieren/NCOP01.mkv"),
            "/media/Anime/Frieren"
        );
        assert_eq!(
            directory_for_plex_scan("/media/TV/Mr. Robot"),
            "/media/TV/Mr. Robot"
        );
    }

    #[test]
    fn delete_event_steps_up_to_parent_bounded_by_section_root() {
        assert_eq!(
            plex_scan_dir_for_event(
                "/media/Movies/Dune (2024)",
                "/media/Movies",
                MediaServerEvent::Delete
            ),
            "/media/Movies"
        );
        assert_eq!(
            plex_scan_dir_for_event(
                "/media/TV/Show/Season 01",
                "/media/TV",
                MediaServerEvent::Delete
            ),
            "/media/TV/Show"
        );
        assert_eq!(
            plex_scan_dir_for_event("/media/Movies", "/media/Movies", MediaServerEvent::Delete),
            "/media/Movies"
        );
        assert_eq!(
            plex_scan_dir_for_event(
                "/media/Movies/Dune (2024)",
                "/media/Movies",
                MediaServerEvent::Import
            ),
            "/media/Movies/Dune (2024)"
        );
    }

    #[tokio::test]
    async fn plex_test_captures_machine_id_and_delete_scans_parent_with_persistent_client_id() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/"))
            .and(header("X-Plex-Client-Identifier", "persisted-marquee-id"))
            .and(header("X-Plex-Token", "plex-tok"))
            .and(header("Accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "friendlyName": "Basement Plex",
                    "version": "1.41.5",
                    "machineIdentifier": "abc123machine"
                }
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .and(header("X-Plex-Client-Identifier", "persisted-marquee-id"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "Directory": [{
                        "key": "1",
                        "title": "Movies",
                        "type": "movie",
                        "Location": [{ "path": "/media/Movies" }]
                    }]
                }
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/library/sections/1/refresh"))
            .and(query_param("path", "/media/Movies"))
            .and(header("X-Plex-Client-Identifier", "persisted-marquee-id"))
            .and(header("Accept", "application/json"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&srv)
            .await;

        let client = PlexMediaServerClient::new(
            MediaServerConfig {
                server_type: MediaServerType::Plex,
                base_url: srv.uri(),
                api_token: SecretString::from("plex-tok".to_string()),
                allow_insecure_tls: false,
                path_mappings: vec![],
            },
            MediaServerContext::new(HttpClientFactory::new_default(), "persisted-marquee-id")
                .with_section_cache(MediaServerSectionCache::new()),
        );

        let info = client.test().await.unwrap();
        assert_eq!(info.server_name, "Basement Plex");
        assert_eq!(info.machine_id.as_deref(), Some("abc123machine"));
        assert_eq!(info.libraries.len(), 1);

        let msg = client
            .refresh_path("/media/Movies/Deleted Movie (2020)", MediaServerEvent::Delete)
            .await
            .unwrap();
        assert!(msg.contains("/media/Movies"));
    }
}

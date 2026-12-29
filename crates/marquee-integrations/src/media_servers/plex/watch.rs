//! Plex Media Server watch-activity history, daily GUID reconciliation, and live sessions.
//!
//! Owns `fetch_watch_activity_inner` and `fetch_active_sessions_inner` on
//! [`PlexMediaServerClient`].
//! Invariants: authenticates strictly via `X-Plex-Token` header (`apply_plex_headers`), never
//! passes tokens in query strings, bounds history/section pagination, and never calls `emptyTrash`.

use std::collections::HashMap;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::http::{DEFAULT_MAX_RESPONSE_BYTES, read_limited_json};
use crate::resilience::ClassifiedHttpError;

use super::PlexMediaServerClient;
use super::headers::apply_plex_headers;
use crate::media_servers::{ActiveSessionItem, WatchActivityItem, WatchActivityPage};

const PLEX_SECTION_PAGE_SIZE: usize = 200;
const PLEX_MAX_SECTION_PAGES: usize = 100;
const PLEX_HISTORY_PAGE_SIZE: usize = 200;
const PLEX_MAX_HISTORY_PAGES: usize = 50;

#[derive(Debug, Default, Clone)]
struct ParsedGuids {
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    imdb_id: Option<String>,
}

fn parse_guid_value(raw: &str, out: &mut ParsedGuids) {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix("tmdb://") {
        if out.tmdb_id.is_none() {
            out.tmdb_id = rest.split('?').next().and_then(|v| v.trim().parse().ok());
        }
    } else if let Some(rest) = s.strip_prefix("tvdb://") {
        if out.tvdb_id.is_none() {
            out.tvdb_id = rest.split('?').next().and_then(|v| v.trim().parse().ok());
        }
    } else if let Some(rest) = s.strip_prefix("imdb://") {
        let id = rest.split('?').next().unwrap_or("").trim();
        if out.imdb_id.is_none() && id.starts_with("tt") {
            out.imdb_id = Some(id.to_string());
        }
    }
}

fn extract_guids(obj: &Value) -> ParsedGuids {
    let mut out = ParsedGuids::default();
    if let Some(guid) = obj.get("guid").and_then(Value::as_str) {
        parse_guid_value(guid, &mut out);
    }
    if let Some(arr) = obj.get("Guid").and_then(Value::as_array) {
        for g in arr {
            if let Some(id) = g.get("id").and_then(Value::as_str) {
                parse_guid_value(id, &mut out);
            }
        }
    }
    out
}

fn value_as_i64(val: Option<&Value>) -> Option<i64> {
    match val? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn value_as_i32(val: Option<&Value>) -> Option<i32> {
    value_as_i64(val).and_then(|v| i32::try_from(v).ok())
}

fn value_as_string(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn epoch_to_utc(epoch: i64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(epoch, 0)
}

impl PlexMediaServerClient {
    pub(super) async fn fetch_active_sessions_inner(&self) -> Result<Vec<ActiveSessionItem>> {
        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;

        let res = apply_plex_headers(
            client.get(format!("{base}/status/sessions")),
            "application/json",
            &self.ctx.instance_client_id,
            Some(token),
        )
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to fetch Plex /status/sessions")?;

        if !res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                res.status(),
                res.headers(),
                format!("Plex /status/sessions returned HTTP {}", res.status()),
            )
            .into());
        }

        let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES).await?;
        let Some(entries) = body
            .pointer("/MediaContainer/Metadata")
            .and_then(Value::as_array)
        else {
            return Ok(Vec::new());
        };

        let mut series_guids_cache: HashMap<String, ParsedGuids> = HashMap::new();
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            let raw_type = entry
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let media_type = match raw_type.as_str() {
                "movie" => "movie",
                "episode" => "episode",
                _ => continue,
            };
            let guids = if media_type == "episode"
                && let Some(gp_rk) = value_as_string(entry.get("grandparentRatingKey"))
            {
                if let Some(cached) = series_guids_cache.get(&gp_rk) {
                    cached.clone()
                } else {
                    let fetched = self
                        .fetch_metadata_guids(&client, &base, token, &gp_rk)
                        .await
                        .unwrap_or_else(|| extract_guids(entry));
                    series_guids_cache.insert(gp_rk, fetched.clone());
                    fetched
                }
            } else {
                extract_guids(entry)
            };
            let account_key = entry
                .pointer("/User/id")
                .and_then(|v| value_as_string(Some(v)));
            out.push(ActiveSessionItem {
                external_account_key: account_key,
                media_type: media_type.to_string(),
                tmdb_id: guids.tmdb_id,
                tvdb_id: guids.tvdb_id,
                imdb_id: guids.imdb_id,
                season_number: (media_type == "episode")
                    .then(|| value_as_i32(entry.get("parentIndex")))
                    .flatten(),
                episode_number: (media_type == "episode")
                    .then(|| value_as_i32(entry.get("index")))
                    .flatten(),
            });
        }
        Ok(out)
    }

    async fn fetch_metadata_guids(
        &self,
        client: &reqwest::Client,
        base: &str,
        token: &str,
        rating_key: &str,
    ) -> Option<ParsedGuids> {
        if !rating_key.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let url = format!("{base}/library/metadata/{rating_key}?includeGuids=1");
        let res = apply_plex_headers(
            client.get(&url),
            "application/json",
            &self.ctx.instance_client_id,
            Some(token),
        )
        .send()
        .await
        .ok()?;
        if !res.status().is_success() {
            return None;
        }
        let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .ok()?;
        let row = body
            .pointer("/MediaContainer/Metadata/0")?;
        let guids = extract_guids(row);
        (guids.tmdb_id.is_some() || guids.tvdb_id.is_some() || guids.imdb_id.is_some())
            .then_some(guids)
    }

    pub(super) async fn fetch_watch_activity_inner(
        &self,
        watermark_epoch: Option<i64>,
        include_full_reconcile: bool,
    ) -> Result<WatchActivityPage> {
        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;

        let sections = self.fetch_sections(&client, &base, token).await?;
        let mut rating_key_guids: HashMap<String, (ParsedGuids, Option<i32>, Option<i32>)> =
            HashMap::new();
        let mut series_guids: HashMap<String, ParsedGuids> = HashMap::new();
        let mut items: Vec<WatchActivityItem> = Vec::new();
        let mut truncated = false;

        // Fetch show-level GUIDs (type=2) so episode rows always match parent series IDs.
        for section in &sections {
            if !matches!(section.media_type.as_str(), "series" | "anime") {
                continue;
            }
            let mut start = 0usize;
            for _ in 0..PLEX_MAX_SECTION_PAGES {
                let url = format!(
                    "{base}/library/sections/{}/all?type=2&includeGuids=1&X-Plex-Container-Start={start}&X-Plex-Container-Size={PLEX_SECTION_PAGE_SIZE}",
                    section.id
                );
                let res = apply_plex_headers(
                    client.get(&url),
                    "application/json",
                    &self.ctx.instance_client_id,
                    Some(token),
                )
                .send()
                .await
                .map_err(|e| e.without_url())
                .context("Failed to fetch Plex show section items")?;
                if !res.status().is_success() {
                    break;
                }
                let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES).await?;
                let Some(rows) = body
                    .pointer("/MediaContainer/Metadata")
                    .and_then(Value::as_array)
                else {
                    break;
                };
                if rows.is_empty() {
                    break;
                }
                for row in rows {
                    if let Some(rk) = value_as_string(row.get("ratingKey")) {
                        series_guids.insert(rk, extract_guids(row));
                    }
                }
                let total_size = body
                    .pointer("/MediaContainer/totalSize")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                start += rows.len();
                if rows.len() < PLEX_SECTION_PAGE_SIZE || total_size.is_some_and(|t| start >= t) {
                    break;
                }
            }
        }

        // Always load movie/episode GUID maps on full reconcile; on incremental runs we also
        // resolve missing history ratingKeys lazily via /library/metadata/{rk}.
        if include_full_reconcile {
            for section in &sections {
                let plex_type = match section.media_type.as_str() {
                    "movie" => "1",
                    "series" | "anime" => "4",
                    _ => continue,
                };
                let mut start = 0usize;
                for _ in 0..PLEX_MAX_SECTION_PAGES {
                    let url = format!(
                        "{base}/library/sections/{}/all?type={plex_type}&includeGuids=1&X-Plex-Container-Start={start}&X-Plex-Container-Size={PLEX_SECTION_PAGE_SIZE}",
                        section.id
                    );
                    let res = apply_plex_headers(
                        client.get(&url),
                        "application/json",
                        &self.ctx.instance_client_id,
                        Some(token),
                    )
                    .send()
                    .await
                    .map_err(|e| e.without_url())
                    .context("Failed to fetch Plex section items")?;
                    if !res.status().is_success() {
                        return Err(ClassifiedHttpError::from_status_and_headers(
                            res.status(),
                            res.headers(),
                            format!("Plex section {} returned HTTP {}", section.id, res.status()),
                        )
                        .into());
                    }
                    let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES).await?;
                    let meta = body
                        .pointer("/MediaContainer/Metadata")
                        .and_then(Value::as_array);
                    let Some(rows) = meta else {
                        break;
                    };
                    if rows.is_empty() {
                        break;
                    }
                    for row in rows {
                        let is_ep = plex_type == "4";
                        let guids = if is_ep {
                            value_as_string(row.get("grandparentRatingKey"))
                                .and_then(|gp| series_guids.get(&gp).cloned())
                                .unwrap_or_else(|| extract_guids(row))
                        } else {
                            extract_guids(row)
                        };
                        let season_num = is_ep
                            .then(|| value_as_i32(row.get("parentIndex")))
                            .flatten();
                        let ep_num = is_ep.then(|| value_as_i32(row.get("index"))).flatten();
                        if let Some(rk) = value_as_string(row.get("ratingKey")) {
                            rating_key_guids.insert(rk, (guids.clone(), season_num, ep_num));
                        }
                        let view_count = value_as_i32(row.get("viewCount")).unwrap_or(0);
                        let view_offset = value_as_i64(row.get("viewOffset")).unwrap_or(0);
                        let last_viewed =
                            value_as_i64(row.get("lastViewedAt")).and_then(epoch_to_utc);
                        if view_count > 0 || view_offset > 0 {
                            items.push(WatchActivityItem {
                                external_account_key: "1".to_string(),
                                media_type: if is_ep { "episode" } else { "movie" }.to_string(),
                                tmdb_id: guids.tmdb_id,
                                tvdb_id: guids.tvdb_id,
                                imdb_id: guids.imdb_id,
                                season_number: season_num,
                                episode_number: ep_num,
                                play_count: view_count,
                                in_progress: view_offset > 0,
                                last_watched_at: last_viewed,
                            });
                        }
                    }
                    let total_size = body
                        .pointer("/MediaContainer/totalSize")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize);
                    start += rows.len();
                    if rows.len() < PLEX_SECTION_PAGE_SIZE
                        || total_size.is_some_and(|t| start >= t)
                    {
                        break;
                    }
                    if start >= PLEX_MAX_SECTION_PAGES * PLEX_SECTION_PAGE_SIZE {
                        truncated = true;
                    }
                }
            }
        }

        // Paginate multi-user play history sorted newest-first, stopping early at watermark_epoch.
        let mut max_epoch = watermark_epoch;
        let mut hist_start = 0usize;
        for page_idx in 0..PLEX_MAX_HISTORY_PAGES {
            let mut hist_url = format!(
                "{base}/status/sessions/history/all?sort=viewedAt:desc&X-Plex-Container-Start={hist_start}&X-Plex-Container-Size={PLEX_HISTORY_PAGE_SIZE}"
            );
            if let Some(wm) = watermark_epoch {
                hist_url.push_str(&format!("&viewedAt%3E%3D={wm}"));
            }
            let hist_res = apply_plex_headers(
                client.get(&hist_url),
                "application/json",
                &self.ctx.instance_client_id,
                Some(token),
            )
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to fetch Plex /status/sessions/history/all")?;

            if !hist_res.status().is_success() {
                return Err(ClassifiedHttpError::from_status_and_headers(
                    hist_res.status(),
                    hist_res.headers(),
                    format!(
                        "Plex /status/sessions/history/all returned HTTP {}",
                        hist_res.status()
                    ),
                )
                .into());
            }

            let hist_body: Value = read_limited_json(hist_res, DEFAULT_MAX_RESPONSE_BYTES).await?;
            let Some(rows) = hist_body
                .pointer("/MediaContainer/Metadata")
                .and_then(Value::as_array)
            else {
                break;
            };
            if rows.is_empty() {
                break;
            }
            let mut hit_watermark = false;
            for row in rows {
                let viewed_at = value_as_i64(row.get("viewedAt"));
                if let (Some(wm), Some(va)) = (watermark_epoch, viewed_at)
                    && va < wm
                {
                    hit_watermark = true;
                    break;
                }
                if let Some(va) = viewed_at {
                    max_epoch = Some(max_epoch.map_or(va, |prev| prev.max(va)));
                }
                let raw_type = row
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let media_type = match raw_type.as_str() {
                    "movie" => "movie",
                    "episode" => "episode",
                    _ => continue,
                };
                let rk = value_as_string(row.get("ratingKey"));
                let gp_rk = value_as_string(row.get("grandparentRatingKey"));
                let inline_guids = extract_guids(row);
                let (guids, mapped_season, mapped_ep) = if media_type == "episode"
                    && let Some(ref gp) = gp_rk
                    && let Some(sg) = series_guids.get(gp)
                    && (sg.tmdb_id.is_some() || sg.tvdb_id.is_some() || sg.imdb_id.is_some())
                {
                    (sg.clone(), None, None)
                } else if inline_guids.tmdb_id.is_some()
                    || inline_guids.tvdb_id.is_some()
                    || inline_guids.imdb_id.is_some()
                {
                    (inline_guids, None, None)
                } else if let Some(ref k) = rk
                    && let Some((g, s, e)) = rating_key_guids.get(k)
                {
                    (g.clone(), *s, *e)
                } else if let Some(ref k) = rk
                    && let Some(fetched) =
                        self.fetch_metadata_guids(&client, &base, token, k).await
                {
                    rating_key_guids.insert(k.clone(), (fetched.clone(), None, None));
                    (fetched, None, None)
                } else {
                    (inline_guids, None, None)
                };
                let account_key =
                    value_as_string(row.get("accountID")).unwrap_or_else(|| "1".to_string());
                items.push(WatchActivityItem {
                    external_account_key: account_key,
                    media_type: media_type.to_string(),
                    tmdb_id: guids.tmdb_id,
                    tvdb_id: guids.tvdb_id,
                    imdb_id: guids.imdb_id,
                    season_number: (media_type == "episode")
                        .then(|| value_as_i32(row.get("parentIndex")).or(mapped_season))
                        .flatten(),
                    episode_number: (media_type == "episode")
                        .then(|| value_as_i32(row.get("index")).or(mapped_ep))
                        .flatten(),
                    play_count: 1,
                    in_progress: false,
                    last_watched_at: viewed_at.and_then(epoch_to_utc),
                });
            }
            if hit_watermark || rows.len() < PLEX_HISTORY_PAGE_SIZE {
                break;
            }
            hist_start += rows.len();
            let total_size = hist_body
                .pointer("/MediaContainer/totalSize")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            if total_size.is_some_and(|t| hist_start >= t) {
                break;
            }
            if page_idx + 1 == PLEX_MAX_HISTORY_PAGES {
                truncated = true;
            }
        }

        Ok(WatchActivityPage {
            items,
            max_history_epoch: max_epoch,
            did_full_reconcile: include_full_reconcile,
            truncated,
        })
    }
}

#[cfg(test)]
mod tests {
    use marquee_domain::MediaServerType;
    use secrecy::SecretString;
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::http::HttpClientFactory;
    use crate::media_servers::{MediaServerConfig, MediaServerContext};

    use super::*;

    fn client(base_url: String) -> PlexMediaServerClient {
        PlexMediaServerClient::new(
            MediaServerConfig {
                server_type: MediaServerType::Plex,
                base_url,
                api_token: SecretString::from("plex-secret".to_string()),
                allow_insecure_tls: false,
                path_mappings: vec![],
            },
            MediaServerContext::new(HttpClientFactory::new_default(), "marquee-test"),
        )
    }

    #[tokio::test]
    async fn plex_watch_activity_and_active_sessions_parse_guids_and_accounts() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .and(header("X-Plex-Token", "plex-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "Directory": [{
                        "key": "1",
                        "title": "Movies",
                        "type": "movie",
                        "Location": [{ "path": "/movies" }]
                    }]
                }
            })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/sections/1/all"))
            .and(header("X-Plex-Token", "plex-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "totalSize": 1,
                    "Metadata": [{
                        "ratingKey": "99",
                        "type": "movie",
                        "viewCount": 2,
                        "lastViewedAt": 1700000100,
                        "Guid": [{ "id": "tmdb://550" }, { "id": "imdb://tt0137523" }]
                    }]
                }
            })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/status/sessions/history/all"))
            .and(header("X-Plex-Token", "plex-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "Metadata": [{
                        "ratingKey": "99",
                        "accountID": 42,
                        "type": "movie",
                        "viewedAt": 1700000500
                    }]
                }
            })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/status/sessions"))
            .and(header("X-Plex-Token", "plex-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "Metadata": [{
                        "type": "movie",
                        "User": { "id": "42" },
                        "Guid": [{ "id": "tmdb://550" }]
                    }]
                }
            })))
            .mount(&srv)
            .await;

        let c = client(srv.uri());
        let page = c.fetch_watch_activity_inner(None, true).await.unwrap();
        assert!(page.did_full_reconcile);
        assert!(!page.truncated);
        assert_eq!(page.max_history_epoch, Some(1_700_000_500));
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[1].external_account_key, "42");
        assert_eq!(page.items[1].tmdb_id, Some(550));

        let sessions = c.fetch_active_sessions_inner().await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].tmdb_id, Some(550));
        assert_eq!(sessions[0].external_account_key.as_deref(), Some("42"));
    }
}

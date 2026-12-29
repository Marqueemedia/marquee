//! TheXEM (`/map/all`) episode mapping adapter with instance-owned short-TTL caching.
//!
//! Owns `AnimeClient::fetch_xem_mappings`, `fetch_xem_by_tvdb`, and `fetch_xem_by_anidb`, plus
//! tolerant deserialization of TheXEM's polymorphic `"data"` field. Does *not* own AniList
//! (`anime::anilist`), Fribb (`anime::fribb`), or episode correlation (`anime::correlate`).
//! Invariants: executes all HTTP requests via `HttpResilience` with redirects disabled; caches
//! mapping lookups in the instance-owned `moka::future::Cache`.

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde::Deserialize;

use crate::http::{DEFAULT_MAX_RESPONSE_BYTES, read_limited_json};
use crate::metadata::send_with_resilience;
use crate::resilience::ClassifiedHttpError;

use super::dto::XemEpisodeMapping;
use super::{AnimeClient, XEM_TIMEOUT};

#[derive(Deserialize)]
struct XemResponse {
    result: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    data: serde_json::Value,
}

#[derive(Deserialize)]
struct XemDataRow {
    tvdb: Option<XemNumSet>,
    scene: Option<XemNumSet>,
    anidb: Option<XemNumSet>,
}

#[derive(Deserialize)]
struct XemNumSet {
    season: Option<i32>,
    episode: Option<i32>,
    absolute: Option<i32>,
}

/// TheXEM returns `"data": "no show with that id found"` (a string), `"data": null`, or an empty
/// object when a mapping does not exist. Extract valid mapping rows safely from arrays only.
fn extract_xem_rows(val: serde_json::Value) -> (Vec<XemDataRow>, Option<String>) {
    match val {
        serde_json::Value::Array(items) => {
            let mut rows = Vec::with_capacity(items.len());
            for item in items {
                if let Ok(row) = serde_json::from_value::<XemDataRow>(item) {
                    rows.push(row);
                }
            }
            (rows, None)
        }
        serde_json::Value::String(s) => (Vec::new(), Some(s)),
        _ => (Vec::new(), None),
    }
}

impl AnimeClient {
    /// Fetches TheXEM scene/TVDB/AniDB episode mappings for `origin` (`"tvdb"` or `"anidb"`).
    /// Successful results are cached in an instance-owned short-TTL cache.
    pub async fn fetch_xem_mappings(&self, origin: &str, id: i32) -> Result<Vec<XemEpisodeMapping>> {
        if id <= 0 {
            return Ok(Vec::new());
        }
        let clean_origin = origin.trim().to_ascii_lowercase();
        if !matches!(clean_origin.as_str(), "tvdb" | "anidb") {
            bail!("Unsupported TheXEM origin '{origin}'; expected 'tvdb' or 'anidb'");
        }

        let cache_key = (clean_origin.clone(), id);
        if let Some(cached) = self.xem_cache.get(&cache_key).await {
            return Ok(cached);
        }

        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/map/all", self.xem_base_url);
        let id_str = id.to_string();
        let res = send_with_resilience(&self.resilience, "thexem", || {
            client
                .get(&url)
                .timeout(XEM_TIMEOUT)
                .query(&[("id", id_str.as_str()), ("origin", clean_origin.as_str())])
        })
        .await
        .context("TheXEM request failed")?;

        if res.status() == StatusCode::NOT_FOUND {
            self.xem_cache.insert(cache_key, Vec::new()).await;
            return Ok(Vec::new());
        }
        if !res.status().is_success() {
            let status = res.status();
            return Err(ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("TheXEM returned HTTP {status}"),
            )
            .into());
        }

        let parsed: XemResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid TheXEM JSON")?;
        let (rows, data_msg) = extract_xem_rows(parsed.data);
        if parsed.result.as_deref() != Some("success") {
            let msg = parsed
                .message
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            let detail = data_msg.as_deref().unwrap_or("").to_ascii_lowercase();
            let is_miss = |s: &str| {
                s.contains("no single match")
                    || s.contains("no show")
                    || s.contains("does not exist")
                    || s.contains("no data")
                    || s.contains("not found")
            };
            if is_miss(&msg) || is_miss(&detail) {
                self.xem_cache.insert(cache_key, Vec::new()).await;
                return Ok(Vec::new());
            }
            if msg.is_empty() && detail.is_empty() {
                // Unknown empty failure shape: return empty without poisoning the 15m cache.
                return Ok(Vec::new());
            }
            bail!(
                "TheXEM returned failure: {}",
                parsed
                    .message
                    .as_deref()
                    .or(data_msg.as_deref())
                    .unwrap_or("")
            );
        }

        let mut out = Vec::new();
        for row in rows {
            let tvdb_pair = row
                .tvdb
                .as_ref()
                .and_then(|t| Some((t.season?, t.episode?)));
            let has_tvdb_abs = row.tvdb.as_ref().is_some_and(|t| t.absolute.is_some());
            let has_anidb = row.anidb.as_ref().is_some_and(|a| {
                (a.season.is_some() && a.episode.is_some()) || a.absolute.is_some()
            });
            if tvdb_pair.is_none() && !has_tvdb_abs && !has_anidb {
                continue;
            }
            let scene = row.scene;
            let anidb = row.anidb;
            out.push(XemEpisodeMapping {
                tvdb_season: tvdb_pair.map(|(s, _)| s),
                tvdb_episode: tvdb_pair.map(|(_, e)| e),
                tvdb_absolute: row.tvdb.and_then(|t| t.absolute),
                scene_season: scene.as_ref().and_then(|x| x.season),
                scene_episode: scene.as_ref().and_then(|x| x.episode),
                scene_absolute: scene.as_ref().and_then(|x| x.absolute),
                anidb_season: anidb.as_ref().and_then(|x| x.season),
                anidb_episode: anidb.as_ref().and_then(|x| x.episode),
                anidb_absolute: anidb.as_ref().and_then(|x| x.absolute),
            });
        }
        self.xem_cache.insert(cache_key, out.clone()).await;
        Ok(out)
    }

    pub async fn fetch_xem_by_tvdb(&self, tvdb_id: i32) -> Result<Vec<XemEpisodeMapping>> {
        self.fetch_xem_mappings("tvdb", tvdb_id).await
    }

    pub async fn fetch_xem_by_anidb(&self, anidb_id: i32) -> Result<Vec<XemEpisodeMapping>> {
        self.fetch_xem_mappings("anidb", anidb_id).await
    }
}

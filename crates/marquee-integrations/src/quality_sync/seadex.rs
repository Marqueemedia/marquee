//! SeaDex (`releases.moe`) PocketBase API client and anime release matcher.
//!
//! Owns `SeaDexClient`, `SeaDexEntry`, `SeaDexRelease`, and `match_release_to_seadex` for fetching
//! curated anime release recommendations by AniList ID. Does *not* own AniList/Fribb ID mapping
//! (`metadata/anime.rs`) or quality-profile scoring (`marquee-domain::quality`).
//! Invariants: instance-owned 6h Moka cache via `try_get_with` (never caches 429/5xx/transport errors) and SSRF-checked base URL.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use moka::future::Cache;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

use marquee_domain::parser::ParsedRelease;
use marquee_domain::quality::SeaDexMatch;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, deserialize_null_default, read_limited_json,
    redact_url_secrets, validate_base_url,
};
use crate::resilience::HttpResilience;

pub const DEFAULT_SEADEX_BASE_URL: &str = "https://releases.moe";

const SEADEX_TIMEOUT: Duration = Duration::from_secs(6);
const SEADEX_CACHE_CAPACITY: u64 = 2_000;
const SEADEX_CACHE_TTL_SECS: u64 = 6 * 3600;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SeaDexRelease {
    pub id: String,
    pub release_group: String,
    pub info_hash: Option<String>,
    pub url: Option<String>,
    pub is_best: bool,
    pub dual_audio: bool,
    pub tracker: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SeaDexEntry {
    pub anilist_id: i32,
    pub notes: Option<String>,
    pub releases: Vec<SeaDexRelease>,
}

#[derive(Deserialize)]
struct PocketBaseListResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    items: Vec<SeaDexEntryRaw>,
}

#[derive(Deserialize)]
struct SeaDexEntryRaw {
    #[serde(rename = "alID")]
    al_id: i32,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    expand: Option<SeaDexExpandRaw>,
}

#[derive(Deserialize)]
struct SeaDexExpandRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    trs: Vec<SeaDexTorrentRaw>,
}

#[derive(Deserialize)]
struct SeaDexTorrentRaw {
    #[serde(default)]
    id: String,
    #[serde(rename = "releaseGroup", default)]
    release_group: String,
    #[serde(rename = "infoHash", default)]
    info_hash: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(rename = "isBest", default)]
    is_best: bool,
    #[serde(rename = "dualAudio", default)]
    dual_audio: bool,
    #[serde(default)]
    tracker: Option<String>,
}

/// Hardened SeaDex (releases.moe) PocketBase client with an instance-owned 6h Moka cache.
/// Never caches 5xx/429/transport errors and validates URLs against cloud metadata SSRF.
#[derive(Clone)]
pub struct SeaDexClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    cache: Cache<i32, Option<SeaDexEntry>>,
}

impl std::fmt::Debug for SeaDexClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeaDexClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .finish()
    }
}

impl SeaDexClient {
    pub fn new(http: HttpClientFactory, base_url: impl AsRef<str>) -> Result<Self> {
        let clean_base = validate_base_url(base_url.as_ref(), DEFAULT_SEADEX_BASE_URL)?;

        let cache = Cache::builder()
            .max_capacity(SEADEX_CACHE_CAPACITY)
            .time_to_live(Duration::from_secs(SEADEX_CACHE_TTL_SECS))
            .build();

        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean_base,
            cache,
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Fetch SeaDex curated release recommendations for an AniList ID.
    ///
    /// Cache behavior: uses `Cache::try_get_with` so concurrent misses coalesce and
    /// transient failures (`429`, `5xx`, transport/parse errors) are NEVER cached.
    pub async fn fetch_entry(&self, anilist_id: i32) -> Result<Option<SeaDexEntry>> {
        if anilist_id <= 0 {
            return Ok(None);
        }

        self.cache
            .try_get_with(anilist_id, async { self.fetch_entry_live(anilist_id).await })
            .await
            .map_err(|err| anyhow::anyhow!("{err}"))
    }

    async fn fetch_entry_live(&self, anilist_id: i32) -> Result<Option<SeaDexEntry>> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/api/collections/entries/records", self.base_url);
        let filter = format!("(alID={anilist_id})");
        let res = self
            .resilience
            .send_with_retry("seadex", || {
                client
                    .get(&url)
                    .timeout(SEADEX_TIMEOUT)
                    .query(&[("filter", filter.as_str()), ("expand", "trs")])
            })
            .await
            .context("SeaDex API request failed")?;

        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            bail!("SeaDex API returned HTTP {}", res.status());
        }

        let parsed: PocketBaseListResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid SeaDex JSON")?;
        let Some(first) = parsed.items.into_iter().find(|item| item.al_id == anilist_id) else {
            return Ok(None);
        };

        let releases: Vec<SeaDexRelease> = first
            .expand
            .map(|e| {
                e.trs
                    .into_iter()
                    .filter(|t| {
                        !t.release_group.trim().is_empty()
                            || t.info_hash
                                .as_deref()
                                .map(str::trim)
                                .is_some_and(|h| !h.is_empty())
                    })
                    .map(|t| SeaDexRelease {
                        id: t.id,
                        release_group: t.release_group.trim().to_string(),
                        info_hash: t
                            .info_hash
                            .map(|h| h.trim().to_ascii_lowercase())
                            .filter(|h| h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit())),
                        url: t.url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()),
                        is_best: t.is_best,
                        dual_audio: t.dual_audio,
                        tracker: t
                            .tracker
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty()),
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(Some(SeaDexEntry {
            anilist_id: first.al_id,
            notes: first
                .notes
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            releases,
        }))
    }
}

/// Match a candidate release (by infohash first, then release group) against a SeaDex entry.
pub fn match_release_to_seadex(
    entry: &SeaDexEntry,
    info_hash: Option<&str>,
    parsed: &ParsedRelease,
) -> Option<SeaDexMatch> {
    let cand_hash = info_hash
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|h| h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()));
    if let Some(ref lower) = cand_hash {
        let best_hash = entry
            .releases
            .iter()
            .filter(|r| r.info_hash.as_deref() == Some(lower.as_str()))
            .max_by_key(|r| (r.is_best, r.dual_audio));
        if let Some(hit) = best_hash {
            return Some(SeaDexMatch {
                is_best: hit.is_best,
                dual_audio: hit.dual_audio,
                release_group: (!hit.release_group.is_empty()).then(|| hit.release_group.clone()),
                matched_by: "infohash".to_string(),
                notes: entry.notes.clone(),
            });
        }
    }

    if let Some(group) = parsed
        .release_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let group_rows: Vec<&SeaDexRelease> = entry
            .releases
            .iter()
            .filter(|r| r.release_group.eq_ignore_ascii_case(group))
            .collect();
        // When the candidate has a verified infohash and every SeaDex entry for this group has a
        // non-redacted infohash that mismatches, do not falsely credit a different release.
        if cand_hash.is_some()
            && !group_rows.is_empty()
            && group_rows.iter().all(|r| r.info_hash.is_some())
        {
            return None;
        }
        let best_hit = group_rows
            .into_iter()
            .max_by_key(|r| (r.is_best, r.dual_audio == parsed.dual_audio, r.dual_audio));
        if let Some(hit) = best_hit {
            return Some(SeaDexMatch {
                is_best: hit.is_best,
                dual_audio: hit.dual_audio,
                release_group: Some(hit.release_group.clone()),
                matched_by: "group".to_string(),
                notes: entry.notes.clone(),
            });
        }
    }

    None
}

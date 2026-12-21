//! Fribb `anime-lists` (`anime-list-full.json`) downloader and streaming JSON deserializer.
//!
//! Owns `AnimeClient::sync_fribb_index`, tolerant field deserializers (`FribbStreamVisitor`),
//! and SSRF-safe manual redirect handling. Does *not* own AniList (`anime::anilist`), TheXEM
//! (`anime::xem`), or episode correlation (`anime::correlate`).
//! Invariants: preserves `If-None-Match` across safe redirects, blocks public→private SSRF hops,
//! caps payloads at `FRIBB_MAX_BYTES`, and runs JSON parsing on `spawn_blocking`.

use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer};
use url::Url;

use crate::http::{is_blocked_metadata_ip, read_limited_bytes, reject_cloud_metadata_url};
use crate::metadata::send_with_resilience;

use super::anilist::non_empty_trimmed_opt;
use super::dto::{FribbEntry, FribbIndex, FribbSyncResult};
use super::{AnimeClient, FRIBB_MAX_BYTES, FRIBB_TIMEOUT};

#[derive(Deserialize)]
#[serde(untagged)]
enum FlexibleIntRaw {
    Int(i64),
    Str(String),
    Bool(bool),
}

fn is_sentinel_str(trimmed: &str) -> bool {
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed.eq_ignore_ascii_case("n/a")
        || trimmed.eq_ignore_ascii_case("na")
        || trimmed.eq_ignore_ascii_case("unknown")
        || trimmed == "-"
}

fn deserialize_flexible_int_min<'de, D>(
    deserializer: D,
    min_val: i64,
) -> std::result::Result<Option<i32>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<FlexibleIntRaw>::deserialize(deserializer)?;
    match opt {
        None | Some(FlexibleIntRaw::Bool(false)) => Ok(None),
        Some(FlexibleIntRaw::Bool(true)) => {
            Err(serde::de::Error::custom("unexpected boolean true for ID"))
        }
        Some(FlexibleIntRaw::Int(n)) => {
            Ok(i32::try_from(n).ok().filter(|&id| i64::from(id) >= min_val))
        }
        Some(FlexibleIntRaw::Str(s)) => {
            let trimmed = s.trim();
            if is_sentinel_str(trimmed) {
                return Ok(None);
            }
            let n = trimmed
                .parse::<i64>()
                .map_err(|_| serde::de::Error::custom("expected integer or numeric string"))?;
            Ok(i32::try_from(n).ok().filter(|&id| i64::from(id) >= min_val))
        }
    }
}

fn deserialize_flexible_positive_int<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<i32>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_flexible_int_min(deserializer, 1)
}

fn deserialize_flexible_non_negative_int<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<i32>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_flexible_int_min(deserializer, 0)
}

fn is_private_or_loopback_host(url: &Url) -> bool {
    let Some(host) = url.host_str().map(str::trim) else {
        return true;
    };
    let clean = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if clean == "localhost" || clean.ends_with(".localhost") || clean.ends_with(".local") {
        return true;
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        return is_blocked_metadata_ip(ip)
            || match ip.to_canonical() {
                IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
                IpAddr::V6(v6) => {
                    v6.is_loopback()
                        || (v6.segments()[0] & 0xfe00) == 0xfc00
                        || (v6.segments()[0] & 0xffc0) == 0xfe80
                }
            };
    }
    false
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FribbTmdbId {
    Int(i64),
    Str(String),
    Bool(bool),
    Obj {
        #[serde(default, deserialize_with = "deserialize_flexible_positive_int")]
        tv: Option<i32>,
        #[serde(default, deserialize_with = "deserialize_flexible_positive_int")]
        movie: Option<i32>,
    },
}

impl FribbTmdbId {
    fn as_id(&self) -> Option<i32> {
        match self {
            Self::Int(v) => i32::try_from(*v).ok().filter(|&id| id > 0),
            Self::Str(s) => s.trim().parse::<i32>().ok().filter(|&id| id > 0),
            Self::Bool(false) | Self::Bool(true) => None,
            Self::Obj { tv, movie } => (*tv).or(*movie),
        }
    }
}

#[derive(Deserialize)]
struct FribbSeasonMap {
    #[serde(default, deserialize_with = "deserialize_flexible_non_negative_int")]
    tmdb: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_flexible_non_negative_int")]
    tvdb: Option<i32>,
}

#[derive(Deserialize)]
struct FribbEntryRaw {
    #[serde(default, deserialize_with = "deserialize_flexible_positive_int")]
    anilist_id: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_flexible_positive_int")]
    anidb_id: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_flexible_positive_int")]
    mal_id: Option<i32>,
    #[serde(default)]
    themoviedb_id: Option<FribbTmdbId>,
    #[serde(default, deserialize_with = "deserialize_flexible_positive_int")]
    thetvdb_id: Option<i32>,
    #[serde(default)]
    imdb_id: Option<String>,
    #[serde(rename = "type", default)]
    entry_type: Option<String>,
    #[serde(default)]
    season: Option<FribbSeasonMap>,
}

fn normalize_fribb_type(raw: Option<&str>) -> String {
    match raw.unwrap_or("").trim().to_ascii_uppercase().as_str() {
        "MOVIE" => "movie".to_string(),
        "OVA" => "ova".to_string(),
        "ONA" => "ona".to_string(),
        "SPECIAL" => "special".to_string(),
        _ => "tv".to_string(),
    }
}

fn deterministic_mapping_id(e: &FribbEntryRaw, idx: usize) -> String {
    if let Some(al) = e.anilist_id {
        format!("fribb:al:{al}")
    } else if let Some(adb) = e.anidb_id {
        format!("fribb:adb:{adb}")
    } else if let Some(mal) = e.mal_id {
        format!("fribb:mal:{mal}")
    } else {
        format!("fribb:row:{idx}")
    }
}

struct FribbStreamVisitor {
    etag: Option<String>,
}

impl<'de> serde::de::Visitor<'de> for FribbStreamVisitor {
    type Value = (usize, usize, Arc<FribbIndex>);

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON array of Fribb anime mapping entries")
    }

    fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        let mut total_parsed = 0usize;
        let mut skipped_malformed = 0usize;
        let mut seen_ids = HashSet::new();
        let mut entries = Vec::new();

        while let Some(val) = seq.next_element::<serde_json::Value>()? {
            let idx = total_parsed;
            total_parsed += 1;
            let Ok(e) = serde_json::from_value::<FribbEntryRaw>(val) else {
                skipped_malformed += 1;
                continue;
            };
            let tmdb_id = e.themoviedb_id.as_ref().and_then(FribbTmdbId::as_id);
            let id_count = [
                e.anilist_id.is_some(),
                e.anidb_id.is_some(),
                e.mal_id.is_some(),
                tmdb_id.is_some(),
                e.thetvdb_id.is_some(),
            ]
            .into_iter()
            .filter(|&b| b)
            .count();
            if id_count < 2 {
                continue;
            }

            let id = deterministic_mapping_id(&e, idx);
            if !seen_ids.insert(id.clone()) {
                continue;
            }

            let (season_tmdb, season_tvdb) = match e.season {
                Some(s) => (s.tmdb, s.tvdb),
                None => (None, None),
            };

            entries.push(FribbEntry {
                id,
                anilist_id: e.anilist_id,
                anidb_id: e.anidb_id,
                mal_id: e.mal_id,
                tmdb_id,
                tvdb_id: e.thetvdb_id,
                imdb_id: non_empty_trimmed_opt(e.imdb_id),
                media_type: normalize_fribb_type(e.entry_type.as_deref()),
                season_tmdb,
                season_tvdb,
            });
        }

        let index = Arc::new(FribbIndex::from_entries(self.etag, entries));
        Ok((total_parsed, skipped_malformed, index))
    }
}

impl AnimeClient {
    /// Downloads and streams Fribb's `anime-list-full.json` with ETag revalidation (preserved
    /// across safe CDN/mirror redirects) and SSRF-safe redirect handling, updating the
    /// instance-owned `FribbIndex` cache.
    pub async fn sync_fribb_index(&self, if_none_match: Option<&str>) -> Result<FribbSyncResult> {
        const MAX_FRIBB_REDIRECTS: usize = 5;
        let _guard = self.fribb_sync_lock.lock().await;
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let initial_url = Url::parse(&self.fribb_url).context("Invalid Fribb URL")?;
        let initial_is_private = is_private_or_loopback_host(&initial_url);
        let mut current_url = initial_url;
        let clean_etag = if_none_match
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let res = 'redir: {
            for hop in 0..=MAX_FRIBB_REDIRECTS {
                reject_cloud_metadata_url(current_url.as_str())?;
                let req_url = current_url.to_string();
                let res = send_with_resilience(&self.resilience, "fribb", || {
                    let mut req = client.get(&req_url).timeout(FRIBB_TIMEOUT);
                    // Preserve `If-None-Match` across safe redirects (non-sensitive cache validator).
                    if let Some(ref etag) = clean_etag {
                        req = req.header(reqwest::header::IF_NONE_MATCH, etag);
                    }
                    req
                })
                .await
                .context("Failed to fetch Fribb anime-lists")?;

                if matches!(
                    res.status(),
                    StatusCode::MOVED_PERMANENTLY
                        | StatusCode::FOUND
                        | StatusCode::SEE_OTHER
                        | StatusCode::TEMPORARY_REDIRECT
                        | StatusCode::PERMANENT_REDIRECT
                ) {
                    if hop == MAX_FRIBB_REDIRECTS {
                        bail!("Fribb exceeded maximum safe redirect hops ({MAX_FRIBB_REDIRECTS})");
                    }
                    let location = res
                        .headers()
                        .get(reqwest::header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .context("Fribb redirect missing Location header")?;
                    if location.chars().any(char::is_control) {
                        bail!("Fribb redirect Location contains disallowed control characters");
                    }
                    let next_url = current_url
                        .join(location)
                        .context("Invalid Fribb redirect Location URL")?;
                    reject_cloud_metadata_url(next_url.as_str())?;
                    if !initial_is_private && is_private_or_loopback_host(&next_url) {
                        bail!(
                            "Blocked Fribb redirect from public origin to private/loopback address"
                        );
                    }
                    current_url = next_url;
                    continue;
                }

                break 'redir res;
            }
            unreachable!("Fribb redirect loop always breaks or returns Err")
        };

        if res.status() == StatusCode::NOT_MODIFIED {
            return Ok(FribbSyncResult::SkippedNotModified);
        }
        if !res.status().is_success() {
            bail!("Fribb anime-lists returned HTTP {}", res.status());
        }

        let new_etag = res
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let bytes = read_limited_bytes(res, FRIBB_MAX_BYTES)
            .await
            .context("Failed reading Fribb anime-lists body")?;

        let parsed_etag = new_etag.clone();
        let (total_parsed, skipped_malformed, index) = tokio::task::spawn_blocking(move || {
            let mut de = serde_json::Deserializer::from_slice(&bytes);
            let parsed = serde::de::Deserializer::deserialize_seq(
                &mut de,
                FribbStreamVisitor { etag: parsed_etag },
            )
            .context("Invalid Fribb anime-lists top-level JSON")?;
            de.end().context("Trailing data in Fribb anime-lists JSON")?;
            Ok::<_, anyhow::Error>(parsed)
        })
        .await
        .context("Fribb index parse task panicked")??;

        let indexed = index.len();
        {
            let mut guard = self
                .fribb_cache
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *guard = Some(Arc::clone(&index));
        }

        Ok(FribbSyncResult::Updated {
            etag: new_etag,
            total_parsed,
            skipped_malformed,
            indexed,
            index,
        })
    }
}

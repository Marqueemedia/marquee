//! Fribb `anime-lists` (`anime-list-full.json`) downloader and streaming JSON deserializer.
//!
//! Owns `AnimeClient::sync_fribb_index`, tolerant field deserializers (`FribbStreamVisitor`),
//! and SSRF-safe manual redirect handling. Does *not* own AniList (`anime::anilist`), TheXEM
//! (`anime::xem`), or episode correlation (`anime::correlate`).
//! Invariants: preserves `If-None-Match` across safe redirects, blocks public→private SSRF hops,
//! caps payloads at `FRIBB_MAX_BYTES`, and runs JSON parsing on `spawn_blocking`.

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer};
use url::Url;

use crate::http::{
    is_public_origin_url, read_limited_bytes, reject_cloud_metadata_url, validate_redirect_target,
};
use crate::metadata::send_with_resilience;
use crate::resilience::ClassifiedHttpError;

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
    fn as_id(&self, is_movie: bool) -> Option<i32> {
        match self {
            Self::Int(v) => i32::try_from(*v).ok().filter(|&id| id > 0),
            Self::Str(s) => s.trim().parse::<i32>().ok().filter(|&id| id > 0),
            Self::Bool(false) | Self::Bool(true) => None,
            Self::Obj { tv, movie } => {
                if is_movie {
                    (*movie).or(*tv)
                } else {
                    (*tv).or(*movie)
                }
            }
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

#[derive(Deserialize)]
#[serde(untagged)]
enum FribbStreamElem {
    Entry(FribbEntryRaw),
    Malformed(serde::de::IgnoredAny),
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

        while let Some(elem) = seq.next_element::<FribbStreamElem>()? {
            let idx = total_parsed;
            total_parsed += 1;
            let FribbStreamElem::Entry(e) = elem else {
                skipped_malformed += 1;
                continue;
            };
            let media_type = normalize_fribb_type(e.entry_type.as_deref());
            let tmdb_id = e
                .themoviedb_id
                .as_ref()
                .and_then(|id| id.as_id(media_type == "movie"));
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
                media_type,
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
        let initial_url = Url::parse(&self.fribb_url).context("Invalid Fribb URL")?;
        let mut entered_public = is_public_origin_url(&initial_url);
        let mut current_url = initial_url;
        let clean_etag = if_none_match
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let res = 'redir: {
            for hop in 0..=MAX_FRIBB_REDIRECTS {
                reject_cloud_metadata_url(current_url.as_str())?;
                let client = if entered_public {
                    self.http
                        .get_or_build_public_only_no_redirects(false, None)
                        .await?
                } else {
                    self.http.get_or_build_no_redirects(false, None).await?
                };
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
                    current_url =
                        validate_redirect_target(&current_url, location, entered_public)
                            .await
                            .context("Blocked unsafe Fribb redirect")?;
                    entered_public |= is_public_origin_url(&current_url);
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
            let status = res.status();
            return Err(ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("Fribb anime-lists returned HTTP {status}"),
            )
            .into());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fribb_tmdb_obj_prefers_movie_for_movies_and_tv_for_series() {
        let obj: FribbTmdbId = serde_json::from_str(r#"{"tv": 100, "movie": 200}"#).unwrap();
        assert_eq!(obj.as_id(true), Some(200));
        assert_eq!(obj.as_id(false), Some(100));

        let tv_only: FribbTmdbId = serde_json::from_str(r#"{"tv": 100}"#).unwrap();
        assert_eq!(tv_only.as_id(true), Some(100));
        assert_eq!(tv_only.as_id(false), Some(100));

        let bool_false: FribbTmdbId = serde_json::from_str("false").unwrap();
        assert_eq!(bool_false.as_id(true), None);
        assert_eq!(bool_false.as_id(false), None);
    }
}

//! Remote HTTP fetchers and streaming parsers for AniList GraphQL, Fribb `anime-lists`, and TheXEM.
//!
//! Owns `AnimeClient::fetch_anilist_by_id`, `search_anilist_by_title`, `sync_fribb_index`,
//! `fetch_xem_mappings`, `fetch_xem_by_tvdb`, and `fetch_xem_by_anidb`, plus all wire DTOs and
//! tolerant deserializers (`FribbStreamVisitor`, `deserialize_xem_data`). Does *not* own episode
//! correlation (`anime::correlate`).
//! Invariants: all HTTP calls go through `HttpResilience`; Fribb redirects block public→private
//! SSRF hops and cap payloads at `FRIBB_MAX_BYTES`; parsing runs on `spawn_blocking`.

use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer};
use url::Url;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, is_blocked_metadata_ip, read_limited_bytes, read_limited_json,
    reject_cloud_metadata_url,
};
use crate::metadata::{deserialize_null_default, send_with_resilience};

use super::dto::{
    AniListMediaInfo, AniListNextAiring, AniListRelation, FribbEntry, FribbIndex, FribbSyncResult,
    XemEpisodeMapping,
};
use super::{ANILIST_TIMEOUT, AnimeClient, FRIBB_MAX_BYTES, FRIBB_TIMEOUT, XEM_TIMEOUT};

const ANILIST_BY_ID_QUERY: &str = r#"
query ($id: Int) {
  Media(id: $id, type: ANIME) {
    id
    idMal
    format
    status
    episodes
    title {
      romaji
      english
      native
    }
    synonyms
    nextAiringEpisode {
      episode
      airingAt
    }
    relations {
      edges {
        relationType
        node {
          id
          format
          title {
            romaji
            english
          }
        }
      }
    }
  }
}
"#;

const ANILIST_SEARCH_QUERY: &str = r#"
query ($search: String) {
  Page(page: 1, perPage: 5) {
    media(search: $search, type: ANIME, sort: POPULARITY_DESC) {
      id
      idMal
      format
      status
      episodes
      title {
        romaji
        english
        native
      }
      synonyms
      nextAiringEpisode {
        episode
        airingAt
      }
      relations {
        edges {
          relationType
          node {
            id
            format
            title {
              romaji
              english
            }
          }
        }
      }
    }
  }
}
"#;

#[derive(Deserialize)]
struct AniListErrorItem {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    status: Option<i32>,
}

#[derive(Deserialize)]
struct AniListSingleResponse {
    data: Option<AniListSingleData>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    errors: Vec<AniListErrorItem>,
}

#[derive(Deserialize)]
struct AniListSingleData {
    #[serde(rename = "Media")]
    media: Option<AniListMediaRaw>,
}

#[derive(Deserialize)]
struct AniListPageResponse {
    data: Option<AniListPageData>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    errors: Vec<AniListErrorItem>,
}

#[derive(Deserialize)]
struct AniListPageData {
    #[serde(rename = "Page")]
    page: Option<AniListPageInner>,
}

#[derive(Deserialize)]
struct AniListPageInner {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    media: Vec<Option<AniListMediaRaw>>,
}

#[derive(Deserialize)]
struct AniListMediaRaw {
    id: i32,
    #[serde(rename = "idMal")]
    id_mal: Option<i32>,
    format: Option<String>,
    status: Option<String>,
    episodes: Option<i32>,
    title: Option<AniListTitleRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    synonyms: Vec<Option<String>>,
    #[serde(rename = "nextAiringEpisode")]
    next_airing_episode: Option<AniListNextAiringRaw>,
    relations: Option<AniListRelationsRaw>,
}

#[derive(Deserialize)]
struct AniListTitleRaw {
    romaji: Option<String>,
    english: Option<String>,
    native: Option<String>,
}

#[derive(Deserialize)]
struct AniListNextAiringRaw {
    episode: i32,
    #[serde(rename = "airingAt")]
    airing_at: i64,
}

#[derive(Deserialize)]
struct AniListRelationsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    edges: Vec<Option<AniListRelationEdgeRaw>>,
}

#[derive(Deserialize)]
struct AniListRelationEdgeRaw {
    #[serde(rename = "relationType")]
    relation_type: Option<String>,
    node: Option<AniListRelationNodeRaw>,
}

#[derive(Deserialize)]
struct AniListRelationNodeRaw {
    id: i32,
    format: Option<String>,
    title: Option<AniListTitleRaw>,
}

fn non_empty_trimmed_opt(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl From<AniListMediaRaw> for AniListMediaInfo {
    fn from(raw: AniListMediaRaw) -> Self {
        let (title_romaji, title_english, title_native) = match raw.title {
            Some(t) => (
                non_empty_trimmed_opt(t.romaji),
                non_empty_trimmed_opt(t.english),
                non_empty_trimmed_opt(t.native),
            ),
            None => (None, None, None),
        };
        let relations = raw
            .relations
            .map(|r| {
                r.edges
                    .into_iter()
                    .flatten()
                    .filter_map(|e| {
                        let node = e.node?;
                        let title = node.title.and_then(|t| {
                            non_empty_trimmed_opt(t.english)
                                .or_else(|| non_empty_trimmed_opt(t.romaji))
                        })?;
                        Some(AniListRelation {
                            relation_type: e.relation_type.unwrap_or_else(|| "OTHER".to_string()),
                            anilist_id: node.id,
                            title,
                            format: node.format,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Self {
            anilist_id: raw.id,
            mal_id: raw.id_mal,
            title_romaji,
            title_english,
            title_native,
            synonyms: raw
                .synonyms
                .into_iter()
                .flatten()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            episodes: raw.episodes,
            format: raw.format,
            status: raw.status,
            next_airing: raw.next_airing_episode.map(|n| AniListNextAiring {
                episode: n.episode,
                airing_at: n.airing_at,
            }),
            relations,
        }
    }
}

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

#[derive(Deserialize)]
struct XemResponse {
    result: Option<String>,
    #[serde(default, deserialize_with = "deserialize_xem_data")]
    data: Vec<XemDataRow>,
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

/// TheXEM returns `"data": "failure"` (a string) or `"data": null` or an empty object when a mapping
/// does not exist. Deserialize all non-array shapes safely to an empty vector.
fn deserialize_xem_data<'de, D>(deserializer: D) -> std::result::Result<Vec<XemDataRow>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::Array(items) => {
            let mut rows = Vec::with_capacity(items.len());
            for item in items {
                if let Ok(row) = serde_json::from_value::<XemDataRow>(item) {
                    rows.push(row);
                }
            }
            Ok(rows)
        }
        _ => Ok(Vec::new()),
    }
}

impl AnimeClient {
    async fn post_anilist_graphql<T: serde::de::DeserializeOwned>(
        &self,
        body: &serde_json::Value,
        allow_not_found: bool,
        req_context: &str,
        json_context: &str,
    ) -> Result<Option<T>> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let res = send_with_resilience(&self.resilience, "anilist", || {
            client
                .post(&self.anilist_url)
                .timeout(ANILIST_TIMEOUT)
                .json(body)
        })
        .await
        .with_context(|| req_context.to_string())?;

        if allow_not_found && res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            bail!("AniList returned HTTP {}", res.status());
        }

        read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map(Some)
            .with_context(|| json_context.to_string())
    }

    /// Fetches a single anime entry by AniList ID, returning `Ok(None)` when not found.
    pub async fn fetch_anilist_by_id(&self, anilist_id: i32) -> Result<Option<AniListMediaInfo>> {
        if anilist_id <= 0 {
            return Ok(None);
        }
        let body = serde_json::json!({
            "query": ANILIST_BY_ID_QUERY,
            "variables": { "id": anilist_id },
        });
        let Some(parsed) = self
            .post_anilist_graphql::<AniListSingleResponse>(
                &body,
                true,
                "AniList GraphQL request failed",
                "Invalid AniList JSON",
            )
            .await?
        else {
            return Ok(None);
        };

        if !parsed.errors.is_empty() {
            let is_not_found = parsed.errors.iter().all(|e| {
                e.status == Some(404)
                    || e.message
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("Not Found."))
                    || e.message
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("Not Found"))
            });
            if is_not_found {
                return Ok(None);
            }
            let formatted = format_anilist_errors(&parsed.errors);
            if let Some(media) = parsed.data.and_then(|d| d.media) {
                tracing::warn!(errors = %formatted, "AniList returned partial GraphQL errors alongside Media data");
                return Ok(Some(AniListMediaInfo::from(media)));
            }
            bail!("AniList GraphQL error: {formatted}");
        }
        Ok(parsed
            .data
            .and_then(|d| d.media)
            .map(AniListMediaInfo::from))
    }

    /// Searches AniList for up to 5 anime entries matching `title`, sorted by popularity.
    pub async fn search_anilist_by_title(&self, title: &str) -> Result<Vec<AniListMediaInfo>> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let body = serde_json::json!({
            "query": ANILIST_SEARCH_QUERY,
            "variables": { "search": trimmed },
        });
        let Some(parsed) = self
            .post_anilist_graphql::<AniListPageResponse>(
                &body,
                false,
                "AniList GraphQL search failed",
                "Invalid AniList search JSON",
            )
            .await?
        else {
            return Ok(Vec::new());
        };

        let results: Vec<AniListMediaInfo> = parsed
            .data
            .and_then(|d| d.page)
            .map(|p| {
                p.media
                    .into_iter()
                    .flatten()
                    .map(AniListMediaInfo::from)
                    .collect()
            })
            .unwrap_or_default();

        if !parsed.errors.is_empty() {
            let formatted = format_anilist_errors(&parsed.errors);
            if !results.is_empty() {
                tracing::warn!(errors = %formatted, "AniList search returned partial GraphQL errors alongside Page data");
                return Ok(results);
            }
            bail!("AniList GraphQL search error: {formatted}");
        }

        Ok(results)
    }

    /// Downloads and streams Fribb's `anime-list-full.json` with ETag revalidation and SSRF-safe
    /// redirect handling, updating the instance-owned `FribbIndex` cache.
    pub async fn sync_fribb_index(&self, if_none_match: Option<&str>) -> Result<FribbSyncResult> {
        const MAX_FRIBB_REDIRECTS: usize = 5;
        let _guard = self.fribb_sync_lock.lock().await;
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let initial_url = Url::parse(&self.fribb_url).context("Invalid Fribb URL")?;
        let initial_is_private = is_private_or_loopback_host(&initial_url);
        let mut current_url = initial_url;
        let mut attach_if_none_match = true;

        let res = 'redir: {
            for hop in 0..=MAX_FRIBB_REDIRECTS {
                reject_cloud_metadata_url(current_url.as_str())?;
                let req_url = current_url.to_string();
                let send_etag = attach_if_none_match;
                let res = send_with_resilience(&self.resilience, "fribb", || {
                    let mut req = client.get(&req_url).timeout(FRIBB_TIMEOUT);
                    if send_etag
                        && let Some(etag) = if_none_match.map(str::trim).filter(|s| !s.is_empty())
                    {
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
                    attach_if_none_match = false;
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

    /// Fetches TheXEM scene/TVDB/AniDB episode mappings for `origin` (`"tvdb"` or `"anidb"`).
    pub async fn fetch_xem_mappings(&self, origin: &str, id: i32) -> Result<Vec<XemEpisodeMapping>> {
        if id <= 0 {
            return Ok(Vec::new());
        }
        let clean_origin = origin.trim().to_ascii_lowercase();
        if !matches!(clean_origin.as_str(), "tvdb" | "anidb") {
            bail!("Unsupported TheXEM origin '{origin}'; expected 'tvdb' or 'anidb'");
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
            return Ok(Vec::new());
        }
        if !res.status().is_success() {
            bail!("TheXEM returned HTTP {}", res.status());
        }

        let parsed: XemResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid TheXEM JSON")?;
        if parsed.result.as_deref() != Some("success") {
            return Ok(Vec::new());
        }

        let mut out = Vec::new();
        for row in parsed.data {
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
        Ok(out)
    }

    pub async fn fetch_xem_by_tvdb(&self, tvdb_id: i32) -> Result<Vec<XemEpisodeMapping>> {
        self.fetch_xem_mappings("tvdb", tvdb_id).await
    }

    pub async fn fetch_xem_by_anidb(&self, anidb_id: i32) -> Result<Vec<XemEpisodeMapping>> {
        self.fetch_xem_mappings("anidb", anidb_id).await
    }
}

fn format_anilist_errors(errors: &[AniListErrorItem]) -> String {
    let parts: Vec<String> = errors
        .iter()
        .filter_map(|e| match (e.status, e.message.as_deref()) {
            (Some(st), Some(msg)) => Some(format!("[{st}] {msg}")),
            (None, Some(msg)) => Some(msg.to_string()),
            (Some(st), None) => Some(format!("HTTP {st}")),
            (None, None) => None,
        })
        .collect();
    if parts.is_empty() {
        "unknown GraphQL error".to_string()
    } else {
        parts.join("; ")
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

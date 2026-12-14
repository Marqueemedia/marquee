use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer, Serialize};
use url::Url;

use marquee_domain::EpisodeOrdering;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, is_blocked_metadata_ip, read_limited_bytes,
    read_limited_json, redact_url_secrets, reject_cloud_metadata_url, validate_base_url,
};
use crate::metadata::{deserialize_null_default, send_with_resilience};
use crate::resilience::HttpResilience;

pub const DEFAULT_ANILIST_URL: &str = "https://graphql.anilist.co";
pub const DEFAULT_FRIBB_URL: &str =
    "https://raw.githubusercontent.com/Fribb/anime-lists/master/anime-list-full.json";
pub const DEFAULT_XEM_BASE_URL: &str = "https://thexem.info";

const ANILIST_TIMEOUT: Duration = Duration::from_secs(12);
const FRIBB_TIMEOUT: Duration = Duration::from_secs(60);
const FRIBB_MAX_BYTES: usize = 50 * 1024 * 1024;
const XEM_TIMEOUT: Duration = Duration::from_secs(10);

pub fn normalize_episode_ordering(raw: &str) -> EpisodeOrdering {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tmdb_episode_group" | "episode_group" => EpisodeOrdering::TmdbEpisodeGroup,
        "absolute" => EpisodeOrdering::Absolute,
        "tvdb_aired" | "tvdb" => EpisodeOrdering::TvdbAired,
        _ => EpisodeOrdering::TmdbAired,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AniListRelation {
    pub relation_type: String,
    pub anilist_id: i32,
    pub title: String,
    pub format: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AniListNextAiring {
    pub episode: i32,
    pub airing_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AniListMediaInfo {
    pub anilist_id: i32,
    pub mal_id: Option<i32>,
    pub title_romaji: Option<String>,
    pub title_english: Option<String>,
    pub title_native: Option<String>,
    pub synonyms: Vec<String>,
    pub episodes: Option<i32>,
    pub format: Option<String>,
    pub status: Option<String>,
    pub next_airing: Option<AniListNextAiring>,
    pub relations: Vec<AniListRelation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FribbEntry {
    pub id: String,
    pub anilist_id: Option<i32>,
    pub anidb_id: Option<i32>,
    pub mal_id: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub media_type: String,
    pub season_tmdb: Option<i32>,
    pub season_tvdb: Option<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct FribbIndex {
    pub etag: Option<String>,
    entries: Vec<FribbEntry>,
    by_tmdb: HashMap<i32, Vec<usize>>,
    by_tvdb: HashMap<i32, Vec<usize>>,
    by_anilist: HashMap<i32, usize>,
    by_anidb: HashMap<i32, Vec<usize>>,
    by_mal: HashMap<i32, usize>,
}

impl FribbIndex {
    pub fn from_entries(etag: Option<String>, entries: Vec<FribbEntry>) -> Self {
        let mut by_tmdb: HashMap<i32, Vec<usize>> = HashMap::new();
        let mut by_tvdb: HashMap<i32, Vec<usize>> = HashMap::new();
        let mut by_anilist = HashMap::new();
        let mut by_anidb: HashMap<i32, Vec<usize>> = HashMap::new();
        let mut by_mal = HashMap::new();

        for (idx, entry) in entries.iter().enumerate() {
            if let Some(tmdb) = entry.tmdb_id {
                by_tmdb.entry(tmdb).or_default().push(idx);
            }
            if let Some(tvdb) = entry.tvdb_id {
                by_tvdb.entry(tvdb).or_default().push(idx);
            }
            if let Some(al) = entry.anilist_id {
                by_anilist.entry(al).or_insert(idx);
            }
            if let Some(adb) = entry.anidb_id {
                by_anidb.entry(adb).or_default().push(idx);
            }
            if let Some(mal) = entry.mal_id {
                by_mal.entry(mal).or_insert(idx);
            }
        }

        Self {
            etag,
            entries,
            by_tmdb,
            by_tvdb,
            by_anilist,
            by_anidb,
            by_mal,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[FribbEntry] {
        &self.entries
    }

    pub fn lookup_by_tmdb(&self, tmdb_id: i32) -> Vec<&FribbEntry> {
        self.by_tmdb
            .get(&tmdb_id)
            .map(|idxs| idxs.iter().filter_map(|&i| self.entries.get(i)).collect())
            .unwrap_or_default()
    }

    pub fn lookup_by_tvdb(&self, tvdb_id: i32) -> Vec<&FribbEntry> {
        self.by_tvdb
            .get(&tvdb_id)
            .map(|idxs| idxs.iter().filter_map(|&i| self.entries.get(i)).collect())
            .unwrap_or_default()
    }

    pub fn lookup_by_anilist(&self, anilist_id: i32) -> Option<&FribbEntry> {
        self.by_anilist
            .get(&anilist_id)
            .and_then(|&i| self.entries.get(i))
    }

    pub fn lookup_by_anidb(&self, anidb_id: i32) -> Vec<&FribbEntry> {
        self.by_anidb
            .get(&anidb_id)
            .map(|idxs| idxs.iter().filter_map(|&i| self.entries.get(i)).collect())
            .unwrap_or_default()
    }

    pub fn lookup_by_mal(&self, mal_id: i32) -> Option<&FribbEntry> {
        self.by_mal.get(&mal_id).and_then(|&i| self.entries.get(i))
    }
}

#[derive(Debug, Clone)]
pub enum FribbSyncResult {
    SkippedNotModified,
    Updated {
        etag: Option<String>,
        total_parsed: usize,
        skipped_malformed: usize,
        indexed: usize,
        index: Arc<FribbIndex>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct XemEpisodeMapping {
    pub tvdb_season: Option<i32>,
    pub tvdb_episode: Option<i32>,
    pub tvdb_absolute: Option<i32>,
    pub scene_season: Option<i32>,
    pub scene_episode: Option<i32>,
    pub scene_absolute: Option<i32>,
    pub anidb_season: Option<i32>,
    pub anidb_episode: Option<i32>,
    pub anidb_absolute: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowEpisodeKey {
    pub season_number: i32,
    pub episode_number: i32,
    pub existing_absolute: Option<i32>,
    pub has_air_timestamp: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowEpisodeContext {
    pub season_number: i32,
    pub episode_number: i32,
    pub existing_absolute: Option<i32>,
    pub air_date: Option<String>,
    pub existing_air_timestamp: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct AnimeCourAiring {
    pub anilist_id: i32,
    pub season_tmdb: Option<i32>,
    pub season_tvdb: Option<i32>,
    pub next_airing: Option<AniListNextAiring>,
}

#[derive(Debug, Clone)]
pub struct AnimeCourContext {
    pub anilist_id: i32,
    pub season_tmdb: Option<i32>,
    pub season_tvdb: Option<i32>,
    pub episode_count: Option<i32>,
    pub next_airing: Option<AniListNextAiring>,
    pub verified_season_one: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrelatedEpisodeUpdate {
    pub season_number: i32,
    pub episode_number: i32,
    pub absolute_number: Option<i32>,
    pub scene_season: Option<i32>,
    pub scene_episode: Option<i32>,
    pub scene_absolute: Option<i32>,
    pub air_timestamp: Option<DateTime<Utc>>,
}

pub fn collect_unique_aliases(info: &AniListMediaInfo, extra: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push = |val: &str| {
        let trimmed = val.trim();
        let chars = trimmed.chars().count();
        if chars == 0 || chars > 200 || trimmed.chars().any(char::is_control) {
            return;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    };

    if let Some(t) = info.title_english.as_deref() {
        push(t);
    }
    if let Some(t) = info.title_romaji.as_deref() {
        push(t);
    }
    if let Some(t) = info.title_native.as_deref() {
        push(t);
    }
    for s in &info.synonyms {
        push(s);
    }
    for e in extra {
        push(e);
    }
    out
}

const AIR_DATE_SANITY_WINDOW_DAYS: i64 = 2;

fn parse_air_date(raw: Option<&str>) -> Option<NaiveDate> {
    let trimmed = raw?.trim();
    if trimmed.len() >= 10 {
        NaiveDate::parse_from_str(&trimmed[..10], "%Y-%m-%d").ok()
    } else {
        NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").ok()
    }
}

fn air_date_within_window(ep_date: Option<NaiveDate>, na_dt: DateTime<Utc>) -> bool {
    match ep_date {
        Some(d) => (na_dt.date_naive() - d).num_days().abs() <= AIR_DATE_SANITY_WINDOW_DAYS,
        None => true,
    }
}

fn air_date_strictly_matches(ep_date: Option<NaiveDate>, na_dt: DateTime<Utc>) -> Option<i64> {
    let d = ep_date?;
    let delta = (na_dt.date_naive() - d).num_days().abs();
    (delta <= AIR_DATE_SANITY_WINDOW_DAYS).then_some(delta)
}

/// Correlate sequential/TMDB/TVDB show episodes against TheXEM mappings and multi-cour AniList
/// `nextAiringEpisode` data with split-cour cumulative offset tracking, `air_date` ±2-day sanity
/// checks, ordering-aware XEM lookup, and delayed air-time updates.
pub fn correlate_anime_episodes_detailed(
    episodes: &[ShowEpisodeContext],
    xem_mappings: &[XemEpisodeMapping],
    cours: &[AnimeCourContext],
    ordering: EpisodeOrdering,
) -> Vec<CorrelatedEpisodeUpdate> {
    let xem_by_tvdb: HashMap<(i32, i32), &XemEpisodeMapping> = xem_mappings
        .iter()
        .filter_map(|m| Some(((m.tvdb_season?, m.tvdb_episode?), m)))
        .collect();

    let mut xem_by_abs: HashMap<i32, &XemEpisodeMapping> = HashMap::new();
    for m in xem_mappings {
        if let Some(abs) = m.tvdb_absolute.filter(|&n| n > 0) {
            xem_by_abs.entry(abs).or_insert(m);
        }
    }
    for m in xem_mappings {
        if let Some(abs) = m.anidb_absolute.filter(|&n| n > 0) {
            xem_by_abs.entry(abs).or_insert(m);
        } else if m.tvdb_season.is_none()
            && m.anidb_season == Some(1)
            && let Some(ep) = m.anidb_episode.filter(|&n| n > 0)
        {
            xem_by_abs.entry(ep).or_insert(m);
        }
    }

    let xem_by_anidb_only: HashMap<(i32, i32), &XemEpisodeMapping> = xem_mappings
        .iter()
        .filter(|m| m.tvdb_season.is_none() && m.tvdb_episode.is_none())
        .filter_map(|m| Some(((m.anidb_season?, m.anidb_episode?), m)))
        .collect();

    // Pass 1: Resolve XEM mappings and absolute episode numbers for each episode.
    let mut running_abs = 0i32;
    let mut resolved_abs: Vec<Option<i32>> = Vec::with_capacity(episodes.len());
    let mut resolved_xem: Vec<Option<&XemEpisodeMapping>> = Vec::with_capacity(episodes.len());
    let mut parsed_dates: Vec<Option<NaiveDate>> = Vec::with_capacity(episodes.len());

    for ep in episodes {
        if ep.season_number > 0 {
            running_abs += 1;
        }
        let existing_abs = ep.existing_absolute.filter(|&n| n > 0);
        let lookup_abs = if ep.season_number > 0 {
            existing_abs.or(Some(running_abs))
        } else {
            None
        };

        let xem = if ordering == EpisodeOrdering::TvdbAired {
            xem_by_tvdb
                .get(&(ep.season_number, ep.episode_number))
                .copied()
                .or_else(|| lookup_abs.and_then(|a| xem_by_abs.get(&a).copied()))
                .or_else(|| {
                    xem_by_anidb_only
                        .get(&(ep.season_number, ep.episode_number))
                        .copied()
                })
        } else {
            lookup_abs
                .and_then(|a| xem_by_abs.get(&a).copied())
                .or_else(|| {
                    xem_by_anidb_only
                        .get(&(ep.season_number, ep.episode_number))
                        .copied()
                })
        };

        let xem_abs = xem
            .and_then(|x| x.tvdb_absolute.or(x.anidb_absolute))
            .filter(|&n| n > 0);
        let absolute_number = xem_abs
            .or(existing_abs)
            .or((ep.season_number > 0).then_some(running_abs));

        if ep.season_number > 0
            && let Some(abs) = absolute_number
        {
            running_abs = running_abs.max(abs);
        }

        resolved_abs.push(absolute_number);
        resolved_xem.push(xem);
        parsed_dates.push(parse_air_date(ep.air_date.as_deref()));
    }

    // Pass 2: Compute cumulative episode offsets per season across ordered AniList cours.
    let mut season_offsets: HashMap<i32, i32> = HashMap::new();
    let mut cour_targets: Vec<(Option<i32>, i32)> = Vec::with_capacity(cours.len());
    for cour in cours {
        let target_season = match ordering {
            EpisodeOrdering::TvdbAired => cour.season_tvdb.or(cour.season_tmdb),
            _ => cour.season_tmdb.or(cour.season_tvdb),
        };
        let effective_offset_season = target_season.or(cour.verified_season_one.then_some(1));
        let offset = effective_offset_season
            .map(|s| *season_offsets.get(&s).unwrap_or(&0))
            .unwrap_or(0);
        cour_targets.push((target_season, offset));
        if let Some(s) = effective_offset_season
            && let Some(cnt) = cour.episode_count.filter(|&n| n > 0)
        {
            *season_offsets.entry(s).or_insert(0) += cnt;
        }
    }

    // Pass 3: Match each cour's nextAiringEpisode to at most one episode (allowing air_timestamp
    // updates for rescheduled/delayed episodes).
    let mut assigned_air_ts: HashMap<usize, DateTime<Utc>> = HashMap::new();
    for (cour_idx, cour) in cours.iter().enumerate() {
        let Some(na) = &cour.next_airing else {
            continue;
        };
        if na.episode <= 0 {
            continue;
        }
        let Some(na_dt) = Utc.timestamp_opt(na.airing_at, 0).single() else {
            continue;
        };
        let (target_season, offset) = cour_targets[cour_idx];

        let chosen_idx: Option<usize> = match target_season {
            Some(s) => {
                let expected_ep = offset.saturating_add(na.episode);
                // Exact (season, offset + na.episode) match with ±2-day air_date sanity check.
                let exact = episodes.iter().enumerate().find_map(|(idx, ep)| {
                    if assigned_air_ts.contains_key(&idx) {
                        return None;
                    }
                    if ep.season_number == s
                        && ep.episode_number == expected_ep
                        && air_date_within_window(parsed_dates[idx], na_dt)
                    {
                        Some(idx)
                    } else {
                        None
                    }
                });

                // Fallback when prior cour's episode_count was unknown: find the closest air_date
                // match within ±2 days inside the target season.
                exact.or_else(|| {
                    episodes
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, ep)| {
                            if assigned_air_ts.contains_key(&idx)
                                || ep.season_number != s
                                || ep.episode_number < na.episode
                            {
                                return None;
                            }
                            let delta = air_date_strictly_matches(parsed_dates[idx], na_dt)?;
                            Some((delta, ep.episode_number, idx))
                        })
                        .min_by_key(|&(delta, ep_num, _)| (delta, ep_num))
                        .map(|(_, _, idx)| idx)
                })
            }
            None => {
                // Season-less Fribb entry: NEVER blindly stamp onto S01E01 unless air_date
                // matches within ±2 days OR the cour is explicitly verified as Season 1.
                let by_date_and_num = episodes
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, ep)| {
                        if assigned_air_ts.contains_key(&idx) || ep.season_number <= 0 {
                            return None;
                        }
                        let delta = air_date_strictly_matches(parsed_dates[idx], na_dt)?;
                        let num_match = ep.episode_number == na.episode
                            || resolved_abs[idx] == Some(na.episode);
                        num_match.then_some((delta, ep.season_number, ep.episode_number, idx))
                    })
                    .min_by_key(|&(delta, s, e, _)| (delta, s, e))
                    .map(|(_, _, _, idx)| idx);

                by_date_and_num
                    .or_else(|| {
                        let date_hits: Vec<usize> = episodes
                            .iter()
                            .enumerate()
                            .filter_map(|(idx, ep)| {
                                if assigned_air_ts.contains_key(&idx) || ep.season_number <= 0 {
                                    return None;
                                }
                                air_date_strictly_matches(parsed_dates[idx], na_dt).map(|_| idx)
                            })
                            .collect();
                        (date_hits.len() == 1).then(|| date_hits[0])
                    })
                    .or_else(|| {
                        if !cour.verified_season_one {
                            return None;
                        }
                        let expected_ep = offset.saturating_add(na.episode);
                        episodes.iter().enumerate().find_map(|(idx, ep)| {
                            if assigned_air_ts.contains_key(&idx) {
                                return None;
                            }
                            if ep.season_number == 1
                                && ep.episode_number == expected_ep
                                && air_date_within_window(parsed_dates[idx], na_dt)
                            {
                                Some(idx)
                            } else {
                                None
                            }
                        })
                    })
            }
        };

        if let Some(idx) = chosen_idx {
            assigned_air_ts.insert(idx, na_dt);
        }
    }

    let mut updates = Vec::with_capacity(episodes.len());
    for (idx, ep) in episodes.iter().enumerate() {
        let xem = resolved_xem[idx];
        updates.push(CorrelatedEpisodeUpdate {
            season_number: ep.season_number,
            episode_number: ep.episode_number,
            absolute_number: resolved_abs[idx],
            scene_season: xem.and_then(|x| x.scene_season),
            scene_episode: xem.and_then(|x| x.scene_episode),
            scene_absolute: xem.and_then(|x| x.scene_absolute),
            air_timestamp: assigned_air_ts.get(&idx).copied(),
        });
    }

    updates
}

/// Correlate sequential/TMDB show episodes against TheXEM mappings and multi-cour AniList `nextAiringEpisode`.
///
/// Backwards-compatible wrapper over [`correlate_anime_episodes_detailed`]. Callers with access
/// to episode `air_date`s, cour episode counts, and active [`EpisodeOrdering`] should prefer
/// [`correlate_anime_episodes_detailed`].
pub fn correlate_anime_episodes(
    episodes: &[ShowEpisodeKey],
    xem_mappings: &[XemEpisodeMapping],
    cours: &[AnimeCourAiring],
) -> Vec<CorrelatedEpisodeUpdate> {
    let ep_contexts: Vec<ShowEpisodeContext> = episodes
        .iter()
        .map(|e| ShowEpisodeContext {
            season_number: e.season_number,
            episode_number: e.episode_number,
            existing_absolute: e.existing_absolute,
            air_date: None,
            existing_air_timestamp: None,
        })
        .collect();
    let single_seasonless = cours.len() == 1
        && cours[0].season_tmdb.is_none()
        && cours[0].season_tvdb.is_none();
    let cour_contexts: Vec<AnimeCourContext> = cours
        .iter()
        .map(|c| AnimeCourContext {
            anilist_id: c.anilist_id,
            season_tmdb: c.season_tmdb,
            season_tvdb: c.season_tvdb,
            episode_count: None,
            next_airing: c.next_airing.clone(),
            verified_season_one: single_seasonless,
        })
        .collect();
    correlate_anime_episodes_detailed(
        &ep_contexts,
        xem_mappings,
        &cour_contexts,
        EpisodeOrdering::TvdbAired,
    )
}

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
                        let title = node
                            .title
                            .and_then(|t| {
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

/// Hardened Anime metadata adapter combining AniList GraphQL, Fribb `anime-lists`, and TheXEM.
/// Owns its in-memory `FribbIndex` lock cleanly with zero process-global `OnceLock`.
#[derive(Clone)]
pub struct AnimeClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    anilist_url: String,
    fribb_url: String,
    xem_base_url: String,
    fribb_cache: Arc<RwLock<Option<Arc<FribbIndex>>>>,
    fribb_sync_lock: Arc<tokio::sync::Mutex<()>>,
}

impl std::fmt::Debug for AnimeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnimeClient")
            .field("anilist_url", &redact_url_secrets(&self.anilist_url))
            .field("fribb_url", &redact_url_secrets(&self.fribb_url))
            .field("xem_base_url", &redact_url_secrets(&self.xem_base_url))
            .finish()
    }
}

impl AnimeClient {
    pub fn new(
        http: HttpClientFactory,
        anilist_url: impl AsRef<str>,
        fribb_url: impl AsRef<str>,
        xem_base_url: impl AsRef<str>,
    ) -> Result<Self> {
        let anilist_url = normalize_endpoint(anilist_url.as_ref(), DEFAULT_ANILIST_URL);
        let fribb_url = normalize_endpoint(fribb_url.as_ref(), DEFAULT_FRIBB_URL);
        reject_cloud_metadata_url(&anilist_url)?;
        reject_cloud_metadata_url(&fribb_url)?;
        let xem_base_url = validate_base_url(xem_base_url.as_ref(), DEFAULT_XEM_BASE_URL)?;

        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            anilist_url,
            fribb_url,
            xem_base_url,
            fribb_cache: Arc::new(RwLock::new(None)),
            fribb_sync_lock: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn cached_fribb_index(&self) -> Option<Arc<FribbIndex>> {
        self.fribb_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub async fn fetch_anilist_by_id(&self, anilist_id: i32) -> Result<Option<AniListMediaInfo>> {
        if anilist_id <= 0 {
            return Ok(None);
        }
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let body = serde_json::json!({
            "query": ANILIST_BY_ID_QUERY,
            "variables": { "id": anilist_id },
        });
        let res = send_with_resilience(&self.resilience, "anilist", || {
            client
                .post(&self.anilist_url)
                .timeout(ANILIST_TIMEOUT)
                .json(&body)
        })
        .await
        .context("AniList GraphQL request failed")?;

        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            bail!("AniList returned HTTP {}", res.status());
        }

        let parsed: AniListSingleResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid AniList JSON")?;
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

    pub async fn search_anilist_by_title(&self, title: &str) -> Result<Vec<AniListMediaInfo>> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let body = serde_json::json!({
            "query": ANILIST_SEARCH_QUERY,
            "variables": { "search": trimmed },
        });
        let res = send_with_resilience(&self.resilience, "anilist", || {
            client
                .post(&self.anilist_url)
                .timeout(ANILIST_TIMEOUT)
                .json(&body)
        })
        .await
        .context("AniList GraphQL search failed")?;

        if !res.status().is_success() {
            bail!("AniList search returned HTTP {}", res.status());
        }

        let parsed: AniListPageResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid AniList search JSON")?;
        if !parsed.errors.is_empty() {
            let formatted = format_anilist_errors(&parsed.errors);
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
            if !results.is_empty() {
                tracing::warn!(errors = %formatted, "AniList search returned partial GraphQL errors alongside Page data");
                return Ok(results);
            }
            bail!("AniList GraphQL search error: {formatted}");
        }

        Ok(parsed
            .data
            .and_then(|d| d.page)
            .map(|p| {
                p.media
                    .into_iter()
                    .flatten()
                    .map(AniListMediaInfo::from)
                    .collect()
            })
            .unwrap_or_default())
    }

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

fn normalize_endpoint(raw: &str, default_url: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        default_url.to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn split_cour_cumulative_offset_maps_part2_ep1_to_s02e13() {
        let mut episodes = Vec::new();
        for ep in 1..=14 {
            let air_date = if ep <= 12 {
                format!("2023-07-{:02}", (ep * 2).min(28))
            } else if ep == 13 {
                "2024-04-07".to_string()
            } else {
                "2024-04-14".to_string()
            };
            episodes.push(ShowEpisodeContext {
                season_number: 2,
                episode_number: ep,
                existing_absolute: None,
                air_date: Some(air_date),
                existing_air_timestamp: None,
            });
        }

        let part2_airing = Utc
            .with_ymd_and_hms(2024, 4, 7, 15, 0, 0)
            .unwrap()
            .timestamp();
        let cours = vec![
            AnimeCourContext {
                anilist_id: 1001,
                season_tmdb: Some(2),
                season_tvdb: Some(2),
                episode_count: Some(12),
                next_airing: None,
                verified_season_one: false,
            },
            AnimeCourContext {
                anilist_id: 1002,
                season_tmdb: Some(2),
                season_tvdb: Some(2),
                episode_count: Some(12),
                next_airing: Some(AniListNextAiring {
                    episode: 1,
                    airing_at: part2_airing,
                }),
                verified_season_one: false,
            },
        ];

        let updates = correlate_anime_episodes_detailed(
            &episodes,
            &[],
            &cours,
            EpisodeOrdering::TmdbAired,
        );
        // S02E01 must NOT receive Part 2's timestamp
        assert!(updates[0].air_timestamp.is_none());
        // S02E13 MUST receive Part 2's timestamp
        assert_eq!(
            updates[12].air_timestamp,
            Some(Utc.with_ymd_and_hms(2024, 4, 7, 15, 0, 0).unwrap())
        );
    }

    #[test]
    fn seasonless_fribb_entry_does_not_blindly_stamp_s01e01() {
        let episodes = vec![
            ShowEpisodeContext {
                season_number: 1,
                episode_number: 1,
                existing_absolute: Some(1),
                air_date: Some("2021-01-10".to_string()),
                existing_air_timestamp: None,
            },
            ShowEpisodeContext {
                season_number: 2,
                episode_number: 1,
                existing_absolute: Some(13),
                air_date: Some("2025-04-06".to_string()),
                existing_air_timestamp: None,
            },
        ];

        // Season 3 cour with no Fribb season numbers and a 2026 air date
        let far_future = Utc
            .with_ymd_and_hms(2026, 10, 4, 15, 0, 0)
            .unwrap()
            .timestamp();
        let unmatched_cours = vec![AnimeCourContext {
            anilist_id: 3001,
            season_tmdb: None,
            season_tvdb: None,
            episode_count: Some(12),
            next_airing: Some(AniListNextAiring {
                episode: 1,
                airing_at: far_future,
            }),
            verified_season_one: false,
        }];

        let updates = correlate_anime_episodes_detailed(
            &episodes,
            &[],
            &unmatched_cours,
            EpisodeOrdering::TmdbAired,
        );
        assert!(
            updates[0].air_timestamp.is_none(),
            "S01E01 must not be stamped by a seasonless cour with mismatched air_date"
        );
        assert!(updates[1].air_timestamp.is_none());

        // When air_date matches within ±2 days, S02E01 matches accurately
        let s2_airing = Utc
            .with_ymd_and_hms(2025, 4, 7, 15, 0, 0)
            .unwrap()
            .timestamp();
        let matching_cours = vec![AnimeCourContext {
            anilist_id: 2001,
            season_tmdb: None,
            season_tvdb: None,
            episode_count: Some(12),
            next_airing: Some(AniListNextAiring {
                episode: 1,
                airing_at: s2_airing,
            }),
            verified_season_one: false,
        }];
        let matched = correlate_anime_episodes_detailed(
            &episodes,
            &[],
            &matching_cours,
            EpisodeOrdering::TmdbAired,
        );
        assert!(matched[0].air_timestamp.is_none());
        assert_eq!(
            matched[1].air_timestamp,
            Some(Utc.with_ymd_and_hms(2025, 4, 7, 15, 0, 0).unwrap())
        );
    }

    #[test]
    fn xem_matching_respects_ordering_and_updates_delayed_air_time() {
        // Under TmdbAired, TMDB S02E01 is absolute #13, while TVDB S02E01 is absolute #25.
        let episodes = vec![ShowEpisodeContext {
            season_number: 2,
            episode_number: 1,
            existing_absolute: Some(13),
            air_date: Some("2024-04-07".to_string()),
            existing_air_timestamp: Some(Utc.with_ymd_and_hms(2024, 4, 6, 15, 0, 0).unwrap()),
        }];
        let xem = vec![
            XemEpisodeMapping {
                tvdb_season: Some(1),
                tvdb_episode: Some(13),
                tvdb_absolute: Some(13),
                scene_season: Some(2),
                scene_episode: Some(1),
                scene_absolute: Some(13),
                anidb_season: Some(1),
                anidb_episode: Some(13),
                anidb_absolute: Some(13),
            },
            XemEpisodeMapping {
                tvdb_season: Some(2),
                tvdb_episode: Some(1),
                tvdb_absolute: Some(25),
                scene_season: Some(3),
                scene_episode: Some(1),
                scene_absolute: Some(25),
                anidb_season: Some(2),
                anidb_episode: Some(1),
                anidb_absolute: Some(25),
            },
        ];

        let delayed_ts = Utc.with_ymd_and_hms(2024, 4, 7, 17, 30, 0).unwrap();
        let cours = vec![AnimeCourContext {
            anilist_id: 500,
            season_tmdb: Some(2),
            season_tvdb: Some(1),
            episode_count: Some(12),
            next_airing: Some(AniListNextAiring {
                episode: 1,
                airing_at: delayed_ts.timestamp(),
            }),
            verified_season_one: false,
        }];

        // Under TmdbAired: matches XEM by absolute #13 (scene S02E01), NOT TVDB S02E01 (scene S03E01)!
        let tmdb_res = correlate_anime_episodes_detailed(
            &episodes,
            &xem,
            &cours,
            EpisodeOrdering::TmdbAired,
        );
        assert_eq!(tmdb_res[0].scene_season, Some(2));
        assert_eq!(tmdb_res[0].scene_episode, Some(1));
        assert_eq!(tmdb_res[0].absolute_number, Some(13));
        // Delayed air timestamp updates even though existing_air_timestamp was already Some
        assert_eq!(tmdb_res[0].air_timestamp, Some(delayed_ts));

        // Under TvdbAired: matches XEM by TVDB (2, 1) -> scene S03E01
        let tvdb_res = correlate_anime_episodes_detailed(
            &episodes,
            &xem,
            &[],
            EpisodeOrdering::TvdbAired,
        );
        assert_eq!(tvdb_res[0].scene_season, Some(3));
        assert_eq!(tvdb_res[0].absolute_number, Some(25));
    }

    #[tokio::test]
    async fn fribb_accepts_boolean_false_tmdb_id_and_xem_keeps_anidb_only_rows() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/fribb.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "anilist_id": 4242,
                    "anidb_id": 8484,
                    "mal_id": 9191,
                    "themoviedb_id": false,
                    "type": "TV"
                }
            ])))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/xem/map/all"))
            .and(query_param("id", "9999"))
            .and(query_param("origin", "tvdb"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": "success",
                "data": [{
                    "anidb": { "season": 1, "episode": 5, "absolute": 5 },
                    "scene": { "season": 1, "episode": 5, "absolute": 5 }
                }]
            })))
            .mount(&server)
            .await;

        let client = AnimeClient::new(
            HttpClientFactory::new_default(),
            format!("{}/graphql", server.uri()),
            format!("{}/fribb.json", server.uri()),
            format!("{}/xem", server.uri()),
        )
        .unwrap();

        let FribbSyncResult::Updated {
            skipped_malformed,
            indexed,
            index,
            ..
        } = client.sync_fribb_index(None).await.unwrap()
        else {
            panic!("expected Updated");
        };
        assert_eq!(skipped_malformed, 0);
        assert_eq!(indexed, 1);
        let entry = index.lookup_by_anilist(4242).unwrap();
        assert_eq!(entry.tmdb_id, None);
        assert_eq!(entry.anidb_id, Some(8484));

        let xem_rows = client.fetch_xem_by_tvdb(9999).await.unwrap();
        assert_eq!(xem_rows.len(), 1);
        assert_eq!(xem_rows[0].anidb_absolute, Some(5));
        assert_eq!(xem_rows[0].scene_episode, Some(5));
    }
}

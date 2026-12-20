//! Public anime metadata DTOs, in-memory `FribbIndex`, and alias/ordering helpers.
//!
//! Owns AniList/Fribb/TheXEM public value types, `FribbIndex` lookup maps,
//! `normalize_episode_ordering`, and `collect_unique_aliases`. Does *not* perform HTTP requests
//! (`anime::sources`) or episode correlation (`anime::correlate`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use marquee_domain::EpisodeOrdering;
use serde::{Deserialize, Serialize};

/// Parses a persisted or user-supplied episode ordering string into `EpisodeOrdering`.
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

/// Multi-key in-memory lookup index built from Fribb's `anime-list-full.json`.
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

/// Collects deduplicated, sanitized title aliases from AniList titles/synonyms and extra strings.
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

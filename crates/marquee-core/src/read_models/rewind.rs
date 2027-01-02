//! Strictly read-only (`ReadDb`) personal "Marquee Rewind" watch recap and privacy-safe
//! Tastemaker Score aggregations.
//!
//! Owns [`ReadModelService::personal_rewind_for_actor`] and its DTOs.
//! Does *not* mutate DB rows or expose other household users' identities or watch logs.
//! Invariants: all queries target `DbPools::read()`; Tastemaker excludes both `actor.user_id`
//! and every `external_account_key` associated with the actor's own watch rows, returning only
//! aggregate distinct household viewer counts.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use marquee_db::entities::{
    episodes, genres, media_external_ids, media_files, media_item_credits, media_item_genres,
    media_items, media_requests, media_servers, media_watch_state, people, user_identities,
    version_targets,
};
use marquee_domain::{ExternalIdProvider, MediaItemId};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};

use super::{IN_CHUNK_SIZE, ReadModelService, fetch_media_items_by_ids};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindFormatBucket {
    pub label: String,
    pub count: u64,
    pub pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindGenreBucket {
    pub name: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindPersonHighlight {
    pub tmdb_person_id: i32,
    pub name: String,
    pub profile_url: Option<String>,
    pub title_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindTitleHighlight {
    pub media_item_id: MediaItemId,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindBingeHighlight {
    pub media_item_id: MediaItemId,
    pub title: String,
    pub poster_url: Option<String>,
    pub episodes_watched: u64,
    pub span_days: f64,
    pub episodes_per_day: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindCrowdPleaser {
    pub media_item_id: MediaItemId,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub distinct_viewers: u64,
    pub total_plays: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RewindTastemakerView {
    pub requests_fulfilled: u64,
    pub total_household_plays: u64,
    pub distinct_household_viewers: u64,
    pub top_crowd_pleaser: Option<RewindCrowdPleaser>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonalRewindView {
    pub period: String,
    pub period_label: String,
    pub available_years: Vec<i32>,
    pub has_watch_history: bool,
    pub total_hours: f64,
    pub titles_completed: u64,
    pub movies_completed: u64,
    pub episodes_completed: u64,
    pub total_plays: u64,
    pub format_mix: Vec<RewindFormatBucket>,
    pub top_genres: Vec<RewindGenreBucket>,
    pub top_actor: Option<RewindPersonHighlight>,
    pub top_director: Option<RewindPersonHighlight>,
    pub fastest_binge: Option<RewindBingeHighlight>,
    pub oldest_release: Option<RewindTitleHighlight>,
    pub newest_release: Option<RewindTitleHighlight>,
    pub tastemaker: RewindTastemakerView,
}

enum ParsedPeriod {
    Year(i32, DateTime<Utc>, DateTime<Utc>),
    Month(DateTime<Utc>, DateTime<Utc>),
    All,
}

fn parse_period(raw: Option<&str>) -> Result<ParsedPeriod, CoreError> {
    let now = Utc::now();
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("year") {
        let y = now.year();
        let start = Utc.with_ymd_and_hms(y, 1, 1, 0, 0, 0).single().unwrap();
        let end = Utc.with_ymd_and_hms(y + 1, 1, 1, 0, 0, 0).single().unwrap();
        return Ok(ParsedPeriod::Year(y, start, end));
    }
    if trimmed.eq_ignore_ascii_case("month") {
        return Ok(ParsedPeriod::Month(now - Duration::days(30), now));
    }
    if trimmed.eq_ignore_ascii_case("all") {
        return Ok(ParsedPeriod::All);
    }
    if trimmed.len() == 4
        && trimmed.bytes().all(|b| b.is_ascii_digit())
        && let Ok(y) = trimmed.parse::<i32>()
        && (1990..=2100).contains(&y)
    {
        let start = Utc.with_ymd_and_hms(y, 1, 1, 0, 0, 0).single().unwrap();
        let end = Utc.with_ymd_and_hms(y + 1, 1, 1, 0, 0, 0).single().unwrap();
        return Ok(ParsedPeriod::Year(y, start, end));
    }
    Err(CoreError::validation(
        format!("Invalid rewind period '{trimmed}' (expected YYYY, 'year', 'month', or 'all')"),
        Some("period"),
    ))
}

fn classify_file_format(resolution: Option<&str>, hdr_format: Option<&str>) -> &'static str {
    let res = resolution.unwrap_or("").to_ascii_lowercase();
    let hdr = hdr_format.unwrap_or("").to_ascii_lowercase();
    let is_4k = res.contains("2160") || res.contains("4k") || res.contains("uhd");
    let is_hdr = !hdr.is_empty() && hdr != "sdr" && hdr != "none";
    if is_4k && is_hdr {
        "4K HDR"
    } else if is_4k {
        "4K SDR"
    } else if res.contains("1080") {
        "1080p"
    } else if res.contains("720") || res.contains("480") || res.contains("576") || res.contains("sd") {
        "720p & SD"
    } else {
        "Other"
    }
}

fn format_rank(label: &str) -> usize {
    match label {
        "4K HDR" => 0,
        "4K SDR" => 1,
        "1080p" => 2,
        "720p & SD" => 3,
        _ => 4,
    }
}

impl ReadModelService {
    /// Computes the caller's personal "Marquee Rewind" watch recap and privacy-safe household
    /// Tastemaker Score for `raw_period` (`YYYY`, `"year"`, `"month"`, or `"all"`).
    pub async fn personal_rewind_for_actor(
        &self,
        actor: &AuthPrincipal,
        raw_period: Option<&str>,
    ) -> Result<PersonalRewindView, CoreError> {
        let parsed = parse_period(raw_period)?;
        let (period, period_label) = match &parsed {
            ParsedPeriod::Year(y, _, _) => (y.to_string(), y.to_string()),
            ParsedPeriod::Month(_, _) => ("month".to_string(), "Last 30 Days".to_string()),
            ParsedPeriod::All => ("all".to_string(), "All Time".to_string()),
        };

        let conn = self.db.read().conn();
        let uid_str = actor.user_id.to_string();

        // Load ALL watch rows for the actor (including `in_progress` / `play_count = 0`) plus
        // linked `user_identities` paired with matching `media_servers` so Tastemaker never
        // counts the actor's own pre-link plays as external household viewers.
        let actor_all_rows = media_watch_state::Entity::find()
            .filter(media_watch_state::Column::UserId.eq(&uid_str))
            .all(conn)
            .await?;

        let mut actor_account_keys: HashSet<(i64, String)> = actor_all_rows
            .iter()
            .map(|r| (r.server_id, r.external_account_key.clone()))
            .collect();
        let identities = user_identities::Entity::find()
            .filter(user_identities::Column::UserId.eq(&uid_str))
            .all(conn)
            .await?;
        if !identities.is_empty() {
            let servers = media_servers::Entity::find().all(conn).await?;
            for ident in identities {
                for srv in &servers {
                    let matches_type = match ident.provider.as_str() {
                        "plex" => srv.server_type.eq_ignore_ascii_case("plex"),
                        "jellyfin" => matches!(
                            srv.server_type.to_ascii_lowercase().as_str(),
                            "jellyfin" | "emby"
                        ),
                        "silo" => srv.server_type.eq_ignore_ascii_case("silo"),
                        _ => false,
                    };
                    if matches_type {
                        actor_account_keys.insert((srv.id, ident.provider_subject.clone()));
                    }
                }
            }
        }

        let all_watch_rows: Vec<media_watch_state::Model> = actor_all_rows
            .into_iter()
            .filter(|r| r.play_count > 0)
            .collect();

        let mut years_set: BTreeSet<i32> = BTreeSet::new();
        for row in &all_watch_rows {
            if let Some(ts) = row.last_watched_at {
                years_set.insert(ts.with_timezone(&Utc).year());
            }
        }
        let mut available_years: Vec<i32> = years_set.into_iter().collect();
        available_years.sort_unstable_by(|a, b| b.cmp(a));

        let filtered_rows: Vec<&media_watch_state::Model> = all_watch_rows
            .iter()
            .filter(|row| match &parsed {
                ParsedPeriod::All => true,
                ParsedPeriod::Year(_, start, end) => row
                    .last_watched_at
                    .map(|ts| {
                        let u = ts.with_timezone(&Utc);
                        u >= *start && u < *end
                    })
                    .unwrap_or(false),
                ParsedPeriod::Month(start, end) => row
                    .last_watched_at
                    .map(|ts| {
                        let u = ts.with_timezone(&Utc);
                        u >= *start && u <= *end
                    })
                    .unwrap_or(false),
            })
            .collect();

        let tastemaker = self
            .compute_tastemaker_score(&uid_str, &actor_account_keys)
            .await?;

        if filtered_rows.is_empty() {
            return Ok(PersonalRewindView {
                period,
                period_label,
                available_years,
                has_watch_history: false,
                total_hours: 0.0,
                titles_completed: 0,
                movies_completed: 0,
                episodes_completed: 0,
                total_plays: 0,
                format_mix: Vec::new(),
                top_genres: Vec::new(),
                top_actor: None,
                top_director: None,
                fastest_binge: None,
                oldest_release: None,
                newest_release: None,
                tastemaker,
            });
        }

        let media_ids: Vec<i64> = filtered_rows
            .iter()
            .map(|r| r.media_item_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let episode_ids: Vec<i64> = filtered_rows
            .iter()
            .filter_map(|r| r.episode_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let items_by_id = fetch_media_items_by_ids(conn, &media_ids).await?;

        let mut ep_runtime_by_id: HashMap<i64, i32> = HashMap::new();
        for chunk in episode_ids.chunks(IN_CHUNK_SIZE) {
            let eps = episodes::Entity::find()
                .filter(episodes::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for ep in eps {
                if let Some(rt) = ep.runtime_mins {
                    ep_runtime_by_id.insert(ep.id, rt);
                }
            }
        }

        let mut total_runtime_mins: u64 = 0;
        let mut total_plays: u64 = 0;
        let mut movie_ids_seen: HashSet<i64> = HashSet::new();
        let mut episode_ids_seen: HashSet<i64> = HashSet::new();
        let mut titles_set: HashSet<i64> = HashSet::new();
        let mut episode_earliest_ts: HashMap<(i64, i64), DateTime<Utc>> = HashMap::new();
        let mut item_best_plays: HashMap<(i64, Option<i64>), u64> = HashMap::new();

        for row in &filtered_rows {
            titles_set.insert(row.media_item_id);
            let plays = row.play_count.max(0) as u64;
            let dedup_key = (row.media_item_id, row.episode_id);
            item_best_plays
                .entry(dedup_key)
                .and_modify(|cur| *cur = (*cur).max(plays))
                .or_insert(plays);

            let item = items_by_id.get(&row.media_item_id);
            if let Some(ep_id) = row.episode_id {
                episode_ids_seen.insert(ep_id);
                if let Some(ts) = row.last_watched_at {
                    let utc_ts = ts.with_timezone(&Utc);
                    episode_earliest_ts
                        .entry((row.media_item_id, ep_id))
                        .and_modify(|cur| {
                            if utc_ts < *cur {
                                *cur = utc_ts;
                            }
                        })
                        .or_insert(utc_ts);
                }
            } else {
                let is_movie = item
                    .map(|m| m.media_type.eq_ignore_ascii_case("movie"))
                    .unwrap_or(true);
                if is_movie {
                    movie_ids_seen.insert(row.media_item_id);
                }
            }
        }

        let movies_completed = movie_ids_seen.len() as u64;
        let episodes_completed = episode_ids_seen.len() as u64;
        let mut binge_timestamps: HashMap<i64, Vec<DateTime<Utc>>> = HashMap::new();
        for ((mid, _ep_id), ts) in episode_earliest_ts {
            binge_timestamps.entry(mid).or_default().push(ts);
        }

        for ((mid, ep_opt), plays) in item_best_plays {
            total_plays += plays;
            let item = items_by_id.get(&mid);
            if let Some(ep_id) = ep_opt {
                let rt = ep_runtime_by_id
                    .get(&ep_id)
                    .copied()
                    .or_else(|| item.and_then(|m| m.runtime_mins))
                    .unwrap_or(45)
                    .max(0) as u64;
                total_runtime_mins += rt * plays;
            } else if movie_ids_seen.contains(&mid) {
                let rt = item.and_then(|m| m.runtime_mins).unwrap_or(110).max(0) as u64;
                total_runtime_mins += rt * plays;
            }
        }

        // Format mix based on the highest-tier file attached to each watched title.
        let format_mix = self.compute_format_mix(&media_ids).await?;
        let top_genres = self.compute_top_genres(&media_ids).await?;
        let (top_actor, top_director) = self.compute_top_people(&media_ids).await?;

        let fastest_binge = binge_timestamps
            .into_iter()
            .filter_map(|(mid, mut timestamps)| {
                if timestamps.len() < 3 {
                    return None;
                }
                timestamps.sort_unstable();
                let min_ts = *timestamps.first()?;
                let max_ts = *timestamps.last()?;
                let span_secs = (max_ts - min_ts).num_seconds().max(0) as f64;
                let span_days = (span_secs / 86_400.0).max(1.0);
                let count = timestamps.len() as u64;
                let pace = ((count as f64) / span_days * 10.0).round() / 10.0;
                let item = items_by_id.get(&mid)?;
                Some(RewindBingeHighlight {
                    media_item_id: MediaItemId::new(mid),
                    title: item.title.clone(),
                    poster_url: item.poster_url.clone(),
                    episodes_watched: count,
                    span_days: (span_days * 10.0).round() / 10.0,
                    episodes_per_day: pace,
                })
            })
            .max_by(|a, b| {
                a.episodes_per_day
                    .total_cmp(&b.episodes_per_day)
                    .then_with(|| a.episodes_watched.cmp(&b.episodes_watched))
            });

        let mut dated_items: Vec<&media_items::Model> = items_by_id
            .values()
            .filter(|m| m.year.is_some())
            .collect();
        dated_items.sort_by_key(|m| (m.year.unwrap_or(0), m.id));
        let oldest_release = dated_items.first().map(|m| to_title_highlight(m));
        let newest_release = dated_items.last().map(|m| to_title_highlight(m));

        let total_hours = ((total_runtime_mins as f64 / 60.0) * 10.0).round() / 10.0;

        Ok(PersonalRewindView {
            period,
            period_label,
            available_years,
            has_watch_history: true,
            total_hours,
            titles_completed: titles_set.len() as u64,
            movies_completed,
            episodes_completed,
            total_plays,
            format_mix,
            top_genres,
            top_actor,
            top_director,
            fastest_binge,
            oldest_release,
            newest_release,
            tastemaker,
        })
    }

    async fn compute_format_mix(&self, media_ids: &[i64]) -> Result<Vec<RewindFormatBucket>, CoreError> {
        let conn = self.db.read().conn();
        let mut target_to_media: HashMap<i64, i64> = HashMap::new();
        for chunk in media_ids.chunks(IN_CHUNK_SIZE) {
            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(version_targets::Column::FileCount.gt(0))
                .all(conn)
                .await?;
            for t in targets {
                target_to_media.insert(t.id, t.media_item_id);
            }
        }
        if target_to_media.is_empty() {
            return Ok(Vec::new());
        }

        let target_ids: Vec<i64> = target_to_media.keys().copied().collect();
        let mut best_by_media: HashMap<i64, &'static str> = HashMap::new();
        for chunk in target_ids.chunks(IN_CHUNK_SIZE) {
            let files = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for f in files {
                let Some(&mid) = target_to_media.get(&f.version_target_id) else {
                    continue;
                };
                let label = classify_file_format(f.resolution.as_deref(), f.hdr_format.as_deref());
                best_by_media
                    .entry(mid)
                    .and_modify(|cur| {
                        if format_rank(label) < format_rank(cur) {
                            *cur = label;
                        }
                    })
                    .or_insert(label);
            }
        }

        let total = best_by_media.len() as f64;
        if total <= 0.0 {
            return Ok(Vec::new());
        }
        let mut counts: HashMap<&'static str, u64> = HashMap::new();
        for label in best_by_media.into_values() {
            *counts.entry(label).or_insert(0) += 1;
        }
        let mut buckets: Vec<RewindFormatBucket> = counts
            .into_iter()
            .map(|(label, count)| RewindFormatBucket {
                label: label.to_string(),
                count,
                pct: ((count as f64 / total) * 1000.0).round() / 10.0,
            })
            .collect();
        buckets.sort_by_key(|b| format_rank(&b.label));
        Ok(buckets)
    }

    async fn compute_top_genres(&self, media_ids: &[i64]) -> Result<Vec<RewindGenreBucket>, CoreError> {
        let conn = self.db.read().conn();
        let mut genre_counts: HashMap<i64, u64> = HashMap::new();
        for chunk in media_ids.chunks(IN_CHUNK_SIZE) {
            let links = media_item_genres::Entity::find()
                .filter(media_item_genres::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for l in links {
                *genre_counts.entry(l.genre_id).or_insert(0) += 1;
            }
        }
        if genre_counts.is_empty() {
            return Ok(Vec::new());
        }
        let gids: Vec<i64> = genre_counts.keys().copied().collect();
        let mut names: HashMap<i64, String> = HashMap::new();
        for chunk in gids.chunks(IN_CHUNK_SIZE) {
            let rows = genres::Entity::find()
                .filter(genres::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for g in rows {
                names.insert(g.id, g.name);
            }
        }
        let mut buckets: Vec<RewindGenreBucket> = genre_counts
            .into_iter()
            .filter_map(|(gid, count)| {
                Some(RewindGenreBucket {
                    name: names.remove(&gid)?,
                    count,
                })
            })
            .collect();
        buckets.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
        buckets.truncate(5);
        Ok(buckets)
    }

    async fn compute_top_people(
        &self,
        media_ids: &[i64],
    ) -> Result<(Option<RewindPersonHighlight>, Option<RewindPersonHighlight>), CoreError> {
        let conn = self.db.read().conn();
        let mut actor_titles: HashMap<i64, HashSet<i64>> = HashMap::new();
        let mut director_titles: HashMap<i64, HashSet<i64>> = HashMap::new();

        for chunk in media_ids.chunks(IN_CHUNK_SIZE) {
            let credits = media_item_credits::Entity::find()
                .filter(media_item_credits::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for c in credits {
                if c.credit_type.eq_ignore_ascii_case("cast") {
                    actor_titles.entry(c.person_id).or_default().insert(c.media_item_id);
                } else if c
                    .job
                    .as_deref()
                    .is_some_and(|j| j.eq_ignore_ascii_case("director"))
                {
                    director_titles
                        .entry(c.person_id)
                        .or_default()
                        .insert(c.media_item_id);
                }
            }
        }

        let top_actor_entry = actor_titles
            .into_iter()
            .map(|(pid, set)| (pid, set.len() as u64))
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)));
        let top_director_entry = director_titles
            .into_iter()
            .map(|(pid, set)| (pid, set.len() as u64))
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)));

        let mut lookup_ids = Vec::new();
        if let Some((pid, _)) = top_actor_entry {
            lookup_ids.push(pid);
        }
        if let Some((pid, _)) = top_director_entry {
            lookup_ids.push(pid);
        }
        if lookup_ids.is_empty() {
            return Ok((None, None));
        }

        let rows = people::Entity::find()
            .filter(people::Column::Id.is_in(lookup_ids))
            .all(conn)
            .await?;
        let people_map: HashMap<i64, people::Model> = rows.into_iter().map(|p| (p.id, p)).collect();

        let top_actor = top_actor_entry.and_then(|(pid, count)| {
            let p = people_map.get(&pid)?;
            Some(RewindPersonHighlight {
                tmdb_person_id: p.tmdb_id,
                name: p.name.clone(),
                profile_url: p.profile_url.clone(),
                title_count: count,
            })
        });
        let top_director = top_director_entry.and_then(|(pid, count)| {
            let p = people_map.get(&pid)?;
            Some(RewindPersonHighlight {
                tmdb_person_id: p.tmdb_id,
                name: p.name.clone(),
                profile_url: p.profile_url.clone(),
                title_count: count,
            })
        });
        Ok((top_actor, top_director))
    }

    async fn compute_tastemaker_score(
        &self,
        actor_uid_str: &str,
        actor_account_keys: &HashSet<(i64, String)>,
    ) -> Result<RewindTastemakerView, CoreError> {
        let conn = self.db.read().conn();
        let reqs = media_requests::Entity::find()
            .filter(media_requests::Column::UserId.eq(actor_uid_str))
            .all(conn)
            .await?;
        if reqs.is_empty() {
            return Ok(RewindTastemakerView::default());
        }

        let mut req_media_ids: BTreeSet<i64> = BTreeSet::new();
        let mut unresolved_movie_tmdbs: Vec<String> = Vec::new();
        let mut unresolved_tv_tmdbs: Vec<String> = Vec::new();
        let mut requests_fulfilled: u64 = 0;

        for r in &reqs {
            if matches!(r.status.as_str(), "available" | "archived" | "partially_available") {
                requests_fulfilled += 1;
                if let Some(mid) = r.media_item_id {
                    req_media_ids.insert(mid);
                } else if r.tmdb_id > 0 {
                    if r.media_type.eq_ignore_ascii_case("movie") {
                        unresolved_movie_tmdbs.push(r.tmdb_id.to_string());
                    } else {
                        unresolved_tv_tmdbs.push(r.tmdb_id.to_string());
                    }
                }
            }
        }

        for chunk in unresolved_movie_tmdbs.chunks(IN_CHUNK_SIZE) {
            let exts = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::TmdbMovie.as_str()))
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for e in exts {
                req_media_ids.insert(e.media_item_id);
            }
        }
        for chunk in unresolved_tv_tmdbs.chunks(IN_CHUNK_SIZE) {
            let exts = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::TmdbTv.as_str()))
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for e in exts {
                req_media_ids.insert(e.media_item_id);
            }
        }

        if req_media_ids.is_empty() {
            return Ok(RewindTastemakerView {
                requests_fulfilled,
                ..Default::default()
            });
        }

        let ids_vec: Vec<i64> = req_media_ids.into_iter().collect();
        let mut total_household_plays: u64 = 0;
        let mut all_distinct_viewers: HashSet<String> = HashSet::new();
        let mut plays_by_media: HashMap<i64, u64> = HashMap::new();
        let mut viewers_by_media: HashMap<i64, HashSet<String>> = HashMap::new();

        for chunk in ids_vec.chunks(IN_CHUNK_SIZE) {
            let rows = media_watch_state::Entity::find()
                .filter(media_watch_state::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_watch_state::Column::PlayCount.gt(0))
                .all(conn)
                .await?;
            for w in rows {
                // Privacy invariant: strictly exclude the requester's own user_id AND any
                // `(server_id, external_account_key)` linked to the requester.
                if w.user_id.as_deref() == Some(actor_uid_str) {
                    continue;
                }
                if actor_account_keys.contains(&(w.server_id, w.external_account_key.clone())) {
                    continue;
                }
                let viewer_key = w
                    .user_id
                    .as_deref()
                    .map(|u| format!("u:{u}"))
                    .unwrap_or_else(|| format!("s:{}:{}", w.server_id, w.external_account_key));
                let plays = w.play_count.max(0) as u64;
                total_household_plays += plays;
                all_distinct_viewers.insert(viewer_key.clone());
                *plays_by_media.entry(w.media_item_id).or_insert(0) += plays;
                viewers_by_media
                    .entry(w.media_item_id)
                    .or_default()
                    .insert(viewer_key);
            }
        }

        let top_entry = viewers_by_media
            .into_iter()
            .map(|(mid, set)| {
                let distinct = set.len() as u64;
                let plays = plays_by_media.get(&mid).copied().unwrap_or(0);
                (mid, distinct, plays)
            })
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));

        let top_crowd_pleaser = if let Some((mid, distinct_viewers, total_plays)) = top_entry {
            let items = fetch_media_items_by_ids(conn, &[mid]).await?;
            items.get(&mid).map(|m| RewindCrowdPleaser {
                media_item_id: MediaItemId::new(m.id),
                media_type: m.media_type.clone(),
                title: m.title.clone(),
                year: m.year,
                poster_url: m.poster_url.clone(),
                distinct_viewers,
                total_plays,
            })
        } else {
            None
        };

        Ok(RewindTastemakerView {
            requests_fulfilled,
            total_household_plays,
            distinct_household_viewers: all_distinct_viewers.len() as u64,
            top_crowd_pleaser,
        })
    }
}

fn to_title_highlight(m: &media_items::Model) -> RewindTitleHighlight {
    RewindTitleHighlight {
        media_item_id: MediaItemId::new(m.id),
        media_type: m.media_type.clone(),
        title: m.title.clone(),
        year: m.year,
        poster_url: m.poster_url.clone(),
    }
}

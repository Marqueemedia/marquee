//! Pure anime episode correlation engine (TheXEM scene mapping + multi-cour AniList airing).
//!
//! Owns `correlate_anime_episodes_detailed` and `correlate_anime_episodes`. Does *not* perform
//! HTTP requests (`anime::sources`) or maintain `FribbIndex` caches (`anime::mod`, `anime::dto`).
//! Invariants: specials (`season_number == 0`) never advance running absolute numbers or receive
//! seasonless cour timestamps; seasonless Fribb entries never blindly stamp S01E01 without an
//! `air_date` ±2-day match or explicit `verified_season_one`.

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use marquee_domain::EpisodeOrdering;

use super::dto::{
    AnimeCourAiring, AnimeCourContext, CorrelatedEpisodeUpdate, ShowEpisodeContext, ShowEpisodeKey,
    XemEpisodeMapping,
};

const AIR_DATE_SANITY_WINDOW_DAYS: i64 = 2;

fn parse_air_date(raw: Option<&str>) -> Option<NaiveDate> {
    let trimmed = raw?.trim();
    let candidate = if trimmed.len() >= 10 {
        trimmed.get(..10)?
    } else {
        trimmed
    };
    NaiveDate::parse_from_str(candidate, "%Y-%m-%d").ok()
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
            if ordering == EpisodeOrdering::Absolute {
                existing_abs
                    .or((ep.episode_number > 0).then_some(ep.episode_number))
                    .or(Some(running_abs))
            } else {
                existing_abs.or(Some(running_abs))
            }
        } else {
            None
        };

        let xem = if ep.season_number <= 0 {
            if ordering == EpisodeOrdering::TvdbAired {
                xem_by_tvdb
                    .get(&(ep.season_number, ep.episode_number))
                    .copied()
            } else {
                None
            }
        } else if ordering == EpisodeOrdering::TvdbAired {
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
                    (ep.season_number == 1)
                        .then(|| xem_by_anidb_only.get(&(1, ep.episode_number)).copied())
                        .flatten()
                })
        };

        let xem_abs = (ep.season_number > 0)
            .then(|| {
                xem.and_then(|x| x.tvdb_absolute.or(x.anidb_absolute))
                    .filter(|&n| n > 0)
            })
            .flatten();
        let absolute_number = if ep.season_number > 0 {
            xem_abs.or(existing_abs).or(Some(running_abs))
        } else {
            None
        };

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
    // Track seasons where a prior cour had an unknown episode count so later cours require a
    // strict air-date match instead of blindly assuming offset = 0.
    let mut season_offsets: HashMap<i32, i32> = HashMap::new();
    let mut season_offset_unknown: std::collections::HashSet<i32> = std::collections::HashSet::new();
    let mut cour_targets: Vec<(Option<i32>, i32, bool)> = Vec::with_capacity(cours.len());
    for cour in cours {
        let target_season = match ordering {
            EpisodeOrdering::TvdbAired => cour.season_tvdb.or(cour.season_tmdb),
            _ => cour.season_tmdb.or(cour.season_tvdb),
        };
        let effective_offset_season = target_season.or(cour.verified_season_one.then_some(1));
        let offset = effective_offset_season
            .map(|s| *season_offsets.get(&s).unwrap_or(&0))
            .unwrap_or(0);
        let offset_unknown = effective_offset_season
            .is_some_and(|s| season_offset_unknown.contains(&s));
        cour_targets.push((target_season, offset, offset_unknown));
        if let Some(s) = effective_offset_season {
            if let Some(cnt) = cour.episode_count.filter(|&n| n > 0) {
                *season_offsets.entry(s).or_insert(0) += cnt;
            } else {
                season_offset_unknown.insert(s);
            }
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
        let (target_season, offset, offset_unknown) = cour_targets[cour_idx];

        let chosen_idx: Option<usize> = match target_season {
            Some(s) => {
                let expected_ep = offset.saturating_add(na.episode);
                // Exact (season, offset + na.episode) match with ±2-day air_date sanity check.
                let exact = if offset_unknown {
                    None
                } else {
                    episodes.iter().enumerate().find_map(|(idx, ep)| {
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
                    })
                };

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
/// Backwards-compatible wrapper over `correlate_anime_episodes_detailed`. Callers with access
/// to episode `air_date`s, cour episode counts, and active `EpisodeOrdering` should prefer
/// `correlate_anime_episodes_detailed`.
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

//! Pre-air release guards, TBA episode checks, claim-key parsing, and series sweep scope planning.
//!
//! Owns pure helpers `is_episode_pre_air`, `is_movie_pre_air`, `should_skip_tba_episodes`,
//! `parse_claim_key`, and `plan_series_sweep_scopes`. Does *not* execute DB or indexer queries.
//! Invariants: honors `SweepMode` filtering, prioritizes missing seasons ahead of upgrade-only
//! seasons before `MAX_SWEEP_SCOPES_PER_SERIES`, and bypasses TBA holds 48 hours after air date.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use marquee_db::entities::{episodes, movie_details};
use marquee_domain::EpisodeTitleRequired;

use super::SweepMode;

const MAX_SWEEP_SCOPES_PER_SERIES: usize = 4;

pub(super) fn parse_claim_key(claim_key: &str) -> Option<(i64, Option<i64>)> {
    let rest = claim_key.strip_prefix("target:")?;
    if let Some(tid_str) = rest.strip_suffix(":movie") {
        let tid = tid_str.parse::<i64>().ok()?;
        return Some((tid, None));
    }
    let (tid_str, eid_str) = rest.split_once(":ep:")?;
    let tid = tid_str.parse::<i64>().ok()?;
    let eid = eid_str.parse::<i64>().ok()?;
    Some((tid, Some(eid)))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_series_sweep_scopes(
    sweep_mode: SweepMode,
    cutoff_met: bool,
    series_type: Option<&str>,
    item_episodes: &[episodes::Model],
    ep_mon_map: Option<&HashMap<i64, bool>>,
    ep_cutoff_map: Option<&HashMap<i64, bool>>,
    covered_ep_ids: Option<&HashSet<i64>>,
    active_ep_claims: Option<&HashSet<i64>>,
    pre_air_eps: Option<&HashSet<i64>>,
    broadcast_pre_air_guard: bool,
    tba_policy: EpisodeTitleRequired,
    now: DateTime<Utc>,
) -> Vec<(Option<i32>, Option<i32>)> {
    if item_episodes.is_empty() {
        return vec![(None, None)];
    }
    let is_daily = series_type.is_some_and(|st| st.eq_ignore_ascii_case("daily"));
    let mut by_season: BTreeMap<i32, Vec<&episodes::Model>> = BTreeMap::new();
    for ep in item_episodes {
        let monitored = ep_mon_map
            .and_then(|m| m.get(&ep.id).copied())
            .unwrap_or(true);
        if !monitored {
            continue;
        }
        if active_ep_claims.is_some_and(|set| set.contains(&ep.id)) {
            continue;
        }
        if broadcast_pre_air_guard && pre_air_eps.is_some_and(|set| set.contains(&ep.id)) {
            continue;
        }
        if tba_policy != EpisodeTitleRequired::Never
            && should_skip_tba_episodes(tba_policy, false, &[ep], now)
        {
            continue;
        }
        let has_file = covered_ep_ids.is_some_and(|set| set.contains(&ep.id));
        let ep_cutoff_met = ep_cutoff_map
            .and_then(|m| m.get(&ep.id).copied())
            .unwrap_or(cutoff_met);
        match sweep_mode {
            SweepMode::Missing if has_file => continue,
            SweepMode::Cutoff if !has_file || ep_cutoff_met => continue,
            SweepMode::All if has_file && ep_cutoff_met => continue,
            _ => {}
        }
        by_season.entry(ep.season_number).or_default().push(ep);
    }

    if by_season.is_empty() {
        return Vec::new();
    }

    // Prioritize seasons containing at least one missing episode ahead of upgrade-only seasons
    // so MAX_SWEEP_SCOPES_PER_SERIES never starves missing episodes in later seasons.
    let mut ordered_seasons: Vec<(bool, i32, Vec<&episodes::Model>)> = by_season
        .into_iter()
        .map(|(season, eps)| {
            let has_missing = eps
                .iter()
                .any(|ep| !covered_ep_ids.is_some_and(|set| set.contains(&ep.id)));
            (!has_missing, season, eps)
        })
        .collect();
    ordered_seasons.sort_by_key(|(not_missing, season, _)| (*not_missing, *season));

    let mut scopes = Vec::new();
    for (_, season, mut eps) in ordered_seasons {
        if scopes.len() >= MAX_SWEEP_SCOPES_PER_SERIES {
            break;
        }
        if is_daily || eps.len() <= 2 {
            if is_daily {
                // Search newest daily episodes first so recent air dates aren't starved.
                eps.sort_by_key(|ep| std::cmp::Reverse((ep.season_number, ep.episode_number)));
            }
            for ep in eps {
                if scopes.len() >= MAX_SWEEP_SCOPES_PER_SERIES {
                    break;
                }
                scopes.push((Some(season), Some(ep.episode_number)));
            }
        } else {
            scopes.push((Some(season), None));
        }
    }
    scopes
}

fn parse_iso_date(raw: Option<&str>) -> Option<NaiveDate> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
}

pub(in crate::acquisition::search) fn is_episode_pre_air(ep: &episodes::Model, now: DateTime<Utc>) -> bool {
    if let Some(air_ts) = ep.air_timestamp {
        return air_ts.with_timezone(&Utc) > now;
    }
    if let Some(air_date) = parse_iso_date(ep.air_date.as_deref()) {
        return air_date > now.date_naive();
    }
    false
}

pub(super) fn is_episode_tba(ep: &episodes::Model) -> bool {
    match ep.title.as_deref().map(str::trim) {
        None | Some("") => true,
        Some(t) => t.eq_ignore_ascii_case("tba") || t.eq_ignore_ascii_case("tbd"),
    }
}

/// Returns `true` when `policy` requires skipping an automatic grab for `matched_eps`.
/// Episodes that aired more than 48 hours ago bypass the TBA hold to avoid permanent deadlocks.
pub(in crate::acquisition::search) fn should_skip_tba_episodes(
    policy: EpisodeTitleRequired,
    is_bulk: bool,
    matched_eps: &[&episodes::Model],
    now: DateTime<Utc>,
) -> bool {
    if matched_eps.is_empty() {
        return false;
    }
    match policy {
        EpisodeTitleRequired::Never => false,
        EpisodeTitleRequired::BulkSeasonReleases if !is_bulk => false,
        EpisodeTitleRequired::Always | EpisodeTitleRequired::BulkSeasonReleases => {
            let cutoff = now - Duration::hours(48);
            let is_pending_tba = |ep: &episodes::Model| {
                if !is_episode_tba(ep) {
                    return false;
                }
                if let Some(ts) = ep.air_timestamp {
                    return ts.with_timezone(&Utc) > cutoff;
                }
                if let Some(ad) = parse_iso_date(ep.air_date.as_deref()) {
                    return ad >= cutoff.date_naive();
                }
                true
            };
            if is_bulk {
                matched_eps.iter().any(|e| is_pending_tba(e))
            } else {
                matched_eps.iter().all(|e| is_pending_tba(e))
            }
        }
    }
}

pub(in crate::acquisition::search) fn is_movie_pre_air(
    minimum_availability: &str,
    details: Option<&movie_details::Model>,
    today: NaiveDate,
    availability_delay_days: i32,
) -> bool {
    let Some(md) = details else {
        return false;
    };
    let effective_today = today - Duration::days(i64::from(availability_delay_days));
    let cinemas = parse_iso_date(md.in_cinemas_date.as_deref());
    let digital = parse_iso_date(md.digital_release_date.as_deref());
    let physical = parse_iso_date(md.physical_release_date.as_deref());

    match minimum_availability.trim().to_ascii_lowercase().as_str() {
        "announced" => false,
        "in_cinemas" => {
            if digital.is_some_and(|d| d <= effective_today)
                || physical.is_some_and(|d| d <= effective_today)
            {
                return false;
            }
            cinemas.is_some_and(|d| d > effective_today)
        }
        _ => {
            // Default: "released"
            if digital.is_some() || physical.is_some() {
                let any_released = digital.is_some_and(|d| d <= effective_today)
                    || physical.is_some_and(|d| d <= effective_today);
                !any_released
            } else {
                cinemas.is_some_and(|d| d > effective_today)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_air_helpers_detect_future_episodes_and_movies() {
        let now = Utc::now();
        let tomorrow = (now + Duration::days(1)).format("%Y-%m-%d").to_string();
        let yesterday = (now - Duration::days(1)).format("%Y-%m-%d").to_string();

        let future_ep = episodes::Model {
            id: 1,
            media_item_id: 1,
            season_id: 1,
            season_number: 1,
            episode_number: 1,
            absolute_number: None,
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            tvdb_id: None,
            title: None,
            overview: None,
            air_date: Some(tomorrow.clone()),
            air_timestamp: None,
            runtime_mins: None,
        };
        assert!(is_episode_pre_air(&future_ep, now));

        let aired_ep = episodes::Model {
            air_date: Some(yesterday.clone()),
            ..future_ep.clone()
        };
        assert!(!is_episode_pre_air(&aired_ep, now));

        let unknown_ep = episodes::Model {
            air_date: None,
            air_timestamp: None,
            ..future_ep.clone()
        };
        assert!(!is_episode_pre_air(&unknown_ep, now));

        let future_ts_ep = episodes::Model {
            air_date: Some(yesterday.clone()),
            air_timestamp: Some((now + Duration::hours(2)).fixed_offset()),
            ..future_ep
        };
        assert!(is_episode_pre_air(&future_ts_ep, now));

        let future_movie = movie_details::Model {
            media_item_id: 1,
            in_cinemas_date: Some(tomorrow.clone()),
            digital_release_date: Some(tomorrow),
            physical_release_date: None,
            collection_checked_at: None,
            studio: None,
            popularity: None,
            youtube_trailer_id: None,
        };
        assert!(is_movie_pre_air("released", Some(&future_movie), now.date_naive(), 0));
        assert!(is_movie_pre_air("in_cinemas", Some(&future_movie), now.date_naive(), 0));
        assert!(!is_movie_pre_air("announced", Some(&future_movie), now.date_naive(), 0));

        let released_movie = movie_details::Model {
            digital_release_date: Some(yesterday),
            ..future_movie
        };
        assert!(!is_movie_pre_air("released", Some(&released_movie), now.date_naive(), 0));
        assert!(!is_movie_pre_air("released", None, now.date_naive(), 0));

        // Positive delay holds back yesterday's release; negative delay unlocks tomorrow's.
        assert!(is_movie_pre_air("released", Some(&released_movie), now.date_naive(), 5));
        assert!(!is_movie_pre_air("released", Some(&released_movie), now.date_naive(), -2));
    }

    #[test]
    fn episode_title_required_guard_handles_tba_bulk_and_48h_bypass() {
        let now = Utc::now();
        let make_ep = |id: i64, title: Option<&str>, days_offset: i64| episodes::Model {
            id,
            media_item_id: 1,
            season_id: 1,
            season_number: 1,
            episode_number: id as i32,
            absolute_number: None,
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            tvdb_id: None,
            title: title.map(str::to_string),
            overview: None,
            air_date: Some((now + Duration::days(days_offset)).format("%Y-%m-%d").to_string()),
            air_timestamp: None,
            runtime_mins: None,
        };
        let tba_fresh = make_ep(1, Some("TBA"), 0);
        let tba_old = make_ep(2, Some("TBD"), -5);
        let named = make_ep(3, Some("Pilot"), 0);

        assert!(!should_skip_tba_episodes(EpisodeTitleRequired::Never, false, &[&tba_fresh], now));
        assert!(should_skip_tba_episodes(EpisodeTitleRequired::Always, false, &[&tba_fresh], now));
        assert!(!should_skip_tba_episodes(EpisodeTitleRequired::Always, false, &[&tba_old], now));
        assert!(!should_skip_tba_episodes(EpisodeTitleRequired::Always, false, &[&named], now));
        assert!(!should_skip_tba_episodes(
            EpisodeTitleRequired::BulkSeasonReleases,
            false,
            &[&tba_fresh],
            now
        ));
        assert!(should_skip_tba_episodes(
            EpisodeTitleRequired::BulkSeasonReleases,
            true,
            &[&named, &tba_fresh],
            now
        ));
    }

    #[test]
    fn parse_claim_key_round_trips_with_build_claim_keys() {
        let movie_keys = crate::acquisition::grab::build_claim_keys(42, "movie", &[]);
        assert_eq!(movie_keys, vec!["target:42:movie"]);
        assert_eq!(parse_claim_key(&movie_keys[0]), Some((42, None)));

        let ep_keys = crate::acquisition::grab::build_claim_keys(42, "series", &[101, 102]);
        assert_eq!(ep_keys, vec!["target:42:ep:101", "target:42:ep:102"]);
        assert_eq!(parse_claim_key(&ep_keys[0]), Some((42, Some(101))));
        assert_eq!(parse_claim_key(&ep_keys[1]), Some((42, Some(102))));

        assert_eq!(parse_claim_key("target:42"), None);
        assert_eq!(parse_claim_key("movie:42"), None);
        assert_eq!(parse_claim_key("ep:42:101"), None);
    }

    #[test]
    fn plan_series_sweep_scopes_honors_sweep_mode_and_prioritizes_missing_seasons() {
        let make_ep = |id: i64, season: i32, ep: i32| episodes::Model {
            id,
            media_item_id: 1,
            season_id: season as i64,
            season_number: season,
            episode_number: ep,
            absolute_number: None,
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            tvdb_id: None,
            title: Some(format!("S{season}E{ep}")),
            overview: None,
            air_date: Some("2020-01-01".to_string()),
            air_timestamp: None,
            runtime_mins: Some(45),
        };
        let mut eps = Vec::new();
        let mut covered = HashSet::new();
        let mut next_id = 1i64;
        // Seasons 1..=5 have files (below cutoff)
        for s in 1..=5 {
            for e in 1..=3 {
                eps.push(make_ep(next_id, s, e));
                covered.insert(next_id);
                next_id += 1;
            }
        }
        // Season 6 Episode 1 is missing
        eps.push(make_ep(next_id, 6, 1));
        let now = Utc::now();

        let missing_scopes = plan_series_sweep_scopes(
            SweepMode::Missing,
            false,
            Some("standard"),
            &eps,
            None,
            None,
            Some(&covered),
            None,
            None,
            false,
            EpisodeTitleRequired::Never,
            now,
        );
        assert_eq!(missing_scopes, vec![(Some(6), Some(1))]);

        let cutoff_scopes = plan_series_sweep_scopes(
            SweepMode::Cutoff,
            false,
            Some("standard"),
            &eps,
            None,
            None,
            Some(&covered),
            None,
            None,
            false,
            EpisodeTitleRequired::Never,
            now,
        );
        assert_eq!(cutoff_scopes.len(), 4);
        assert!(cutoff_scopes.iter().all(|(s, _)| *s != Some(6)));

        let all_scopes = plan_series_sweep_scopes(
            SweepMode::All,
            false,
            Some("standard"),
            &eps,
            None,
            None,
            Some(&covered),
            None,
            None,
            false,
            EpisodeTitleRequired::Never,
            now,
        );
        assert_eq!(all_scopes[0], (Some(6), Some(1)));
        assert_eq!(all_scopes.len(), 4);
    }

    #[test]
    fn plan_series_sweep_scopes_uses_per_episode_cutoff_and_daily_newest_first() {
        let make_ep = |id: i64, season: i32, ep: i32| episodes::Model {
            id,
            media_item_id: 1,
            season_id: season as i64,
            season_number: season,
            episode_number: ep,
            absolute_number: None,
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            tvdb_id: None,
            title: Some(format!("S{season}E{ep}")),
            overview: None,
            air_date: Some("2020-01-01".to_string()),
            air_timestamp: None,
            runtime_mins: Some(45),
        };
        let mut eps = Vec::new();
        let mut covered = HashSet::new();
        let mut ep_cutoff = HashMap::new();
        let mut next_id = 1i64;
        for s in 1..=5 {
            for e in 1..=3 {
                eps.push(make_ep(next_id, s, e));
                covered.insert(next_id);
                ep_cutoff.insert(next_id, s <= 4);
                next_id += 1;
            }
        }
        let now = Utc::now();
        let cutoff_scopes = plan_series_sweep_scopes(
            SweepMode::Cutoff,
            false,
            Some("standard"),
            &eps,
            None,
            Some(&ep_cutoff),
            Some(&covered),
            None,
            None,
            false,
            EpisodeTitleRequired::Never,
            now,
        );
        assert_eq!(cutoff_scopes, vec![(Some(5), None)]);

        let daily_eps: Vec<episodes::Model> = (1..=6).map(|e| make_ep(e, 1, e as i32)).collect();
        let daily_scopes = plan_series_sweep_scopes(
            SweepMode::Missing,
            false,
            Some("daily"),
            &daily_eps,
            None,
            None,
            None,
            None,
            None,
            false,
            EpisodeTitleRequired::Never,
            now,
        );
        assert_eq!(
            daily_scopes,
            vec![
                (Some(1), Some(6)),
                (Some(1), Some(5)),
                (Some(1), Some(4)),
                (Some(1), Some(3)),
            ]
        );
    }
}

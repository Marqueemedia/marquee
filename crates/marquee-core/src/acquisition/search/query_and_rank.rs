//! Indexer query construction, fallback text search, and release candidate ranking.
//!
//! Owns sanitizing search titles/aliases, executing fallback text searches when ID queries return
//! empty, and scoring candidates against quality profiles, custom formats, and blocklists.
//! Does *not* own target search orchestration (`target_search`) or download client submission (`grab`).
//! Invariant: pure ranking + read-only DB/indexer lookups; never mutates catalog or download state.

use std::collections::{HashMap, HashSet};

use marquee_db::entities::{episodes, media_external_ids, media_items};
use marquee_domain::{DownloadProtocol, FreeleechMode, MediaType, PropersRepacksPolicy};
use marquee_integrations::indexers::SearchQueryParams;

use super::EvaluatedReleaseView;

pub(super) fn build_search_query_params(
    item: &media_items::Model,
    ext_ids: &[media_external_ids::Model],
    series_type: Option<&str>,
    item_episodes: &[episodes::Model],
    season: Option<i32>,
    episode: Option<i32>,
    interactive: bool,
) -> SearchQueryParams {
    let is_daily = series_type.is_some_and(|st| st.eq_ignore_ascii_case("daily"));
    let is_anime = item.media_type.eq_ignore_ascii_case("anime")
        || series_type.is_some_and(|st| st.eq_ignore_ascii_case("anime"));

    let mut eff_season = season;
    let mut eff_episode = episode;
    let mut air_date: Option<String> = None;
    let mut absolute_episode: Option<i32> = None;

    if item.media_type != "movie" {
        if let (Some(s), Some(e)) = (season, episode)
            && let Some(ep_row) = item_episodes
                .iter()
                .find(|ep| ep.season_number == s && ep.episode_number == e)
        {
            if is_daily {
                air_date = ep_row
                    .air_date
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| d.len() == 10)
                    .map(str::to_string);
            }
            if let (Some(scene_s), Some(scene_e)) =
                (ep_row.scene_season_number, ep_row.scene_episode_number)
            {
                eff_season = Some(scene_s);
                eff_episode = Some(scene_e);
            }
            if is_anime {
                absolute_episode = ep_row.scene_absolute_number.or(ep_row.absolute_number);
            }
        } else if let (Some(s), None) = (season, episode) {
            let scene_seasons: HashSet<i32> = item_episodes
                .iter()
                .filter(|ep| ep.season_number == s)
                .map(|ep| ep.scene_season_number.unwrap_or(ep.season_number))
                .collect();
            if scene_seasons.len() == 1
                && let Some(&only_scene_s) = scene_seasons.iter().next()
            {
                eff_season = Some(only_scene_s);
            }
        }
    }

    let mut query_params = SearchQueryParams {
        query: Some(item.title.clone()),
        supplement_low_yield: interactive,
        interactive,
        media_type: item.media_type.parse::<MediaType>().ok(),
        year: item.year,
        season: eff_season,
        episode: eff_episode,
        air_date,
        absolute_episode,
        ..Default::default()
    };
    for ext in ext_ids {
        match ext.provider.as_str() {
            "tmdb_movie" | "tmdb_tv" => {
                if let Ok(v) = ext.external_id.parse::<i32>() {
                    query_params.tmdb_id = Some(v);
                }
            }
            "tvdb" => {
                if let Ok(v) = ext.external_id.parse::<i32>() {
                    query_params.tvdb_id = Some(v);
                }
            }
            "imdb" => {
                query_params.imdb_id = Some(ext.external_id.clone());
            }
            "anidb" => {
                if let Ok(v) = ext.external_id.parse::<i32>() {
                    query_params.anidb_id = Some(v);
                }
            }
            "anilist" => {
                if let Ok(v) = ext.external_id.parse::<i32>() {
                    query_params.anilist_id = Some(v);
                }
            }
            _ => {}
        }
    }
    query_params
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProtocolRanking {
    None,
    /// Global Hybrid Protocol Override (`prefer_usenet` / `prefer_torrent`):
    /// strictly prioritizes accepted releases of this protocol before fallback protocol releases.
    Override(DownloadProtocol),
    /// Score Only mode deferred to the target's Delay Profile:
    /// breaks ties after quality tier and Custom Format score.
    Tiebreaker(DownloadProtocol),
}

pub(super) fn sort_evaluated_releases(
    evaluated: &mut [EvaluatedReleaseView],
    prefer_freeleech_map: &HashMap<i64, FreeleechMode>,
    indexer_priority_map: &HashMap<i64, i32>,
    _season: Option<i32>,
    episode: Option<i32>,
    protocol_ranking: ProtocolRanking,
    propers_repacks_policy: PropersRepacksPolicy,
) {
    evaluated.sort_by(|a, b| {
        let pack_cmp = if episode.is_none() {
            b.is_season_pack.cmp(&a.is_season_pack)
        } else {
            std::cmp::Ordering::Equal
        };
        let proto_override_cmp = match protocol_ranking {
            ProtocolRanking::Override(pref) => {
                let a_pref = a.protocol == pref;
                let b_pref = b.protocol == pref;
                b_pref.cmp(&a_pref)
            }
            _ => std::cmp::Ordering::Equal,
        };
        let rev_cmp = if propers_repacks_policy != PropersRepacksPolicy::DoNotPrefer {
            b.revision.cmp(&a.revision)
        } else {
            std::cmp::Ordering::Equal
        };
        b.accepted
            .cmp(&a.accepted)
            .then(proto_override_cmp)
            .then(pack_cmp)
            .then_with(|| {
                a.quality_rank
                    .unwrap_or(usize::MAX)
                    .cmp(&b.quality_rank.unwrap_or(usize::MAX))
            })
            .then_with(|| b.custom_format_score.cmp(&a.custom_format_score))
            .then(rev_cmp)
            .then_with(|| {
                a.preferred_size_delta_tenths
                    .unwrap_or(u32::MAX)
                    .cmp(&b.preferred_size_delta_tenths.unwrap_or(u32::MAX))
            })
            .then_with(|| match protocol_ranking {
                ProtocolRanking::Tiebreaker(pref) => {
                    let a_pref = a.protocol == pref;
                    let b_pref = b.protocol == pref;
                    b_pref.cmp(&a_pref)
                }
                _ => std::cmp::Ordering::Equal,
            })
            .then_with(|| {
                let a_fl = prefer_freeleech_map
                    .get(&a.indexer_id.as_i64())
                    .copied()
                    .unwrap_or(FreeleechMode::None)
                    == FreeleechMode::Prefer
                    && a.is_freeleech;
                let b_fl = prefer_freeleech_map
                    .get(&b.indexer_id.as_i64())
                    .copied()
                    .unwrap_or(FreeleechMode::None)
                    == FreeleechMode::Prefer
                    && b.is_freeleech;
                b_fl.cmp(&a_fl)
            })
            .then_with(|| {
                let a_prio = indexer_priority_map
                    .get(&a.indexer_id.as_i64())
                    .copied()
                    .unwrap_or(i32::MAX);
                let b_prio = indexer_priority_map
                    .get(&b.indexer_id.as_i64())
                    .copied()
                    .unwrap_or(i32::MAX);
                a_prio.cmp(&b_prio)
            })
            .then_with(|| b.seeders.unwrap_or(0).cmp(&a.seeders.unwrap_or(0)))
    });
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use marquee_domain::IndexerId;

    use super::*;

    fn sample_release(
        title: &str,
        protocol: DownloadProtocol,
        seeders: Option<i32>,
    ) -> EvaluatedReleaseView {
        EvaluatedReleaseView {
            indexer_id: IndexerId::new(1),
            indexer_name: "Test".to_string(),
            guid: title.to_string(),
            title: title.to_string(),
            download_url: "https://idx.example/dl".to_string(),
            download_url_redacted: "https://idx.example/dl".to_string(),
            info_url: None,
            protocol,
            size_bytes: Some(1_000_000),
            seeders,
            leechers: None,
            peers: None,
            grabs: None,
            info_hash: None,
            published_at: None,
            age_hours: None,
            is_freeleech: false,
            flags: Vec::new(),
            quality: "Bluray-1080p".to_string(),
            quality_rank: Some(1),
            matched_formats: Vec::new(),
            custom_format_score: 100,
            preferred_size_delta_tenths: None,
            accepted: true,
            rejection_reasons: Vec::new(),
            is_blocklisted: false,
            is_upgrade: false,
            matched_episode_ids: Vec::new(),
            is_season_pack: false,
            revision: (0, 0),
        }
    }

    #[test]
    fn sort_evaluated_releases_honors_protocol_override_and_tiebreaker() {
        let fl_map = HashMap::new();
        let prio_map = HashMap::new();

        // Tiebreaker (Score Only -> Delay Profile preference): wins on equal score
        let mut usenet_tie = vec![
            sample_release("Movie.Torrent", DownloadProtocol::Torrent, Some(500)),
            sample_release("Movie.Usenet", DownloadProtocol::Usenet, None),
        ];
        sort_evaluated_releases(
            &mut usenet_tie,
            &fl_map,
            &prio_map,
            None,
            None,
            ProtocolRanking::Tiebreaker(DownloadProtocol::Usenet),
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert_eq!(usenet_tie[0].protocol, DownloadProtocol::Usenet);

        let mut torrent_tie = vec![
            sample_release("Movie.Usenet", DownloadProtocol::Usenet, None),
            sample_release("Movie.Torrent", DownloadProtocol::Torrent, Some(1)),
        ];
        sort_evaluated_releases(
            &mut torrent_tie,
            &fl_map,
            &prio_map,
            None,
            None,
            ProtocolRanking::Tiebreaker(DownloadProtocol::Torrent),
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert_eq!(torrent_tie[0].protocol, DownloadProtocol::Torrent);

        // In Tiebreaker mode, higher quality rank still wins over protocol preference
        let mut quality_wins = vec![
            sample_release("Movie.Usenet.720p", DownloadProtocol::Usenet, None),
            sample_release("Movie.Torrent.1080p", DownloadProtocol::Torrent, Some(50)),
        ];
        quality_wins[0].quality_rank = Some(3);
        quality_wins[1].quality_rank = Some(1);
        sort_evaluated_releases(
            &mut quality_wins,
            &fl_map,
            &prio_map,
            None,
            None,
            ProtocolRanking::Tiebreaker(DownloadProtocol::Usenet),
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert_eq!(quality_wins[0].title, "Movie.Torrent.1080p");

        // In Global Override mode, accepted Usenet strictly outranks higher-quality/higher-CF Torrent
        let mut override_usenet = vec![
            sample_release("Movie.Torrent.1080p", DownloadProtocol::Torrent, Some(500)),
            sample_release("Movie.Usenet.720p", DownloadProtocol::Usenet, None),
        ];
        override_usenet[0].quality_rank = Some(1);
        override_usenet[0].custom_format_score = 500;
        override_usenet[1].quality_rank = Some(3);
        override_usenet[1].custom_format_score = 0;
        sort_evaluated_releases(
            &mut override_usenet,
            &fl_map,
            &prio_map,
            None,
            None,
            ProtocolRanking::Override(DownloadProtocol::Usenet),
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert_eq!(override_usenet[0].title, "Movie.Usenet.720p");

        // Rejected Usenet never outranks accepted Torrent even under Global Override
        let mut fallback_to_torrent = vec![
            sample_release("Movie.Usenet.Rejected", DownloadProtocol::Usenet, None),
            sample_release("Movie.Torrent.Accepted", DownloadProtocol::Torrent, Some(10)),
        ];
        fallback_to_torrent[0].accepted = false;
        sort_evaluated_releases(
            &mut fallback_to_torrent,
            &fl_map,
            &prio_map,
            None,
            None,
            ProtocolRanking::Override(DownloadProtocol::Usenet),
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert_eq!(fallback_to_torrent[0].title, "Movie.Torrent.Accepted");
    }

    #[test]
    fn build_search_query_params_handles_daily_scene_and_anime_episodes() {
        let now = Utc::now().fixed_offset();
        let make_item = |title: &str, media_type: &str| media_items::Model {
            id: 1,
            media_type: media_type.to_string(),
            title: title.to_string(),
            original_title: None,
            sort_title: title.to_string(),
            year: Some(2024),
            overview: None,
            status: "continuing".to_string(),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            tmdb_rating: None,
            tmdb_votes: None,
            imdb_rating: None,
            imdb_votes: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            last_metadata_sync_at: None,
            metadata_refresh_failed_at: None,
            created_at: now,
            updated_at: now,
        };
        let ep = episodes::Model {
            id: 10,
            media_item_id: 1,
            season_id: 1,
            season_number: 1,
            episode_number: 13,
            absolute_number: Some(13),
            scene_season_number: Some(2),
            scene_episode_number: Some(1),
            scene_absolute_number: Some(14),
            tvdb_id: None,
            title: None,
            overview: None,
            air_date: Some("2026-03-15".to_string()),
            air_timestamp: None,
            runtime_mins: None,
        };

        // Daily show sets `air_date`
        let daily_q = build_search_query_params(
            &make_item("The Daily Show", "series"),
            &[],
            Some("daily"),
            std::slice::from_ref(&ep),
            Some(1),
            Some(13),
            true,
        );
        assert_eq!(daily_q.air_date.as_deref(), Some("2026-03-15"));
        assert!(daily_q.supplement_low_yield);

        // Anime uses scene S/E and prefers `scene_absolute_number`
        let anime_q = build_search_query_params(
            &make_item("Offset Anime", "anime"),
            &[],
            Some("anime"),
            std::slice::from_ref(&ep),
            Some(1),
            Some(13),
            false,
        );
        assert_eq!(anime_q.season, Some(2));
        assert_eq!(anime_q.episode, Some(1));
        assert_eq!(anime_q.absolute_episode, Some(14));
        assert_eq!(anime_q.air_date, None);
        assert!(!anime_q.supplement_low_yield);
    }

    #[test]
    fn sort_evaluated_releases_prefers_season_packs_for_full_series_and_full_season_only() {
        let fl_map = HashMap::new();
        let prio_map = HashMap::new();
        let make_pair = || {
            let mut single =
                sample_release("Show.S01E01.1080p", DownloadProtocol::Torrent, Some(200));
            single.custom_format_score = 250;
            single.is_season_pack = false;

            let mut pack = sample_release("Show.S01.1080p", DownloadProtocol::Torrent, Some(20));
            pack.custom_format_score = 100;
            pack.is_season_pack = true;
            vec![single, pack]
        };

        // Whole-series search (season: None, episode: None) prefers season packs first
        let mut series_search = make_pair();
        sort_evaluated_releases(
            &mut series_search,
            &fl_map,
            &prio_map,
            None,
            None,
            ProtocolRanking::None,
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert!(series_search[0].is_season_pack);

        // Full-season search (season: Some(1), episode: None) prefers season packs first
        let mut season_search = make_pair();
        sort_evaluated_releases(
            &mut season_search,
            &fl_map,
            &prio_map,
            Some(1),
            None,
            ProtocolRanking::None,
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert!(season_search[0].is_season_pack);

        // Single-episode search (season: Some(1), episode: Some(1)) does not force season pack ahead
        let mut episode_search = make_pair();
        sort_evaluated_releases(
            &mut episode_search,
            &fl_map,
            &prio_map,
            Some(1),
            Some(1),
            ProtocolRanking::None,
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert!(!episode_search[0].is_season_pack);
    }

    #[test]
    fn sort_evaluated_releases_breaks_ties_using_preferred_size_delta() {
        let fl_map = HashMap::new();
        let prio_map = HashMap::new();
        let mut far = sample_release("Movie.Far.1080p", DownloadProtocol::Torrent, Some(100));
        far.preferred_size_delta_tenths = Some(80);
        let mut close = sample_release("Movie.Close.1080p", DownloadProtocol::Torrent, Some(1));
        close.preferred_size_delta_tenths = Some(5);

        let mut list = vec![far, close];
        sort_evaluated_releases(
            &mut list,
            &fl_map,
            &prio_map,
            None,
            None,
            ProtocolRanking::None,
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert_eq!(list[0].title, "Movie.Close.1080p");
    }

    #[test]
    fn sort_evaluated_releases_breaks_ties_using_indexer_priority() {
        let fl_map = HashMap::new();
        let prio_map = HashMap::from([(1i64, 5i32), (2i64, 25i32)]);
        let mut low_prio =
            sample_release("Movie.LowPrio.1080p", DownloadProtocol::Torrent, Some(500));
        low_prio.indexer_id = IndexerId::new(2);
        let mut high_prio =
            sample_release("Movie.HighPrio.1080p", DownloadProtocol::Torrent, Some(10));
        high_prio.indexer_id = IndexerId::new(1);

        let mut list = vec![low_prio, high_prio];
        sort_evaluated_releases(
            &mut list,
            &fl_map,
            &prio_map,
            None,
            None,
            ProtocolRanking::None,
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert_eq!(list[0].title, "Movie.HighPrio.1080p");
    }

    #[test]
    fn sort_evaluated_releases_honors_propers_repacks_policy() {
        let fl_map = HashMap::new();
        let prio_map = HashMap::new();
        let mut initial =
            sample_release("Movie.2024.1080p.WEB-DL-GRP", DownloadProtocol::Torrent, Some(100));
        initial.revision = (0, 1);
        let mut repack = sample_release(
            "Movie.2024.1080p.WEB-DL.REPACK-GRP",
            DownloadProtocol::Torrent,
            Some(10),
        );
        repack.revision = (0, 2);

        let mut prefer = vec![initial.clone(), repack.clone()];
        sort_evaluated_releases(
            &mut prefer,
            &fl_map,
            &prio_map,
            None,
            None,
            ProtocolRanking::None,
            PropersRepacksPolicy::PreferAndUpgrade,
        );
        assert_eq!(prefer[0].title, "Movie.2024.1080p.WEB-DL.REPACK-GRP");

        let mut do_not_prefer = vec![initial, repack];
        sort_evaluated_releases(
            &mut do_not_prefer,
            &fl_map,
            &prio_map,
            None,
            None,
            ProtocolRanking::None,
            PropersRepacksPolicy::DoNotPrefer,
        );
        assert_eq!(do_not_prefer[0].title, "Movie.2024.1080p.WEB-DL-GRP");
    }

    #[test]
    fn partial_xem_mapping_does_not_rewrite_full_season_query() {
        let now = Utc::now().fixed_offset();
        let item = media_items::Model {
            id: 1,
            media_type: "series".to_string(),
            title: "Split Cour Show".to_string(),
            original_title: None,
            sort_title: "Split Cour Show".to_string(),
            year: Some(2024),
            overview: None,
            status: "continuing".to_string(),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            tmdb_rating: None,
            tmdb_votes: None,
            imdb_rating: None,
            imdb_votes: None,
            original_language: Some("ja".to_string()),
            collection_id: None,
            last_metadata_sync_at: None,
            metadata_refresh_failed_at: None,
            created_at: now,
            updated_at: now,
        };
        let ep1 = episodes::Model {
            id: 1,
            media_item_id: 1,
            season_id: 1,
            season_number: 1,
            episode_number: 1,
            absolute_number: Some(1),
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            tvdb_id: None,
            title: None,
            overview: None,
            air_date: None,
            air_timestamp: None,
            runtime_mins: None,
        };
        let mut ep13 = ep1.clone();
        ep13.id = 2;
        ep13.episode_number = 13;
        ep13.scene_season_number = Some(2);
        ep13.scene_episode_number = Some(1);

        let q = build_search_query_params(
            &item,
            &[],
            Some("anime"),
            &[ep1, ep13],
            Some(1),
            None,
            false,
        );
        assert_eq!(q.season, Some(1), "partial XEM mapping must not rewrite full season query");
    }
}

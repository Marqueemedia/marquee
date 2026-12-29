//! Hardened Anime metadata adapter combining AniList GraphQL, Fribb `anime-lists`, and TheXEM.
//!
//! Owns `AnimeClient` construction, instance-scoped `FribbIndex` and short-TTL AniList/TheXEM
//! Moka caches, and public re-exports. Does *not* own DTOs/index storage (`anime::dto`), episode
//! correlation logic (`anime::correlate`), or provider HTTP fetchers (`anime::anilist`,
//! `anime::fribb`, `anime::xem`).
//! Invariants: zero process-global `OnceLock` state; all remote endpoints validate against
//! cloud-metadata SSRF and execute through `HttpResilience`.

mod anilist;
mod correlate;
mod dto;
mod fribb;
mod xem;

use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Result;
use moka::future::Cache;

use crate::http::{
    HttpClientFactory, redact_url_secrets, reject_cloud_metadata_url, reject_url_credentials,
    validate_base_url,
};
use crate::resilience::HttpResilience;

pub use self::correlate::{correlate_anime_episodes, correlate_anime_episodes_detailed};
pub use self::dto::{
    AniListMediaInfo, AniListNextAiring, AniListRelation, AnimeCourAiring, AnimeCourContext,
    CorrelatedEpisodeUpdate, FribbEntry, FribbIndex, FribbSyncResult, ShowEpisodeContext,
    ShowEpisodeKey, XemEpisodeMapping, collect_unique_aliases, normalize_episode_ordering,
};

pub const DEFAULT_ANILIST_URL: &str = "https://graphql.anilist.co";
pub const DEFAULT_FRIBB_URL: &str =
    "https://raw.githubusercontent.com/Fribb/anime-lists/master/anime-list-full.json";
pub const DEFAULT_XEM_BASE_URL: &str = "https://thexem.info";

pub(super) const ANILIST_TIMEOUT: Duration = Duration::from_secs(12);
pub(super) const FRIBB_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const FRIBB_MAX_BYTES: usize = 50 * 1024 * 1024;
pub(super) const XEM_TIMEOUT: Duration = Duration::from_secs(10);
const ANIME_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const ANIME_CACHE_MAX_CAPACITY: u64 = 512;

/// Hardened Anime metadata adapter combining AniList GraphQL, Fribb `anime-lists`, and TheXEM.
/// Owns its in-memory `FribbIndex` and short-TTL AniList/TheXEM caches cleanly with zero
/// process-global `OnceLock`.
#[derive(Clone)]
pub struct AnimeClient {
    pub(super) http: HttpClientFactory,
    pub(super) resilience: HttpResilience,
    pub(super) anilist_url: String,
    pub(super) fribb_url: String,
    pub(super) xem_base_url: String,
    pub(super) fribb_cache: Arc<RwLock<Option<Arc<FribbIndex>>>>,
    pub(super) fribb_sync_lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) anilist_by_id_cache: Cache<i32, Option<AniListMediaInfo>>,
    pub(super) xem_cache: Cache<(String, i32), Vec<XemEpisodeMapping>>,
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
    /// Creates a new `AnimeClient` after SSRF-validating AniList, Fribb, and TheXEM endpoints.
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
        if let Ok(u) = url::Url::parse(&anilist_url) {
            reject_url_credentials(&u)?;
        }
        if let Ok(u) = url::Url::parse(&fribb_url) {
            reject_url_credentials(&u)?;
        }
        let xem_base_url = validate_base_url(xem_base_url.as_ref(), DEFAULT_XEM_BASE_URL)?;

        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            anilist_url,
            fribb_url,
            xem_base_url,
            fribb_cache: Arc::new(RwLock::new(None)),
            fribb_sync_lock: Arc::new(tokio::sync::Mutex::new(())),
            anilist_by_id_cache: Cache::builder()
                .max_capacity(ANIME_CACHE_MAX_CAPACITY)
                .time_to_live(ANIME_CACHE_TTL)
                .build(),
            xem_cache: Cache::builder()
                .max_capacity(ANIME_CACHE_MAX_CAPACITY)
                .time_to_live(ANIME_CACHE_TTL)
                .build(),
        })
    }

    /// Attaches a shared instance-owned `HttpResilience` coordinator.
    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    /// Returns the most recently synced in-memory `FribbIndex`, if any.
    pub fn cached_fribb_index(&self) -> Option<Arc<FribbIndex>> {
        self.fribb_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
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
    use chrono::{TimeZone, Utc};
    use marquee_domain::EpisodeOrdering;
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
    fn specials_do_not_advance_absolute_numbers_or_receive_seasonless_air_timestamps() {
        let airing = Utc
            .with_ymd_and_hms(2025, 1, 10, 15, 0, 0)
            .unwrap()
            .timestamp();
        let episodes = vec![
            ShowEpisodeContext {
                season_number: 0,
                episode_number: 1,
                existing_absolute: None,
                air_date: Some("2025-01-10".to_string()),
                existing_air_timestamp: None,
            },
            ShowEpisodeContext {
                season_number: 1,
                episode_number: 1,
                existing_absolute: None,
                air_date: Some("2025-01-10".to_string()),
                existing_air_timestamp: None,
            },
        ];
        let cours = vec![AnimeCourContext {
            anilist_id: 4001,
            season_tmdb: None,
            season_tvdb: None,
            episode_count: Some(12),
            next_airing: Some(AniListNextAiring {
                episode: 1,
                airing_at: airing,
            }),
            verified_season_one: false,
        }];
        let updates = correlate_anime_episodes_detailed(
            &episodes,
            &[],
            &cours,
            EpisodeOrdering::TmdbAired,
        );
        assert_eq!(updates[0].absolute_number, None);
        assert!(updates[0].air_timestamp.is_none());
        assert_eq!(updates[1].absolute_number, Some(1));
        assert_eq!(
            updates[1].air_timestamp,
            Some(Utc.with_ymd_and_hms(2025, 1, 10, 15, 0, 0).unwrap())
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

    #[tokio::test]
    async fn fribb_preserves_if_none_match_across_safe_redirect_and_caches_anilist_xem() {
        use wiremock::matchers::header;

        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/fribb-start"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/fribb-cdn.json", server.uri())),
            )
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/fribb-cdn.json"))
            .and(header("If-None-Match", "\"fribb-etag-1\""))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "Media": {
                        "id": 154587,
                        "idMal": 52991,
                        "format": "TV",
                        "status": "FINISHED",
                        "episodes": 28,
                        "title": { "romaji": "Sousou no Frieren", "english": "Frieren" },
                        "synonyms": []
                    }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/xem/map/all"))
            .and(query_param("id", "424536"))
            .and(query_param("origin", "tvdb"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": "success",
                "data": [{ "tvdb": { "season": 1, "episode": 1, "absolute": 1 } }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = AnimeClient::new(
            HttpClientFactory::new_default(),
            format!("{}/graphql", server.uri()),
            format!("{}/fribb-start", server.uri()),
            format!("{}/xem", server.uri()),
        )
        .unwrap();

        let res = client
            .sync_fribb_index(Some("\"fribb-etag-1\""))
            .await
            .unwrap();
        assert!(matches!(res, FribbSyncResult::SkippedNotModified));

        // Repeat calls hit instance-owned Moka caches (wiremock expects exactly 1 hit each).
        let a1 = client.fetch_anilist_by_id(154587).await.unwrap().unwrap();
        let a2 = client.fetch_anilist_by_id(154587).await.unwrap().unwrap();
        assert_eq!(a1.title_english.as_deref(), Some("Frieren"));
        assert_eq!(a2.anilist_id, 154587);

        let x1 = client.fetch_xem_by_tvdb(424536).await.unwrap();
        let x2 = client.fetch_xem_by_tvdb(424536).await.unwrap();
        assert_eq!(x1.len(), 1);
        assert_eq!(x2.len(), 1);
    }

    #[tokio::test]
    async fn fetch_anilist_by_ids_batches_cache_misses_in_one_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "Page": {
                        "media": [
                            {
                                "id": 101,
                                "idMal": 1001,
                                "format": "TV",
                                "status": "FINISHED",
                                "episodes": 12,
                                "title": { "romaji": "Show One", "english": "Show One" },
                                "synonyms": []
                            },
                            {
                                "id": 102,
                                "idMal": 1002,
                                "format": "TV",
                                "status": "FINISHED",
                                "episodes": 24,
                                "title": { "romaji": "Show Two", "english": "Show Two" },
                                "synonyms": []
                            }
                        ]
                    }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = AnimeClient::new(
            HttpClientFactory::new_default(),
            format!("{}/graphql", server.uri()),
            format!("{}/fribb", server.uri()),
            format!("{}/xem", server.uri()),
        )
        .unwrap();

        let map = client.fetch_anilist_by_ids(&[101, 102, 101]).await.unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map[&101].title_english.as_deref(), Some("Show One"));
        assert_eq!(map[&102].episodes, Some(24));
    }

    #[test]
    fn correlate_skips_specials_and_unknown_prior_cour_blind_offset() {
        let eps = vec![
            ShowEpisodeContext {
                season_number: 0,
                episode_number: 1,
                existing_absolute: None,
                air_date: None,
                existing_air_timestamp: None,
            },
            ShowEpisodeContext {
                season_number: 1,
                episode_number: 1,
                existing_absolute: Some(1),
                air_date: None,
                existing_air_timestamp: None,
            },
        ];
        let cours = vec![
            AnimeCourContext {
                anilist_id: 1001,
                season_tmdb: Some(1),
                season_tvdb: Some(1),
                episode_count: None,
                next_airing: None,
                verified_season_one: true,
            },
            AnimeCourContext {
                anilist_id: 1002,
                season_tmdb: Some(1),
                season_tvdb: Some(1),
                episode_count: Some(12),
                next_airing: Some(AniListNextAiring {
                    episode: 1,
                    airing_at: 1_750_000_000,
                }),
                verified_season_one: false,
            },
        ];
        let updates = correlate_anime_episodes_detailed(
            &eps,
            &[],
            &cours,
            marquee_domain::EpisodeOrdering::TvdbAired,
        );
        assert!(
            updates
                .iter()
                .all(|u| !(u.season_number == 0 && u.air_timestamp.is_some())),
            "season 0 special must never match regular cour airing: {updates:?}"
        );
        assert!(
            updates.iter().all(|u| !(u.season_number == 1
                && u.episode_number == 1
                && u.air_timestamp.is_some())),
            "unknown prior cour must prevent blind offset=0 matching: {updates:?}"
        );
    }
}

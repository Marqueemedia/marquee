use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Utc;
use marquee_core::{
    AddWatchlistItemInput, AppRuntime, ApproveRequestInput, AuditContext, AuthPrincipal,
    CreateLibraryInput, CreateRequestInput, CreateRoutingRuleInput, CreateUserInput,
    DeclineRequestInput, DomainEvent, ImportFileRequest, ImportMode, JOB_TARGET_SEARCH,
    OUTBOX_TOPIC_NOTIFICATION_DISPATCH, PageRequest, ROLE_REQUESTER, RequestFilter,
    SaveQualityProfileInput, SetupRequest, UpdateRequestSettingsInput,
    UpdateRoleRequestPolicyInput, UpdateUserRequestPolicyInput, UpdateUserRequestPreferencesInput,
    UpsertEpisodeInput, UpsertMediaFileInput, UpsertSeasonInput, UpsertSeriesInput,
};
use marquee_db::entities::{
    jobs, outbox_events, roles, user_watchlist_items, version_target_episodes,
};
use marquee_domain::quality::QualityTierConfig;
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, ImportConflictPolicy, LibraryId, MediaType,
    MinimumAvailability, MonitorPreset, PermissionEffect, ProfileMode, QualityProfileId,
    QuotaOverrideSpec, RequestSource, RequestStatus, RoleId, RoleProfileGrantSpec,
    RoutingConditions, ScanLabelMode, ScanProfileMode, SeriesType, TvQuotaMode,
    UserProfileGrantOverrideSpec, VirtualMediaType, WatchlistSource,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use crate::common::test_runtime_without_ffprobe;

async fn setup_admin_and_requester(
    rt: &Arc<AppRuntime>,
) -> (AuthPrincipal, AuthPrincipal, RoleId) {
    let (admin, _) = rt
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.test".to_string()),
                password: "password1234".to_string(),
            },
            None,
            None,
        )
        .await
        .expect("setup admin");

    let req_role = roles::Entity::find()
        .filter(roles::Column::Name.eq(ROLE_REQUESTER))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("Requester role seeded");
    let req_role_id = RoleId::new(req_role.id);

    let created = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "alice".to_string(),
                email: Some("alice@example.test".to_string()),
                password: Some("password1234".to_string()),
                role_ids: vec![req_role_id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .expect("create requester user");

    let (requester, _) = rt
        .auth
        .login_local("alice", "password1234", None, None)
        .await
        .expect("login requester");
    assert_eq!(requester.user_id, created.id);
    assert!(requester.has_permission("library.view"));
    assert!(requester.has_permission("requests.create"));
    assert!(!requester.has_permission("requests.manage"));
    assert!(!requester.has_permission("library.manage"));

    (admin, requester, req_role_id)
}

async fn create_simple_profile(
    rt: &Arc<AppRuntime>,
    name: &str,
    media_type: VirtualMediaType,
) -> QualityProfileId {
    let p = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            name: name.to_string(),
            media_type,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                QualityTierConfig {
                    name: "Bluray-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
                QualityTierConfig {
                    name: "WEBDL-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
            ],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .expect("create quality profile");
    p.id
}

async fn create_test_library(
    rt: &Arc<AppRuntime>,
    name: &str,
    media_type: MediaType,
    default_profile: Option<QualityProfileId>,
    root_folders: Vec<String>,
) -> LibraryId {
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: name.to_string(),
            media_type,
            default_quality_profile_id: default_profile,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::LibraryName,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: media_type != MediaType::Movie,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders,
            default_tag_ids: Vec::new(),
        })
        .await
        .expect("create test library");
    lib.id
}

#[tokio::test]
async fn profile_grants_role_defaults_and_user_overrides_gate_requests() {
    let (dir, rt) = test_runtime_without_ffprobe("req_grants.sqlite", false).await;
    let (_admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;

    let p_1080 = create_simple_profile(&rt, "Movies 1080p", VirtualMediaType::Movie).await;
    let p_4k = create_simple_profile(&rt, "Movies 4K", VirtualMediaType::Movie).await;

    let movie_root = dir.path().join("movies");
    std::fs::create_dir_all(&movie_root).unwrap();
    create_test_library(
        &rt,
        "Movies",
        MediaType::Movie,
        Some(p_1080),
        vec![movie_root.to_string_lossy().to_string()],
    )
    .await;

    // Initially Requester has zero granted profiles -> 403 Forbidden.
    let denied = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 603,
                tvdb_id: None,
                imdb_id: None,
                title: Some("The Matrix".to_string()),
                year: Some(1999),
                poster_url: None,
                quality_profile_id: p_1080,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await;
    assert!(matches!(denied, Err(marquee_core::CoreError::Forbidden(_))));

    // Grant 1080p to Requester role with manual approval.
    rt.requests
        .put_role_policy(
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec::default(),
            },
        )
        .await
        .unwrap();

    let opts = rt
        .requests
        .get_request_options(&requester, MediaType::Movie, 603)
        .await
        .unwrap();
    assert_eq!(opts.profiles.len(), 1);
    assert_eq!(opts.profiles[0].quality_profile_id, p_1080);
    assert!(!opts.profiles[0].auto_approve);

    // 4K is still forbidden for Requester.
    let denied_4k = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 603,
                tvdb_id: None,
                imdb_id: None,
                title: Some("The Matrix".to_string()),
                year: Some(1999),
                poster_url: None,
                quality_profile_id: p_4k,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await;
    assert!(matches!(
        denied_4k,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Per-user override: deny 1080p, grant 4K with auto_approve = true.
    rt.requests
        .put_user_policy(
            requester.user_id,
            UpdateUserRequestPolicyInput {
                profile_overrides: vec![
                    UserProfileGrantOverrideSpec {
                        media_type: MediaType::Movie,
                        quality_profile_id: p_1080,
                        effect: PermissionEffect::Deny,
                        auto_approve: None,
                    },
                    UserProfileGrantOverrideSpec {
                        media_type: MediaType::Movie,
                        quality_profile_id: p_4k,
                        effect: PermissionEffect::Grant,
                        auto_approve: Some(true),
                    },
                ],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: None,
                plex_auto_request_tv: None,
            },
        )
        .await
        .unwrap();

    let opts_after = rt
        .requests
        .get_request_options(&requester, MediaType::Movie, 603)
        .await
        .unwrap();
    assert_eq!(opts_after.profiles.len(), 1);
    assert_eq!(opts_after.profiles[0].quality_profile_id, p_4k);
    assert!(opts_after.profiles[0].auto_approve);

    // Submitting 4K auto-approves, fulfills into catalog + target, and enqueues target_search job.
    let created = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 603,
                tvdb_id: None,
                imdb_id: Some("tt0133093".to_string()),
                title: Some("The Matrix".to_string()),
                year: Some(1999),
                poster_url: None,
                quality_profile_id: p_4k,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: Some("Please get the 4K remaster".to_string()),
                source: RequestSource::Manual,
            },
        )
        .await
        .expect("auto-approved 4K request succeeds");
    assert_eq!(created.status, RequestStatus::Processing);
    assert!(created.media_item_id.is_some());
    assert!(created.version_target_id.is_some());
    assert_eq!(created.note.as_deref(), Some("Please get the 4K remaster"));

    let search_jobs = jobs::Entity::find()
        .filter(jobs::Column::Kind.eq(JOB_TARGET_SEARCH))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(search_jobs.len(), 1);

    // Duplicate movie request for the same profile must fail with Conflict.
    let dup = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 603,
                tvdb_id: None,
                imdb_id: None,
                title: Some("The Matrix".to_string()),
                year: Some(1999),
                poster_url: None,
                quality_profile_id: p_4k,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await;
    assert!(matches!(dup, Err(marquee_core::CoreError::Conflict(_))));
}

#[tokio::test]
async fn three_tier_quotas_rolling_window_and_declined_cancelled_restoration() {
    let (_dir, rt) = test_runtime_without_ffprobe("req_quotas.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;

    let p_movie = create_simple_profile(&rt, "HD Movie", VirtualMediaType::Movie).await;
    let p_tv = create_simple_profile(&rt, "HD TV", VirtualMediaType::Series).await;

    // 1. Global defaults: 1 movie / 7d, 2 TV seasons / 7d.
    rt.requests
        .update_settings(UpdateRequestSettingsInput {
            movie_limit: Some(1),
            movie_window_days: Some(7),
            tv_limit: Some(2),
            tv_window_days: Some(7),
            tv_quota_mode: Some(TvQuotaMode::Season),
            ..Default::default()
        })
        .await
        .unwrap();

    // 2. Role defaults: grant profiles (manual approval) and raise movie_limit to 2.
    rt.requests
        .put_role_policy(
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![
                    RoleProfileGrantSpec {
                        media_type: MediaType::Movie,
                        quality_profile_id: p_movie,
                        auto_approve: Some(false),
                    },
                    RoleProfileGrantSpec {
                        media_type: MediaType::Series,
                        quality_profile_id: p_tv,
                        auto_approve: Some(false),
                    },
                ],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: None,
                    tv_window_days: None,
                },
            },
        )
        .await
        .unwrap();

    let q_role = rt.requests.get_user_quota(&requester).await.unwrap();
    assert_eq!(q_role.movie.limit, 2);
    assert_eq!(q_role.tv.limit, 2);

    // 3. Per-user override tightens movie_limit back to 1.
    rt.requests
        .put_user_policy(
            requester.user_id,
            UpdateUserRequestPolicyInput {
                profile_overrides: Vec::new(),
                quota_override: QuotaOverrideSpec {
                    movie_limit: Some(1),
                    movie_window_days: None,
                    tv_limit: None,
                    tv_window_days: None,
                },
                plex_auto_request_movies: Some(true),
                plex_auto_request_tv: Some(false),
            },
        )
        .await
        .unwrap();

    let prefs = rt
        .requests
        .get_user_preferences(requester.user_id)
        .await
        .unwrap();
    assert!(prefs.plex_auto_request_movies);
    assert!(!prefs.plex_auto_request_tv);

    let updated_prefs = rt
        .requests
        .put_user_preferences(
            requester.user_id,
            UpdateUserRequestPreferencesInput {
                plex_auto_request_movies: None,
                plex_auto_request_tv: Some(true),
            },
        )
        .await
        .unwrap();
    assert!(updated_prefs.plex_auto_request_movies);
    assert!(updated_prefs.plex_auto_request_tv);

    // Request movie #1 -> ok; movie #2 -> TooManyRequests.
    let m1 = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 101,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Movie One".to_string()),
                year: Some(2020),
                poster_url: None,
                quality_profile_id: p_movie,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .unwrap();
    assert_eq!(m1.status, RequestStatus::Pending);

    let q_used = rt.requests.get_user_quota(&requester).await.unwrap();
    assert_eq!(q_used.movie.used, 1);
    assert_eq!(q_used.movie.remaining, Some(0));
    assert!(q_used.movie.resets_at.is_some());

    let m2_err = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 102,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Movie Two".to_string()),
                year: Some(2021),
                poster_url: None,
                quality_profile_id: p_movie,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await;
    assert!(matches!(
        m2_err,
        Err(marquee_core::CoreError::TooManyRequests(_))
    ));

    // Requester cancels pending movie #1 -> quota restored immediately.
    rt.requests
        .cancel_or_delete_request(&requester, m1.id)
        .await
        .unwrap();
    let q_after_cancel = rt.requests.get_user_quota(&requester).await.unwrap();
    assert_eq!(q_after_cancel.movie.used, 0);
    assert_eq!(q_after_cancel.movie.remaining, Some(1));

    // Movie #2 now succeeds; then admin declines it -> quota restored again.
    let m2 = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 102,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Movie Two".to_string()),
                year: Some(2021),
                poster_url: None,
                quality_profile_id: p_movie,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .unwrap();
    let declined = rt
        .requests
        .decline_request(
            &admin,
            m2.id,
            DeclineRequestInput {
                reason: Some("Not available yet".to_string()),
            },
        )
        .await
        .unwrap();
    assert_eq!(declined.status, RequestStatus::Declined);
    assert_eq!(
        declined.decline_reason.as_deref(),
        Some("Not available yet")
    );
    assert_eq!(
        rt.requests.get_user_quota(&requester).await.unwrap().movie.used,
        0
    );

    // Season quota mode: 2 seasons in one request consumes 2 of 2 TV quota.
    let tv1 = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 1396,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Breaking Bad".to_string()),
                year: Some(2008),
                poster_url: None,
                quality_profile_id: p_tv,
                target_library_id: None,
                seasons: vec![1, 2],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .unwrap();
    assert_eq!(tv1.seasons.len(), 2);
    assert_eq!(
        rt.requests.get_user_quota(&requester).await.unwrap().tv.used,
        2
    );

    // Season 3 exceeds TV season quota (2/2).
    let tv_over = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 1396,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Breaking Bad".to_string()),
                year: Some(2008),
                poster_url: None,
                quality_profile_id: p_tv,
                target_library_id: None,
                seasons: vec![3],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await;
    assert!(matches!(
        tv_over,
        Err(marquee_core::CoreError::TooManyRequests(_))
    ));

    // Switching tv_quota_mode to Series counts that request as 1 series -> remaining = 1.
    rt.requests
        .update_settings(UpdateRequestSettingsInput {
            tv_quota_mode: Some(TvQuotaMode::Series),
            ..Default::default()
        })
        .await
        .unwrap();
    let q_series = rt.requests.get_user_quota(&requester).await.unwrap();
    assert_eq!(q_series.tv.used, 1);
    assert_eq!(q_series.tv.remaining, Some(1));
}

#[tokio::test]
async fn per_season_tv_requests_additive_merge_and_import_reconciliation() {
    let (dir, rt) = test_runtime_without_ffprobe("req_tv_seasons.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;

    let p_tv = create_simple_profile(&rt, "TV 1080p", VirtualMediaType::Series).await;
    let tv_root = dir.path().join("tv");
    std::fs::create_dir_all(&tv_root).unwrap();
    create_test_library(
        &rt,
        "TV Shows",
        MediaType::Series,
        Some(p_tv),
        vec![tv_root.to_string_lossy().to_string()],
    )
    .await;

    // Seed series + 2 seasons x 2 aired episodes in catalog.
    let series = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "95396".to_string())],
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: true,
        })
        .await
        .unwrap();
    rt.catalog
        .sync_seasons_and_episodes(
            series.id,
            vec![
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2022-02-18".to_string()),
                    episodes: vec![
                        UpsertEpisodeInput {
                            episode_number: 1,
                            absolute_number: None,
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Good News About Hell".to_string()),
                            overview: None,
                            air_date: Some("2022-02-18".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(57),
                        },
                        UpsertEpisodeInput {
                            episode_number: 2,
                            absolute_number: None,
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Half Loop".to_string()),
                            overview: None,
                            air_date: Some("2022-02-18".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(55),
                        },
                    ],
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Season 2".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2025-01-17".to_string()),
                    episodes: vec![
                        UpsertEpisodeInput {
                            episode_number: 1,
                            absolute_number: None,
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Hello, Ms. Cobel".to_string()),
                            overview: None,
                            air_date: Some("2025-01-17".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(52),
                        },
                        UpsertEpisodeInput {
                            episode_number: 2,
                            absolute_number: None,
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Goodbye, Mrs. Selvig".to_string()),
                            overview: None,
                            air_date: Some("2025-01-24".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(47),
                        },
                    ],
                },
            ],
            None,
        )
        .await
        .unwrap();

    let detail = rt.catalog.get_item(series.id).await.unwrap();
    let s1e1 = detail.seasons[0].episodes[0].id;
    let s1e2 = detail.seasons[0].episodes[1].id;
    let s2e1 = detail.seasons[1].episodes[0].id;
    let s2e2 = detail.seasons[1].episodes[1].id;

    // Grant TV profile (manual approval).
    rt.requests
        .put_role_policy(
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Series,
                    quality_profile_id: p_tv,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec::default(),
            },
        )
        .await
        .unwrap();

    // Request Season 1 only.
    let req_s1 = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 95396,
                tvdb_id: None,
                imdb_id: None,
                title: None,
                year: None,
                poster_url: None,
                quality_profile_id: p_tv,
                target_library_id: None,
                seasons: vec![1],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .unwrap();
    assert_eq!(req_s1.status, RequestStatus::Pending);
    assert_eq!(req_s1.title, "Severance");
    assert_eq!(req_s1.seasons.len(), 1);
    assert_eq!(req_s1.seasons[0].season_number, 1);

    // Admin approves Season 1 -> creates target with ONLY Season 1 monitored.
    let approved_s1 = rt
        .requests
        .approve_request(&admin, req_s1.id, ApproveRequestInput::default())
        .await
        .unwrap();
    assert_eq!(approved_s1.status, RequestStatus::Processing);
    let target_id = approved_s1.version_target_id.expect("linked target");

    let vtes = version_target_episodes::Entity::find()
        .filter(version_target_episodes::Column::VersionTargetId.eq(target_id.as_i64()))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    let is_mon = |eid: marquee_domain::EpisodeId| {
        vtes.iter()
            .find(|v| v.episode_id == eid.as_i64())
            .is_some_and(|v| v.monitored)
    };
    assert!(is_mon(s1e1) && is_mon(s1e2), "Season 1 episodes must be monitored");
    assert!(
        !is_mon(s2e1) && !is_mon(s2e2),
        "Season 2 episodes must remain unmonitored"
    );

    // Duplicate Season 1 request must fail with Conflict.
    let dup_s1 = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 95396,
                tvdb_id: None,
                imdb_id: None,
                title: None,
                year: None,
                poster_url: None,
                quality_profile_id: p_tv,
                target_library_id: None,
                seasons: vec![1],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await;
    assert!(matches!(dup_s1, Err(marquee_core::CoreError::Conflict(_))));

    // Additive Season 2 request succeeds and merges onto the SAME version_target!
    let req_s2 = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 95396,
                tvdb_id: None,
                imdb_id: None,
                title: None,
                year: None,
                poster_url: None,
                quality_profile_id: p_tv,
                target_library_id: None,
                seasons: vec![2],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .unwrap();
    let approved_s2 = rt
        .requests
        .approve_request(&admin, req_s2.id, ApproveRequestInput::default())
        .await
        .unwrap();
    assert_eq!(approved_s2.version_target_id, Some(target_id));

    // Both Season 1 and Season 2 are now monitored on the single version_target.
    let vtes2 = version_target_episodes::Entity::find()
        .filter(version_target_episodes::Column::VersionTargetId.eq(target_id.as_i64()))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(vtes2.iter().all(|v| v.monitored));

    // Subscribe to DomainEvent bus and simulate episode files arriving via TargetService::upsert_media_file.
    let mut rx = rt.events.subscribe();

    rt.targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: target_id,
            relative_path: "Season 01/Severance.S01E01.1080p.WEB-DL.mkv".to_string(),
            size_bytes: 1_500_000_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("h264".to_string()),
            hdr_format: None,
            audio_codec: Some("eac3".to_string()),
            audio_channels: Some("5.1".to_string()),
            audio_languages: Some("en".to_string()),
            subtitle_languages: None,
            release_group: Some("NTb".to_string()),
            quality_source: Some("webdl".to_string()),
            quality_tier: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: None,
            media_info_json: None,
            episode_ids: vec![s1e1],
        })
        .await
        .unwrap();

    // Season 1 request is now partially_available; Season 2 is still processing.
    let s1_mid = rt.requests.get_request(&requester, req_s1.id).await.unwrap();
    assert_eq!(s1_mid.status, RequestStatus::PartiallyAvailable);
    assert_eq!(s1_mid.seasons[0].status, RequestStatus::PartiallyAvailable);
    assert_eq!(
        rt.requests
            .get_request(&requester, req_s2.id)
            .await
            .unwrap()
            .status,
        RequestStatus::Processing
    );

    // Deliver S01E02 -> Season 1 becomes Available + outbox notification + RequestUpdated event.
    rt.targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: target_id,
            relative_path: "Season 01/Severance.S01E02.1080p.WEB-DL.mkv".to_string(),
            size_bytes: 1_500_000_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("h264".to_string()),
            hdr_format: None,
            audio_codec: Some("eac3".to_string()),
            audio_channels: Some("5.1".to_string()),
            audio_languages: Some("en".to_string()),
            subtitle_languages: None,
            release_group: Some("NTb".to_string()),
            quality_source: Some("webdl".to_string()),
            quality_tier: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: None,
            media_info_json: None,
            episode_ids: vec![s1e2],
        })
        .await
        .unwrap();

    let s1_done = rt.requests.get_request(&requester, req_s1.id).await.unwrap();
    assert_eq!(s1_done.status, RequestStatus::Available);
    assert_eq!(s1_done.seasons[0].status, RequestStatus::Available);

    // Check outbox contains request_available event for req_s1.
    let outbox_rows = outbox_events::Entity::find()
        .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_NOTIFICATION_DISPATCH))
        .filter(
            outbox_events::Column::DedupKey
                .eq(format!("request_available:{}", req_s1.id.as_i64())),
        )
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(outbox_rows.len(), 1);

    // Confirm DomainEvent::RequestUpdated(Available) was published.
    let mut saw_available_event = false;
    while let Ok(ev) = rx.try_recv() {
        if let DomainEvent::RequestUpdated {
            request_id, status, ..
        } = ev
            && request_id == req_s1.id
            && status == RequestStatus::Available
        {
            saw_available_event = true;
        }
    }
    assert!(saw_available_event, "expected RequestUpdated(Available) event");
}

#[tokio::test]
async fn routing_rule_fulfilled_request_failure_retry_and_import_flow_reconcile() {
    let (dir, rt) = test_runtime_without_ffprobe("req_routing_import.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;

    let p_1080 = create_simple_profile(&rt, "Movies 1080p", VirtualMediaType::Movie).await;
    let p_4k = create_simple_profile(&rt, "Movies 4K", VirtualMediaType::Movie).await;

    let root_1080 = dir.path().join("movies-1080");
    let root_4k = dir.path().join("movies-4k");
    std::fs::create_dir_all(&root_1080).unwrap();
    std::fs::create_dir_all(&root_4k).unwrap();

    let lib_1080 = create_test_library(
        &rt,
        "Movies 1080p",
        MediaType::Movie,
        Some(p_1080),
        vec![root_1080.to_string_lossy().to_string()],
    )
    .await;
    let lib_4k = create_test_library(&rt, "Movies 4K", MediaType::Movie, Some(p_4k), Vec::new())
        .await;

    // Grant 4K profile with auto_approve = true.
    rt.requests
        .put_role_policy(
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_4k,
                    auto_approve: Some(true),
                }],
                quota: QuotaOverrideSpec::default(),
            },
        )
        .await
        .unwrap();

    // Temporarily disable lib_1080 so there is NO enabled movie library with a root folder -> graceful failure!
    rt.libraries
        .update(
            lib_1080,
            marquee_core::UpdateLibraryInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let failed = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 27205,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Inception".to_string()),
                year: Some(2010),
                poster_url: None,
                quality_profile_id: p_4k,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .expect("failed fulfillment returns failed view rather than dropping request");
    assert_eq!(failed.status, RequestStatus::Failed);
    assert!(failed.failure_reason.is_some());

    // Add root folder to 4K library, re-enable 1080p library, and add a routing rule sending p_4k -> lib_4k.
    let rf_4k = rt
        .libraries
        .add_root_folder(lib_4k, &root_4k.to_string_lossy(), true)
        .await
        .unwrap();
    rt.libraries
        .update(
            lib_1080,
            marquee_core::UpdateLibraryInput {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let rule = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Route 4K Movies".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib_4k,
            target_root_folder_id: rf_4k.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                quality_profile_ids: vec![p_4k],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // Retry fulfillment -> routes into lib_4k with label "4K"!
    let retried = rt
        .requests
        .retry_request(&admin, failed.id)
        .await
        .expect("retry succeeds");
    assert_eq!(retried.status, RequestStatus::Processing);
    assert!(retried.failure_reason.is_none());
    let target_id = retried.version_target_id.expect("target created");
    let target_detail = rt.targets.get_target(target_id).await.unwrap();
    assert_eq!(target_detail.summary.library_id, lib_4k);
    assert_eq!(target_detail.summary.label, "4K");
    assert_eq!(target_detail.summary.routed_by_rule_id, Some(rule.id));

    // Import an actual video file via ImportService -> reconciles request to Available!
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();
    let src_file = dl_dir.join("Inception.2010.1080p.BluRay.x264-GRP.mkv");
    std::fs::write(&src_file, vec![0u8; 64 * 1024]).unwrap();

    rt.importer
        .import_file(ImportFileRequest {
            version_target_id: target_id,
            source_path: src_file,
            episode_ids: Vec::new(),
            mode: ImportMode::Copy,
            source_title: Some("Inception.2010.1080p.BluRay.x264-GRP".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
            tracked_download_id: None,
            replace_existing: true,
        })
        .await
        .expect("import movie file");

    let after_import = rt.requests.get_request(&requester, failed.id).await.unwrap();
    assert_eq!(after_import.status, RequestStatus::Available);

    // Summary reflects 1 available request.
    let summary = rt.requests.summary(&admin, false).await.unwrap();
    assert_eq!(summary.total, 1);
    assert_eq!(summary.available, 1);
}

#[tokio::test]
async fn watchlist_local_crud_dedup_with_plex_and_library_request_hydration() {
    let (dir, rt) = test_runtime_without_ffprobe("watchlist_hydration.sqlite", false).await;
    let (_admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;

    let p_1080 = create_simple_profile(&rt, "HD Movie", VirtualMediaType::Movie).await;
    let movie_root = dir.path().join("movies");
    std::fs::create_dir_all(&movie_root).unwrap();
    create_test_library(
        &rt,
        "Movies",
        MediaType::Movie,
        Some(p_1080),
        vec![movie_root.to_string_lossy().to_string()],
    )
    .await;

    rt.requests
        .put_role_policy(
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    auto_approve: Some(true),
                }],
                quota: QuotaOverrideSpec::default(),
            },
        )
        .await
        .unwrap();

    // Add local watchlist entry.
    let added = rt
        .watchlist
        .add_local(
            requester.user_id,
            AddWatchlistItemInput {
                media_type: MediaType::Movie,
                tmdb_id: 155,
                tvdb_id: None,
                imdb_id: Some("tt0468569".to_string()),
                title: Some("The Dark Knight".to_string()),
                year: Some(2008),
                poster_url: Some(
                    "https://image.tmdb.org/t/p/w500/qJ2tW6WMUDux911r6m7haRef0WH.jpg".to_string(),
                ),
            },
        )
        .await
        .unwrap();
    assert_eq!(added.sources, vec![WatchlistSource::Local]);
    assert!(!added.in_library);
    assert_eq!(added.request_status, None);

    // Insert a sibling 'plex' row for the same (user, movie, tmdb_id) to verify deduplication.
    let now = Utc::now().fixed_offset();
    rt.db
        .write_tx(|tx| {
            let uid = requester.user_id.to_string();
            Box::pin(async move {
                user_watchlist_items::ActiveModel {
                    user_id: Set(uid),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(155),
                    tvdb_id: Set(None),
                    imdb_id: Set(Some("tt0468569".to_string())),
                    title: Set("The Dark Knight".to_string()),
                    year: Set(Some(2008)),
                    poster_url: Set(None),
                    source: Set(WatchlistSource::Plex.as_str().to_string()),
                    external_rating_key: Set(Some("plex-rk-155".to_string())),
                    added_at: Set(now),
                    synced_at: Set(Some(now)),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    // Auto-approved request creates the catalog item + version target; upsert file makes it available.
    let req = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 155,
                tvdb_id: None,
                imdb_id: Some("tt0468569".to_string()),
                title: Some("The Dark Knight".to_string()),
                year: Some(2008),
                poster_url: None,
                quality_profile_id: p_1080,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .unwrap();
    rt.targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: req.version_target_id.unwrap(),
            relative_path: "The.Dark.Knight.2008.1080p.BluRay.mkv".to_string(),
            size_bytes: 5_000_000_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("h264".to_string()),
            hdr_format: None,
            audio_codec: Some("dts".to_string()),
            audio_channels: Some("5.1".to_string()),
            audio_languages: Some("en".to_string()),
            subtitle_languages: None,
            release_group: Some("GRP".to_string()),
            quality_source: Some("bluray".to_string()),
            quality_tier: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: None,
            media_info_json: None,
            episode_ids: Vec::new(),
        })
        .await
        .unwrap();

    // List watchlist -> 1 deduplicated item with both sources + library & request hydration.
    let page = rt
        .watchlist
        .list_watchlist(requester.user_id, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(page.total, 1);
    let item = &page.items[0];
    assert_eq!(
        item.sources,
        vec![WatchlistSource::Local, WatchlistSource::Plex]
    );
    assert!(item.in_library);
    assert_eq!(item.media_item_id, req.media_item_id);
    assert_eq!(item.available_profile_ids, vec![p_1080]);
    assert_eq!(item.request_status, Some(RequestStatus::Available));
    assert_eq!(item.request_id, Some(req.id));

    // contains_map reports membership.
    let map = rt
        .watchlist
        .contains_map(
            requester.user_id,
            &[(MediaType::Movie, 155), (MediaType::Movie, 999)],
        )
        .await
        .unwrap();
    assert!(map.contains(&(MediaType::Movie, 155)));
    assert!(!map.contains(&(MediaType::Movie, 999)));

    // List requests scoped to requester.
    let req_page = rt
        .requests
        .list_requests(&requester, RequestFilter::default(), PageRequest::default())
        .await
        .unwrap();
    assert_eq!(req_page.total, 1);

    // Removing local watchlist item leaves the Plex-synced row intact.
    assert!(
        rt.watchlist
            .remove_local(requester.user_id, MediaType::Movie, 155)
            .await
            .unwrap()
    );
    assert!(
        !rt.watchlist
            .remove_local(requester.user_id, MediaType::Movie, 155)
            .await
            .unwrap()
    );
    let after_rm = rt
        .watchlist
        .list_watchlist(requester.user_id, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(after_rm.total, 1);
    assert_eq!(after_rm.items[0].sources, vec![WatchlistSource::Plex]);
}

#[tokio::test]
async fn plex_link_token_encryption_watchlist_sync_pruning_auto_request_and_stale_recovery() {
    use marquee_core::{
        AuditContext, ExternalAuthService, UpdateUserRequestPreferencesInput, WatchlistService,
    };
    use marquee_db::entities::user_identities;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use serde_json::json;
    use tokio_util::sync::CancellationToken;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (dir, rt) = test_runtime_without_ffprobe("plex_watchlist_sync.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;

    let p_1080 = create_simple_profile(&rt, "Movie 1080p", VirtualMediaType::Movie).await;
    let movie_root = dir.path().join("movies");
    std::fs::create_dir_all(&movie_root).unwrap();
    create_test_library(
        &rt,
        "Movies",
        MediaType::Movie,
        Some(p_1080),
        vec![movie_root.to_string_lossy().to_string()],
    )
    .await;

    // Grant Requester manual-approval access to p_1080 so auto-requested movies start pending.
    rt.requests
        .put_role_policy(
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec::default(),
            },
        )
        .await
        .unwrap();

    // 1. Mock plex.tv PIN + /api/v2/user for account linking.
    let plex_auth_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 91001,
            "code": "LINKCODE1"
        })))
        .mount(&plex_auth_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/91001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 91001,
            "code": "LINKCODE1",
            "authToken": "plex-secret-token-abc"
        })))
        .mount(&plex_auth_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .and(header("X-Plex-Token", "plex-secret-token-abc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 424242,
            "username": "alice_plex",
            "email": "alice@plex.example"
        })))
        .mount(&plex_auth_srv)
        .await;

    let ext_auth = ExternalAuthService::new(
        rt.db.clone(),
        rt.secret_key.clone(),
        rt.auth.clone(),
        rt.settings.clone(),
        rt.http_factory.clone(),
    )
    .with_plex_api_base(plex_auth_srv.uri());

    // Initially unlinked.
    let initial = ext_auth
        .get_user_plex_link_status(requester.user_id)
        .await
        .unwrap();
    assert!(!initial.linked);
    assert!(!initial.has_token);

    // Start link PIN as requester; admin must NOT be able to poll requester's PIN.
    let pin = ext_auth.plex_link_start(requester.user_id).await.unwrap();
    assert_eq!(pin.pin_id, 91001);
    let hijack = ext_auth
        .plex_link_poll(admin.user_id, pin.pin_id, AuditContext::default())
        .await;
    assert!(matches!(hijack, Err(marquee_core::CoreError::Forbidden(_))));

    // Requester completes link -> encrypted token persisted with per-row AAD.
    let linked = ext_auth
        .plex_link_poll(requester.user_id, pin.pin_id, AuditContext::default())
        .await
        .unwrap();
    assert!(linked.authorized);
    let status = linked.status.unwrap();
    assert!(status.linked);
    assert!(status.has_token);
    assert!(!status.token_stale);
    assert_eq!(status.plex_username.as_deref(), Some("alice_plex"));
    assert!(status.can_remove_identity);

    let ident_row = user_identities::Entity::find()
        .filter(user_identities::Column::UserId.eq(requester.user_id.to_string()))
        .filter(user_identities::Column::Provider.eq("plex"))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("plex identity row must exist");
    let enc = ident_row
        .access_token_enc
        .as_deref()
        .expect("encrypted token must be stored");
    assert!(
        !enc.contains("plex-secret-token-abc"),
        "stored token must be encrypted, never plaintext"
    );
    let decrypted = rt
        .secret_key
        .decrypt_with_aad(
            enc,
            marquee_core::plex_identity_token_aad(ident_row.id).as_bytes(),
        )
        .expect("per-row AAD decryption must succeed");
    assert_eq!(
        secrecy::ExposeSecret::expose_secret(&decrypted),
        "plex-secret-token-abc"
    );

    // 2. Add a local bookmark to verify Plex sync merges and never deletes local rows.
    rt.watchlist
        .add_local(
            requester.user_id,
            AddWatchlistItemInput {
                media_type: MediaType::Movie,
                tmdb_id: 603,
                tvdb_id: None,
                imdb_id: Some("tt0133093".to_string()),
                title: Some("The Matrix".to_string()),
                year: Some(1999),
                poster_url: None,
            },
        )
        .await
        .unwrap();

    // Enable auto-request for movies for requester.
    rt.requests
        .put_user_preferences(
            requester.user_id,
            UpdateUserRequestPreferencesInput {
                plex_auto_request_movies: Some(true),
                plex_auto_request_tv: Some(false),
            },
        )
        .await
        .unwrap();

    // Enable global plex_watchlist_sync_enabled and verify job_schedules updated too.
    rt.requests
        .update_settings(UpdateRequestSettingsInput {
            plex_watchlist_sync_enabled: Some(true),
            plex_watchlist_sync_interval_secs: Some(900),
            ..Default::default()
        })
        .await
        .unwrap();
    let sched = marquee_db::entities::job_schedules::Entity::find_by_id(
        marquee_core::JOB_PLEX_WATCHLIST_SYNC,
    )
    .one(rt.db.read().conn())
    .await
    .unwrap()
    .expect("plex_watchlist_sync schedule seeded");
    assert!(sched.enabled);
    assert_eq!(sched.interval_secs, 900);

    // 3. Mock discover.provider.plex.tv: 2 movies (1 with inline Guid, 1 needing /library/metadata/{rk}).
    let plex_discover = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/watchlist/all"))
        .and(header("X-Plex-Token", "plex-secret-token-abc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": {
                "size": 2,
                "totalSize": 2,
                "Metadata": [
                    {
                        "ratingKey": "rk_matrix",
                        "type": "movie",
                        "title": "The Matrix",
                        "year": 1999,
                        "watchlistedAt": 1_700_000_100,
                        "Guid": [{ "id": "tmdb://603" }, { "id": "imdb://tt0133093" }]
                    },
                    {
                        "ratingKey": "rk_dune",
                        "type": "movie",
                        "title": "Dune",
                        "year": 2021,
                        "watchlistedAt": 1_700_000_200
                    }
                ]
            }
        })))
        .mount(&plex_discover)
        .await;
    Mock::given(method("GET"))
        .and(path("/library/metadata/rk_dune"))
        .and(header("X-Plex-Token", "plex-secret-token-abc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": {
                "Metadata": [{
                    "ratingKey": "rk_dune",
                    "Guid": [{ "id": "tmdb://438631" }, { "id": "imdb://tt1160419" }]
                }]
            }
        })))
        .mount(&plex_discover)
        .await;

    let watchlist_svc = WatchlistService::new(
        rt.db.clone(),
        rt.secret_key.clone(),
        rt.settings.clone(),
        rt.requests.clone(),
        rt.http_factory.clone(),
        rt.http_resilience.clone(),
        rt.events.clone(),
    )
    .with_plex_discover_base_url(plex_discover.uri());

    let batch = watchlist_svc
        .sync_all_plex_watchlists(&CancellationToken::new())
        .await
        .unwrap();
    assert!(!batch.skipped_disabled);
    assert_eq!(batch.users_processed, 1);
    assert_eq!(batch.users_succeeded, 1);
    assert_eq!(batch.total_synced_items, 2);
    assert_eq!(batch.total_auto_requested, 2);

    // Watchlist shows Matrix with [Local, Plex] and Dune with [Plex].
    let wl_page = watchlist_svc
        .list_watchlist(requester.user_id, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(wl_page.total, 2);
    let matrix = wl_page.items.iter().find(|i| i.tmdb_id == 603).unwrap();
    assert_eq!(
        matrix.sources,
        vec![WatchlistSource::Local, WatchlistSource::Plex]
    );
    let dune = wl_page.items.iter().find(|i| i.tmdb_id == 438631).unwrap();
    assert_eq!(dune.sources, vec![WatchlistSource::Plex]);

    // Auto-created requests have source = PlexWatchlist.
    let reqs = rt
        .requests
        .list_requests(&requester, RequestFilter::default(), PageRequest::default())
        .await
        .unwrap();
    assert_eq!(reqs.total, 2);
    assert!(reqs.items.iter().all(|r| r.source == RequestSource::PlexWatchlist));

    // Decline Dune; subsequent sync must NOT re-request a previously declined item.
    let dune_req = reqs.items.iter().find(|r| r.tmdb_id == 438631).unwrap();
    rt.requests
        .decline_request(
            &admin,
            dune_req.id,
            DeclineRequestInput {
                reason: Some("Already have on disc".to_string()),
            },
        )
        .await
        .unwrap();

    // 4. Second sync where Matrix is removed from Plex -> Plex row pruned, Local bookmark stays!
    let plex_discover_v2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/watchlist/all"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": {
                "size": 1,
                "totalSize": 1,
                "Metadata": [{
                    "ratingKey": "rk_dune",
                    "type": "movie",
                    "title": "Dune",
                    "year": 2021,
                    "watchlistedAt": 1_700_000_200,
                    "Guid": [{ "id": "tmdb://438631" }]
                }]
            }
        })))
        .mount(&plex_discover_v2)
        .await;

    let watchlist_v2 = WatchlistService::new(
        rt.db.clone(),
        rt.secret_key.clone(),
        rt.settings.clone(),
        rt.requests.clone(),
        rt.http_factory.clone(),
        rt.http_resilience.clone(),
        rt.events.clone(),
    )
    .with_plex_discover_base_url(plex_discover_v2.uri());

    let res2 = watchlist_v2
        .sync_plex_watchlist_for_user(requester.user_id)
        .await
        .unwrap();
    assert_eq!(res2.pruned_items, 1);
    assert_eq!(
        res2.auto_requested, 0,
        "previously declined Plex Watchlist item must not be auto-requested again"
    );

    let wl_after_prune = watchlist_v2
        .list_watchlist(requester.user_id, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(wl_after_prune.total, 2);
    let matrix_local_only = wl_after_prune
        .items
        .iter()
        .find(|i| i.tmdb_id == 603)
        .unwrap();
    assert_eq!(matrix_local_only.sources, vec![WatchlistSource::Local]);

    // 5. HTTP 401 from Plex sets token_stale without failing batch sync.
    let plex_401 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/watchlist/all"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&plex_401)
        .await;

    let watchlist_401 = WatchlistService::new(
        rt.db.clone(),
        rt.secret_key.clone(),
        rt.settings.clone(),
        rt.requests.clone(),
        rt.http_factory.clone(),
        rt.http_resilience.clone(),
        rt.events.clone(),
    )
    .with_plex_discover_base_url(plex_401.uri());

    let batch_401 = watchlist_401
        .sync_all_plex_watchlists(&CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(batch_401.users_token_stale, 1);
    assert_eq!(batch_401.users_failed, 0);

    let stale_status = ext_auth
        .get_user_plex_link_status(requester.user_id)
        .await
        .unwrap();
    assert!(stale_status.token_stale);

    // 6. Unlinking removes Plex identity (user has local password) and Plex watchlist rows, keeping Local.
    assert!(
        ext_auth
            .unlink_plex_account(requester.user_id, AuditContext::default())
            .await
            .unwrap()
    );
    let after_unlink = ext_auth
        .get_user_plex_link_status(requester.user_id)
        .await
        .unwrap();
    assert!(!after_unlink.linked);
    assert!(!after_unlink.has_token);

    let wl_final = watchlist_v2
        .list_watchlist(requester.user_id, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(wl_final.total, 1);
    assert_eq!(wl_final.items[0].tmdb_id, 603);
    assert_eq!(wl_final.items[0].sources, vec![WatchlistSource::Local]);
}

#[tokio::test]
async fn shareable_invites_anti_escalation_local_and_plex_onboarding_and_enriched_policies() {
    use marquee_core::{
        AcceptLocalInviteInput, AuditContext, CreateInviteInput, InviteService, InviteStatus,
    };
    use marquee_db::entities::{roles, user_identities, user_invites};
    use marquee_domain::{PermissionEffect, UserProfileGrantOverrideSpec};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (_dir, rt) = test_runtime_without_ffprobe("invites_e2e.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;
    let p_1080 = create_simple_profile(&rt, "Invite 1080p", VirtualMediaType::Movie).await;
    let p_4k = create_simple_profile(&rt, "Invite 4K", VirtualMediaType::Movie).await;

    let admin_role_id = roles::Entity::find()
        .filter(roles::Column::Name.eq("Admin"))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap()
        .id;
    let mod_role_id = roles::Entity::find()
        .filter(roles::Column::Name.eq("Moderator"))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap()
        .id;

    // Create a Moderator user (has requests.manage, NOT Admin) to test anti-escalation.
    let mod_user = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "mod_alice".to_string(),
                email: None,
                password: Some("ModPass123!".to_string()),
                role_ids: vec![marquee_domain::RoleId::new(mod_role_id)],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (mod_principal, _) = rt
        .auth
        .login_local("mod_alice", "ModPass123!", None, None)
        .await
        .unwrap();
    assert_eq!(mod_principal.user_id, mod_user.id);

    // Moderator MUST NOT be able to create an Admin invite.
    let esc = rt
        .invites
        .create_invite(
            &mod_principal,
            CreateInviteInput {
                label: Some("Sneaky Admin".to_string()),
                role_id: Some(marquee_domain::RoleId::new(admin_role_id)),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                expires_in_hours: Some(24),
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(esc, Err(marquee_core::CoreError::Forbidden(_))));

    // Admin creates an Admin invite: Moderator MUST NOT see its decrypted code or revoke it!
    let admin_inv = rt
        .invites
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("Admin Bootstrap".to_string()),
                role_id: Some(marquee_domain::RoleId::new(admin_role_id)),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                expires_in_hours: Some(24),
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    assert!(admin_inv.code.is_some());

    let mod_listed = rt.invites.list_invites(&mod_principal).await.unwrap();
    let seen_by_mod = mod_listed.iter().find(|i| i.id == admin_inv.id).unwrap();
    assert!(
        seen_by_mod.code.is_none(),
        "non-Admin Moderator must never receive decrypted Admin invite code"
    );

    let mod_revoke = rt
        .invites
        .revoke_invite(&mod_principal, admin_inv.id, AuditContext::default())
        .await;
    assert!(matches!(
        mod_revoke,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Unsafe poster_url schemes (javascript:, data:) are stripped cleanly.
    let wl_xss = rt
        .watchlist
        .add_local(
            requester.user_id,
            AddWatchlistItemInput {
                media_type: MediaType::Movie,
                tmdb_id: 999_888,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Poster Sanitize Test".to_string()),
                year: Some(2025),
                poster_url: Some("javascript:alert(1)".to_string()),
            },
        )
        .await
        .unwrap();
    assert!(
        wl_xss.poster_url.is_none(),
        "javascript: poster_url must be stripped"
    );

    // Requester cannot create invites at all.
    let req_err = rt
        .invites
        .create_invite(
            &requester,
            CreateInviteInput {
                label: None,
                role_id: None,
                allow_local: true,
                allow_plex: true,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                expires_in_hours: None,
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(req_err, Err(marquee_core::CoreError::Forbidden(_))));

    // Creating a Plex invite while Plex Auth is disabled must be rejected (prevents passwordless lockout).
    let plex_disabled_err = rt
        .invites
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("Should Fail".to_string()),
                role_id: Some(req_role_id),
                allow_local: false,
                allow_plex: true,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                expires_in_hours: None,
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(
        plex_disabled_err,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    // Enable Plex Auth so Plex invites can be created and redeemed.
    let mut auth_cfg = rt.settings.get_auth().await.unwrap().settings;
    auth_cfg.plex.enabled = true;
    rt.settings
        .update_auth(marquee_core::UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: None,
        })
        .await
        .unwrap();

    // 1. Admin creates a single-use Local + Plex invite with 4K grant + 3-movie quota.
    let inv = rt
        .invites
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("Family 4K".to_string()),
                role_id: Some(req_role_id),
                allow_local: true,
                allow_plex: true,
                profile_overrides: vec![UserProfileGrantOverrideSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_4k,
                    effect: PermissionEffect::Grant,
                    auto_approve: Some(true),
                }],
                quota_override: QuotaOverrideSpec {
                    movie_limit: Some(3),
                    movie_window_days: Some(14),
                    tv_limit: Some(0),
                    tv_window_days: None,
                },
                plex_auto_request_movies: true,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                expires_in_hours: Some(48),
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let raw_code = inv.code.clone().expect("active invite returns code");
    assert_eq!(inv.status, InviteStatus::Active);

    // Code is encrypted at rest in DB (not plaintext).
    let db_row = user_invites::Entity::find_by_id(inv.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(!db_row.code_enc.as_deref().unwrap().contains(&raw_code));

    // Preview returns public metadata.
    let preview = rt.invites.preview_invite(&raw_code).await.unwrap();
    assert!(preview.valid);
    assert_eq!(preview.role_name, "Requester");
    assert_eq!(preview.remaining_uses, Some(1));

    // Accept locally -> user created with Requester role + 4K override + quota + session!
    let (new_principal, session_tok) = rt
        .invites
        .accept_local_invite(
            &raw_code,
            AcceptLocalInviteInput {
                username: "cousin_sam".to_string(),
                email: Some("sam@example.test".to_string()),
                password: "SamPassword123!".to_string(),
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    assert!(!session_tok.is_empty());
    assert_eq!(new_principal.username, "cousin_sam");
    assert_eq!(new_principal.roles, vec!["Requester".to_string()]);

    // Enriched user policy reflects auth_providers = ["local"], overrides, and live quota.
    let sam_policy = rt
        .requests
        .get_user_policy(new_principal.user_id)
        .await
        .unwrap();
    assert_eq!(sam_policy.auth_providers, vec!["local".to_string()]);
    assert_eq!(sam_policy.profile_overrides.len(), 1);
    assert_eq!(sam_policy.profile_overrides[0].quality_profile_id, p_4k);
    assert_eq!(sam_policy.quota_usage.movie.limit, 3);
    assert_eq!(sam_policy.quota_usage.movie.window_days, 14);
    assert!(sam_policy.quota_usage.tv.unlimited);
    assert!(sam_policy.plex_auto_request_movies);

    // Second redemption of single-use invite fails with 409 Conflict.
    let second = rt
        .invites
        .accept_local_invite(
            &raw_code,
            AcceptLocalInviteInput {
                username: "other_person".to_string(),
                email: None,
                password: "OtherPassword123!".to_string(),
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(second, Err(marquee_core::CoreError::Conflict(_))));

    // list_invites marks it used_up and clears code from response.
    let listed = rt.invites.list_invites(&admin).await.unwrap();
    let used_inv = listed.iter().find(|i| i.id == inv.id).unwrap();
    assert_eq!(used_inv.status, InviteStatus::UsedUp);
    assert!(used_inv.code.is_none());

    // 2. Plex-only invite onboarding via wiremock.
    let plex_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 92001,
            "code": "PLEXINV1"
        })))
        .mount(&plex_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/92001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 92001,
            "code": "PLEXINV1",
            "authToken": "plex-invite-tok-xyz"
        })))
        .mount(&plex_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .and(header("X-Plex-Token", "plex-invite-tok-xyz"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 888999,
            "username": "plex_friend",
            "email": "friend@plex.test"
        })))
        .mount(&plex_srv)
        .await;

    let invite_svc = InviteService::new(
        rt.db.clone(),
        rt.secret_key.clone(),
        rt.auth.clone(),
        rt.external_auth.clone(),
        rt.settings.clone(),
        rt.http_factory.clone(),
    )
    .with_plex_api_base(plex_srv.uri());

    let plex_inv = invite_svc
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("Plex Only".to_string()),
                role_id: Some(req_role_id),
                allow_local: false,
                allow_plex: true,
                profile_overrides: vec![UserProfileGrantOverrideSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    effect: PermissionEffect::Grant,
                    auto_approve: Some(false),
                }],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: true,
                max_uses: Some(2),
                expires_in_hours: None,
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let plex_code = plex_inv.code.unwrap();

    // Local accept rejected on Plex-only invite.
    let local_blocked = invite_svc
        .accept_local_invite(
            &plex_code,
            AcceptLocalInviteInput {
                username: "blocked".to_string(),
                email: None,
                password: "BlockedPassword123!".to_string(),
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(
        local_blocked,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    let pin = invite_svc.plex_invite_start(&plex_code).await.unwrap();
    let (poll_res, plex_sess) = invite_svc
        .plex_invite_poll(&plex_code, pin.pin_id, AuditContext::default())
        .await
        .unwrap();
    assert!(poll_res.authorized);
    assert!(plex_sess.is_some());
    let plex_principal = poll_res.principal.unwrap();
    assert_eq!(plex_principal.username, "plex_friend");

    // Encrypted X-Plex-Token persisted on user_identities & reflected in enriched user policy!
    let plex_policy = rt
        .requests
        .get_user_policy(plex_principal.user_id)
        .await
        .unwrap();
    assert_eq!(plex_policy.auth_providers, vec!["plex".to_string()]);
    assert!(plex_policy.plex_watchlist_connected);
    assert!(!plex_policy.plex_token_stale);
    assert!(plex_policy.plex_auto_request_tv);

    let ident = user_identities::Entity::find()
        .filter(user_identities::Column::UserId.eq(plex_principal.user_id.to_string()))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(ident.access_token_enc.is_some());

    // Revoking invite clears code_enc and marks preview invalid/revoked.
    invite_svc
        .revoke_invite(&admin, plex_inv.id, AuditContext::default())
        .await
        .unwrap();
    let revoked_preview = invite_svc.preview_invite(&plex_code).await.unwrap();
    assert!(!revoked_preview.valid);
    assert_eq!(revoked_preview.status, InviteStatus::Revoked);
}

#[tokio::test]
async fn scoped_api_key_and_moderator_policy_anti_escalation() {
    use marquee_core::CreateInviteInput;

    let (_dir, rt) = test_runtime_without_ffprobe("scoped_key_rbac.sqlite", false).await;
    let (admin, _requester, req_role_id) = setup_admin_and_requester(&rt).await;
    let p4k = create_simple_profile(&rt, "Scoped 4K", VirtualMediaType::Movie).await;

    let admin_role_id = RoleId::new(
        roles::Entity::find()
            .filter(roles::Column::Name.eq("Admin"))
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .id,
    );

    // 1. Admin creates a scoped API key with ONLY `requests.manage`.
    let (_summary, raw_manage_key) = rt
        .auth
        .create_api_key(
            admin.user_id,
            "triage-bot",
            Some(vec!["requests.manage".to_string()]),
        )
        .await
        .unwrap();
    let scoped_manage = rt.auth.authenticate_api_key(&raw_manage_key).await.unwrap();
    assert!(
        !scoped_manage.is_effective_admin(),
        "scoped API key owned by Admin must not be treated as effective Admin"
    );

    // Scoped key MUST NOT create an Admin invite.
    let esc_inv = rt
        .invites
        .create_invite(
            &scoped_manage,
            CreateInviteInput {
                label: Some("Scoped Esc".to_string()),
                role_id: Some(admin_role_id),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                expires_in_hours: Some(24),
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(
        esc_inv,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Admin creates an Admin invite: scoped key MUST NOT see its code or revoke it.
    let admin_inv = rt
        .invites
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("Real Admin".to_string()),
                role_id: Some(admin_role_id),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                expires_in_hours: Some(24),
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let scoped_listed = rt.invites.list_invites(&scoped_manage).await.unwrap();
    assert!(
        scoped_listed
            .iter()
            .find(|i| i.id == admin_inv.id)
            .unwrap()
            .code
            .is_none(),
        "scoped API key must not decrypt Admin invite code"
    );
    assert!(matches!(
        rt.invites
            .revoke_invite(&scoped_manage, admin_inv.id, AuditContext::default())
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Scoped `requests.manage` key MUST NOT edit Admin role/user policies or grant auto_approve/unlimited.
    assert!(matches!(
        rt.requests
            .put_role_policy_for_actor(
                &scoped_manage,
                admin_role_id,
                UpdateRoleRequestPolicyInput {
                    profile_grants: vec![],
                    quota: QuotaOverrideSpec::default(),
                },
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));
    assert!(matches!(
        rt.requests
            .put_user_policy_for_actor(
                &scoped_manage,
                admin.user_id,
                UpdateUserRequestPolicyInput {
                    profile_overrides: vec![],
                    quota_override: QuotaOverrideSpec::default(),
                    plex_auto_request_movies: None,
                    plex_auto_request_tv: None,
                },
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));
    assert!(matches!(
        rt.requests
            .put_role_policy_for_actor(
                &scoped_manage,
                req_role_id,
                UpdateRoleRequestPolicyInput {
                    profile_grants: vec![RoleProfileGrantSpec {
                        media_type: MediaType::Movie,
                        quality_profile_id: p4k,
                        auto_approve: Some(true),
                    }],
                    quota: QuotaOverrideSpec::default(),
                },
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));
    assert!(matches!(
        rt.requests
            .put_role_policy_for_actor(
                &scoped_manage,
                req_role_id,
                UpdateRoleRequestPolicyInput {
                    profile_grants: vec![],
                    quota: QuotaOverrideSpec {
                        movie_limit: Some(0),
                        ..Default::default()
                    },
                },
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // 2. Scoped API key with ONLY `requests.create` is NOT an unrestricted manager or unlimited quota.
    let (_s2, raw_create_key) = rt
        .auth
        .create_api_key(
            admin.user_id,
            "requester-bot",
            Some(vec!["requests.create".to_string()]),
        )
        .await
        .unwrap();
    let scoped_create = rt.auth.authenticate_api_key(&raw_create_key).await.unwrap();
    assert!(!marquee_core::RequestService::is_unrestricted_manager(
        &scoped_create
    ));
    let scoped_opts = rt
        .requests
        .get_request_options(&scoped_create, MediaType::Movie, 777_111)
        .await
        .unwrap();
    assert!(
        scoped_opts.profiles.is_empty(),
        "scoped requests.create key must not bypass profile grants via Admin role"
    );
}

#[tokio::test]
async fn fulfillment_honors_monitor_future_seasons_and_marks_failed_seasons() {
    let (dir, rt) = test_runtime_without_ffprobe("fulfill_future_fail.sqlite", false).await;
    let (admin, _requester, _req_role_id) = setup_admin_and_requester(&rt).await;
    let p1080 = create_simple_profile(&rt, "TV 1080p", VirtualMediaType::Series).await;
    let tv_root = dir.path().join("tv_future");
    std::fs::create_dir_all(&tv_root).unwrap();
    let tv_lib = create_test_library(
        &rt,
        "TV Future",
        MediaType::Series,
        Some(p1080),
        vec![tv_root.to_string_lossy().to_string()],
    )
    .await;

    // 1. Auto-approved TV request with `monitor_future_seasons = true` sets target preset to `future`.
    let created = rt
        .requests
        .create_request(
            &admin,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 888_420,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Future Season Show".to_string()),
                year: Some(2025),
                poster_url: None,
                quality_profile_id: p1080,
                target_library_id: Some(tv_lib),
                seasons: vec![1],
                all_seasons: false,
                monitor_future_seasons: true,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .unwrap();
    assert_eq!(created.status, RequestStatus::Processing);
    let vt_id = created.version_target_id.expect("target created");
    let vt = marquee_db::entities::version_targets::Entity::find_by_id(vt_id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(vt.monitor_preset, "future");

    // 2. When fulfillment fails (disable all TV libraries), child season rows are also marked Failed.
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                marquee_db::entities::libraries::Entity::update_many()
                    .col_expr(
                        marquee_db::entities::libraries::Column::Enabled,
                        sea_orm::sea_query::Expr::value(false),
                    )
                    .filter(marquee_db::entities::libraries::Column::MediaType.eq("series"))
                    .exec(tx)
                    .await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let failed = rt
        .requests
        .create_request(
            &admin,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 888_421,
                tvdb_id: None,
                imdb_id: None,
                title: Some("No Library Show".to_string()),
                year: Some(2025),
                poster_url: None,
                quality_profile_id: p1080,
                target_library_id: None,
                seasons: vec![1, 2],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .unwrap();
    assert_eq!(failed.status, RequestStatus::Failed);
    assert_eq!(failed.seasons.len(), 2);
    assert!(
        failed
            .seasons
            .iter()
            .all(|s| s.status == RequestStatus::Failed),
        "child request seasons must be marked Failed when fulfillment fails"
    );
}

#[tokio::test]
async fn plex_import_reuses_existing_plex_auth_and_media_server_tokens() {
    use marquee_core::{AuditContext, ExternalAuthService};
    use marquee_db::entities::media_servers;
    use marquee_integrations::media_servers::PlexDiscoveryStore;
    use sea_orm::{ActiveModelTrait, Set};
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (_dir, rt) = test_runtime_without_ffprobe("plex_import_reuse.sqlite", false).await;
    let (admin, requester, _req_role_id) = setup_admin_and_requester(&rt).await;

    let plex_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 92001,
            "code": "OWNERPIN1"
        })))
        .mount(&plex_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/92001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 92001,
            "code": "OWNERPIN1",
            "authToken": "plex-owner-auth-tok"
        })))
        .mount(&plex_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "name": "Home Plex",
                "clientIdentifier": "machine-home-01",
                "provides": "server",
                "owned": true,
                "connections": []
            }
        ])))
        .mount(&plex_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .and(header("X-Plex-Token", "plex-owner-auth-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1001,
            "username": "owner_plex",
            "email": "owner@plex.example"
        })))
        .mount(&plex_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .and(header("X-Plex-Token", "plex-integration-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1002,
            "username": "server_owner_plex",
            "email": "srv@plex.example"
        })))
        .mount(&plex_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/users"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<MediaContainer>
  <User id="2001" username="friend_bob" email="bob@plex.example">
    <Server machineIdentifier="machine-home-01" />
  </User>
  <User id="2002" username="other_server_user" email="other@plex.example">
    <Server machineIdentifier="machine-other-99" />
  </User>
</MediaContainer>"#,
        ))
        .mount(&plex_srv)
        .await;

    let ext_auth = ExternalAuthService::new(
        rt.db.clone(),
        rt.secret_key.clone(),
        rt.auth.clone(),
        rt.settings.clone(),
        rt.http_factory.clone(),
    )
    .with_plex_api_base(plex_srv.uri());

    let store = PlexDiscoveryStore::new();

    // 1. Link admin's Plex account (persists encrypted token in user_identities).
    let pin = ext_auth.plex_link_start(admin.user_id).await.unwrap();
    let linked = ext_auth
        .plex_link_poll(admin.user_id, pin.pin_id, AuditContext::default())
        .await
        .unwrap();
    assert!(linked.authorized);

    // Calling list_plex_auth_users with NO discovery_token and NO machine_id must reuse
    // the admin's stored Plex Auth token and auto-discover `machine-home-01`.
    let from_auth = ext_auth
        .list_plex_auth_users(&store, &admin.user_id.to_string(), None, None)
        .await
        .unwrap();
    assert_eq!(from_auth.server_users.len(), 2);
    assert!(
        from_auth
            .server_users
            .iter()
            .any(|u| u.external_id == "1001" && u.username == "owner_plex" && u.is_owner)
    );
    assert!(
        from_auth
            .server_users
            .iter()
            .any(|u| u.external_id == "2001" && u.username == "friend_bob" && !u.is_owner)
    );

    // 2. For a caller WITHOUT a Plex user_identity (and no persisted Plex Auth discovery token),
    //    a configured Plex Media Server integration MUST NOT leak into Auth/Users/Requests discovery.
    let now = chrono::Utc::now().fixed_offset();
    let secret_key = rt.secret_key.clone();
    rt.db
        .write_tx(|tx| {
            let secret_key = secret_key.clone();
            Box::pin(async move {
                let inserted = media_servers::ActiveModel {
                    name: Set("Main Plex".to_string()),
                    server_type: Set("plex".to_string()),
                    base_url: Set("http://127.0.0.1:32400".to_string()),
                    api_token_enc: Set(None),
                    allow_insecure_tls: Set(false),
                    enabled: Set(true),
                    notify_on_import: Set(true),
                    notify_on_upgrade: Set(true),
                    notify_on_rename: Set(true),
                    notify_on_delete: Set(false),
                    path_mappings_json: Set("[]".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let aad = format!("media_servers:{}:api_token", inserted.id);
                let enc = secret_key
                    .encrypt_with_aad("plex-integration-tok", aad.as_bytes())
                    .unwrap();
                let mut am: media_servers::ActiveModel = inserted.into();
                am.api_token_enc = Set(Some(enc));
                am.update(tx).await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let from_integration = ext_auth
        .list_plex_auth_users(&store, &requester.user_id.to_string(), None, None)
        .await
        .unwrap();
    assert!(
        from_integration.server_users.is_empty(),
        "Plex Media Server integration tokens must not cross over into Auth/Users/Requests discovery"
    );
}

#[tokio::test]
async fn stage1a_multi_target_availability_batched_policies_and_summary_parity() {
    let (_tmp, rt) = test_runtime_without_ffprobe("stage1a_requests.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;
    let tv_profile = create_simple_profile(&rt, "TV 1080p", VirtualMediaType::Series).await;
    let movie_profile = create_simple_profile(&rt, "Movies 1080p", VirtualMediaType::Movie).await;

    rt.requests
        .put_role_policy(
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![
                    RoleProfileGrantSpec {
                        media_type: MediaType::Series,
                        quality_profile_id: tv_profile,
                        auto_approve: Some(false),
                    },
                    RoleProfileGrantSpec {
                        media_type: MediaType::Movie,
                        quality_profile_id: movie_profile,
                        auto_approve: Some(false),
                    },
                ],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(5),
                    movie_window_days: Some(7),
                    tv_limit: Some(4),
                    tv_window_days: Some(7),
                },
            },
        )
        .await
        .unwrap();

    // 1. Multi-target series availability: target A has 0 files, target B (same profile) has all S1 episodes.
    let lib_dir = tempfile::tempdir().unwrap();
    let lib_id = create_test_library(
        &rt,
        "TV",
        MediaType::Series,
        Some(tv_profile),
        vec![lib_dir.path().to_string_lossy().into_owned()],
    )
    .await;
    let lib = rt.libraries.get(lib_id).await.unwrap();
    let rf_id = lib.root_folders[0].id;

    let series = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Multi Target Show".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "90123".to_string())],
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: true,
        })
        .await
        .unwrap();

    rt.catalog
        .sync_seasons_and_episodes(
            series.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: None,
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    absolute_number: None,
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("Pilot".to_string()),
                    overview: None,
                    air_date: None,
                    air_timestamp: None,
                    runtime_mins: None,
                }],
            }],
            None,
        )
        .await
        .unwrap();

    // Target A: empty
    let _target_a = rt
        .targets
        .create_target(marquee_core::CreateVersionTargetInput {
            media_item_id: series.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Empty Copy".to_string(),
            folder_path: "Multi Target Show (2024) - A".to_string(),
            quality_profile_id: Some(tv_profile),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: marquee_domain::SourceKind::Manual,
            tag_ids: Vec::new(),
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    // Target B: same quality_profile_id, has S01E01 available
    let target_b = rt
        .targets
        .create_target(marquee_core::CreateVersionTargetInput {
            media_item_id: series.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Available Copy".to_string(),
            folder_path: "Multi Target Show (2024) - B".to_string(),
            quality_profile_id: Some(tv_profile),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: marquee_domain::SourceKind::Manual,
            tag_ids: Vec::new(),
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let vte_rows = version_target_episodes::Entity::find()
        .filter(version_target_episodes::Column::VersionTargetId.eq(target_b.summary.id.as_i64()))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(vte_rows.len(), 1);
    let vte_vt_id = vte_rows[0].version_target_id;
    let vte_ep_id = vte_rows[0].episode_id;
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                let row = version_target_episodes::Entity::find_by_id((vte_vt_id, vte_ep_id))
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: version_target_episodes::ActiveModel = row.into();
                am.has_file = Set(true);
                am.update(tx).await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    // get_request_options must see Season 1 as Available across target B even though target A is empty.
    let opts = rt
        .requests
        .get_request_options(&requester, MediaType::Series, 90123)
        .await
        .unwrap();
    let s1 = opts
        .seasons
        .iter()
        .find(|s| s.season_number == 1)
        .expect("Season 1 present");
    assert_eq!(
        s1.profiles[0].status,
        marquee_core::SeasonRequestOptionStatus::Available
    );

    // create_request for Season 1 must be rejected as Conflict (already available in target B).
    let err = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 90123,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Multi Target Show".to_string()),
                year: Some(2024),
                poster_url: None,
                quality_profile_id: tv_profile,
                target_library_id: None,
                seasons: vec![1],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, marquee_core::CoreError::Conflict(_)),
        "expected Conflict when second target with same profile already has season, got {err:?}"
    );

    // 2. Create one movie request as requester and verify batched list_user_policies == get_user_policy
    //    AND summary_with_mine returns accurate scope vs mine counts in a single query.
    let _req = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 603,
                tvdb_id: None,
                imdb_id: None,
                title: Some("The Matrix".to_string()),
                year: Some(1999),
                poster_url: None,
                quality_profile_id: movie_profile,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
            },
        )
        .await
        .unwrap();

    let listed = rt.requests.list_user_policies().await.unwrap();
    for user_pol in &listed {
        let single = rt.requests.get_user_policy(user_pol.user_id).await.unwrap();
        assert_eq!(user_pol.quota_usage.movie.limit, single.quota_usage.movie.limit);
        assert_eq!(user_pol.quota_usage.movie.used, single.quota_usage.movie.used);
        assert_eq!(
            user_pol.quota_usage.movie.unlimited,
            single.quota_usage.movie.unlimited
        );
        assert_eq!(user_pol.quota_usage.tv.limit, single.quota_usage.tv.limit);
        assert_eq!(user_pol.quota_usage.tv.used, single.quota_usage.tv.used);
        assert_eq!(user_pol.quota_usage.tv.unlimited, single.quota_usage.tv.unlimited);
    }

    let (admin_scope, admin_mine) = rt.requests.summary_with_mine(&admin).await.unwrap();
    assert_eq!(admin_scope.total, 1);
    assert_eq!(admin_scope.pending, 1);
    assert_eq!(admin_mine.total, 0);
    assert_eq!(admin_mine.pending, 0);

    let (req_scope, req_mine) = rt.requests.summary_with_mine(&requester).await.unwrap();
    assert_eq!(req_scope.total, 1);
    assert_eq!(req_scope.pending, 1);
    assert_eq!(req_mine.total, 1);
    assert_eq!(req_mine.pending, 1);
}

#[tokio::test]
async fn stage1b_revoke_invite_anti_escalation_and_reassignment_clears_oauth_token() {
    use marquee_core::{CreateInviteInput, GrantExternalUserInput, SaveRoleInput};
    use marquee_db::entities::user_identities;

    let (_tmp, rt) = test_runtime_without_ffprobe("stage1b_invites_grants.sqlite", false).await;
    let (admin, requester, _req_role_id) = setup_admin_and_requester(&rt).await;
    let movie_profile = create_simple_profile(&rt, "Movies 1080p", VirtualMediaType::Movie).await;

    // Create a custom non-system role with only `requests.create` (subset of moderator's permissions).
    let custom_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "VIP Requester".to_string(),
                description: None,
                permissions: vec!["requests.create".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    // Create a limited moderator who holds `requests.manage` + `requests.create`
    // but does NOT hold `requests.auto_approve`, `library.manage`, or `requests.unlimited`.
    let mod_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "Request Moderator".to_string(),
                description: None,
                permissions: vec![
                    "requests.manage".to_string(),
                    "requests.create".to_string(),
                ],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.iam
        .create_user(
            CreateUserInput {
                username: "mod_user".to_string(),
                email: Some("mod@example.test".to_string()),
                password: Some("password1234".to_string()),
                role_ids: vec![mod_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (moderator, _) = rt
        .auth
        .login_local("mod_user", "password1234", None, None)
        .await
        .unwrap();

    // Admin creates an invite for `VIP Requester` that grants `auto_approve` on `movie_profile`.
    let auto_invite = rt
        .invites
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("VIP Auto".to_string()),
                role_id: Some(custom_role.id),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![UserProfileGrantOverrideSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: movie_profile,
                    effect: PermissionEffect::Grant,
                    auto_approve: Some(true),
                }],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                expires_in_hours: None,
                target_plex_id: None,
                target_plex_username: None,
                target_plex_email: None,
            },
            AuditContext::default(),
        )
        .await
        .unwrap();

    // Moderator must NOT be able to revoke an invite granting auto_approve they don't hold.
    let err = rt
        .invites
        .revoke_invite(&moderator, auto_invite.id, AuditContext::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err, marquee_core::CoreError::Forbidden(_)),
        "moderator without auto_approve must not revoke auto_approve invite, got {err:?}"
    );

    // Admin CAN revoke it.
    rt.invites
        .revoke_invite(&admin, auto_invite.id, AuditContext::default())
        .await
        .unwrap();

    // 2. Identity reassignment clears stored encrypted OAuth token so User B never inherits User A's token.
    let now = Utc::now().fixed_offset();
    let secret_key = rt.secret_key.clone();
    let requester_uid = requester.user_id.to_string();
    rt.db
        .write_tx(|tx| {
            let secret_key = secret_key.clone();
            let requester_uid = requester_uid.clone();
            Box::pin(async move {
                let inserted = user_identities::ActiveModel {
                    user_id: Set(requester_uid),
                    provider: Set("plex".to_string()),
                    provider_subject: Set("plex-sub-999".to_string()),
                    metadata_json: Set(Some("{\"username\":\"alice_plex\"}".to_string())),
                    access_token_enc: Set(None),
                    token_updated_at: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let aad = marquee_core::plex_identity_token_aad(inserted.id);
                let enc = secret_key
                    .encrypt_with_aad("secret-plex-oauth-token", aad.as_bytes())
                    .unwrap();
                let mut am: user_identities::ActiveModel = inserted.into();
                am.access_token_enc = Set(Some(enc));
                am.token_updated_at = Set(Some(now));
                am.update(tx).await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    // Reassign `plex-sub-999` from `requester` to `moderator`.
    rt.external_auth
        .grant_external_user_access(
            "plex",
            GrantExternalUserInput {
                external_id: "plex-sub-999".to_string(),
                external_username: "alice_plex".to_string(),
                external_email: None,
                mode: "link".to_string(),
                marquee_user_id: Some(moderator.user_id.to_string()),
                role: None,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    let reassigned = user_identities::Entity::find()
        .filter(user_identities::Column::Provider.eq("plex"))
        .filter(user_identities::Column::ProviderSubject.eq("plex-sub-999"))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("reassigned identity exists");
    assert_eq!(reassigned.user_id, moderator.user_id.to_string());
    assert!(
        reassigned.access_token_enc.is_none(),
        "reassigned identity must clear previous user's encrypted OAuth token"
    );
    assert!(reassigned.token_updated_at.is_none());
}

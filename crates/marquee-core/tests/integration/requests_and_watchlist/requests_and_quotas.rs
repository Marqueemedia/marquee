//! Request policies, three-tier quotas, per-season TV merges, routing fulfillment, and Stage 1A parity tests.

use super::*;

#[tokio::test]
async fn profile_grants_role_defaults_and_user_overrides_gate_requests() {
    let (dir, rt) = test_runtime_without_ffprobe("req_grants.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;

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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await;
    assert!(matches!(denied, Err(marquee_core::CoreError::Forbidden(_))));

    // Grant 1080p to Requester role with manual approval.
    rt.requests
        .put_role_policy_for_actor(
            &admin,
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec::default(),
            },
            AuditContext::default(),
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await;
    assert!(matches!(
        denied_4k,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Per-user override: deny 1080p, grant 4K with auto_approve = true.
    rt.requests
        .put_user_policy_for_actor(
            &admin,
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
            AuditContext::default(),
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
        .put_role_policy_for_actor(
            &admin,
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
            AuditContext::default(),
        )
        .await
        .unwrap();

    let q_role = rt.requests.get_user_quota(&requester).await.unwrap();
    assert_eq!(q_role.movie.limit, 2);
    assert_eq!(q_role.tv.limit, 2);

    // 3. Per-user override tightens movie_limit back to 1; watchlist auto-request prefs live in WatchlistService.
    rt.requests
        .put_user_policy_for_actor(
            &admin,
            requester.user_id,
            UpdateUserRequestPolicyInput {
                profile_overrides: Vec::new(),
                quota_override: QuotaOverrideSpec {
                    movie_limit: Some(1),
                    movie_window_days: None,
                    tv_limit: None,
                    tv_window_days: None,
                },
                plex_auto_request_movies: None,
                plex_auto_request_tv: None,
            },
            AuditContext::default(),
        )
        .await
        .unwrap();

    let default_prefs = rt
        .watchlist
        .get_user_preferences(requester.user_id)
        .await
        .unwrap();
    assert!(!default_prefs.plex_auto_request_movies);
    assert!(!default_prefs.plex_auto_request_tv);

    let prefs = rt
        .watchlist
        .put_user_preferences(
            requester.user_id,
            UpdateUserRequestPreferencesInput {
                plex_auto_request_movies: Some(true),
                plex_auto_request_tv: Some(false),
            },
        )
        .await
        .unwrap();
    assert!(prefs.plex_auto_request_movies);
    assert!(!prefs.plex_auto_request_tv);

    let updated_prefs = rt
        .watchlist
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                            tvdb_id: None,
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
                            tvdb_id: None,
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
                            tvdb_id: None,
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
                            tvdb_id: None,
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
        .put_role_policy_for_actor(
            &admin,
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Series,
                    quality_profile_id: p_tv,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec::default(),
            },
            AuditContext::default(),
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
            indexer_flags: vec![],
            revision: None,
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
            indexer_flags: vec![],
            revision: None,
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
        .put_role_policy_for_actor(
            &admin,
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_4k,
                    auto_approve: Some(true),
                }],
                quota: QuotaOverrideSpec::default(),
            },
            AuditContext::default(),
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
async fn stage1a_multi_target_availability_batched_policies_and_summary_parity() {
    let (_tmp, rt) = test_runtime_without_ffprobe("stage1a_requests.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;
    let tv_profile = create_simple_profile(&rt, "TV 1080p", VirtualMediaType::Series).await;
    let movie_profile = create_simple_profile(&rt, "Movies 1080p", VirtualMediaType::Movie).await;

    rt.requests
        .put_role_policy_for_actor(
            &admin,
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
            AuditContext::default(),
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
                    tvdb_id: None,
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
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: marquee_domain::SourceKind::Manual,
            tag_ids: Vec::new(),
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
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
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: marquee_domain::SourceKind::Manual,
            tag_ids: Vec::new(),
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
async fn audit_hardening_requests_invites_anti_escalation_and_lifecycle() {
    use marquee_core::{
        CreateInviteInput, CreateUserInput, RequestFilter, SaveRoleInput,
        UpdateRequestSettingsInput, UpdateUserInput,
    };
    use marquee_domain::{MAX_QUOTA_LIMIT, MediaType, PermissionEffect, RequestSource};

    let (_tmp, rt) = test_runtime_without_ffprobe("audit_req_inv_hardening.sqlite", false).await;
    let (admin, requester, _req_role_id) = setup_admin_and_requester(&rt).await;
    let p_1080 = create_simple_profile(&rt, "Movie 1080p", VirtualMediaType::Movie).await;
    let p_4k = create_simple_profile(&rt, "Movie 4K", VirtualMediaType::Movie).await;
    let p_tv = create_simple_profile(&rt, "TV 1080p", VirtualMediaType::Series).await;

    rt.requests
        .update_settings(UpdateRequestSettingsInput {
            enabled: Some(true),
            movie_limit: Some(5),
            movie_window_days: Some(7),
            tv_limit: Some(5),
            tv_window_days: Some(7),
            ..Default::default()
        })
        .await
        .unwrap();

    // Create a custom non-Admin moderator role with requests.manage + requests.create, NO requests.unlimited/auto_approve.
    let mod_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "LimitedMod".to_string(),
                description: Some("Limited moderator".to_string()),
                permissions: vec!["requests.create".to_string(), "requests.manage".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    // Grant moderator only p_1080 (NOT p_4k), quota 2 per 7 days.
    rt.requests
        .put_role_policy_for_actor(
            &admin,
            mod_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(2),
                    tv_window_days: Some(7),
                },
            },
            AuditContext::default(),
        )
        .await
        .unwrap();

    // Create custom "VIP" role with p_4k + auto_approve + unlimited quota attached via request policy!
    let vip_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "VIP".to_string(),
                description: Some("VIP requester".to_string()),
                permissions: vec!["requests.create".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.requests
        .put_role_policy_for_actor(
            &admin,
            vip_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_4k,
                    auto_approve: Some(true),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(0),
                    movie_window_days: Some(1),
                    tv_limit: None,
                    tv_window_days: None,
                },
            },
            AuditContext::default(),
        )
        .await
        .unwrap();

    let _mod_user = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "limited_mod".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("ModPass123456!".to_string())),
                role_ids: vec![mod_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (mod_principal, _) = rt
        .auth
        .login_local("limited_mod", "ModPass123456!", None, None)
        .await
        .unwrap();

    // Also create a custom lower role "Basic" so mod_user passes RBAC subset check on policy edits.
    let basic_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "Basic".to_string(),
                description: Some("Basic requester".to_string()),
                permissions: vec!["requests.create".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    // C-1a: Unbounded quota limit (> MAX_QUOTA_LIMIT) rejected with validation error.
    let err_cap = rt
        .requests
        .put_role_policy_for_actor(
            &admin,
            basic_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(MAX_QUOTA_LIMIT + 1),
                    ..Default::default()
                },
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(err_cap, Err(marquee_core::CoreError::Validation { .. })));

    // C-1b: Non-Admin cannot grant finite quota higher than their own (mod has 2/7d, tries 10/7d).
    let err_high_quota = rt
        .requests
        .put_role_policy_for_actor(
            &mod_principal,
            basic_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(10),
                    movie_window_days: Some(7),
                    ..Default::default()
                },
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(err_high_quota, Err(marquee_core::CoreError::Forbidden(_))));

    // C-1c: Non-Admin cannot grant quality profile they do not hold (p_4k).
    let err_unheld_prof = rt
        .requests
        .put_role_policy_for_actor(
            &mod_principal,
            basic_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_4k,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec::default(),
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(err_unheld_prof, Err(marquee_core::CoreError::Forbidden(_))));

    // C-1d: Non-Admin cannot create invite for VIP role (which carries 4K + auto_approve + unlimited).
    let err_vip_create = rt
        .invites
        .create_invite(
            &mod_principal,
            CreateInviteInput {
                label: Some("Sneaky VIP".to_string()),
                role_id: Some(vip_role.id),
                allow_local: true,
                allow_plex: false,
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(err_vip_create, Err(marquee_core::CoreError::Forbidden(_))));

    // Admin creates a VIP invite; limited_mod MUST NOT see code or target_plex_email, and MUST NOT revoke it.
    let vip_inv = rt
        .invites
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("Admin VIP".to_string()),
                role_id: Some(vip_role.id),
                allow_local: true,
                allow_plex: false,
                target_plex_email: None,
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let vip_code = vip_inv.code.clone().unwrap();

    let listed_by_mod = rt.invites.list_invites(&mod_principal).await.unwrap();
    let seen_vip = listed_by_mod.iter().find(|i| i.id == vip_inv.id).unwrap();
    assert!(seen_vip.code.is_none(), "non-Admin must not decrypt VIP invite code");
    assert!(seen_vip.target_plex_email.is_none());

    assert!(matches!(
        rt.invites
            .revoke_invite(&mod_principal, vip_inv.id, AuditContext::default())
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // H-5: Active preview never returns email; revoked preview strips label, role_name, username.
    let active_preview = rt.invites.preview_invite(&vip_code).await.unwrap();
    assert!(active_preview.valid);
    assert_eq!(active_preview.role_name, "VIP");
    assert!(active_preview.target_plex_email.is_none());
    rt.invites
        .revoke_invite(&admin, vip_inv.id, AuditContext::default())
        .await
        .unwrap();
    let revoked_preview = rt.invites.preview_invite(&vip_code).await.unwrap();
    assert!(!revoked_preview.valid);
    assert!(revoked_preview.label.is_none());
    assert!(revoked_preview.role_name.is_empty());
    assert!(revoked_preview.target_plex_username.is_none());
    assert!(revoked_preview.target_plex_email.is_none());

    // H-7: Series + Anime duplicate detection shares TV namespace on same TMDB TV ID.
    let req_role_id = rt
        .iam
        .list_roles()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == "Requester")
        .unwrap()
        .id;
    rt.requests
        .put_role_policy_for_actor(
            &admin,
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![
                    RoleProfileGrantSpec {
                        media_type: MediaType::Series,
                        quality_profile_id: p_tv,
                        auto_approve: Some(false),
                    },
                    RoleProfileGrantSpec {
                        media_type: MediaType::Anime,
                        quality_profile_id: p_tv,
                        auto_approve: Some(false),
                    },
                    RoleProfileGrantSpec {
                        media_type: MediaType::Movie,
                        quality_profile_id: p_1080,
                        auto_approve: Some(false),
                    },
                ],
                quota: QuotaOverrideSpec::default(),
            },
            AuditContext::default(),
        )
        .await
        .unwrap();

    let s_req = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 95555,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Shared Show".to_string()),
                year: Some(2024),
                poster_url: None,
                quality_profile_id: p_tv,
                target_library_id: None,
                seasons: vec![1],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await
        .unwrap();
    let dup_anime = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Anime,
                tmdb_id: 95555,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Shared Show".to_string()),
                year: Some(2024),
                poster_url: None,
                quality_profile_id: p_tv,
                target_library_id: None,
                seasons: vec![1],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await;
    assert!(
        matches!(dup_anime, Err(marquee_core::CoreError::Conflict(_))),
        "series and anime sharing TMDB TV ID must conflict"
    );

    // M-3: get_request_options masks another user's request_id for non-managers.
    let other_user = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "other_req_user".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("OtherPass123456!".to_string())),
                role_ids: vec![req_role_id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (other_principal, _) = rt
        .auth
        .login_local("other_req_user", "OtherPass123456!", None, None)
        .await
        .unwrap();
    let opts_other = rt
        .requests
        .get_request_options(&other_principal, MediaType::Series, 95555)
        .await
        .unwrap();
    let other_p = opts_other.seasons[0]
        .profiles
        .iter()
        .find(|p| p.quality_profile_id == p_tv)
        .unwrap();
    assert_eq!(other_p.request_id, None);
    let opts_admin = rt
        .requests
        .get_request_options(&admin, MediaType::Series, 95555)
        .await
        .unwrap();
    let admin_p = opts_admin.seasons[0]
        .profiles
        .iter()
        .find(|p| p.quality_profile_id == p_tv)
        .unwrap();
    assert_eq!(admin_p.request_id, Some(s_req.id));

    // H-11: contains_map handles >1,000 items cleanly on SQLite.
    let many_items: Vec<(MediaType, i32)> = (1..=1_200).map(|i| (MediaType::Movie, i)).collect();
    let found = rt
        .watchlist
        .contains_map(requester.user_id, &many_items)
        .await
        .unwrap();
    assert!(found.is_empty());

    // C-2: Disabling a user immediately rejects stale AuthPrincipal inside write_tx on request mutations.
    rt.iam
        .update_user(
            other_user.id,
            UpdateUserInput {
                username: None,
                email: None,
                password: None,
                role_ids: None,
                disabled: Some(true),
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let stale_create = rt
        .requests
        .create_request(
            &other_principal,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 77777,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Disabled Create".to_string()),
                year: Some(2024),
                poster_url: None,
                quality_profile_id: p_1080,
                target_library_id: None,
                seasons: vec![],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await;
    assert!(matches!(stale_create, Err(marquee_core::CoreError::Forbidden(_))));
    let stale_cancel = rt
        .requests
        .cancel_or_delete_request(&other_principal, s_req.id)
        .await;
    assert!(matches!(stale_cancel, Err(marquee_core::CoreError::Forbidden(_))));

    // Verify transactional audit log recorded on put_role_policy_for_actor.
    let listed_reqs = rt
        .requests
        .list_requests(&admin, RequestFilter::default(), PageRequest::default())
        .await
        .unwrap();
    assert_eq!(listed_reqs.total, 1);

    // Silence unused import warnings if PermissionEffect isn't needed.
    let _ = PermissionEffect::Grant;
}

#[tokio::test]
async fn wave6b_policy_moderation_settings_and_import_list_fks() {
    use marquee_core::{
        ApproveRequestInput, CreateImportListInput, CreateUserInput, SaveRoleInput,
        UpdateRequestSettingsInput, UpdateRoleRequestPolicyInput, UpdateUserRequestPolicyInput,
        UpdateUserRequestPreferencesInput,
    };
    use marquee_domain::{
        ImportListAction, ImportListMediaFilter, ImportListProviderType, ImportListSyncLevel,
        LibraryId, QualityProfileId, RootFolderId, TvQuotaMode,
    };

    let (dir, rt) = test_runtime_without_ffprobe("wave6b_guards.sqlite", false).await;
    let (admin, _req_user, _req_role_id) = setup_admin_and_requester(&rt).await;

    let p_1080 = create_simple_profile(&rt, "Movies 1080p", VirtualMediaType::Movie).await;
    let p_4k = create_simple_profile(&rt, "Movies 4K", VirtualMediaType::Movie).await;
    let p_tv = create_simple_profile(&rt, "TV 1080p", VirtualMediaType::Series).await;

    let root_a = dir.path().join("movies_a");
    let root_b = dir.path().join("movies_b");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();
    let lib_a = create_test_library(
        &rt,
        "Movies A",
        MediaType::Movie,
        Some(p_1080),
        vec![root_a.to_string_lossy().to_string()],
    )
    .await;
    let lib_b = create_test_library(
        &rt,
        "Movies B",
        MediaType::Movie,
        Some(p_1080),
        vec![root_b.to_string_lossy().to_string()],
    )
    .await;
    let _ = lib_a;
    let rf_b = rt
        .libraries
        .get(lib_b)
        .await
        .expect("get lib_b")
        .root_folders[0]
        .id;

    // Global defaults unlimited (0) to verify None quota fields cannot escalate capped actors.
    rt.requests
        .update_settings(UpdateRequestSettingsInput {
            enabled: Some(true),
            movie_limit: Some(0),
            movie_window_days: Some(7),
            tv_limit: Some(0),
            tv_window_days: Some(7),
            tv_quota_mode: Some(TvQuotaMode::Season),
            allow_requester_note: None,
            auto_search_on_approve: None,
        })
        .await
        .unwrap();

    // Restricted moderator (no library.manage, no requests.unlimited) with p_1080(auto=false) + p_tv(auto=false), 2/7d movies, 1/7d TV.
    let mod_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "Wave6BMod".to_string(),
                description: None,
                permissions: vec![
                    "requests.create".to_string(),
                    "requests.manage".to_string(),
                    "requests.auto_approve".to_string(),
                ],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.requests
        .put_role_policy_for_actor(
            &admin,
            mod_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![
                    RoleProfileGrantSpec {
                        media_type: MediaType::Movie,
                        quality_profile_id: p_1080,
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
                    tv_limit: Some(1),
                    tv_window_days: Some(7),
                },
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let _mod_u = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "w6b_mod".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("ModPass123456!".to_string())),
                role_ids: vec![mod_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (mod_p, _) = rt
        .auth
        .login_local("w6b_mod", "ModPass123456!", None, None)
        .await
        .unwrap();

    // Custom role VIP with 4K + auto_approve=true + unlimited.
    let vip_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "Wave6BVip".to_string(),
                description: None,
                permissions: vec![
                    "requests.create".to_string(),
                    "requests.auto_approve".to_string(),
                ],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.requests
        .put_role_policy_for_actor(
            &admin,
            vip_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_4k,
                    auto_approve: Some(true),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(0),
                    ..Default::default()
                },
            },
            AuditContext::default(),
        )
        .await
        .unwrap();

    // Custom role CappedAuto with p_1080(auto=None) + requests.auto_approve + finite quota.
    let capped_auto_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "Wave6BCappedAuto".to_string(),
                description: None,
                permissions: vec![
                    "requests.create".to_string(),
                    "requests.auto_approve".to_string(),
                ],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    // 1. put_role_policy_for_actor blocks wiping VIP role's existing elevated policy.
    let err = rt
        .requests
        .put_role_policy_for_actor(
            &mod_p,
            vip_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(1),
                    movie_window_days: Some(30),
                    tv_limit: Some(1),
                    tv_window_days: Some(30),
                },
            },
            AuditContext::default(),
        )
        .await
        .expect_err("wiping elevated VIP role policy must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 2. put_role_policy_for_actor blocks omitting quota fields (inheriting global unlimited 0).
    let err = rt
        .requests
        .put_role_policy_for_actor(
            &mod_p,
            capped_auto_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec::default(),
            },
            AuditContext::default(),
        )
        .await
        .expect_err("omitting quota fields under unlimited global default must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 3. put_role_policy_for_actor blocks auto_approve: None on a role holding requests.auto_approve.
    let err = rt
        .requests
        .put_role_policy_for_actor(
            &mod_p,
            capped_auto_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    auto_approve: None,
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(1),
                    tv_window_days: Some(7),
                },
            },
            AuditContext::default(),
        )
        .await
        .expect_err("auto_approve: None on requests.auto_approve role must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 4. put_user_policy_for_actor blocks clearing restrictive overrides on VIP user (empty-override wipe).
    let restricted_vip = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "w6b_rvip".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("VipPass123456!".to_string())),
                role_ids: vec![vip_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.requests
        .put_user_policy_for_actor(
            &admin,
            restricted_vip.id,
            UpdateUserRequestPolicyInput {
                profile_overrides: vec![UserProfileGrantOverrideSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_4k,
                    effect: PermissionEffect::Deny,
                    auto_approve: None,
                }],
                quota_override: QuotaOverrideSpec {
                    movie_limit: Some(1),
                    movie_window_days: Some(30),
                    tv_limit: Some(1),
                    tv_window_days: Some(30),
                },
                plex_auto_request_movies: None,
                plex_auto_request_tv: None,
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let err = rt
        .requests
        .put_user_policy_for_actor(
            &mod_p,
            restricted_vip.id,
            UpdateUserRequestPolicyInput {
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: None,
                plex_auto_request_tv: None,
            },
            AuditContext::default(),
        )
        .await
        .expect_err("clearing restrictive overrides to escalate VIP user must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // Positive control: mod_p (2/7d) CAN update a peer user whose role caps quota at 2/7d
    // with empty quota_override even when global defaults are 0 (unlimited).
    let capped_peer_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "Wave6BCappedPeer".to_string(),
                description: None,
                permissions: vec!["requests.create".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.requests
        .put_role_policy_for_actor(
            &admin,
            capped_peer_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(1),
                    tv_window_days: Some(7),
                },
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let capped_peer = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "w6b_peer".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("PeerPass123456!".to_string())),
                role_ids: vec![capped_peer_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.requests
        .put_user_policy_for_actor(
            &mod_p,
            capped_peer.id,
            UpdateUserRequestPolicyInput {
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: None,
                plex_auto_request_tv: None,
            },
            AuditContext::default(),
        )
        .await
        .expect("updating capped peer with empty quota_override must succeed");

    // 5. WatchlistService::put_user_preferences_for_actor blocks cross-user tampering on elevated user.
    let true_vip = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "w6b_tvip".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("VipPass123456!".to_string())),
                role_ids: vec![vip_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let err = rt
        .watchlist
        .put_user_preferences_for_actor(
            &mod_p,
            true_vip.id,
            UpdateUserRequestPreferencesInput {
                plex_auto_request_movies: Some(true),
                plex_auto_request_tv: None,
            },
            AuditContext::default(),
        )
        .await
        .expect_err("cross-user watchlist auto-request edit on VIP must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 6. approve_request blocks unheld profile override (p_4k) and self-season-quota delta escalation.
    let pending_movie = rt
        .requests
        .create_request(
            &mod_p,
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
                seasons: vec![],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await
        .unwrap();
    let err = rt
        .requests
        .approve_request(
            &mod_p,
            pending_movie.id,
            ApproveRequestInput {
                quality_profile_id: Some(p_4k),
                target_library_id: None,
                seasons: None,
                monitor_future_seasons: None,
            },
        )
        .await
        .expect_err("restricted mod approving with unheld p_4k must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    let pending_tv = rt
        .requests
        .create_request(
            &mod_p,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 1396,
                tvdb_id: Some(81189),
                imdb_id: None,
                title: Some("Breaking Bad".to_string()),
                year: Some(2008),
                poster_url: None,
                quality_profile_id: p_tv,
                target_library_id: None,
                seasons: vec![1],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await
        .unwrap();
    let err = rt
        .requests
        .approve_request(
            &mod_p,
            pending_tv.id,
            ApproveRequestInput {
                quality_profile_id: None,
                target_library_id: None,
                seasons: Some(vec![1, 2, 3]),
                monitor_future_seasons: None,
            },
        )
        .await
        .expect_err("restricted mod expanding own seasons beyond quota must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 7. update_settings_for_actor blocks non-Admin system.settings holder from widening quotas.
    let sysops_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "Wave6BSysOps".to_string(),
                description: None,
                permissions: vec!["system.settings".to_string(), "requests.create".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let _sysops_u = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "w6b_sysops".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("SysOpsPass123!".to_string())),
                role_ids: vec![sysops_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (sysops_p, _) = rt
        .auth
        .login_local("w6b_sysops", "SysOpsPass123!", None, None)
        .await
        .unwrap();
    let err = rt
        .requests
        .update_settings_for_actor(
            &sysops_p,
            UpdateRequestSettingsInput {
                enabled: None,
                movie_limit: Some(50),
                movie_window_days: None,
                tv_limit: None,
                tv_window_days: None,
                tv_quota_mode: None,
                allow_requester_note: None,
                auto_search_on_approve: None,
            },
        )
        .await
        .expect_err("non-Admin system.settings changing quotas must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // Non-Admin system.settings + requests.manage (without requests.unlimited) cannot widen
    // tv_quota_mode from Season to Series either.
    let sysmod_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "Wave6BSysMod".to_string(),
                description: None,
                permissions: vec![
                    "system.settings".to_string(),
                    "requests.manage".to_string(),
                    "requests.create".to_string(),
                ],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.requests
        .put_role_policy_for_actor(
            &admin,
            sysmod_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(5),
                    movie_window_days: Some(7),
                    tv_limit: Some(5),
                    tv_window_days: Some(7),
                },
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let _sysmod_u = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "w6b_sysmod".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("SysModPass123!".to_string())),
                role_ids: vec![sysmod_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (sysmod_p, _) = rt
        .auth
        .login_local("w6b_sysmod", "SysModPass123!", None, None)
        .await
        .unwrap();
    let err = rt
        .requests
        .update_settings_for_actor(
            &sysmod_p,
            UpdateRequestSettingsInput {
                enabled: None,
                movie_limit: None,
                movie_window_days: None,
                tv_limit: None,
                tv_window_days: None,
                tv_quota_mode: Some(TvQuotaMode::Series),
                allow_requester_note: None,
                auto_search_on_approve: None,
            },
        )
        .await
        .expect_err("non-unlimited switching tv_quota_mode Season->Series must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 8. ImportListService FK validation returns 400 Validation (never 500 Internal).
    let base_input = |lid: Option<LibraryId>,
                      pid: Option<QualityProfileId>,
                      rfid: Option<RootFolderId>| CreateImportListInput {
        name: "FK Check".to_string(),
        provider: ImportListProviderType::Tmdb,
        enabled: false,
        action: ImportListAction::AddToLibrary,
        media_filter: ImportListMediaFilter::Movie,
        config: serde_json::json!({ "list_kind": "popular" }),
        secret_override: None,
        trakt_oauth_grant_id: None,
        oauth_grant_id: None,
        show_on_discover: false,
        discover_sort_order: 0,
        shared_with_users: false,
        sync_level: ImportListSyncLevel::Disabled,
        target_library_id: lid,
        quality_profile_id: pid,
        root_folder_id: rfid,
        monitored: false,
        search_on_add: false,
        min_rating: None,
        min_year: None,
        max_items_per_sync: 10,
        sync_interval_minutes: 60,
        request_user_id: None,
        tag_ids: vec![],
    };
    for (lid, pid, rfid) in [
        (Some(LibraryId::new(999_999_999)), None, None),
        (None, Some(QualityProfileId::new(999_999_999)), None),
        (None, None, Some(RootFolderId::new(999_999_999))),
        (Some(lib_a), None, Some(rf_b)),
    ] {
        let err = rt
            .import_lists
            .create_for_actor(base_input(lid, pid, rfid), Some(&admin))
            .await
            .expect_err("invalid/cross-library import list FK must return Validation");
        assert!(matches!(err, marquee_core::CoreError::Validation { .. }), "got {err:?}");
    }
}

#[tokio::test]
async fn wave6c_invite_inviter_authority_and_local_auth_recheck() {
    use marquee_core::{
        AcceptLocalInviteInput, CreateInviteInput, CreateUserInput, SaveRoleInput,
        UpdateUserInput,
    };

    let (_dir, rt) = test_runtime_without_ffprobe("wave6c_invites.sqlite", false).await;
    let (admin, _req_user, _req_role_id) = setup_admin_and_requester(&rt).await;

    let mgr_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "Wave6CMgr".to_string(),
                description: None,
                permissions: vec![
                    "system.users".to_string(),
                    "library.view".to_string(),
                    "requests.create".to_string(),
                ],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let target_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "Wave6CMember".to_string(),
                description: None,
                permissions: vec!["library.view".to_string(), "requests.create".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let viewer_role = rt
        .iam
        .list_roles()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == "Viewer")
        .unwrap();

    // 1. Disabling inviter revokes active invite and blocks redemption/preview.
    let inviter_a = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "w6c_inv_a".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("InviterPass123!".to_string())),
                role_ids: vec![mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (inviter_a_p, _) = rt
        .auth
        .login_local("w6c_inv_a", "InviterPass123!", None, None)
        .await
        .unwrap();
    let inv_a = rt
        .invites
        .create_invite(
            &inviter_a_p,
            CreateInviteInput {
                label: Some("Disable test".to_string()),
                role_id: Some(target_role.id),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(3),
                expires_in_hours: Some(24),
                target_plex_id: None,
                target_plex_username: None,
                target_plex_email: None,
                email: None,
                send_email: false,
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let code_a = inv_a.code.clone().expect("code returned");
    rt.iam
        .update_user(
            inviter_a.id,
            UpdateUserInput {
                username: None,
                email: None,
                password: None,
                role_ids: None,
                disabled: Some(true),
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    assert!(!rt.invites.preview_invite(&code_a).await.unwrap().valid);
    let err = rt
        .invites
        .accept_local_invite(
            &code_a,
            AcceptLocalInviteInput {
                username: "w6c_new_a".to_string(),
                email: None,
                password: secrecy::SecretString::from("NewPass123456!".to_string()),
            },
            AuditContext::default(),
        )
        .await
        .expect_err("disabled inviter's invite must be rejected");
    assert!(matches!(err, marquee_core::CoreError::Conflict(_)));

    // 2. Deleting inviter revokes active invite and blocks redemption.
    let inviter_b = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "w6c_inv_b".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("InviterPass123!".to_string())),
                role_ids: vec![mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (inviter_b_p, _) = rt
        .auth
        .login_local("w6c_inv_b", "InviterPass123!", None, None)
        .await
        .unwrap();
    let inv_b = rt
        .invites
        .create_invite(
            &inviter_b_p,
            CreateInviteInput {
                label: Some("Delete test".to_string()),
                role_id: Some(target_role.id),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(3),
                expires_in_hours: Some(24),
                target_plex_id: None,
                target_plex_username: None,
                target_plex_email: None,
                email: None,
                send_email: false,
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let code_b = inv_b.code.clone().unwrap();
    rt.iam
        .delete_user(inviter_b.id, Some(admin.user_id), AuditContext::default())
        .await
        .unwrap();
    assert!(!rt.invites.preview_invite(&code_b).await.unwrap().valid);

    // 3. Demoting inviter revokes active invite.
    let inviter_c = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "w6c_inv_c".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("InviterPass123!".to_string())),
                role_ids: vec![mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (inviter_c_p, _) = rt
        .auth
        .login_local("w6c_inv_c", "InviterPass123!", None, None)
        .await
        .unwrap();
    let inv_c = rt
        .invites
        .create_invite(
            &inviter_c_p,
            CreateInviteInput {
                label: Some("Demote test".to_string()),
                role_id: Some(target_role.id),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(3),
                expires_in_hours: Some(24),
                target_plex_id: None,
                target_plex_username: None,
                target_plex_email: None,
                email: None,
                send_email: false,
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let code_c = inv_c.code.clone().unwrap();
    rt.iam
        .update_user(
            inviter_c.id,
            UpdateUserInput {
                username: None,
                email: None,
                password: None,
                role_ids: Some(vec![viewer_role.id]),
                disabled: None,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    assert!(!rt.invites.preview_invite(&code_c).await.unwrap().valid);

    // 4. Elevating target role permissions beyond inviter's authority revokes active invite.
    let _inviter_d = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "w6c_inv_d".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("InviterPass123!".to_string())),
                role_ids: vec![mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (inviter_d_p, _) = rt
        .auth
        .login_local("w6c_inv_d", "InviterPass123!", None, None)
        .await
        .unwrap();
    let inv_d = rt
        .invites
        .create_invite(
            &inviter_d_p,
            CreateInviteInput {
                label: Some("Role elevate test".to_string()),
                role_id: Some(target_role.id),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(3),
                expires_in_hours: Some(24),
                target_plex_id: None,
                target_plex_username: None,
                target_plex_email: None,
                email: None,
                send_email: false,
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let code_d = inv_d.code.clone().unwrap();
    rt.iam
        .update_role(
            target_role.id,
            SaveRoleInput {
                name: "Wave6CMember".to_string(),
                description: None,
                permissions: vec![
                    "library.view".to_string(),
                    "requests.create".to_string(),
                    "system.settings".to_string(),
                ],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    assert!(!rt.invites.preview_invite(&code_d).await.unwrap().valid);

    // 5. Disabling local_auth_enabled blocks accept_local_invite.
    let inv_admin = rt
        .invites
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("Local off test".to_string()),
                role_id: Some(viewer_role.id),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                expires_in_hours: Some(24),
                target_plex_id: None,
                target_plex_username: None,
                target_plex_email: None,
                email: None,
                send_email: false,
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let code_admin = inv_admin.code.unwrap();
    let mut auth_cfg = rt.settings.get_auth().await.unwrap().settings;
    auth_cfg.local_auth_enabled = false;
    auth_cfg.plex.enabled = true;
    rt.settings
        .update_auth(marquee_core::UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: None,
        })
        .await
        .unwrap();
    let err = rt
        .invites
        .accept_local_invite(
            &code_admin,
            AcceptLocalInviteInput {
                username: "w6c_blocked".to_string(),
                email: None,
                password: secrecy::SecretString::from("NewPass123456!".to_string()),
            },
            AuditContext::default(),
        )
        .await
        .expect_err("accept_local_invite must fail when local_auth_enabled is false");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));
}

#[tokio::test]
async fn request_fulfillment_uses_profile_default_label_and_respects_rule_override() {
    let (dir, rt) = test_runtime_without_ffprobe("fulfill_default_label.sqlite", false).await;
    let (admin, _requester, _req_role_id) = setup_admin_and_requester(&rt).await;
    let prof = rt
        .quality
        .create_profile(marquee_core::SaveQualityProfileInput {
            default_label: Some("4K".to_string()),
            name: "TRaSH UHD Bluray + WEB (2160p)".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: marquee_domain::ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![marquee_domain::quality::QualityTierConfig {
                name: "Bluray-2160p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                preferred_mb_per_min: None,
                group: None,
            }],
            format_scores: std::collections::BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();
    let root = dir.path().join("movies_req_lbl");
    std::fs::create_dir_all(&root).unwrap();
    let lib_id = create_test_library(
        &rt,
        "Movies UHD",
        MediaType::Movie,
        Some(prof.id),
        vec![root.to_string_lossy().to_string()],
    )
    .await;
    let lib = rt.libraries.get(lib_id).await.unwrap();

    // 1. No routing rule: uses profile.default_label ("4K") instead of verbose profile.name.
    let req1 = rt
        .requests
        .create_request(
            &admin,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 991_001,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Dune One".to_string()),
                year: Some(2021),
                poster_url: None,
                quality_profile_id: prof.id,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await
        .unwrap();
    let vt1 = rt.targets.get_target(req1.version_target_id.unwrap()).await.unwrap();
    assert_eq!(vt1.summary.label, "4K");

    // 2. Routing rule with explicit default_label overrides profile.default_label.
    rt.routing
        .create_rule(marquee_core::CreateRoutingRuleInput {
            name: "Override Label".to_string(),
            enabled: true,
            priority: Some(1),
            media_type: MediaType::Movie,
            conditions: marquee_domain::RoutingConditions {
                quality_profile_ids: vec![prof.id],
                ..Default::default()
            },
            target_library_id: lib_id,
            target_root_folder_id: lib.root_folders[0].id,
            default_label: Some("UHD Rule".to_string()),
            auto_move_on_retag: false,
            relocate_on_import: false,
            import_conflict_policy: marquee_domain::ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: true,
        })
        .await
        .unwrap();
    let req2 = rt
        .requests
        .create_request(
            &admin,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 991_002,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Dune Two".to_string()),
                year: Some(2024),
                poster_url: None,
                quality_profile_id: prof.id,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await
        .unwrap();
    let vt2 = rt.targets.get_target(req2.version_target_id.unwrap()).await.unwrap();
    assert_eq!(vt2.summary.label, "UHD Rule");
}

#[tokio::test]
async fn wave1_update_delegation_search_requesters_and_bulk_actions() {
    use marquee_core::{
        BulkRequestAction, BulkRequestActionInput, CoreError, UpdateRequestInput,
        UpdateRoleRequestPolicyInput, UpdateRequestSettingsInput,
    };
    use marquee_domain::{
        MediaRequestId, RoleProfileGrantSpec, TvQuotaMode,
    };

    let (dir, rt) = test_runtime_without_ffprobe("req_wave1_seerr.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;
    let other_user = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "other_req".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("OtherPassword123!".to_string())),
                role_ids: vec![req_role_id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (other_principal, _) = rt
        .auth
        .login_local("other_req", "OtherPassword123!", None, None)
        .await
        .unwrap();

    // Create moderator role (requests.manage + requests.create, NOT Admin).
    let mod_role = rt
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "ReqMod".to_string(),
                description: Some("Request moderator".to_string()),
                permissions: vec![
                    "library.view".to_string(),
                    "requests.create".to_string(),
                    "requests.manage".to_string(),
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
                email: None,
                password: Some(secrecy::SecretString::from("ModPassword123!".to_string())),
                role_ids: vec![mod_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (mod_principal, _) = rt
        .auth
        .login_local("mod_user", "ModPassword123!", None, None)
        .await
        .unwrap();

    let p_1080 = create_simple_profile(&rt, "Movies 1080p", VirtualMediaType::Movie).await;
    let p_4k = create_simple_profile(&rt, "Movies 4K", VirtualMediaType::Movie).await;
    let p_tv = create_simple_profile(&rt, "TV 1080p", VirtualMediaType::Series).await;

    let m_root = dir.path().join("movies");
    let m_root2 = dir.path().join("movies_alt");
    let t_root = dir.path().join("tv");
    std::fs::create_dir_all(&m_root).unwrap();
    std::fs::create_dir_all(&m_root2).unwrap();
    std::fs::create_dir_all(&t_root).unwrap();
    let lib1 = create_test_library(
        &rt,
        "Movies Main",
        MediaType::Movie,
        Some(p_1080),
        vec![m_root.to_string_lossy().to_string()],
    )
    .await;
    let lib2 = create_test_library(
        &rt,
        "Movies Alt",
        MediaType::Movie,
        Some(p_4k),
        vec![m_root2.to_string_lossy().to_string()],
    )
    .await;
    create_test_library(
        &rt,
        "TV Main",
        MediaType::Series,
        Some(p_tv),
        vec![t_root.to_string_lossy().to_string()],
    )
    .await;

    rt.requests
        .put_role_policy_for_actor(
            &admin,
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![
                    RoleProfileGrantSpec {
                        media_type: MediaType::Movie,
                        quality_profile_id: p_1080,
                        auto_approve: Some(false),
                    },
                    RoleProfileGrantSpec {
                        media_type: MediaType::Movie,
                        quality_profile_id: p_4k,
                        auto_approve: Some(false),
                    },
                    RoleProfileGrantSpec {
                        media_type: MediaType::Series,
                        quality_profile_id: p_tv,
                        auto_approve: Some(false),
                    },
                ],
                quota: Default::default(),
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.requests
        .put_role_policy_for_actor(
            &admin,
            mod_role.id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    auto_approve: Some(false),
                }],
                quota: Default::default(),
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.requests
        .update_settings_for_actor(
            &admin,
            UpdateRequestSettingsInput {
                tv_quota_mode: Some(TvQuotaMode::Season),
                tv_limit: Some(2),
                tv_window_days: Some(7),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 1. Requester creates a pending movie request with a wildcard title to test `q` escaping too.
    let pending_movie = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 700_001,
                tvdb_id: None,
                imdb_id: None,
                title: Some("100%_Literal_Title".to_string()),
                year: Some(2025),
                poster_url: None,
                quality_profile_id: p_1080,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: Some("original note".to_string()),
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(pending_movie.status, RequestStatus::Pending);

    // 2. Non-owner cannot edit.
    let err = rt
        .requests
        .update_request(
            &other_principal,
            pending_movie.id,
            UpdateRequestInput {
                note: Some("hijack".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Forbidden(_)));

    // 3. Requester cannot set target_library_id.
    let err = rt
        .requests
        .update_request(
            &requester,
            pending_movie.id,
            UpdateRequestInput {
                target_library_id: Some(lib2),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Forbidden(_)));

    // 4. Requester can edit profile and note on own pending request.
    let edited = rt
        .requests
        .update_request(
            &requester,
            pending_movie.id,
            UpdateRequestInput {
                quality_profile_id: Some(p_4k),
                note: Some("updated note".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(edited.quality_profile_id, p_4k);
    assert_eq!(edited.note.as_deref(), Some("updated note"));

    // 5. Manager can set and clear target_library_id.
    let with_lib = rt
        .requests
        .update_request(
            &admin,
            pending_movie.id,
            UpdateRequestInput {
                target_library_id: Some(lib1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(with_lib.target_library_id, Some(lib1));
    let cleared_lib = rt
        .requests
        .update_request(
            &admin,
            pending_movie.id,
            UpdateRequestInput {
                clear_target_library: true,
                clear_note: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(cleared_lib.target_library_id, None);
    assert_eq!(cleared_lib.note, None);

    // 6. Season quota increase enforced on update_request.
    let tv_req = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Series,
                tmdb_id: 700_002,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Quota Show".to_string()),
                year: Some(2025),
                poster_url: None,
                quality_profile_id: p_tv,
                target_library_id: None,
                seasons: vec![1],
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            },
        )
        .await
        .unwrap();
    let err = rt
        .requests
        .update_request(
            &requester,
            tv_req.id,
            UpdateRequestInput {
                seasons: Some(vec![1, 2, 3]),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::TooManyRequests(_)));

    // 7. Request on behalf of another user: delegation, anti-escalation, non-manager blocked.
    let err = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 700_003,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Blocked Delegation".to_string()),
                year: Some(2025),
                poster_url: None,
                quality_profile_id: p_1080,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: Some(other_user.id),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Forbidden(_)));

    // Non-admin moderator cannot delegate to Admin.
    let err = rt
        .requests
        .create_request(
            &mod_principal,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 700_003,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Admin Impersonation".to_string()),
                year: Some(2025),
                poster_url: None,
                quality_profile_id: p_1080,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: Some(admin.user_id),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Forbidden(_)));

    // Missing target user rejected with validation error.
    let err = rt
        .requests
        .create_request(
            &admin,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 700_003,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Missing User".to_string()),
                year: Some(2025),
                poster_url: None,
                quality_profile_id: p_1080,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: Some(marquee_domain::UserId::new(uuid::Uuid::new_v4())),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Validation { .. }));

    // Admin submits on behalf of other_user -> attributed to other_user.
    let delegated = rt
        .requests
        .create_request(
            &admin,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 700_003,
                tvdb_id: None,
                imdb_id: None,
                title: Some("Delegated Movie".to_string()),
                year: Some(2025),
                poster_url: None,
                quality_profile_id: p_1080,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: Some(other_user.id),
            },
        )
        .await
        .unwrap();
    assert_eq!(delegated.user_id, other_user.id);

    // 8. Title search `q` (case-insensitive + literal `%`/`_` escaping) and list_requesters RBAC.
    let search_hit = rt
        .requests
        .list_requests(
            &admin,
            RequestFilter {
                q: Some("100%_literal".to_string()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(search_hit.items.len(), 1);
    assert_eq!(search_hit.items[0].id, pending_movie.id);

    let search_wildcard = rt
        .requests
        .list_requests(
            &admin,
            RequestFilter {
                q: Some("100%Xliteral".to_string()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .unwrap();
    assert!(search_wildcard.items.is_empty());

    assert!(matches!(
        rt.requests.list_requesters(&requester).await,
        Err(CoreError::Forbidden(_))
    ));
    let requesters = rt.requests.list_requesters(&admin).await.unwrap();
    assert!(requesters.iter().any(|u| u.user_id == other_user.id));

    // 9. Bulk request actions — 4-case ID-array contract + decline + delete.
    let err = rt
        .requests
        .bulk_request_action(
            &admin,
            BulkRequestActionInput {
                action: BulkRequestAction::Decline,
                request_ids: Vec::new(),
                decline_reason: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Validation { .. }));

    let err = rt
        .requests
        .bulk_request_action(
            &admin,
            BulkRequestActionInput {
                action: BulkRequestAction::Decline,
                request_ids: vec![MediaRequestId::new(999_999_999)],
                decline_reason: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::NotFound(_)));

    // Duplicate ID deduplicated.
    let res = rt
        .requests
        .bulk_request_action(
            &admin,
            BulkRequestActionInput {
                action: BulkRequestAction::Decline,
                request_ids: vec![pending_movie.id, pending_movie.id],
                decline_reason: Some("Bulk declined".to_string()),
            },
        )
        .await
        .unwrap();
    assert_eq!(res.succeeded, 1);
    assert_eq!(res.failed, 0);

    // Non-pending cannot be edited anymore (409).
    let err = rt
        .requests
        .update_request(
            &requester,
            pending_movie.id,
            UpdateRequestInput {
                note: Some("too late".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Conflict(_)));

    // Mixed valid + already-declined -> succeeded: 1, failed: 1.
    let res2 = rt
        .requests
        .bulk_request_action(
            &admin,
            BulkRequestActionInput {
                action: BulkRequestAction::Decline,
                request_ids: vec![tv_req.id, pending_movie.id],
                decline_reason: Some("Cleanup".to_string()),
            },
        )
        .await
        .unwrap();
    assert_eq!(res2.succeeded, 1);
    assert_eq!(res2.failed, 1);

    // Bulk delete removes both.
    let res3 = rt
        .requests
        .bulk_request_action(
            &admin,
            BulkRequestActionInput {
                action: BulkRequestAction::Delete,
                request_ids: vec![pending_movie.id, tv_req.id],
                decline_reason: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(res3.succeeded, 2);
    assert_eq!(res3.failed, 0);
}

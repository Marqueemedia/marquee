//! Local/Plex/MDBList watchlist CRUD, sync, truncation safety, and target lifecycle hook tests.

use super::*;

#[tokio::test]
async fn watchlist_local_crud_dedup_with_plex_and_library_request_hydration() {
    let (dir, rt) = test_runtime_without_ffprobe("watchlist_hydration.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;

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
        .put_role_policy_for_actor(
            &admin,
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_1080,
                    auto_approve: Some(true),
                }],
                quota: QuotaOverrideSpec::default(),
            },
            AuditContext::default(),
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
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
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
            indexer_flags: vec![],
            revision: None,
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
    .with_identity_hook(std::sync::Arc::new(
        marquee_core::watchlist::WatchlistIdentityLifecycleHook::new(rt.events.clone()),
    ))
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
    rt.watchlist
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
    rt.watchlist
        .update_settings(marquee_core::UpdateWatchlistSettingsInput {
            plex_watchlist_sync_enabled: Some(true),
            plex_watchlist_sync_interval_secs: Some(900),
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
    .with_config_store(rt.config_store.clone())
    .with_external_auth(ext_auth.clone())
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
    .with_config_store(rt.config_store.clone())
    .with_external_auth(ext_auth.clone())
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
    .with_config_store(rt.config_store.clone())
    .with_external_auth(ext_auth.clone())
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
async fn step2_mdblist_links_isolation_409_conflict_legacy_aad_and_last_admin_lockout() {
    use marquee_core::{
        UpdateAuthSettingsInput, UpdateMetadataSettingsInput, UpdateUserInput,
    };
    use marquee_db::entities::{user_identities, user_watchlist_links, users};
    use serde_json::json;
    use tokio_util::sync::CancellationToken;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (_dir, rt) = test_runtime_without_ffprobe("step2_mdblist_isolation.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;

    let mdb_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(query_param("apikey", "mdb-key-shared"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user_id": 4242,
            "username": "mdb_alice"
        })))
        .mount(&mdb_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(query_param("apikey", "mdb-key-disabled"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user_id": 5555,
            "username": "mdb_disabled"
        })))
        .mount(&mdb_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(query_param("apikey", "mdb-key-admin"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user_id": 9999,
            "username": "mdb_admin"
        })))
        .mount(&mdb_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/watchlist/items"))
        .and(query_param("apikey", "mdb-key-shared"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "tmdb_id": 550,
                "imdb_id": "tt0137523",
                "title": "Fight Club",
                "release_year": 1999,
                "mediatype": "movie"
            }
        ])))
        .mount(&mdb_srv)
        .await;

    let mut meta = rt.settings.get_metadata().await.unwrap().settings;
    meta.mdblist_base_url = mdb_srv.uri();
    rt.settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: meta,
            tmdb_api_key: None,
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .unwrap();

    // 1. Linking MDBList stores credentials strictly in sidecar `user_watchlist_links`, NEVER Core `user_identities`.
    let link_status = rt
        .watchlist
        .link_mdblist_account(
            requester.user_id,
            &secrecy::SecretString::from("mdb-key-shared".to_string()),
            Some(false),
        )
        .await
        .unwrap();
    assert!(link_status.linked);
    assert_eq!(link_status.username.as_deref(), Some("mdb_alice"));

    let mdb_in_identities = user_identities::Entity::find()
        .filter(user_identities::Column::Provider.eq("mdblist"))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(
        mdb_in_identities.is_empty(),
        "non-login MDBList credentials must never be stored in Core user_identities"
    );
    let mdb_link_row = user_watchlist_links::Entity::find()
        .filter(user_watchlist_links::Column::UserId.eq(requester.user_id.to_string()))
        .filter(user_watchlist_links::Column::Provider.eq("mdblist"))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("MDBList row stored in user_watchlist_links");

    // 2. Duplicate MDBList account link across users returns 409 Conflict.
    let dup = rt
        .watchlist
        .link_mdblist_account(
            admin.user_id,
            &secrecy::SecretString::from("mdb-key-shared".to_string()),
            Some(false),
        )
        .await;
    assert!(
        matches!(dup, Err(marquee_core::CoreError::Conflict(_))),
        "linking same MDBList account to another user must return 409 Conflict, got {dup:?}"
    );

    // 3. Legacy pre-m0019 AAD ciphertext (`user_identity:{user_id}:mdblist`) decrypts seamlessly.
    let legacy_aad = format!("user_identity:{}:mdblist", requester.user_id);
    let legacy_enc = rt
        .secret_key
        .encrypt_with_aad("mdb-key-shared", legacy_aad.as_bytes())
        .unwrap();
    let row_id = mdb_link_row.id;
    rt.db
        .write_tx(|tx| {
            let legacy_enc = legacy_enc.clone();
            Box::pin(async move {
                let row = user_watchlist_links::Entity::find_by_id(row_id)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: user_watchlist_links::ActiveModel = row.into();
                am.api_key_enc = Set(legacy_enc);
                am.update(tx).await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    // 4. Disabled users with MDBList links are skipped via Core IamService::filter_active_user_ids_conn.
    let disabled_user = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "disabled_mdb".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("DisabledPass123!".to_string())),
                role_ids: vec![req_role_id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.watchlist
        .link_mdblist_account(
            disabled_user.id,
            &secrecy::SecretString::from("mdb-key-disabled".to_string()),
            Some(false),
        )
        .await
        .unwrap();
    rt.iam
        .update_user(
            disabled_user.id,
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

    let batch = rt
        .watchlist
        .sync_all_mdblist_watchlists(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(batch.users_processed, 1, "disabled user must be skipped");
    assert_eq!(batch.users_failed, 0);
    assert_eq!(batch.total_upserted, 1);

    let wl = rt
        .watchlist
        .list_watchlist(requester.user_id, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(wl.total, 1);
    assert_eq!(wl.items[0].tmdb_id, 550);
    assert_eq!(wl.items[0].sources, vec![WatchlistSource::MdbList]);

    // 5. Linking MDBList on a passwordless Plex-only Admin MUST NOT bypass last-Admin lockout protection!
    let mut auth_cfg = rt.settings.get_auth().await.unwrap().settings;
    auth_cfg.plex.enabled = true;
    rt.settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: None,
        })
        .await
        .unwrap();
    // Give the sole Admin a Plex login identity and remove their local password so Plex is their ONLY login method.
    let admin_uid = admin.user_id.to_string();
    let now = Utc::now().fixed_offset();
    rt.db
        .write_tx(|tx| {
            let admin_uid = admin_uid.clone();
            Box::pin(async move {
                let u = users::Entity::find_by_id(&admin_uid).one(tx).await?.unwrap();
                let mut uam: users::ActiveModel = u.into();
                uam.password_hash = Set(None);
                uam.update(tx).await?;
                user_identities::ActiveModel {
                    user_id: Set(admin_uid),
                    provider: Set("plex".to_string()),
                    provider_subject: Set("sole-admin-plex-1".to_string()),
                    metadata_json: Set(Some("{\"username\":\"admin_plex\"}".to_string())),
                    access_token_enc: Set(None),
                    token_updated_at: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    rt.watchlist
        .link_mdblist_account(
            admin.user_id,
            &secrecy::SecretString::from("mdb-key-admin".to_string()),
            Some(false),
        )
        .await
        .unwrap();

    // Even with MDBList linked, Plex remains the sole usable login method -> can_remove_identity is false!
    let admin_plex_status = rt
        .external_auth
        .get_user_plex_link_status(admin.user_id)
        .await
        .unwrap();
    assert!(admin_plex_status.linked);
    assert!(
        !admin_plex_status.can_remove_identity,
        "MDBList link must not satisfy login-method checks for Plex identity removal"
    );

    // unlink_plex_account must preserve the Plex login row (only clearing watchlist token) instead of deleting it.
    rt.external_auth
        .unlink_plex_account(admin.user_id, AuditContext::default())
        .await
        .unwrap();
    let plex_ident = user_identities::Entity::find()
        .filter(user_identities::Column::UserId.eq(admin.user_id.to_string()))
        .filter(user_identities::Column::Provider.eq("plex"))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("sole passwordless Plex Admin must keep Plex login identity after unlink_plex_account");

    // And IAM identity revocation must explicitly reject removing the sole Admin's last usable login identity!
    let revoke_err = rt
        .iam
        .revoke_user_identity_with_actor_permissions(
            admin.user_id,
            marquee_domain::UserIdentityId::new(plex_ident.id),
            Some(admin.user_id),
            Some(&admin.permissions),
            AuditContext::default(),
        )
        .await;
    assert!(
        revoke_err.is_err(),
        "sole passwordless Plex Admin must not be allowed to revoke Plex identity just because MDBList is linked"
    );
}

#[tokio::test]
async fn step2_plex_watchlist_truncation_skips_pruning_and_preserves_existing_items() {
    use marquee_core::{ExternalAuthService, UpdateWatchlistSettingsInput, WatchlistService};
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (_dir, rt) = test_runtime_without_ffprobe("step2_plex_truncation.sqlite", false).await;
    let (_admin, requester, _req_role_id) = setup_admin_and_requester(&rt).await;

    let plex_auth_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 93001,
            "code": "TRUNCPIN"
        })))
        .mount(&plex_auth_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/93001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 93001,
            "code": "TRUNCPIN",
            "authToken": "plex-trunc-tok"
        })))
        .mount(&plex_auth_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .and(header("X-Plex-Token", "plex-trunc-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 445566,
            "username": "trunc_alice"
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
    .with_config_store(rt.config_store.clone())
    .with_plex_api_base(plex_auth_srv.uri());

    let pin = ext_auth.plex_link_start(requester.user_id).await.unwrap();
    let linked = ext_auth
        .plex_link_poll(requester.user_id, pin.pin_id, AuditContext::default())
        .await
        .unwrap();
    assert!(linked.authorized);

    rt.watchlist
        .update_settings(UpdateWatchlistSettingsInput {
            plex_watchlist_sync_enabled: Some(true),
            plex_watchlist_sync_interval_secs: Some(900),
        })
        .await
        .unwrap();

    // Seed an existing Plex watchlist item that lives on page 2 (tmdb_id = 999002).
    let now = Utc::now().fixed_offset();
    let uid = requester.user_id.to_string();
    rt.db
        .write_tx(|tx| {
            let uid = uid.clone();
            Box::pin(async move {
                user_watchlist_items::ActiveModel {
                    user_id: Set(uid),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(999_002),
                    title: Set("Page Two Movie".to_string()),
                    year: Set(Some(2024)),
                    source: Set("plex".to_string()),
                    added_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    // Mock Plex Discover returning page 1 of a 2-page watchlist (size=1, totalSize=2).
    let plex_discover = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/watchlist/all"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": {
                "size": 1,
                "totalSize": 2,
                "Metadata": [{
                    "ratingKey": "rk_page1",
                    "type": "movie",
                    "title": "Page One Movie",
                    "year": 2023,
                    "watchlistedAt": 1_700_000_500,
                    "Guid": [{ "id": "tmdb://999001" }]
                }]
            }
        })))
        .mount(&plex_discover)
        .await;

    let wl_svc = WatchlistService::new(
        rt.db.clone(),
        rt.secret_key.clone(),
        rt.settings.clone(),
        rt.requests.clone(),
        rt.http_factory.clone(),
        rt.http_resilience.clone(),
        rt.events.clone(),
    )
    .with_config_store(rt.config_store.clone())
    .with_external_auth(ext_auth)
    .with_plex_discover_base_url(plex_discover.uri())
    .with_plex_max_pages(1);

    let res = wl_svc
        .sync_plex_watchlist_for_user(requester.user_id)
        .await
        .unwrap();
    assert_eq!(res.synced_items, 1);
    assert_eq!(
        res.pruned_items, 0,
        "truncated Plex watchlist sync must NEVER prune existing Plex rows"
    );

    let items = wl_svc
        .list_watchlist(requester.user_id, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(items.total, 2);
    assert!(items.items.iter().any(|i| i.tmdb_id == 999_001));
    assert!(items.items.iter().any(|i| i.tmdb_id == 999_002));
}


#[tokio::test]
async fn step2_target_lifecycle_hook_reconciles_delete_and_replace() {
    use marquee_core::{CreateVersionTargetInput, MoveCollisionAction, MoveTargetRequest};
    use marquee_db::entities::media_requests;
    use marquee_domain::SourceKind;
    use tokio_util::sync::CancellationToken;

    let (dir, rt) = test_runtime_without_ffprobe("step2_target_hook.sqlite", false).await;
    let (admin, requester, _req_role_id) = setup_admin_and_requester(&rt).await;
    let p_movie = create_simple_profile(&rt, "Hook 1080p", VirtualMediaType::Movie).await;

    let root_a = dir.path().join("movies_a");
    let root_b = dir.path().join("movies_b");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();

    let lib_a = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies A".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(p_movie),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::LibraryName,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: true,
            root_folders: vec![root_a.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let lib_b = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies B".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(p_movie),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::LibraryName,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![root_b.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Grant requester profile so they can submit a movie request.
    rt.requests
        .put_user_policy_for_actor(
            &admin,
            requester.user_id,
            UpdateUserRequestPolicyInput {
                profile_overrides: vec![UserProfileGrantOverrideSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_movie,
                    effect: PermissionEffect::Grant,
                    auto_approve: Some(false),
                }],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: None,
                plex_auto_request_tv: None,
            },
            AuditContext::default(),
        )
        .await
        .unwrap();

    let req = rt
        .requests
        .create_request(
            &requester,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 27205,
                tvdb_id: None,
                imdb_id: Some("tt1375666".to_string()),
                title: Some("Inception".to_string()),
                year: Some(2010),
                poster_url: None,
                quality_profile_id: p_movie,
                target_library_id: Some(lib_a.id),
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
    let approved = rt
        .requests
        .approve_request(
            &admin,
            req.id,
            ApproveRequestInput {
                quality_profile_id: Some(p_movie),
                target_library_id: Some(lib_a.id),
                seasons: None,
                monitor_future_seasons: None,
            },
        )
        .await
        .unwrap();
    let target_a_id = approved
        .version_target_id
        .expect("approved request linked to target A");
    let media_id = approved
        .media_item_id
        .expect("approved request linked to media item");

    // 1. Create a second target in Library B and move it into Library A replacing target_a_id:
    //    Core TargetService::move_target fires TargetLifecycleHook::on_target_replaced_tx to re-point media_requests!
    let target_b = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: media_id,
            library_id: lib_b.id,
            root_folder_id: lib_b.root_folders[0].id,
            label: "Movies B".to_string(),
            folder_path: "Inception (2010)".to_string(),
            quality_profile_id: Some(p_movie),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let target_b_id = target_b.summary.id;

    rt.targets
        .move_target(
            MoveTargetRequest {
                version_target_id: target_b_id,
                dest_library_id: lib_a.id,
                dest_root_folder_id: lib_a.root_folders[0].id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: false,
                collision_action: MoveCollisionAction::ReplaceExisting {
                    replace_target_id: target_a_id,
                },
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let after_replace = media_requests::Entity::find_by_id(req.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after_replace.version_target_id,
        Some(target_b_id.as_i64()),
        "TargetLifecycleHook::on_target_replaced_tx must re-point media_requests to surviving target"
    );
    assert_ne!(after_replace.version_target_id, Some(target_a_id.as_i64()));

    // 2. Deleting target_b fires TargetLifecycleHook::before_target_deleted_tx and publishes DomainEvent::RequestUpdated!
    let mut rx = rt.events.subscribe();
    rt.targets
        .delete_target(target_b_id, false, false)
        .await
        .unwrap();

    let mut saw_request_event = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, DomainEvent::RequestUpdated { request_id, .. } if request_id == req.id) {
            saw_request_event = true;
        }
    }
    assert!(
        saw_request_event,
        "TargetLifecycleHook::before_target_deleted_tx must emit DomainEvent::RequestUpdated"
    );
    let after_delete = media_requests::Entity::find_by_id(req.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(after_delete.version_target_id.is_none());
}

#[tokio::test]
async fn trakt_end_to_end_oauth_watchlist_refresh_and_import_lists() {
    use marquee_core::{
        CoreError, CreateImportListInput, MetadataSettings, RequestFilter,
        UpdateMetadataSettingsInput, UpdateRoleRequestPolicyInput,
    };
    use marquee_db::entities::{import_list_items, user_watchlist_links};
    use marquee_domain::{
        ImportListAction, ImportListMediaFilter, ImportListProviderType, QuotaOverrideSpec,
        RoleProfileGrantSpec,
    };
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use tokio_util::sync::CancellationToken;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (dir, rt) = test_runtime_without_ffprobe("trakt_e2e.sqlite", false).await;
    let (admin, requester, req_role_id) = setup_admin_and_requester(&rt).await;

    // Seed a Movie library + profile grant so auto-request from Trakt Watchlist creates a real request.
    let p_movie = create_simple_profile(&rt, "Trakt HD Movie", VirtualMediaType::Movie).await;
    let movie_root = dir.path().join("movies");
    std::fs::create_dir_all(&movie_root).unwrap();
    create_test_library(
        &rt,
        "Movies",
        MediaType::Movie,
        Some(p_movie),
        vec![movie_root.to_string_lossy().to_string()],
    )
    .await;
    rt.requests
        .put_role_policy_for_actor(
            &admin,
            req_role_id,
            UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_movie,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec::default(),
            },
            AuditContext::default(),
        )
        .await
        .unwrap();

    // Stand up a wiremock Trakt v2 API server.
    let trakt_srv = MockServer::start().await;

    // 1. Configure Trakt Client ID + Client Secret in Metadata settings & test connection.
    Mock::given(method("GET"))
        .and(path("/movies/popular"))
        .and(header("trakt-api-version", "2"))
        .and(header("trakt-api-key", "trakt-cid-e2e"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "title": "Dune: Part Two",
                "year": 2024,
                "ids": { "trakt": 1, "tmdb": 693134, "imdb": "tt15239678" },
                "rating": 8.5
            }
        ])))
        .mount(&trakt_srv)
        .await;

    let meta = MetadataSettings {
        trakt_base_url: trakt_srv.uri(),
        trakt_client_id: "trakt-cid-e2e".to_string(),
        ..Default::default()
    };
    let saved_meta = rt
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: meta,
            tmdb_api_key: None,
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: Some(secrecy::SecretString::from("trakt-sec-e2e".to_string())),
        })
        .await
        .expect("save trakt metadata settings");
    assert!(saved_meta.has_trakt_client_secret);

    let test_res = rt
        .settings
        .test_trakt_with_overrides(None, None, None)
        .await
        .expect("test trakt connection");
    assert!(test_res.ok);
    assert!(test_res.has_client_secret);

    // 2. Personal Trakt Watchlist Device Code OAuth flow (with expired initial token to test 24h refresh rotation).
    Mock::given(method("POST"))
        .and(path("/oauth/device/code"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "device_code": "dev-code-wl",
            "user_code": "ABCD-9999",
            "verification_url": "https://trakt.tv/activate",
            "expires_in": 600,
            "interval": 5
        })))
        .mount(&trakt_srv)
        .await;

    // Issue an already-near-expiry token so the first sync exercises automatic refresh + rotation!
    Mock::given(method("POST"))
        .and(path("/oauth/device/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "wl-access-1",
            "token_type": "bearer",
            "expires_in": 60,
            "refresh_token": "wl-refresh-1",
            "scope": "public",
            "created_at": chrono::Utc::now().timestamp()
        })))
        .mount(&trakt_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/users/settings"))
        .and(header("authorization", "Bearer wl-access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "user": {
                "username": "alice_trakt",
                "name": "Alice",
                "vip": true,
                "private": false,
                "ids": { "slug": "alice-trakt" }
            }
        })))
        .mount(&trakt_srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "wl-access-2",
            "token_type": "bearer",
            "expires_in": 86400,
            "refresh_token": "wl-refresh-2",
            "scope": "public",
            "created_at": chrono::Utc::now().timestamp()
        })))
        .mount(&trakt_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/sync/last_activities"))
        .and(header("authorization", "Bearer wl-access-2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movies": { "watchlisted_at": "2026-12-21T10:00:00.000Z" },
            "shows": { "watchlisted_at": "2026-12-21T10:00:00.000Z" }
        })))
        .mount(&trakt_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/sync/watchlist"))
        .and(header("authorization", "Bearer wl-access-2"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-pagination-page-count", "1")
                .set_body_json(serde_json::json!([
                    {
                        "rank": 1,
                        "type": "movie",
                        "movie": {
                            "title": "The Matrix",
                            "year": 1999,
                            "ids": { "trakt": 481, "tmdb": 603, "imdb": "tt0133093" },
                            "rating": 8.7
                        }
                    },
                    {
                        "rank": 2,
                        "type": "season",
                        "season": { "number": 1 },
                        "show": {
                            "title": "Andor",
                            "year": 2022,
                            "ids": { "trakt": 175658, "tmdb": 83867, "imdb": "tt9253284" }
                        }
                    }
                ])),
        )
        .mount(&trakt_srv)
        .await;

    let started = rt
        .watchlist
        .start_trakt_device_link(requester.user_id)
        .await
        .expect("start device link");
    assert_eq!(started.user_code, "ABCD-9999");

    // Another user must NOT be able to poll requester's poll_id.
    let wrong_user = rt
        .watchlist
        .poll_trakt_device_link(admin.user_id, &started.poll_id)
        .await;
    assert!(matches!(wrong_user, Err(CoreError::Forbidden(_))));

    let polled = rt
        .watchlist
        .poll_trakt_device_link(requester.user_id, &started.poll_id)
        .await
        .expect("poll device link");
    assert_eq!(polled.status, "linked");
    assert_eq!(
        polled.link.as_ref().and_then(|l| l.username.as_deref()),
        Some("alice_trakt")
    );

    // Enable auto-request on the linked Trakt watchlist.
    let updated_link = rt
        .watchlist
        .update_trakt_auto_request(requester.user_id, true)
        .await
        .expect("enable trakt auto request");
    assert!(updated_link.auto_request_enabled);

    // Duplicate Trakt account link by admin must return 409 Conflict!
    let started_admin = rt
        .watchlist
        .start_trakt_device_link(admin.user_id)
        .await
        .expect("start admin device link");
    let dup = rt
        .watchlist
        .poll_trakt_device_link(admin.user_id, &started_admin.poll_id)
        .await;
    assert!(
        matches!(dup, Err(CoreError::Conflict(_))),
        "same Trakt account linked to second user must return 409 Conflict"
    );

    // Sync refreshes expired token -> persists rotated wl-access-2 -> syncs watchlist -> auto-requests Matrix!
    let sync_res = rt
        .watchlist
        .sync_trakt_watchlist_for_user(requester.user_id, false, CancellationToken::new())
        .await
        .expect("sync trakt watchlist");
    assert_eq!(sync_res.upserted, 1);
    assert_eq!(sync_res.requests_created, 1);
    assert!(!sync_res.skipped_unchanged);

    // Second scheduled sync with identical last_activities watermark short-circuits cleanly!
    let sync_res2 = rt
        .watchlist
        .sync_trakt_watchlist_for_user(requester.user_id, false, CancellationToken::new())
        .await
        .expect("second sync skips unchanged");
    assert!(sync_res2.skipped_unchanged);

    // Verify watchlist item source == Trakt and request source == TraktWatchlist.
    let wl = rt
        .watchlist
        .list_watchlist(requester.user_id, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(wl.items.len(), 1);
    assert_eq!(wl.items[0].sources, vec![WatchlistSource::Trakt]);

    let reqs = rt
        .requests
        .list_requests(&requester, RequestFilter::default(), PageRequest::default())
        .await
        .unwrap();
    assert_eq!(reqs.items.len(), 1);
    assert_eq!(reqs.items[0].source, RequestSource::TraktWatchlist);

    // Unlink cleans up both user_watchlist_links and user_watchlist_items(source='trakt').
    rt.watchlist
        .unlink_trakt_account(requester.user_id)
        .await
        .expect("unlink trakt");
    let wl_after = rt
        .watchlist
        .list_watchlist(requester.user_id, PageRequest::default())
        .await
        .unwrap();
    assert!(wl_after.items.is_empty());
    let link_rows = user_watchlist_links::Entity::find()
        .filter(user_watchlist_links::Column::Provider.eq("trakt"))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(link_rows.is_empty());

    // 3. Admin Trakt Import List: OAuth grant + Browse My Lists + Sync into Discover snapshot.
    Mock::given(method("GET"))
        .and(path("/users/me/lists"))
        .and(header("authorization", "Bearer wl-access-2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "name": "Private Sci-Fi",
                "privacy": "private",
                "item_count": 2,
                "ids": { "trakt": 77, "slug": "private-sci-fi" },
                "user": { "username": "alice_trakt", "ids": { "slug": "alice-trakt" } }
            }
        ])))
        .mount(&trakt_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/users/alice-trakt/lists/private-sci-fi/items/movies,shows"))
        .and(header("authorization", "Bearer wl-access-2"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-pagination-page-count", "1")
                .set_body_json(serde_json::json!([
                    {
                        "rank": 1,
                        "type": "movie",
                        "movie": {
                            "title": "Arrival",
                            "year": 2016,
                            "ids": { "trakt": 100, "tmdb": 329865, "imdb": "tt2543164" },
                            "rating": 8.0
                        }
                    }
                ])),
        )
        .mount(&trakt_srv)
        .await;

    let il_start = rt
        .import_lists
        .start_provider_oauth(admin.user_id, ImportListProviderType::Trakt)
        .await
        .expect("start import list trakt oauth");
    let il_poll = rt
        .import_lists
        .poll_provider_oauth(
            admin.user_id,
            ImportListProviderType::Trakt,
            &il_start.poll_id,
            None,
        )
        .await
        .expect("poll import list trakt oauth");
    assert_eq!(il_poll.status, "authorized");
    let grant_id = il_poll.grant_id.expect("grant_id returned");

    let my_lists = rt
        .import_lists
        .browse_trakt_lists("user", admin.user_id, Some(&grant_id), None)
        .await
        .expect("browse personal trakt lists");
    assert_eq!(my_lists.len(), 1);
    assert_eq!(my_lists[0].slug, "private-sci-fi");

    let created_list = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "Alice Private Sci-Fi".to_string(),
                provider: ImportListProviderType::Trakt,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({
                    "list_kind": "custom_list",
                    "username": "alice-trakt",
                    "list_slug": "private-sci-fi",
                    "media_scope": "all",
                    "limit": 50
                }),
                secret_override: None,
                trakt_oauth_grant_id: Some(grant_id),
                oauth_grant_id: None,
                show_on_discover: true,
                shared_with_users: false,
                discover_sort_order: 10,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 720,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("create trakt import list");
    assert!(created_list.has_secret_override);

    let list_sync = rt
        .import_lists
        .sync_list(created_list.id, CancellationToken::new())
        .await
        .expect("sync private trakt import list");
    assert_eq!(list_sync.fetched, 1);
    assert_eq!(list_sync.cached_items, 1);

    let cached_rows = import_list_items::Entity::find()
        .filter(import_list_items::Column::ImportListId.eq(created_list.id.as_i64()))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(cached_rows.len(), 1);
    assert_eq!(cached_rows[0].tmdb_id, 329865);
}

#[tokio::test]
async fn import_lists_expansion_crud_tvdb_sync_and_anti_exfiltration_guards() {
    use marquee_core::{
        CreateImportListInput, MetadataSettings, UpdateImportListInput,
        UpdateMetadataSettingsInput,
    };
    use marquee_db::entities::import_list_items;
    use marquee_domain::{ImportListAction, ImportListMediaFilter, ImportListProviderType};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use secrecy::SecretString;
    use tokio_util::sync::CancellationToken;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let tmdb_srv = MockServer::start().await;
    let feed_srv_a = MockServer::start().await;
    let feed_srv_b = MockServer::start().await;
    let plex_srv = MockServer::start().await;

    // TMDB mocks: /list/700, /find/371980?external_source=tvdb_id, /tv/95396
    Mock::given(method("GET"))
        .and(path("/list/700"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "700",
            "page": 1,
            "total_pages": 1,
            "items": [
                {
                    "id": 603,
                    "media_type": "movie",
                    "title": "The Matrix",
                    "release_date": "1999-03-31",
                    "poster_path": "/matrix.jpg",
                    "vote_average": 8.2
                }
            ]
        })))
        .mount(&tmdb_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/find/371980"))
        .and(query_param("external_source", "tvdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movie_results": [],
            "tv_results": [
                {
                    "id": 95396,
                    "name": "Severance",
                    "first_air_date": "2022-02-18",
                    "poster_path": "/sev.jpg",
                    "vote_average": 8.4
                }
            ]
        })))
        .mount(&tmdb_srv)
        .await;

    // Custom JSON feed with TVDB-only series entry + custom auth header
    Mock::given(method("GET"))
        .and(path("/v1.json"))
        .and(header("X-Api-Key", "feed-secret-a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "tvdbId": 371980,
                "mediaType": "series",
                "title": "Untitled"
            }
        ])))
        .mount(&feed_srv_a)
        .await;

    Mock::given(method("GET"))
        .and(path("/v2.json"))
        .and(header("X-Api-Key", "feed-secret-a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "tmdbId": 603,
                "title": "The Matrix",
                "year": 1999
            }
        ])))
        .mount(&feed_srv_a)
        .await;

    // Attacker / secondary origin feed that must NEVER receive feed-secret-a
    Mock::given(method("GET"))
        .and(path("/public.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "tmdbId": 550,
                "title": "Fight Club",
                "year": 1999
            }
        ])))
        .mount(&feed_srv_b)
        .await;

    // Custom RSS feed
    Mock::given(method("GET"))
        .and(path("/feed.xml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:tmdb="https://themoviedb.org">
  <channel>
    <title>Custom Feed</title>
    <item>
      <title>Inception (2010)</title>
      <tmdb:movieId>27205</tmdb:movieId>
    </item>
  </channel>
</rss>"#,
        ))
        .mount(&feed_srv_a)
        .await;

    // Plex Discover watchlist mock
    Mock::given(method("GET"))
        .and(path("/library/sections/watchlist/all"))
        .and(header("X-Plex-Token", "plex-list-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": {
                "size": 1,
                "totalSize": 1,
                "Metadata": [
                    {
                        "ratingKey": "rk_1",
                        "type": "movie",
                        "title": "Dune",
                        "year": 2021,
                        "Guid": [{ "id": "tmdb://438631" }]
                    }
                ]
            }
        })))
        .mount(&plex_srv)
        .await;

    let (_dir, rt) = test_runtime_without_ffprobe("w5_import_lists_expansion.sqlite", false).await;
    let import_lists = rt
        .import_lists
        .clone()
        .with_plex_discover_base_url(Some(plex_srv.uri()));
    let (admin, _requester, _req_role_id) = setup_admin_and_requester(&rt).await;

    // Point TMDB client at wiremock
    rt.settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings {
                tmdb_base_url: tmdb_srv.uri(),
                ..MetadataSettings::default()
            },
            tmdb_api_key: Some(secrecy::SecretString::from("tmdb-key-test".to_string())),
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .expect("configure tmdb mock");

    // 1. Letterboxd rejects secret_override; TMDB provider CRUD + sync
    let letterboxd_with_secret = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "Bad Letterboxd".to_string(),
                provider: ImportListProviderType::Letterboxd,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({ "username": "alice", "limit": 20 }),
                secret_override: Some(SecretString::from("not-allowed".to_string())),
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 1,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await;
    assert!(
        letterboxd_with_secret.is_err(),
        "letterboxd must reject secret_override"
    );

    let tmdb_list = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "TMDB Public List".to_string(),
                provider: ImportListProviderType::Tmdb,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({ "list_kind": "list", "list_id": 700, "limit": 20 }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: true,
                shared_with_users: false,
                discover_sort_order: 1,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("create tmdb import list");
    let tmdb_sync = rt
        .import_lists
        .sync_list(tmdb_list.id, CancellationToken::new())
        .await
        .expect("sync tmdb import list");
    assert_eq!(tmdb_sync.cached_items, 1);

    // 2. Plex token mode CRUD + sync + rejects plaintext secret in config & non-rss.plex.tv URL
    let plex_bad_rss = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "Bad Plex RSS".to_string(),
                provider: ImportListProviderType::Plex,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({ "mode": "rss", "limit": 50 }),
                secret_override: Some(SecretString::from("http://evil.example/rss".to_string())),
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 2,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await;
    assert!(plex_bad_rss.is_err(), "plex rss must enforce https://rss.plex.tv/");

    let plex_list = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "System Plex Watchlist".to_string(),
                provider: ImportListProviderType::Plex,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({ "mode": "token", "limit": 50 }),
                secret_override: Some(SecretString::from("plex-list-tok".to_string())),
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 2,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("create plex token list");
    let plex_sync = import_lists
        .sync_list(plex_list.id, CancellationToken::new())
        .await
        .expect("sync plex token list");
    assert_eq!(plex_sync.cached_items, 1);

    // Switching Plex mode from token -> rss without fresh secret or clear_secret must be rejected
    let plex_mode_switch = rt
        .import_lists
        .update_for_actor(
            plex_list.id,
            UpdateImportListInput {
                sync_level: Default::default(),
                name: "System Plex Watchlist".to_string(),
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({ "mode": "rss", "limit": 50 }),
                secret_override: None,
                clear_secret: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 2,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await;
    assert!(
        plex_mode_switch.is_err(),
        "switching Plex mode without replacing/clearing saved secret must fail"
    );

    // 3. Letterboxd rejects HTML list URLs & accepts valid username
    let lbd_html = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "Bad LBD".to_string(),
                provider: ImportListProviderType::Letterboxd,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({ "url": "https://letterboxd.com/alice/list/top10/", "limit": 50 }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 3,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await;
    assert!(lbd_html.is_err(), "letterboxd HTML list URL must be rejected");

    let lbd_ok = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "Alice Letterboxd".to_string(),
                provider: ImportListProviderType::Letterboxd,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({ "username": "alice_99", "limit": 50 }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 3,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("create letterboxd list");
    assert!(!lbd_ok.has_secret_override);

    // 4. Custom JSON CRUD + tvdb_id -> tmdb_id sync resolution + anti-exfiltration + clear_secret
    let json_list = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "Sonarr TVDB JSON".to_string(),
                provider: ImportListProviderType::CustomJson,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({
                    "url": format!("{}/v1.json", feed_srv_a.uri()),
                    "default_media_type": "series",
                    "auth_header_name": "X-Api-Key",
                    "limit": 50
                }),
                secret_override: Some(SecretString::from("feed-secret-a".to_string())),
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 4,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("create custom_json list");
    assert!(json_list.has_secret_override);

    let json_sync = rt
        .import_lists
        .sync_list(json_list.id, CancellationToken::new())
        .await
        .expect("sync custom_json with tvdb_id resolution");
    assert_eq!(json_sync.cached_items, 1);
    let json_rows = import_list_items::Entity::find()
        .filter(import_list_items::Column::ImportListId.eq(json_list.id.as_i64()))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(json_rows.len(), 1);
    assert_eq!(json_rows[0].tmdb_id, 95396);
    assert_eq!(json_rows[0].tvdb_id, Some(371980));
    assert_eq!(json_rows[0].title, "Severance");
    assert_eq!(json_rows[0].year, Some(2022));

    // Repeat sync resolves tvdb_id -> tmdb_id + cached title/year from local DB with 0 extra TMDB /find calls
    let find_calls_before = tmdb_srv
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/find/371980")
        .count();
    assert_eq!(find_calls_before, 1);
    let json_resync = rt
        .import_lists
        .sync_list(json_list.id, CancellationToken::new())
        .await
        .expect("repeat sync custom_json uses local cache");
    assert_eq!(json_resync.cached_items, 1);
    let find_calls_after = tmdb_srv
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/find/371980")
        .count();
    assert_eq!(
        find_calls_after, 1,
        "repeat sync must reuse cached tvdb_id -> tmdb_id without calling TMDB /find again"
    );
    let json_rows_after = import_list_items::Entity::find()
        .filter(import_list_items::Column::ImportListId.eq(json_list.id.as_i64()))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(json_rows_after[0].title, "Severance");
    assert_eq!(json_rows_after[0].year, Some(2022));

    // Anti-exfiltration: browse_trakt_lists(scope="user") MUST reject non-Trakt saved_list_id
    rt.settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings {
                tmdb_base_url: tmdb_srv.uri(),
                trakt_client_id: "trakt-cid-test".to_string(),
                trakt_base_url: feed_srv_b.uri(),
                ..MetadataSettings::default()
            },
            tmdb_api_key: None,
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .expect("configure trakt mock");
    let cross_trakt_browse = rt
        .import_lists
        .browse_trakt_lists("user", admin.user_id, None, Some(json_list.id))
        .await;
    assert!(
        cross_trakt_browse.is_err(),
        "browse_trakt_lists must refuse non-Trakt saved_list_id"
    );
    let cross_plex_trakt_browse = rt
        .import_lists
        .browse_trakt_lists("user", admin.user_id, None, Some(plex_list.id))
        .await;
    assert!(
        cross_plex_trakt_browse.is_err(),
        "browse_trakt_lists must refuse Plex saved_list_id"
    );
    assert!(
        feed_srv_b.received_requests().await.unwrap().is_empty(),
        "Trakt browse must never send a non-Trakt saved secret outbound"
    );

    // Plaintext secret inside Custom JSON config_json must be rejected
    let plaintext_json_cfg = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "Bad Plaintext Secret JSON".to_string(),
                provider: ImportListProviderType::CustomJson,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({
                    "url": format!("{}/v1.json", feed_srv_a.uri()),
                    "auth_header_name": "X-Api-Key",
                    "auth_header_value": "should-be-rejected"
                }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 4,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await;
    assert!(
        plaintext_json_cfg.is_err(),
        "custom_json config_json must reject plaintext auth_header_value"
    );

    // Anti-exfiltration: test_list_for_actor MUST refuse saved secret reuse on different origin
    let exfil_test = rt
        .import_lists
        .test_list_for_actor(
            ImportListProviderType::CustomJson,
            &serde_json::json!({
                "url": format!("{}/public.json", feed_srv_b.uri()),
                "default_media_type": "movie",
                "auth_header_name": "X-Api-Key",
                "limit": 20
            }),
            None,
            None,
            Some(json_list.id),
            false,
            Some(admin.user_id),
        )
        .await;
    assert!(exfil_test.is_err(), "cross-origin saved secret reuse must fail");
    assert!(
        feed_srv_b.received_requests().await.unwrap().is_empty(),
        "attacker server must never receive a request when origin guard blocks"
    );

    // Anti-exfiltration: cross-provider saved_list_id reuse must fail
    let cross_provider_test = rt
        .import_lists
        .test_list_for_actor(
            ImportListProviderType::CustomRss,
            &serde_json::json!({
                "url": format!("{}/feed.xml", feed_srv_a.uri()),
                "default_media_type": "movie",
                "limit": 20
            }),
            None,
            None,
            Some(json_list.id),
            false,
            Some(admin.user_id),
        )
        .await;
    assert!(
        cross_provider_test.is_err(),
        "cross-provider saved secret reuse must fail"
    );

    // Same-origin path update succeeds and keeps saved secret intact
    let same_origin_updated = rt
        .import_lists
        .update_for_actor(
            json_list.id,
            UpdateImportListInput {
                sync_level: Default::default(),
                name: "Sonarr TVDB JSON".to_string(),
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({
                    "url": format!("{}/v2.json", feed_srv_a.uri()),
                    "default_media_type": "movie",
                    "auth_header_name": "X-Api-Key",
                    "limit": 50
                }),
                secret_override: None,
                clear_secret: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 4,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("same-origin path change preserves saved secret");
    assert!(same_origin_updated.has_secret_override);

    // Changing origin without fresh secret or clear_secret must be REJECTED
    let origin_change_err = rt
        .import_lists
        .update_for_actor(
            json_list.id,
            UpdateImportListInput {
                sync_level: Default::default(),
                name: "Sonarr TVDB JSON".to_string(),
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({
                    "url": format!("{}/public.json", feed_srv_b.uri()),
                    "default_media_type": "movie",
                    "auth_header_name": "X-Api-Key",
                    "limit": 50
                }),
                secret_override: None,
                clear_secret: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 4,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await;
    assert!(
        origin_change_err.is_err(),
        "origin change on update without fresh secret or clear_secret must fail"
    );

    // HTTPS -> HTTP downgrade guard (create an HTTPS custom_json list, attempt downgrade)
    let https_list = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "HTTPS Feed".to_string(),
                provider: ImportListProviderType::CustomJson,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({
                    "url": "https://feeds.example.org/list.json",
                    "default_media_type": "movie",
                    "auth_header_name": "Authorization",
                    "limit": 20
                }),
                secret_override: Some(SecretString::from("Bearer https-only-tok".to_string())),
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 5,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("create https feed");

    let downgrade_err = rt
        .import_lists
        .update_for_actor(
            https_list.id,
            UpdateImportListInput {
                sync_level: Default::default(),
                name: "HTTPS Feed".to_string(),
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({
                    "url": "http://feeds.example.org/list.json",
                    "default_media_type": "movie",
                    "auth_header_name": "Authorization",
                    "limit": 20
                }),
                secret_override: None,
                clear_secret: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 5,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await;
    assert!(
        downgrade_err.is_err(),
        "HTTPS -> HTTP downgrade without replacing/clearing secret must fail"
    );

    // Testing & updating with clear_secret: true succeeds on new origin and clears secret_enc
    let cleared_test = rt
        .import_lists
        .test_list_for_actor(
            ImportListProviderType::CustomJson,
            &serde_json::json!({
                "url": format!("{}/public.json", feed_srv_b.uri()),
                "default_media_type": "movie",
                "limit": 20
            }),
            None,
            None,
            Some(json_list.id),
            true,
            Some(admin.user_id),
        )
        .await
        .expect("test with clear_secret=true succeeds on new origin");
    assert_eq!(cleared_test.fetched_count, 1);

    let cleared_updated = rt
        .import_lists
        .update_for_actor(
            json_list.id,
            UpdateImportListInput {
                sync_level: Default::default(),
                name: "Public Feed B".to_string(),
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({
                    "url": format!("{}/public.json", feed_srv_b.uri()),
                    "default_media_type": "movie",
                    "limit": 50
                }),
                secret_override: None,
                clear_secret: Some(true),
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 4,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("update with clear_secret=true succeeds");
    assert!(!cleared_updated.has_secret_override);

    // 5. Custom RSS CRUD + sync
    let rss_list = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                sync_level: Default::default(),
                name: "Custom RSS".to_string(),
                provider: ImportListProviderType::CustomRss,
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({
                    "url": format!("{}/feed.xml", feed_srv_a.uri()),
                    "default_media_type": "movie",
                    "limit": 50
                }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 6,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 50,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("create custom_rss list");
    let rss_sync = rt
        .import_lists
        .sync_list(rss_list.id, CancellationToken::new())
        .await
        .expect("sync custom_rss list");
    assert_eq!(rss_sync.cached_items, 1);
}

#[tokio::test]
async fn import_lists_w5_audit_remediation_guards() {
    use marquee_core::{
        CoreError, CreateImportListInput, UpdateImportListInput, UpdateMetadataSettingsInput,
    };
    use marquee_domain::{
        ImportListAction, ImportListId, ImportListMediaFilter, ImportListProviderType,
    };
    use secrecy::SecretString;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (_dir, rt) = test_runtime_without_ffprobe("import_lists_w5_remediation.sqlite", false).await;
    let (admin, _requester, _req_role_id) = setup_admin_and_requester(&rt).await;

    let feed_srv = MockServer::start().await;
    let other_srv = MockServer::start().await;
    let trakt_srv = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/items.json"))
        .and(header("X-Api-Key", "secret-val-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "tmdbId": 603, "title": "The Matrix" }
        ])))
        .mount(&feed_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/public.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "tmdbId": 603, "title": "The Matrix" }
        ])))
        .mount(&other_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/device/code"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "device_code": "dev-code-123",
            "user_code": "ABCD-1234",
            "verification_url": "https://trakt.tv/activate",
            "expires_in": 600,
            "interval": 5
        })))
        .mount(&trakt_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/device/token"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&trakt_srv)
        .await;

    let mut meta = rt.settings.get_metadata().await.unwrap().settings;
    meta.trakt_base_url = trakt_srv.uri();
    meta.trakt_client_id = "trakt-cid".to_string();
    rt.settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: meta,
            tmdb_api_key: None,
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: Some(secrecy::SecretString::from("trakt-csec".to_string())),
        })
        .await
        .unwrap();

    // Base helper for minimal CreateImportListInput
    let base_create = |name: &str,
                       provider: ImportListProviderType,
                       enabled: bool,
                       config: serde_json::Value,
                       secret_override: Option<SecretString>,
                       trakt_oauth_grant_id: Option<String>| CreateImportListInput {
        sync_level: Default::default(),
        name: name.to_string(),
        provider,
        enabled,
        action: ImportListAction::BrowseOnly,
        media_filter: ImportListMediaFilter::All,
        config,
        secret_override,
        trakt_oauth_grant_id,
        oauth_grant_id: None,
        show_on_discover: false,
        shared_with_users: false,
        discover_sort_order: 1,
        target_library_id: None,
        quality_profile_id: None,
        root_folder_id: None,
        monitored: true,
        search_on_add: false,
        min_rating: None,
        min_year: None,
        max_items_per_sync: 20,
        sync_interval_minutes: 360,
        request_user_id: None,
        tag_ids: vec![],
    };

    // 1. [M-1] Unknown fields & plaintext secret keys rejected across all providers.
    for (prov, bad_cfg) in [
        (
            ImportListProviderType::Tmdb,
            serde_json::json!({ "list_kind": "popular", "unknown_field": 1 }),
        ),
        (
            ImportListProviderType::Tmdb,
            serde_json::json!({ "list_kind": "popular", "api_key": "plain" }),
        ),
        (
            ImportListProviderType::Letterboxd,
            serde_json::json!({ "username": "alice", "extra": true }),
        ),
        (
            ImportListProviderType::Letterboxd,
            serde_json::json!({ "username": "alice", "token": "plain" }),
        ),
        (
            ImportListProviderType::MdbList,
            serde_json::json!({ "list_id": 42, "bogus": 1 }),
        ),
        (
            ImportListProviderType::Trakt,
            serde_json::json!({ "list_kind": "chart", "chart": "trending", "secret": "plain" }),
        ),
    ] {
        let res = rt
            .import_lists
            .create_for_actor(base_create("Bad Cfg", prov, true, bad_cfg, None, None), Some(&admin))
            .await;
        assert!(res.is_err(), "expected validation failure for {prov:?}");
    }

    // 2. [H-3] Saved-secret auth_header_name mutation blocked on test & update; case-only OK.
    let json_list = rt
        .import_lists
        .create_for_actor(
            base_create(
                "Auth JSON",
                ImportListProviderType::CustomJson,
                true,
                serde_json::json!({
                    "url": format!("{}/items.json", feed_srv.uri()),
                    "default_media_type": "movie",
                    "auth_header_name": "X-Api-Key",
                    "limit": 20
                }),
                Some(SecretString::from("secret-val-1".to_string())),
                None,
            ),
            Some(&admin),
        )
        .await
        .expect("create auth json list");

    let hdr_pivot_test = rt
        .import_lists
        .test_list_for_actor(
            ImportListProviderType::CustomJson,
            &serde_json::json!({
                "url": format!("{}/items.json", feed_srv.uri()),
                "default_media_type": "movie",
                "auth_header_name": "X-Leak-Header",
                "limit": 20
            }),
            None,
            None,
            Some(json_list.id),
            false,
            Some(admin.user_id),
        )
        .await;
    assert!(hdr_pivot_test.is_err(), "auth_header_name mutation on test must be blocked");

    let hdr_pivot_update = rt
        .import_lists
        .update_for_actor(
            json_list.id,
            UpdateImportListInput {
                sync_level: Default::default(),
                name: "Auth JSON".to_string(),
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({
                    "url": format!("{}/items.json", feed_srv.uri()),
                    "default_media_type": "movie",
                    "auth_header_name": "X-Leak-Header",
                    "limit": 20
                }),
                secret_override: None,
                clear_secret: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 1,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await;
    assert!(hdr_pivot_update.is_err(), "auth_header_name mutation on update must be blocked");

    // Case-only header name change (`x-api-key`) stays allowed
    let case_only_test = rt
        .import_lists
        .test_list_for_actor(
            ImportListProviderType::CustomJson,
            &serde_json::json!({
                "url": format!("{}/items.json", feed_srv.uri()),
                "default_media_type": "movie",
                "auth_header_name": "x-api-key",
                "limit": 20
            }),
            None,
            None,
            Some(json_list.id),
            false,
            Some(admin.user_id),
        )
        .await
        .expect("case-only auth_header_name preserves saved secret");
    assert_eq!(case_only_test.fetched_count, 1);

    // 3. [M-2] Nonexistent saved_list_id returns NotFound; cross-provider rejected even when secretless.
    let missing_err = rt
        .import_lists
        .test_list_for_actor(
            ImportListProviderType::CustomJson,
            &serde_json::json!({ "url": format!("{}/public.json", other_srv.uri()), "limit": 10 }),
            None,
            None,
            Some(ImportListId::new(999_999)),
            false,
            Some(admin.user_id),
        )
        .await;
    assert!(
        matches!(missing_err, Err(CoreError::NotFound(_))),
        "expected NotFound for nonexistent saved_list_id, got {missing_err:?}"
    );

    let secretless_tmdb = rt
        .import_lists
        .create_for_actor(
            base_create(
                "Secretless TMDB",
                ImportListProviderType::Tmdb,
                true,
                serde_json::json!({ "list_kind": "popular", "media_scope": "movie", "limit": 10 }),
                None,
                None,
            ),
            Some(&admin),
        )
        .await
        .expect("create secretless tmdb");
    assert!(!secretless_tmdb.has_secret_override);

    let cross_prov_secretless = rt
        .import_lists
        .test_list_for_actor(
            ImportListProviderType::CustomJson,
            &serde_json::json!({ "url": format!("{}/public.json", other_srv.uri()), "limit": 10 }),
            None,
            None,
            Some(secretless_tmdb.id),
            false,
            Some(admin.user_id),
        )
        .await;
    assert!(
        matches!(cross_prov_secretless, Err(CoreError::Validation { .. })),
        "cross-provider saved_list_id must fail even when saved list has no secret"
    );

    // 4. [M-3] Conflicting trakt_oauth_grant_id + secret_override rejected; empty-string clears secret on test.
    let conflict_create = rt
        .import_lists
        .create_for_actor(
            base_create(
                "Conflicting Trakt",
                ImportListProviderType::Trakt,
                true,
                serde_json::json!({ "list_kind": "chart", "chart": "trending", "limit": 10 }),
                Some(SecretString::from("manual-tok".to_string())),
                Some("grant-123".to_string()),
            ),
            Some(&admin),
        )
        .await;
    assert!(conflict_create.is_err(), "combining grant_id and secret_override must fail on create");

    let conflict_test = rt
        .import_lists
        .test_list_for_actor(
            ImportListProviderType::Trakt,
            &serde_json::json!({ "list_kind": "chart", "chart": "trending", "limit": 10 }),
            Some("manual-tok"),
            Some("grant-123"),
            None,
            false,
            Some(admin.user_id),
        )
        .await;
    assert!(conflict_test.is_err(), "combining grant_id and secret_override must fail on test");

    // Empty-string secret_override acts as explicit clear on test_list_for_actor (aligned with update).
    let empty_clear_test = rt
        .import_lists
        .test_list_for_actor(
            ImportListProviderType::CustomJson,
            &serde_json::json!({ "url": format!("{}/public.json", other_srv.uri()), "limit": 10 }),
            Some("   "),
            None,
            Some(json_list.id),
            false,
            Some(admin.user_id),
        )
        .await
        .expect("empty-string secret_override clears saved secret on test");
    assert_eq!(empty_clear_test.fetched_count, 1);

    // 5. [M-4] Enabled Plex list requires secret on create & update; disabled may omit/clear; CRLF rejected.
    let plex_no_secret_enabled = rt
        .import_lists
        .create_for_actor(
            base_create(
                "Plex Missing",
                ImportListProviderType::Plex,
                true,
                serde_json::json!({ "mode": "token", "limit": 20 }),
                None,
                None,
            ),
            Some(&admin),
        )
        .await;
    assert!(plex_no_secret_enabled.is_err(), "enabled Plex list without secret must fail");

    let plex_bad_tok = rt
        .import_lists
        .create_for_actor(
            base_create(
                "Plex Bad Token",
                ImportListProviderType::Plex,
                true,
                serde_json::json!({ "mode": "token", "limit": 20 }),
                Some(SecretString::from("bad\r\ntoken".to_string())),
                None,
            ),
            Some(&admin),
        )
        .await;
    assert!(plex_bad_tok.is_err(), "Plex token with CRLF must fail");

    let plex_disabled = rt
        .import_lists
        .create_for_actor(
            base_create(
                "Plex Disabled",
                ImportListProviderType::Plex,
                false,
                serde_json::json!({ "mode": "token", "limit": 20 }),
                None,
                None,
            ),
            Some(&admin),
        )
        .await
        .expect("disabled Plex list without secret allowed");
    assert!(!plex_disabled.has_secret_override);

    // Re-enabling secretless Plex list without supplying a secret fails
    let plex_reenable_err = rt
        .import_lists
        .update_for_actor(
            plex_disabled.id,
            UpdateImportListInput {
                sync_level: Default::default(),
                name: "Plex Disabled".to_string(),
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({ "mode": "token", "limit": 20 }),
                secret_override: None,
                clear_secret: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 1,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await;
    assert!(plex_reenable_err.is_err(), "re-enabling secretless Plex list must fail");

    let plex_enabled = rt
        .import_lists
        .create_for_actor(
            base_create(
                "Plex Enabled",
                ImportListProviderType::Plex,
                true,
                serde_json::json!({ "mode": "token", "limit": 20 }),
                Some(SecretString::from("valid-plex-tok".to_string())),
                None,
            ),
            Some(&admin),
        )
        .await
        .expect("enabled Plex list with secret succeeds");
    assert!(plex_enabled.has_secret_override);

    let plex_clear_while_enabled = rt
        .import_lists
        .update_for_actor(
            plex_enabled.id,
            UpdateImportListInput {
                sync_level: Default::default(),
                name: "Plex Enabled".to_string(),
                enabled: true,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({ "mode": "token", "limit": 20 }),
                secret_override: None,
                clear_secret: Some(true),
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 1,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await;
    assert!(plex_clear_while_enabled.is_err(), "clearing secret on enabled Plex list must fail");

    let plex_clear_while_disabled = rt
        .import_lists
        .update_for_actor(
            plex_enabled.id,
            UpdateImportListInput {
                sync_level: Default::default(),
                name: "Plex Enabled".to_string(),
                enabled: false,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::All,
                config: serde_json::json!({ "mode": "token", "limit": 20 }),
                secret_override: None,
                clear_secret: Some(true),
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 1,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 360,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("clearing secret while disabling Plex list succeeds");
    assert!(!plex_clear_while_disabled.has_secret_override);

    // 6. [L-1] poll_provider_oauth pre-validates saved_list_id before polling Trakt (expect(0) on /oauth/device/token).
    let started = rt
        .import_lists
        .start_provider_oauth(admin.user_id, ImportListProviderType::Trakt)
        .await
        .unwrap();
    let poll_missing = rt
        .import_lists
        .poll_provider_oauth(
            admin.user_id,
            ImportListProviderType::Trakt,
            &started.poll_id,
            Some(ImportListId::new(888_888)),
        )
        .await;
    assert!(
        matches!(poll_missing, Err(CoreError::NotFound(_))),
        "nonexistent saved_list_id must fail before polling Trakt"
    );
    let poll_wrong_provider = rt
        .import_lists
        .poll_provider_oauth(
            admin.user_id,
            ImportListProviderType::Trakt,
            &started.poll_id,
            Some(secretless_tmdb.id),
        )
        .await;
    assert!(
        matches!(poll_wrong_provider, Err(CoreError::Validation { .. })),
        "non-Trakt saved_list_id must fail before polling Trakt"
    );
}

#[tokio::test]
async fn import_list_oauth_providers_require_secret_on_enable_and_clear() {
    use marquee_core::{CoreError, CreateImportListInput, UpdateImportListInput};
    use marquee_domain::{ImportListAction, ImportListMediaFilter, ImportListProviderType};
    use secrecy::SecretString;
    use serde_json::json;

    let (_dir, rt) = test_runtime_without_ffprobe("import_lists_oauth_enable_guard.sqlite", false).await;
    let (admin, _requester, _req_role_id) = setup_admin_and_requester(&rt).await;

    for provider in [
        ImportListProviderType::Simkl,
        ImportListProviderType::AniList,
        ImportListProviderType::MyAnimeList,
    ] {
        let cfg = match provider {
            ImportListProviderType::Simkl => {
                json!({ "list_kind": "plan_to_watch", "media_scope": "all", "limit": 50 })
            }
            ImportListProviderType::AniList => json!({ "status": "planning", "limit": 50 }),
            ImportListProviderType::MyAnimeList => json!({ "status": "plan_to_watch", "limit": 50 }),
            _ => unreachable!(),
        };

        // Disabled without OAuth succeeds.
        let disabled = rt
            .import_lists
            .create_for_actor(
                CreateImportListInput {
                    sync_level: Default::default(),
                    name: format!("Disabled {}", provider.as_str()),
                    provider,
                    enabled: false,
                    action: ImportListAction::BrowseOnly,
                    media_filter: ImportListMediaFilter::All,
                    config: cfg.clone(),
                    secret_override: None,
                    trakt_oauth_grant_id: None,
                    oauth_grant_id: None,
                    show_on_discover: false,
                    shared_with_users: false,
                    discover_sort_order: 100,
                    target_library_id: None,
                    quality_profile_id: None,
                    root_folder_id: None,
                    monitored: true,
                    search_on_add: false,
                    min_rating: None,
                    min_year: None,
                    max_items_per_sync: 20,
                    sync_interval_minutes: 360,
                    request_user_id: None,
                    tag_ids: vec![],
                },
                Some(&admin),
            )
            .await
            .expect("disabled OAuth provider list without secret should save");

        // Enabling without OAuth must be rejected on update_for_actor.
        let err = rt
            .import_lists
            .update_for_actor(
                disabled.id,
                UpdateImportListInput {
                    sync_level: Default::default(),
                    name: disabled.name.clone(),
                    enabled: true,
                    action: ImportListAction::BrowseOnly,
                    media_filter: ImportListMediaFilter::All,
                    config: cfg.clone(),
                    secret_override: None,
                    clear_secret: None,
                    trakt_oauth_grant_id: None,
                    oauth_grant_id: None,
                    show_on_discover: false,
                    shared_with_users: false,
                    discover_sort_order: 100,
                    target_library_id: None,
                    quality_profile_id: None,
                    root_folder_id: None,
                    monitored: true,
                    search_on_add: false,
                    min_rating: None,
                    min_year: None,
                    max_items_per_sync: 20,
                    sync_interval_minutes: 360,
                    request_user_id: None,
                    tag_ids: vec![],
                },
                Some(&admin),
            )
            .await
            .expect_err("enabling OAuth provider without secret must fail");
        assert!(matches!(err, CoreError::Validation { .. }));

        // Creating enabled WITH secret succeeds, and clearing while remaining enabled fails.
        let enabled = rt
            .import_lists
            .create_for_actor(
                CreateImportListInput {
                    sync_level: Default::default(),
                    name: format!("Enabled {}", provider.as_str()),
                    provider,
                    enabled: true,
                    action: ImportListAction::BrowseOnly,
                    media_filter: ImportListMediaFilter::All,
                    config: cfg.clone(),
                    secret_override: Some(SecretString::from("test-oauth-tok".to_string())),
                    trakt_oauth_grant_id: None,
                    oauth_grant_id: None,
                    show_on_discover: false,
                    shared_with_users: false,
                    discover_sort_order: 100,
                    target_library_id: None,
                    quality_profile_id: None,
                    root_folder_id: None,
                    monitored: true,
                    search_on_add: false,
                    min_rating: None,
                    min_year: None,
                    max_items_per_sync: 20,
                    sync_interval_minutes: 360,
                    request_user_id: None,
                    tag_ids: vec![],
                },
                Some(&admin),
            )
            .await
            .expect("enabled OAuth provider with secret should save");

        let clear_err = rt
            .import_lists
            .update_for_actor(
                enabled.id,
                UpdateImportListInput {
                    sync_level: Default::default(),
                    name: enabled.name.clone(),
                    enabled: true,
                    action: ImportListAction::BrowseOnly,
                    media_filter: ImportListMediaFilter::All,
                    config: cfg,
                    secret_override: None,
                    clear_secret: Some(true),
                    trakt_oauth_grant_id: None,
                    oauth_grant_id: None,
                    show_on_discover: false,
                    shared_with_users: false,
                    discover_sort_order: 100,
                    target_library_id: None,
                    quality_profile_id: None,
                    root_folder_id: None,
                    monitored: true,
                    search_on_add: false,
                    min_rating: None,
                    min_year: None,
                    max_items_per_sync: 20,
                    sync_interval_minutes: 360,
                    request_user_id: None,
                    tag_ids: vec![],
                },
                Some(&admin),
            )
            .await
            .expect_err("clearing secret while enabled must fail");
        assert!(matches!(clear_err, CoreError::Validation { .. }));
    }
}

#[tokio::test]
async fn import_list_mal_and_mdblist_oauth_helpers_classify_unauthorized_for_refresh_retry() {
    let mal_err: anyhow::Error = marquee_integrations::MalApiUnauthorizedError(401).into();
    assert!(mal_err
        .downcast_ref::<marquee_integrations::MalApiUnauthorizedError>()
        .is_some());

    let mdb_err: anyhow::Error = marquee_integrations::MdbListApiError {
        kind: marquee_integrations::MdbListApiErrorKind::Unauthorized,
        message: "MDBList rejected".to_string(),
    }
    .into();
    assert!(
        mdb_err
            .downcast_ref::<marquee_integrations::MdbListApiError>()
            .is_some_and(marquee_integrations::MdbListApiError::is_unauthorized)
    );
}

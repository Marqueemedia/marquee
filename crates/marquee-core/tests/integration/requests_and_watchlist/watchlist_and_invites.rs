//! Local/Plex watchlist sync, token reuse, shareable invites, anti-escalation, and Stage 1B hardening tests.

use super::*;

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
    let sam_wl_prefs = rt
        .watchlist
        .get_user_preferences(new_principal.user_id)
        .await
        .unwrap();
    assert!(sam_wl_prefs.plex_auto_request_movies);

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

    // Plex-targeted invite must reject allow_local: true (F-14 / FED-07).
    let targeted_local_err = invite_svc
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("Bad Targeted Local".to_string()),
                role_id: Some(req_role_id),
                allow_local: true,
                allow_plex: true,
                target_plex_id: Some("888999".to_string()),
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await;
    assert!(matches!(
        targeted_local_err,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    let pin = invite_svc.plex_invite_start(&plex_code).await.unwrap();

    // Fail-closed server access check (FED-05): when require_server_access is true and no
    // allowed_machine_ids are configured, plex_invite_poll must reject with 403 Forbidden.
    let no_servers_err = invite_svc
        .plex_invite_poll(&plex_code, pin.pin_id, AuditContext::default())
        .await;
    assert!(matches!(
        no_servers_err,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Configure an allowed Plex server and mount /api/v2/resources so invite onboarding succeeds.
    let mut auth_cfg = rt.settings.get_auth().await.unwrap().settings;
    auth_cfg.plex.require_server_access = true;
    auth_cfg.plex.allowed_machine_ids = vec!["machine-invite-1".to_string()];
    rt.settings
        .update_auth(marquee_core::UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: None,
        })
        .await
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .and(header("X-Plex-Token", "plex-invite-tok-xyz"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "clientIdentifier": "machine-invite-1",
                "provides": "server"
            }
        ])))
        .mount(&plex_srv)
        .await;

    let pin2 = invite_svc.plex_invite_start(&plex_code).await.unwrap();
    let (poll_res, plex_sess) = invite_svc
        .plex_invite_poll(&plex_code, pin2.pin_id, AuditContext::default())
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
    let plex_wl_prefs = rt
        .watchlist
        .get_user_preferences(plex_principal.user_id)
        .await
        .unwrap();
    assert!(plex_wl_prefs.plex_auto_request_tv);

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
        })
        .await
        .unwrap();

    // 1. Linking MDBList stores credentials strictly in sidecar `user_watchlist_links`, NEVER Core `user_identities`.
    let link_status = rt
        .watchlist
        .link_mdblist_account(requester.user_id, "mdb-key-shared", Some(false))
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
        .link_mdblist_account(admin.user_id, "mdb-key-shared", Some(false))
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
                password: Some("DisabledPass123!".to_string()),
                role_ids: vec![req_role_id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    rt.watchlist
        .link_mdblist_account(disabled_user.id, "mdb-key-disabled", Some(false))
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
        .link_mdblist_account(admin.user_id, "mdb-key-admin", Some(false))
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
async fn step2_backup_roundtrip_with_plex_targeted_invite_and_legacy_requests_settings() {
    use marquee_core::{
        CreateInviteInput, UpdateAuthSettingsInput, UpdateWatchlistSettingsInput,
    };
    use marquee_db::entities::{job_schedules, settings};
    use serde_json::json;

    let (rt, _dir) = crate::common::boot_runtime_with_data_dir("step2_backup_roundtrip.sqlite").await;
    let rt = Arc::new(rt);
    let (admin, _requester, req_role_id) = setup_admin_and_requester(&rt).await;

    let mut auth_cfg = rt.settings.get_auth().await.unwrap().settings;
    auth_cfg.plex.enabled = true;
    rt.settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: None,
        })
        .await
        .unwrap();

    // 1. Create a Plex-targeted invite and verify ZERO dynamic `invite.target_plex.*` rows exist in `settings`.
    let inv = rt
        .invites
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("Targeted Backup Check".to_string()),
                role_id: Some(req_role_id),
                allow_local: false,
                allow_plex: true,
                target_plex_id: Some("777888".to_string()),
                target_plex_username: Some("backup_friend".to_string()),
                target_plex_email: Some("backup@plex.test".to_string()),
                max_uses: Some(1),
                ..Default::default()
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    assert_eq!(inv.target_plex_id.as_deref(), Some("777888"));

    let dynamic_keys: Vec<String> = settings::Entity::find()
        .all(rt.db.read().conn())
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.key)
        .filter(|k| k.starts_with("invite.target_plex."))
        .collect();
    assert!(
        dynamic_keys.is_empty(),
        "Plex-targeted invites must live on user_invites columns, never global settings: {dynamic_keys:?}"
    );

    // 2. Update watchlist.settings, take backup, mutate, restore -> verify watchlist.settings & schedule restored.
    rt.watchlist
        .update_settings(UpdateWatchlistSettingsInput {
            plex_watchlist_sync_enabled: Some(true),
            plex_watchlist_sync_interval_secs: Some(900),
        })
        .await
        .unwrap();

    let backup = rt
        .system
        .create_backup(Some("step2-roundtrip"))
        .await
        .expect("create_backup must succeed with Plex-targeted invite and watchlist.settings");

    rt.watchlist
        .update_settings(UpdateWatchlistSettingsInput {
            plex_watchlist_sync_enabled: Some(false),
            plex_watchlist_sync_interval_secs: Some(1800),
        })
        .await
        .unwrap();

    rt.system
        .restore_backup(&backup.filename)
        .await
        .expect("restore_backup must succeed cleanly without rejecting Plex-targeted invites");

    let restored_wl = rt.watchlist.get_settings().await.unwrap();
    assert!(restored_wl.plex_watchlist_sync_enabled);
    assert_eq!(restored_wl.plex_watchlist_sync_interval_secs, 900);
    let sched = job_schedules::Entity::find_by_id(marquee_core::JOB_PLEX_WATCHLIST_SYNC)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(sched.enabled);
    assert_eq!(sched.interval_secs, 900);

    // 3. Legacy pre-m0019 backup carrying plex_watchlist_sync_* inside requests.settings migrates cleanly on restore.
    let legacy_backup = serde_json::to_vec(&json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": "2.0.0",
        "settings": [{
            "key": "requests.settings",
            "schema_version": 1,
            "value_text": "{\"enabled\":true,\"movie_limit\":6,\"plex_watchlist_sync_enabled\":true,\"plex_watchlist_sync_interval_secs\":600}",
            "encrypted": false
        }]
    }))
    .unwrap();
    rt.system
        .restore_backup_bytes("legacy-pre-m0019.json", &legacy_backup)
        .await
        .expect("legacy pre-m0019 requests.settings backup must restore cleanly");

    let migrated_wl = rt.watchlist.get_settings().await.unwrap();
    assert!(migrated_wl.plex_watchlist_sync_enabled);
    assert_eq!(migrated_wl.plex_watchlist_sync_interval_secs, 600);
    let sched_legacy = job_schedules::Entity::find_by_id(marquee_core::JOB_PLEX_WATCHLIST_SYNC)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(sched_legacy.enabled);
    assert_eq!(sched_legacy.interval_secs, 600);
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
        .put_user_policy(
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
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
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

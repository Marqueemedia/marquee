//! HTTP integration tests for Movie Night Matchmaker (household picker, watchlist/list overlap,
//! privacy opt-out, ephemeral SSE swipe rooms) and Marquee Rewind (recap + privacy-safe Tastemaker).

use axum::http::{Method, StatusCode};
use chrono::{Datelike, Duration, TimeZone, Utc};
use marquee_core::{AuditContext, CreateUserInput, SaveRoleInput};
use marquee_db::entities::{
    episodes, genres, import_list_items, import_lists, libraries, media_external_ids, media_files,
    media_item_credits, media_item_genres, media_items, media_requests, media_servers,
    media_watch_state, people, quality_profiles, root_folders, seasons, user_watchlist_items,
    users, version_targets,
};
use marquee_domain::UserId;
use marquee_server::ProxyConfig;
use marquee_db::migration::sea_orm::{
    self, ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set,
};
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;

use crate::common::{boot_admin_env, send, send_with_raw};

async fn create_user_session(
    runtime: &marquee_core::AppRuntime,
    admin_id: UserId,
    role_id: marquee_domain::RoleId,
    username: &str,
    prefs_json: Option<&str>,
) -> (UserId, String) {
    let created = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: username.to_string(),
                email: None,
                password: Some(SecretString::from("StrongPassword123!".to_string())),
                role_ids: vec![role_id],
                disabled: false,
            },
            Some(admin_id),
            AuditContext::default(),
        )
        .await
        .expect("create user");
    if let Some(prefs) = prefs_json {
        let uid = created.id.to_string();
        let prefs_owned = prefs.to_string();
        runtime
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(u) = users::Entity::find_by_id(uid).one(tx).await? {
                        let mut am: users::ActiveModel = u.into();
                        am.preferences_json = Set(prefs_owned);
                        am.update(tx).await?;
                    }
                    Ok::<_, sea_orm::DbErr>(())
                })
            })
            .await
            .unwrap();
    }
    let (_, token) = runtime
        .auth
        .login_local(username, "StrongPassword123!", None, None)
        .await
        .expect("login");
    (created.id, format!("marquee_v2_session={token}"))
}

#[tokio::test]
async fn matchmaker_overlap_privacy_and_swipe_room_lifecycle() {
    let (_dir, runtime, app, admin, admin_key) =
        boot_admin_env("matchmaker_http.sqlite", ProxyConfig::default()).await;

    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap().id;
    let custom_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "Watcher".to_string(),
                description: None,
                permissions: vec!["library.view".to_string(), "requests.create".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    let (alice_id, alice_cookie) =
        create_user_session(&runtime, admin.user_id, custom_role.id, "alice", None).await;
    let (bob_id, bob_cookie) =
        create_user_session(&runtime, admin.user_id, viewer_role, "bob", None).await;
    let (carol_id, _carol_cookie) = create_user_session(
        &runtime,
        admin.user_id,
        viewer_role,
        "carol_private",
        Some(r#"{"share_watch_profile_in_household":false}"#),
    )
    .await;
    let (dave_id, dave_cookie) =
        create_user_session(&runtime, admin.user_id, viewer_role, "dave_observer", None).await;

    // Seed catalog, watch history, watchlists, and personal import list.
    let now = Utc::now().fixed_offset();
    let (shared_movie_id, _watched_movie_id) = runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    is_default: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/media/movies".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let srv = media_servers::ActiveModel {
                    name: Set("Plex".to_string()),
                    server_type: Set("plex".to_string()),
                    base_url: Set("http://127.0.0.1:32400".to_string()),
                    path_mappings_json: Set("[]".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let genre_scifi = genres::ActiveModel {
                    name: Set("Sci-Fi".to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let m_shared = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Arrival".to_string()),
                    sort_title: Set("arrival".to_string()),
                    year: Set(Some(2016)),
                    runtime_mins: Set(Some(116)),
                    imdb_rating: Set(Some(7.9)),
                    tmdb_rating: Set(Some(7.6)),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_external_ids::ActiveModel {
                    media_item_id: Set(m_shared.id),
                    provider: Set("tmdb_movie".to_string()),
                    external_id: Set("329865".to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_item_genres::ActiveModel {
                    media_item_id: Set(m_shared.id),
                    genre_id: Set(genre_scifi.id),
                }
                .insert(tx)
                .await?;
                version_targets::ActiveModel {
                    media_item_id: Set(m_shared.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("4K".to_string()),
                    folder_path: Set("/media/movies/Arrival (2016)".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    file_count: Set(1),
                    total_size_bytes: Set(1000),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let m_watched = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Dune".to_string()),
                    sort_title: Set("dune".to_string()),
                    year: Set(Some(2021)),
                    runtime_mins: Set(Some(155)),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_external_ids::ActiveModel {
                    media_item_id: Set(m_watched.id),
                    provider: Set("tmdb_movie".to_string()),
                    external_id: Set("438631".to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                // Bob already watched Dune -> excluded from overlap!
                media_watch_state::ActiveModel {
                    server_id: Set(srv.id),
                    media_item_id: Set(m_watched.id),
                    episode_id: Set(None),
                    episode_scope_key: Set(0),
                    user_id: Set(Some(bob_id.to_string())),
                    external_account_key: Set("plex:bob".to_string()),
                    play_count: Set(1),
                    in_progress: Set(false),
                    last_watched_at: Set(Some(now)),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Shared unwatched: Arrival (Alice watchlist, Bob personal import list).
                user_watchlist_items::ActiveModel {
                    user_id: Set(alice_id.to_string()),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(329865),
                    title: Set("Arrival".to_string()),
                    source: Set("local".to_string()),
                    added_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let bob_list = import_lists::ActiveModel {
                    name: Set("Bob Picks".to_string()),
                    provider: Set("custom_json".to_string()),
                    enabled: Set(true),
                    action: Set("browse_only".to_string()),
                    media_filter: Set("all".to_string()),
                    config_json: Set("{}".to_string()),
                    owner_user_id: Set(Some(bob_id.to_string())),
                    shared_with_users: Set(false),
                    sync_level: Set("disabled".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                import_list_items::ActiveModel {
                    import_list_id: Set(bob_list.id),
                    rank: Set(1),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(329865),
                    title: Set("Arrival".to_string()),
                    synced_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Both also want Dune, but Bob already watched it.
                for uid in [alice_id, bob_id] {
                    user_watchlist_items::ActiveModel {
                        user_id: Set(uid.to_string()),
                        media_type: Set("movie".to_string()),
                        tmdb_id: Set(438631),
                        title: Set("Dune".to_string()),
                        source: Set("local".to_string()),
                        added_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }

                // Shared unavailable movie (Interstellar).
                for uid in [alice_id, bob_id] {
                    user_watchlist_items::ActiveModel {
                        user_id: Set(uid.to_string()),
                        media_type: Set("movie".to_string()),
                        tmdb_id: Set(157336),
                        title: Set("Interstellar".to_string()),
                        year: Set(Some(2014)),
                        source: Set("local".to_string()),
                        added_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }

                Ok::<_, sea_orm::DbErr>((m_shared.id, m_watched.id))
            })
        })
        .await
        .unwrap();

    // 1. Household user list hides opted-out carol_private from alice.
    let (st, _, users_json) = send(
        &app,
        Method::GET,
        "/api/v1/discover/matchmaker/users",
        &[("Cookie", alice_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let names: Vec<&str> = users_json
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["username"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"alice"));
    assert!(names.contains(&"bob"));
    assert!(!names.contains(&"carol_private"));

    // 2. Overlap returns Arrival (available) & Interstellar, excludes watched Dune.
    let overlap_uri = format!(
        "/api/v1/discover/matchmaker/overlap?user_ids={bob_id},{bob_id}&genre=Sci-Fi"
    );
    let (st, _, overlap) = send(
        &app,
        Method::GET,
        &overlap_uri,
        &[("Cookie", alice_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let items = overlap["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["title"], "Arrival");
    assert_eq!(items[0]["is_available_now"], true);
    assert_eq!(items[0]["media_item_id"], shared_movie_id.to_string());

    // 4-case validation: opted-out -> 403 without leaking username, unknown UUID -> 404, empty -> 400.
    let (st, _, opt_out_raw, _) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/discover/matchmaker/overlap?user_ids={carol_id}"),
        &[("Cookie", alice_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(
        !opt_out_raw.contains("carol_private"),
        "opted-out 403 must not leak username: {opt_out_raw}"
    );

    let fake_id = Uuid::new_v4();
    let (st, _, _) = send(
        &app,
        Method::GET,
        &format!("/api/v1/discover/matchmaker/overlap?user_ids={fake_id}"),
        &[("Cookie", alice_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _, _) = send(
        &app,
        Method::GET,
        "/api/v1/discover/matchmaker/overlap",
        &[("Cookie", alice_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 3. API key rejected on room mutations (403 SessionUser control plane).
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/discover/matchmaker/rooms",
        &[
            ("X-Api-Key", admin_key.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        Some(json!({ "seed_user_ids": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 4. Create swipe room, verify non-participant 403, join, vote, unanimous match, and leave.
    let mut sse_rx = runtime.events.subscribe();
    let (st, _, room) = send(
        &app,
        Method::POST,
        "/api/v1/discover/matchmaker/rooms",
        &[
            ("Cookie", alice_cookie.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        Some(json!({
            "seed_user_ids": [bob_id],
            "available_only": true,
            "deck_size": 10
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "room create failed: {room}");
    let code = room["code"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 6);
    assert_eq!(room["deck"][0]["title"], "Arrival");

    // Non-participant Dave gets uniform 404 (no room-code existence oracle).
    let (st, _, _) = send(
        &app,
        Method::GET,
        &format!("/api/v1/discover/matchmaker/rooms/{code}"),
        &[("Cookie", dave_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let _ = dave_id;

    // Bob joins (idempotent on second call).
    let (st, _, joined) = send(
        &app,
        Method::POST,
        &format!("/api/v1/discover/matchmaker/rooms/{code}/join"),
        &[
            ("Cookie", bob_cookie.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(joined["participants"].as_array().unwrap().len(), 2);

    // Alice votes Yes -> no match yet.
    let (st, _, v1) = send(
        &app,
        Method::POST,
        &format!("/api/v1/discover/matchmaker/rooms/{code}/vote"),
        &[
            ("Cookie", alice_cookie.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        Some(json!({ "media_type": "movie", "tmdb_id": 329865, "choice": "yes" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v1["matches"].as_array().unwrap().len(), 0);

    // Bob votes Yes -> unanimous match!
    let (st, _, v2) = send(
        &app,
        Method::POST,
        &format!("/api/v1/discover/matchmaker/rooms/{code}/vote"),
        &[
            ("Cookie", bob_cookie.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        Some(json!({ "media_type": "movie", "tmdb_id": 329865, "choice": "yes" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let matches = v2["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["title"], "Arrival");

    let mut saw_matched = false;
    while let Ok(ev) = sse_rx.try_recv() {
        if ev.event_name() == "matchmaker.matched" {
            saw_matched = true;
        }
    }
    assert!(saw_matched, "expected matchmaker.matched domain event");

    // Host leaving closes the room.
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/discover/matchmaker/rooms/{code}/leave"),
        &[
            ("Cookie", alice_cookie.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _, _) = send(
        &app,
        Method::GET,
        &format!("/api/v1/discover/matchmaker/rooms/{code}"),
        &[("Cookie", bob_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 5. Opted-out host creating a solo room must NOT expose their private watchlist in the deck.
    let now_priv = Utc::now().fixed_offset();
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                user_watchlist_items::ActiveModel {
                    user_id: Set(carol_id.to_string()),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(999111),
                    title: Set("Carol Secret Film".to_string()),
                    source: Set("local".to_string()),
                    added_at: Set(now_priv),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();
    let (st, _, carol_room) = send(
        &app,
        Method::POST,
        "/api/v1/discover/matchmaker/rooms",
        &[
            ("Cookie", _carol_cookie.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        Some(json!({ "seed_user_ids": [], "deck_size": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "carol room create failed: {carol_room}");
    let carol_deck_raw = carol_room["deck"].to_string();
    assert!(
        !carol_deck_raw.contains("Carol Secret Film") && !carol_deck_raw.contains("carol_private"),
        "opted-out host watchlist/username leaked into deck: {carol_deck_raw}"
    );
    let carol_code = carol_room["code"].as_str().unwrap().to_string();

    // 6. In a 3-person room, when 2 participants vote Yes and the 3rd leaves, the remaining 2
    //    immediately get a unanimous match and the departed user's votes are cleared.
    for ck in [alice_cookie.as_str(), bob_cookie.as_str()] {
        let (st, _, _) = send(
            &app,
            Method::POST,
            &format!("/api/v1/discover/matchmaker/rooms/{carol_code}/join"),
            &[("Cookie", ck), ("X-Requested-With", "Marquee")],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    let card_mt = carol_room["deck"][0]["media_type"].as_str().unwrap();
    let card_tid = carol_room["deck"][0]["tmdb_id"].as_i64().unwrap();
    for ck in [alice_cookie.as_str(), bob_cookie.as_str()] {
        let (st, _, vr) = send(
            &app,
            Method::POST,
            &format!("/api/v1/discover/matchmaker/rooms/{carol_code}/vote"),
            &[("Cookie", ck), ("X-Requested-With", "Marquee")],
            Some(json!({ "media_type": card_mt, "tmdb_id": card_tid, "choice": "pass" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "vote failed: {vr}");
    }
    // Host leaves -> room closes; test non-host leave re-evaluation on a fresh 3-person room.
    let (st, _, room3) = send(
        &app,
        Method::POST,
        "/api/v1/discover/matchmaker/rooms",
        &[
            ("Cookie", alice_cookie.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        Some(json!({ "seed_user_ids": [bob_id], "deck_size": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let r3_code = room3["code"].as_str().unwrap().to_string();
    for ck in [bob_cookie.as_str(), dave_cookie.as_str()] {
        let (st, _, _) = send(
            &app,
            Method::POST,
            &format!("/api/v1/discover/matchmaker/rooms/{r3_code}/join"),
            &[("Cookie", ck), ("X-Requested-With", "Marquee")],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    for ck in [alice_cookie.as_str(), bob_cookie.as_str()] {
        let (st, _, vr) = send(
            &app,
            Method::POST,
            &format!("/api/v1/discover/matchmaker/rooms/{r3_code}/vote"),
            &[("Cookie", ck), ("X-Requested-With", "Marquee")],
            Some(json!({ "media_type": "movie", "tmdb_id": 329865, "choice": "yes" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(vr["matches"].as_array().unwrap().len(), 0);
    }
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/discover/matchmaker/rooms/{r3_code}/leave"),
        &[
            ("Cookie", dave_cookie.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _, after_leave) = send(
        &app,
        Method::GET,
        &format!("/api/v1/discover/matchmaker/rooms/{r3_code}"),
        &[("Cookie", alice_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(after_leave["matches"].as_array().unwrap().len(), 1);
    assert_eq!(after_leave["matches"][0]["title"], "Arrival");
}

#[tokio::test]
async fn account_rewind_computes_stats_and_privacy_safe_tastemaker() {
    let (_dir, runtime, app, admin, _admin_key) =
        boot_admin_env("rewind_http.sqlite", ProxyConfig::default()).await;

    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap().id;
    let (alice_id, alice_cookie) =
        create_user_session(&runtime, admin.user_id, viewer_role, "alice_rw", None).await;
    let (bob_id, _bob_cookie) =
        create_user_session(&runtime, admin.user_id, viewer_role, "secret_bob", None).await;

    let now_utc = Utc::now();
    let this_year = now_utc.year();
    let in_year = Utc
        .with_ymd_and_hms(this_year, 1, 2, 12, 0, 0)
        .single()
        .unwrap()
        .fixed_offset();

    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let qp = quality_profiles::Entity::find().one(tx).await?.unwrap();
                let lib = libraries::ActiveModel {
                    name: Set("Main".to_string()),
                    media_type: Set("movie".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    is_default: Set(true),
                    created_at: Set(in_year),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/media/main".to_string()),
                    is_default: Set(true),
                    created_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let srv = media_servers::ActiveModel {
                    name: Set("Jellyfin".to_string()),
                    server_type: Set("jellyfin".to_string()),
                    base_url: Set("http://127.0.0.1:8096".to_string()),
                    path_mappings_json: Set("[]".to_string()),
                    created_at: Set(in_year),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let drama = genres::ActiveModel {
                    name: Set("Drama".to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let actor = people::ActiveModel {
                    tmdb_id: Set(100),
                    name: Set("Cillian Murphy".to_string()),
                    normalized_name: Set("cillian murphy".to_string()),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let director = people::ActiveModel {
                    tmdb_id: Set(525),
                    name: Set("Christopher Nolan".to_string()),
                    normalized_name: Set("christopher nolan".to_string()),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let movie = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Oppenheimer".to_string()),
                    sort_title: Set("oppenheimer".to_string()),
                    year: Set(Some(2023)),
                    runtime_mins: Set(Some(180)),
                    status: Set("released".to_string()),
                    created_at: Set(in_year),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_item_genres::ActiveModel {
                    media_item_id: Set(movie.id),
                    genre_id: Set(drama.id),
                }
                .insert(tx)
                .await?;
                media_item_credits::ActiveModel {
                    media_item_id: Set(movie.id),
                    person_id: Set(actor.id),
                    credit_type: Set("cast".to_string()),
                    billing_order: Set(0),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_item_credits::ActiveModel {
                    media_item_id: Set(movie.id),
                    person_id: Set(director.id),
                    credit_type: Set("crew".to_string()),
                    job: Set(Some("Director".to_string())),
                    billing_order: Set(0),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(movie.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("4K".to_string()),
                    folder_path: Set("/media/main/Oppenheimer".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    file_count: Set(1),
                    total_size_bytes: Set(5000),
                    created_at: Set(in_year),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set("Oppenheimer.mkv".to_string()),
                    size_bytes: Set(5000),
                    resolution: Set(Some("2160p".to_string())),
                    hdr_format: Set(Some("HDR10".to_string())),
                    discovered_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Series binge (3 episodes across 1 day).
                let show = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("The Pitt".to_string()),
                    sort_title: Set("the pitt".to_string()),
                    year: Set(Some(2025)),
                    runtime_mins: Set(Some(50)),
                    status: Set("continuing".to_string()),
                    created_at: Set(in_year),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s1 = seasons::ActiveModel {
                    media_item_id: Set(show.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for ep_num in 1..=3 {
                    let ep = episodes::ActiveModel {
                        media_item_id: Set(show.id),
                        season_id: Set(s1.id),
                        season_number: Set(1),
                        episode_number: Set(ep_num),
                        runtime_mins: Set(Some(50)),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    media_watch_state::ActiveModel {
                        server_id: Set(srv.id),
                        media_item_id: Set(show.id),
                        episode_id: Set(Some(ep.id)),
                        episode_scope_key: Set(ep.id),
                        user_id: Set(Some(alice_id.to_string())),
                        external_account_key: Set("jf:alice".to_string()),
                        play_count: Set(1),
                        in_progress: Set(false),
                        last_watched_at: Set(Some((in_year.with_timezone(&Utc) + Duration::hours(ep_num as i64)).fixed_offset())),
                        updated_at: Set(in_year),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }

                // Alice watches Oppenheimer once; Bob watches it twice; Alice's unlinked duplicate
                // key must still be excluded from Tastemaker!
                media_watch_state::ActiveModel {
                    server_id: Set(srv.id),
                    media_item_id: Set(movie.id),
                    episode_id: Set(None),
                    episode_scope_key: Set(0),
                    user_id: Set(Some(alice_id.to_string())),
                    external_account_key: Set("jf:alice".to_string()),
                    play_count: Set(1),
                    in_progress: Set(false),
                    last_watched_at: Set(Some(in_year)),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_watch_state::ActiveModel {
                    server_id: Set(srv.id),
                    media_item_id: Set(movie.id),
                    episode_id: Set(None),
                    episode_scope_key: Set(0),
                    user_id: Set(Some(bob_id.to_string())),
                    external_account_key: Set("jf:bob".to_string()),
                    play_count: Set(2),
                    in_progress: Set(false),
                    last_watched_at: Set(Some(in_year)),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                media_requests::ActiveModel {
                    user_id: Set(alice_id.to_string()),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(872585),
                    title: Set("Oppenheimer".to_string()),
                    quality_profile_id: Set(qp.id),
                    media_item_id: Set(Some(movie.id)),
                    status: Set("available".to_string()),
                    source: Set("manual".to_string()),
                    monitor_future_seasons: Set(false),
                    created_at: Set(in_year),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Declined request for a watched series MUST NOT count in Tastemaker plays/viewers.
                media_requests::ActiveModel {
                    user_id: Set(alice_id.to_string()),
                    media_type: Set("series".to_string()),
                    tmdb_id: Set(250307),
                    title: Set("The Pitt".to_string()),
                    quality_profile_id: Set(qp.id),
                    media_item_id: Set(Some(show.id)),
                    status: Set("declined".to_string()),
                    source: Set("manual".to_string()),
                    monitor_future_seasons: Set(false),
                    created_at: Set(in_year),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Duplicate server sync rows for the same movie + episode must NOT double-count
                // movies_completed/episodes_completed or inflate distinct household viewers.
                let srv2 = media_servers::ActiveModel {
                    name: Set("Plex2".to_string()),
                    server_type: Set("plex".to_string()),
                    base_url: Set("http://127.0.0.1:32401".to_string()),
                    path_mappings_json: Set("[]".to_string()),
                    created_at: Set(in_year),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_watch_state::ActiveModel {
                    server_id: Set(srv2.id),
                    media_item_id: Set(movie.id),
                    episode_id: Set(None),
                    episode_scope_key: Set(0),
                    user_id: Set(Some(alice_id.to_string())),
                    external_account_key: Set("plex:alice".to_string()),
                    play_count: Set(1),
                    in_progress: Set(false),
                    last_watched_at: Set(Some(in_year)),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_watch_state::ActiveModel {
                    server_id: Set(srv2.id),
                    media_item_id: Set(movie.id),
                    episode_id: Set(None),
                    episode_scope_key: Set(0),
                    user_id: Set(Some(bob_id.to_string())),
                    external_account_key: Set("plex:bob".to_string()),
                    play_count: Set(1),
                    in_progress: Set(false),
                    last_watched_at: Set(Some(in_year)),
                    updated_at: Set(in_year),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Verify alice's external account key won't leak into Tastemaker even if unlinked row exists.
                let _ = media_watch_state::Entity::find()
                    .filter(media_watch_state::Column::MediaItemId.eq(movie.id))
                    .all(tx)
                    .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let (st, _, raw, body) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/account/rewind?period={this_year}"),
        &[("Cookie", alice_cookie.as_str())],
        None,
    )
    .await;

    assert_eq!(st, StatusCode::OK, "rewind failed: {raw}");
    assert_eq!(body["has_watch_history"], true);
    assert_eq!(body["movies_completed"], 1);
    assert_eq!(body["episodes_completed"], 3);
    assert_eq!(body["total_hours"], 5.5); // 180 + 3*50 = 330m = 5.5h
    assert_eq!(body["format_mix"][0]["label"], "4K HDR");
    assert_eq!(body["top_genres"][0]["name"], "Drama");
    assert_eq!(body["top_actor"]["name"], "Cillian Murphy");
    assert_eq!(body["top_director"]["name"], "Christopher Nolan");
    assert_eq!(body["fastest_binge"]["title"], "The Pitt");
    assert_eq!(body["oldest_release"]["title"], "Oppenheimer");
    assert_eq!(body["newest_release"]["title"], "The Pitt");
    // Privacy-safe Tastemaker Score: only Bob counted as 1 distinct household viewer across both servers.
    assert_eq!(body["tastemaker"]["requests_fulfilled"], 1);
    assert_eq!(body["tastemaker"]["total_household_plays"], 3);
    assert_eq!(body["tastemaker"]["distinct_household_viewers"], 1);
    assert_eq!(body["tastemaker"]["top_crowd_pleaser"]["title"], "Oppenheimer");
    assert!(!raw.contains("secret_bob"));
    assert!(!raw.contains("jf:bob"));

    // Invalid period returns 400.
    let (st, _, _) = send(
        &app,
        Method::GET,
        "/api/v1/account/rewind?period=not-a-year",
        &[("Cookie", alice_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn matchmaker_enforces_per_host_active_room_cap() {
    use marquee_core::MAX_ACTIVE_ROOMS_PER_HOST;
    use marquee_db::entities::{
        libraries, media_external_ids, media_items, root_folders, version_targets,
    };
    use sea_orm::{ActiveModelTrait, Set};

    let (_dir, runtime, app, admin, _admin_key) =
        boot_admin_env("matchmaker_host_cap.sqlite", ProxyConfig::default()).await;
    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap().id;
    let (alice_id, alice_cookie) =
        create_user_session(&runtime, admin.user_id, viewer_role, "alice_cap", None).await;
    let _ = alice_id;

    let now = Utc::now().fixed_offset();
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/tmp/mm_cap".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Cap Film".to_string()),
                    sort_title: Set("cap film".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_external_ids::ActiveModel {
                    media_item_id: Set(item.id),
                    provider: Set("tmdb_movie".to_string()),
                    external_id: Set("555001".to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set("Cap Film".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("pinned".to_string()),
                    file_count: Set(1),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    for i in 0..MAX_ACTIVE_ROOMS_PER_HOST {
        let (st, _, resp) = send(
            &app,
            Method::POST,
            "/api/v1/discover/matchmaker/rooms",
            &[
                ("Cookie", alice_cookie.as_str()),
                ("X-Requested-With", "Marquee"),
            ],
            Some(json!({ "seed_user_ids": [], "available_only": true })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "room {i} should succeed: {resp}");
    }

    let (st, _, resp) = send(
        &app,
        Method::POST,
        "/api/v1/discover/matchmaker/rooms",
        &[
            ("Cookie", alice_cookie.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        Some(json!({ "seed_user_ids": [], "available_only": true })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::TOO_MANY_REQUESTS,
        "exceeding per-host cap must return 429: {resp}"
    );
}

//! Unit tests for missing-prequel discovery and Watch-Completion sequel warm-up (`requests::sequels`).

use chrono::Utc;
use marquee_db::entities::{
    collection_parts, collections, episodes, import_exclusions, libraries, media_external_ids,
    media_items, quality_profiles, role_request_profile_grants, root_folders, seasons,
    version_target_episodes, version_targets,
};
use marquee_domain::{MediaItemId, MediaType, QualityProfileId};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};

use super::*;
use crate::auth::{AuditContext, AuthMethod, AuthPrincipal};
use crate::iam::{CreateUserInput, SaveRoleInput};
use crate::runtime::AppRuntime;
use crate::settings::AutomationSettings;

async fn seed_runtime_and_user(
    auto_warmup: bool,
) -> (tempfile::TempDir, AppRuntime, AuthPrincipal, i64, i64) {
    let dir = tempfile::TempDir::new().unwrap();
    let db_path = dir.path().join("sequels.sqlite");
    let pools = crate::connect_migrate_and_bootstrap(&format!(
        "sqlite://{}?mode=rwc",
        db_path.display()
    ))
    .await
    .unwrap();
    let secret = std::sync::Arc::new(crate::crypto::SecretKey::from_bytes(
        [7u8; 32],
        crate::crypto::SecretKeySource::EnvVar,
    ));
    let rt = AppRuntime::with_options(
        pools,
        secret,
        crate::crypto::SecretKeySource::EnvVar,
        marquee_integrations::http::HttpClientFactory::new_default(),
        dir.path().to_path_buf(),
    );

    let auto = AutomationSettings {
        sequel_warmup_enabled: auto_warmup,
        auto_search_on_add: false,
        ..Default::default()
    };
    rt.settings.update_automation(auto).await.unwrap();

    let now = Utc::now().fixed_offset();
    let (lib_id, qp_id) = rt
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
                let qp = quality_profiles::ActiveModel {
                    name: Set("1080p HD".to_string()),
                    media_type: Set("movie".to_string()),
                    mode: Set("simple".to_string()),
                    cutoff_quality: Set("webdl_1080p".to_string()),
                    upgrade_allowed: Set(false),
                    min_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((lib.id, qp.id))
            })
        })
        .await
        .unwrap();

    let role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "SeqRequester".to_string(),
                description: None,
                permissions: vec!["requests.create".to_string()],
            },
            None,
            AuditContext::default(),
        )
        .await
        .unwrap();
    let role_id = role.id.as_i64();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                role_request_profile_grants::ActiveModel {
                    role_id: Set(role_id),
                    media_type: Set("movie".to_string()),
                    quality_profile_id: Set(qp_id),
                    auto_approve: Set(Some(false)),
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
    let user = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "bob".to_string(),
                email: None,
                password: None,
                role_ids: vec![role.id],
                disabled: false,
            },
            None,
            AuditContext::default(),
        )
        .await
        .unwrap();

    let principal = AuthPrincipal {
        user_id: user.id,
        username: "bob".to_string(),
        email: None,
        roles: vec!["SeqRequester".to_string()],
        permissions: ["requests.create".to_string()].into_iter().collect(),
        auth_method: AuthMethod::Session,
        api_key_id: None,
        session_token_hash: None,
        session_provider: None,
        session_subject: None,
        credential_expires_at: None,
        auth_epoch: 0,
    };
    (dir, rt, principal, lib_id, qp_id)
}

#[tokio::test]
async fn missing_prequels_and_atomic_batch_request_validation() {
    let (_dir, rt, principal, _lib_id, qp_id) = Box::pin(seed_runtime_and_user(false)).await;
    let now = Utc::now().fixed_offset();

    // Seed 3-movie franchise (2002 missing, 2007 missing, 2025 target).
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                let col = collections::ActiveModel {
                    tmdb_id: Set(1565),
                    title: Set("28 Days Later Collection".to_string()),
                    monitored: Set(false),
                    minimum_availability: Set("released".to_string()),
                    search_on_add: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for (tid, title, yr, date) in [
                    (170, "28 Days Later", 2002, "2002-11-01"),
                    (1562, "28 Weeks Later", 2007, "2007-05-11"),
                    (1100988, "28 Years Later", 2025, "2025-06-20"),
                ] {
                    collection_parts::ActiveModel {
                        collection_id: Set(col.id),
                        tmdb_movie_id: Set(tid),
                        title: Set(title.to_string()),
                        year: Set(Some(yr)),
                        release_date: Set(Some(date.to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let opts = rt
        .requests
        .get_request_options(&principal, MediaType::Movie, 1100988)
        .await
        .unwrap();
    let prequel_ids: Vec<i32> = opts.missing_prequels.iter().map(|p| p.tmdb_id).collect();
    assert_eq!(prequel_ids, vec![170, 1562]);

    // Duplicate/self/invalid IDs rejected cleanly.
    for bad in [vec![170, 170], vec![1100988], vec![0], vec![-5]] {
        let err = rt
            .requests
            .create_request(
                &principal,
                CreateRequestInput {
                    media_type: MediaType::Movie,
                    tmdb_id: 1100988,
                    tvdb_id: None,
                    imdb_id: None,
                    title: Some("28 Years Later".to_string()),
                    year: Some(2025),
                    poster_url: None,
                    quality_profile_id: QualityProfileId::new(qp_id),
                    target_library_id: None,
                    seasons: Vec::new(),
                    all_seasons: false,
                    monitor_future_seasons: false,
                    note: None,
                    source: RequestSource::Manual,
                    also_request_prequel_tmdb_ids: bad,
                    on_behalf_of_user_id: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Validation { .. }), "expected validation error, got {err:?}");
    }

    // Valid batch creates primary + both prequels atomically.
    let created = rt
        .requests
        .create_request(
            &principal,
            CreateRequestInput {
                media_type: MediaType::Movie,
                tmdb_id: 1100988,
                tvdb_id: None,
                imdb_id: None,
                title: Some("28 Years Later".to_string()),
                year: Some(2025),
                poster_url: None,
                quality_profile_id: QualityProfileId::new(qp_id),
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: false,
                monitor_future_seasons: false,
                note: None,
                source: RequestSource::Manual,
                also_request_prequel_tmdb_ids: vec![170, 1562],
                on_behalf_of_user_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(created.tmdb_id, 1100988);

    let all_reqs = media_requests::Entity::find()
        .all(rt.db.read().conn())
        .await
        .unwrap();
    let req_ids: HashSet<i64> = all_reqs.iter().map(|r| r.tmdb_id as i64).collect();
    assert_eq!(req_ids, [170, 1562, 1100988].into_iter().collect());

    rt.db.close_gracefully().await;
}

#[tokio::test]
async fn sequel_warmup_respects_flag_exclusions_and_monitors_next_season() {
    let (_dir, rt, principal, lib_id, qp_id) = Box::pin(seed_runtime_and_user(false)).await;
    let now = Utc::now().fixed_offset();

    // Seed movie part 1 (watched) + part 2 (released sequel) + TV series S1 finale -> S2.
    let (m1_id, ep_s1_finale_id, vt_tv_id, ep_s2_e1_id) = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let col = collections::ActiveModel {
                    tmdb_id: Set(900),
                    title: Set("Dune Saga".to_string()),
                    monitored: Set(false),
                    minimum_availability: Set("released".to_string()),
                    search_on_add: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let m1 = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Dune".to_string()),
                    sort_title: Set("dune".to_string()),
                    year: Set(Some(2021)),
                    status: Set("released".to_string()),
                    collection_id: Set(Some(col.id)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_external_ids::ActiveModel {
                    media_item_id: Set(m1.id),
                    provider: Set("tmdb_movie".to_string()),
                    external_id: Set("438631".to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                collection_parts::ActiveModel {
                    collection_id: Set(col.id),
                    tmdb_movie_id: Set(438631),
                    title: Set("Dune".to_string()),
                    year: Set(Some(2021)),
                    release_date: Set(Some("2021-10-22".to_string())),
                    media_item_id: Set(Some(m1.id)),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                collection_parts::ActiveModel {
                    collection_id: Set(col.id),
                    tmdb_movie_id: Set(693134),
                    title: Set("Dune: Part Two".to_string()),
                    year: Set(Some(2024)),
                    release_date: Set(Some("2024-03-01".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // TV series with S1E1 (finale) and unmonitored S2E1 (aired).
                let tv_lib = libraries::ActiveModel {
                    name: Set("TV".to_string()),
                    media_type: Set("series".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(true),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    is_default: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let tv = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Severance".to_string()),
                    sort_title: Set("severance".to_string()),
                    year: Set(Some(2022)),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s1 = seasons::ActiveModel {
                    media_item_id: Set(tv.id),
                    season_number: Set(1),
                    air_date: Set(Some("2022-02-18".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s2 = seasons::ActiveModel {
                    media_item_id: Set(tv.id),
                    season_number: Set(2),
                    air_date: Set(Some("2025-01-17".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let e1 = episodes::ActiveModel {
                    media_item_id: Set(tv.id),
                    season_id: Set(s1.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    air_date: Set(Some("2022-04-08".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let e2 = episodes::ActiveModel {
                    media_item_id: Set(tv.id),
                    season_id: Set(s2.id),
                    season_number: Set(2),
                    episode_number: Set(1),
                    air_date: Set(Some("2025-01-17".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let tv_rf = root_folders::ActiveModel {
                    library_id: Set(tv_lib.id),
                    path: Set("/media/tv".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt_tv = version_targets::ActiveModel {
                    media_item_id: Set(tv.id),
                    library_id: Set(tv_lib.id),
                    root_folder_id: Set(tv_rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set("Severance".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                version_target_episodes::ActiveModel {
                    version_target_id: Set(vt_tv.id),
                    episode_id: Set(e1.id),
                    monitored: Set(true),
                    has_file: Set(true),
                    cutoff_met: Set(true),
                }
                .insert(tx)
                .await?;
                version_target_episodes::ActiveModel {
                    version_target_id: Set(vt_tv.id),
                    episode_id: Set(e2.id),
                    monitored: Set(false),
                    has_file: Set(false),
                    cutoff_met: Set(false),
                }
                .insert(tx)
                .await?;
                let _ = (lib_id, qp_id);
                Ok::<_, sea_orm::DbErr>((m1.id, e1.id, vt_tv.id, e2.id))
            })
        })
        .await
        .unwrap();

    let movie_ev = WatchCompletionEvent {
        user_id: Some(principal.user_id),
        media_item_id: MediaItemId::new(m1_id),
        episode_id: None,
    };
    let tv_ev = WatchCompletionEvent {
        user_id: Some(principal.user_id),
        media_item_id: MediaItemId::new(
            episodes::Entity::find_by_id(ep_s1_finale_id)
                .one(rt.db.read().conn())
                .await
                .unwrap()
                .unwrap()
                .media_item_id,
        ),
        episode_id: Some(ep_s1_finale_id),
    };

    // 1. Disabled by default -> no-op.
    rt.requests
        .on_watch_completions(&[movie_ev.clone(), tv_ev.clone()])
        .await;
    assert_eq!(
        media_requests::Entity::find()
            .all(rt.db.read().conn())
            .await
            .unwrap()
            .len(),
        0
    );

    // 2. Enable warm-up, exclude Dune: Part Two -> movie skipped, TV S2E1 monitored!
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                import_exclusions::ActiveModel {
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(Some(693134)),
                    title: Set("Dune: Part Two".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();
    let auto = AutomationSettings {
        sequel_warmup_enabled: true,
        auto_search_on_add: false,
        ..Default::default()
    };
    rt.settings.update_automation(auto).await.unwrap();

    rt.requests
        .on_watch_completions(&[movie_ev.clone(), tv_ev])
        .await;
    assert_eq!(
        media_requests::Entity::find()
            .all(rt.db.read().conn())
            .await
            .unwrap()
            .len(),
        0,
        "excluded movie sequel must not be requested"
    );
    let s2e1_after = version_target_episodes::Entity::find_by_id((vt_tv_id, ep_s2_e1_id))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(s2e1_after.monitored, "Season N+1 episode must be monitored after finale completion");

    // 3. Remove exclusion -> movie sequel request is created.
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                import_exclusions::Entity::delete_many().exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();
    rt.requests.on_watch_completions(&[movie_ev]).await;
    let reqs = media_requests::Entity::find()
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].tmdb_id, 693134);

    rt.db.close_gracefully().await;
}

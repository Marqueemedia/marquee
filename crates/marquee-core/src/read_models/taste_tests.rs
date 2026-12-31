//! Unit tests for deterministic Personal Taste shelves (`read_models::taste`).

use chrono::Utc;
use marquee_db::DbPools;
use marquee_db::entities::{
    genres, libraries, media_external_ids, media_item_credits, media_item_genres, media_items,
    media_servers, media_watch_state, people, root_folders, user_watchlist_items, users,
    version_targets,
};
use marquee_domain::UserId;
use marquee_integrations::http::HttpClientFactory;
use sea_orm::{ActiveModelTrait, Set};
use tempfile::TempDir;

use super::*;
use crate::config_store::ConfigStore;
use crate::crypto::{SecretKey, SecretKeySource};
use crate::settings::SettingsService;

async fn seed_taste_env() -> (TempDir, DbPools, ReadModelService, AuthPrincipal, i64, i64, i64) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("taste.sqlite");
    let pools = DbPools::connect_and_migrate(&format!("sqlite://{}?mode=rwc", db_path.display()))
        .await
        .unwrap();
    let secret = std::sync::Arc::new(SecretKey::from_bytes(
        [7u8; 32],
        SecretKeySource::EnvVar,
    ));
    let config = ConfigStore::new(pools.clone(), secret);
    let settings = SettingsService::new(config, HttpClientFactory::new_default());
    let read_models = ReadModelService::new(pools.clone(), settings);
    let now = Utc::now().fixed_offset();
    let uid = UserId::new(uuid::Uuid::new_v4());

    let (lib_id, rf_id, server_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                users::ActiveModel {
                    id: Set(uid.to_string()),
                    username: Set("alice".to_string()),
                    password_hash: Set(Some("hash".to_string())),
                    disabled: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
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
                Ok::<_, sea_orm::DbErr>((lib.id, rf.id, srv.id))
            })
        })
        .await
        .unwrap();

    let principal = AuthPrincipal {
        user_id: uid,
        username: "alice".to_string(),
        email: None,
        roles: vec!["Viewer".to_string()],
        permissions: ["library.view".to_string()].into_iter().collect(),
        auth_method: crate::auth::AuthMethod::Session,
        api_key_id: None,
        session_token_hash: None,
        session_provider: None,
        session_subject: None,
        credential_expires_at: None,
        auth_epoch: 0,
    };
    (dir, pools, read_models, principal, lib_id, rf_id, server_id)
}

async fn insert_movie(
    pools: &DbPools,
    lib_id: i64,
    rf_id: i64,
    title: &str,
    tmdb_id: i32,
    imdb: f64,
    available: bool,
) -> i64 {
    let now = Utc::now().fixed_offset();
    let title = title.to_string();
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let m = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set(title.clone()),
                    sort_title: Set(title.to_lowercase()),
                    year: Set(Some(2020)),
                    status: Set("released".to_string()),
                    imdb_rating: Set(Some(imdb)),
                    tmdb_rating: Set(Some(imdb)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_external_ids::ActiveModel {
                    media_item_id: Set(m.id),
                    provider: Set("tmdb_movie".to_string()),
                    external_id: Set(tmdb_id.to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                version_targets::ActiveModel {
                    media_item_id: Set(m.id),
                    library_id: Set(lib_id),
                    root_folder_id: Set(rf_id),
                    label: Set("1080p".to_string()),
                    folder_path: Set(title),
                    monitored: Set(true),
                    file_count: Set(if available { 1 } else { 0 }),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(m.id)
            })
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn empty_watch_history_returns_no_taste_shelves() {
    let (_dir, pools, rm, principal, _, _, _) = seed_taste_env().await;
    let res = rm.personal_taste_shelves_for_actor(&principal).await.unwrap();
    assert!(!res.has_watch_history);
    assert!(res.shelves.is_empty());
    pools.close_gracefully().await;
}

#[tokio::test]
async fn more_from_director_and_unwatched_server_gems_subtract_watched_and_watchlist() {
    let (_dir, pools, rm, principal, lib_id, rf_id, server_id) = seed_taste_env().await;
    let w1 = insert_movie(&pools, lib_id, rf_id, "Inception", 27205, 8.8, true).await;
    let w2 = insert_movie(&pools, lib_id, rf_id, "Interstellar", 157336, 8.7, true).await;
    let dir_avail = insert_movie(&pools, lib_id, rf_id, "Prestige", 1124, 8.5, true).await;
    let dir_unavail = insert_movie(&pools, lib_id, rf_id, "Tenet", 577922, 7.3, false).await;
    let gem_ok = insert_movie(&pools, lib_id, rf_id, "Arrival", 329865, 7.9, true).await;
    let gem_low = insert_movie(&pools, lib_id, rf_id, "Mediocre", 99911, 6.1, true).await;
    let gem_wl = insert_movie(&pools, lib_id, rf_id, "Watchlisted Gem", 99912, 8.2, true).await;

    let now = Utc::now().fixed_offset();
    let uid = principal.user_id.to_string();
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let nolan = people::ActiveModel {
                    tmdb_id: Set(525),
                    name: Set("Christopher Nolan".to_string()),
                    normalized_name: Set("christopher nolan".to_string()),
                    known_for_department: Set(Some("Directing".to_string())),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for mid in [w1, w2, dir_avail, dir_unavail] {
                    media_item_credits::ActiveModel {
                        media_item_id: Set(mid),
                        person_id: Set(nolan.id),
                        credit_type: Set("crew".to_string()),
                        department: Set(Some("Directing".to_string())),
                        job: Set(Some("Director".to_string())),
                        billing_order: Set(0),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }
                let scifi = genres::ActiveModel {
                    name: Set("Sci-Fi".to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for mid in [w1, w2, gem_ok, gem_low, gem_wl] {
                    media_item_genres::ActiveModel {
                        media_item_id: Set(mid),
                        genre_id: Set(scifi.id),
                    }
                    .insert(tx)
                    .await?;
                }
                for mid in [w1, w2] {
                    media_watch_state::ActiveModel {
                        server_id: Set(server_id),
                        media_item_id: Set(mid),
                        episode_scope_key: Set(0),
                        user_id: Set(Some(uid.clone())),
                        external_account_key: Set("plex-alice".to_string()),
                        play_count: Set(1),
                        in_progress: Set(false),
                        last_watched_at: Set(Some(now)),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }
                user_watchlist_items::ActiveModel {
                    user_id: Set(uid),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(99912),
                    title: Set("Watchlisted Gem".to_string()),
                    source: Set("local".to_string()),
                    added_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let res = rm.personal_taste_shelves_for_actor(&principal).await.unwrap();
    assert!(res.has_watch_history);

    let dir_shelf = res
        .shelves
        .iter()
        .find(|s| s.kind == TasteShelfKind::MoreFromPerson)
        .expect("expected More From Christopher Nolan shelf");
    assert_eq!(dir_shelf.title, "More From Christopher Nolan");
    let dir_ids: Vec<i32> = dir_shelf.items.iter().map(|i| i.entry.tmdb_id).collect();
    assert_eq!(dir_ids, vec![1124, 577922], "available item must sort first, watched excluded");

    let gems = res
        .shelves
        .iter()
        .find(|s| s.kind == TasteShelfKind::UnwatchedServerGems)
        .expect("expected Unwatched Server Gems shelf");
    let gem_ids: Vec<i32> = gems.items.iter().map(|i| i.entry.tmdb_id).collect();
    assert!(gem_ids.contains(&329865));
    assert!(!gem_ids.contains(&1124), "movie without matching watched genre is excluded from gems");
    assert!(!gem_ids.contains(&27205), "watched must be excluded");
    assert!(!gem_ids.contains(&99911), "IMDb < 7.3 must be excluded");
    assert!(!gem_ids.contains(&99912), "watchlisted must be excluded");

    pools.close_gracefully().await;
}

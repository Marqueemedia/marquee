//! Unit and wiremock integration tests for `ArtworkService` lifecycle, single-flight prefetch,
//! sibling-slot preservation, cache clearing, and orphan directory pruning.

use std::sync::Arc;

use marquee_db::entities::{collections, media_artwork};
use marquee_domain::{ArtworkKind, ArtworkVariant, ExternalIdProvider};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::crypto::{SecretKey, SecretKeySource};
use crate::runtime::AppRuntime;
use crate::{UpsertCollectionInput, UpsertMovieInput};
use marquee_integrations::HttpClientFactory;

// Minimal valid 1x1 baseline JPEG image bytes (pure test fixture).
const TINY_JPEG: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x01, 0x00,
    0x48, 0x00, 0x48, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x03, 0x02, 0x02, 0x03, 0x02,
    0x02, 0x03, 0x03, 0x03, 0x03, 0x04, 0x03, 0x03, 0x04, 0x05, 0x08, 0x05, 0x05, 0x04, 0x04,
    0x05, 0x0A, 0x07, 0x07, 0x06, 0x08, 0x0C, 0x0A, 0x0C, 0x0C, 0x0B, 0x0A, 0x0B, 0x0B, 0x0D,
    0x0E, 0x12, 0x10, 0x0D, 0x0E, 0x11, 0x0E, 0x0B, 0x0B, 0x10, 0x16, 0x10, 0x11, 0x13, 0x14,
    0x15, 0x15, 0x15, 0x0C, 0x0F, 0x17, 0x18, 0x16, 0x14, 0x18, 0x12, 0x14, 0x15, 0x14, 0xFF,
    0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00,
    0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x08,
    0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0x37, 0xFF, 0xD9,
];

async fn test_runtime_with_dir() -> (TempDir, Arc<AppRuntime>) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("artwork_test.sqlite");
    let url = marquee_db::pools::sqlite_url_for_path(&db_path);
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let secret = Arc::new(SecretKey::from_bytes([7u8; 32], SecretKeySource::Ephemeral));
    let rt = Arc::new(AppRuntime::with_options(
        pools,
        secret,
        SecretKeySource::Ephemeral,
        HttpClientFactory::new_default(),
        dir.path().to_path_buf(),
    ));
    rt.artwork.set_allow_local_fetch_for_tests(true);
    (dir, rt)
}

#[tokio::test]
async fn artwork_lifecycle_prefetch_preserves_siblings_clears_and_prunes_orphans() {
    assert!(std::mem::size_of::<ArtworkService>() <= 16);
    let (_dir, rt) = test_runtime_with_dir().await;
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/poster.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TINY_JPEG))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fanart.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TINY_JPEG))
        .mount(&server)
        .await;

    let poster_url = format!("{}/poster.jpg", server.uri());
    let fanart_url = format!("{}/fanart.jpg", server.uri());

    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Artwork Movie".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: Some(poster_url),
            backdrop_url: Some(fanart_url),
            runtime_mins: Some(120),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "424242".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    // Without spawning the background worker, serve_media_artwork returns None immediately.
    let miss_no_worker = rt
        .artwork
        .serve_media_artwork(movie.id.as_i64(), ArtworkKind::Poster, ArtworkVariant::W250)
        .await
        .unwrap();
    assert!(miss_no_worker.is_none());

    // Now spawn worker and trigger single-flight prefetch for Poster ONLY.
    ArtworkService::spawn_worker(rt.clone());
    let served_poster = rt
        .artwork
        .serve_media_artwork(movie.id.as_i64(), ArtworkKind::Poster, ArtworkVariant::W250)
        .await
        .unwrap()
        .expect("single-flight prefetch should cache poster");
    assert_eq!(served_poster.content_type, "image/jpeg");
    assert!(!served_poster.bytes.is_empty());

    // Sibling Fanart row MUST still exist in DB (never deleted by Poster prefetch).
    let rows = media_artwork::Entity::find()
        .filter(media_artwork::Column::MediaItemId.eq(movie.id.as_i64()))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "poster prefetch must preserve sibling fanart row");
    assert!(rows.iter().any(|r| r.kind == "poster" && r.state == "cached"));
    assert!(
        rows.iter()
            .any(|r| r.kind == "fanart" && (r.state == "pending" || r.state == "cached")),
        "sibling fanart row must remain pending or be cached by background drain: {rows:?}"
    );

    // Clear cache resets rows to pending and removes files from disk.
    let cleared = rt.artwork.clear_cache().await.unwrap();
    assert!(cleared >= 2);
    let stats_after_clear = rt.artwork.stats().await.unwrap();
    assert_eq!(stats_after_clear.cached_items, 0);

    // TOCTOU safety: directory IDs above max_snapshot_id (999999) must NOT be deleted.
    let future_id_dir = rt.artwork.cache_dir().join("media").join("999999");
    std::fs::create_dir_all(&future_id_dir).unwrap();
    let pruned_future = rt.artwork.prune_orphans(&CancellationToken::new()).await.unwrap();
    assert_eq!(pruned_future, 0, "TOCTOU guard must skip IDs above max_snapshot_id");
    assert!(future_id_dir.exists());

    // Real orphan (ID below max_snapshot_id and mtime before snapshot_started_at) IS pruned.
    let keeper = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Keeper Movie".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(90),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "424243".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    assert!(keeper.id.as_i64() > movie.id.as_i64());
    let deleted_id = movie.id.as_i64();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                marquee_db::entities::media_items::Entity::delete_by_id(deleted_id)
                    .exec(tx)
                    .await
            })
        })
        .await
        .unwrap();
    let orphan_dir = rt.artwork.cache_dir().join("media").join(deleted_id.to_string());
    std::fs::create_dir_all(&orphan_dir).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    let pruned = rt.artwork.prune_orphans(&CancellationToken::new()).await.unwrap();
    assert_eq!(pruned, 1);
    assert!(!orphan_dir.exists());
    assert!(future_id_dir.exists());

    // Collection artwork caching works identically.
    let col = rt
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 999_111,
            title: "Artwork Trilogy".to_string(),
            overview: None,
            poster_url: Some(format!("{}/poster.jpg", server.uri())),
            backdrop_url: None,
            parts: vec![],
        })
        .await
        .unwrap();
    let served_col = rt
        .artwork
        .serve_collection_artwork(col.summary.id.as_i64(), ArtworkKind::Poster, ArtworkVariant::W500)
        .await
        .unwrap()
        .expect("collection poster cached");
    assert!(!served_col.bytes.is_empty());

    let col_count = collections::Entity::find().all(rt.db.read().conn()).await.unwrap().len();
    assert_eq!(col_count, 1);

    rt.shutdown_gracefully(std::time::Duration::from_secs(2)).await;
}


#[tokio::test]
async fn banner_clearlogo_extra_sync_and_proxy_hmac_security() {
    let (_dir, rt) = test_runtime_with_dir().await;
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/banner.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TINY_JPEG))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/clearlogo.png"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TINY_JPEG))
        .mount(&server)
        .await;

    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Extra Artwork Movie".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "434343".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    let banner_url = format!("{}/banner.jpg", server.uri());
    let logo_url = format!("{}/clearlogo.png", server.uri());
    let now = Utc::now().fixed_offset();
    let mid = movie.id.as_i64();

    // Insert banner + clearlogo; non-rematch None preserves them; rematch None clears them.
    rt.db
        .write_tx_retry(|tx| {
            let banner_url = banner_url.clone();
            let logo_url = logo_url.clone();
            Box::pin(async move {
                sync_media_item_extra_artwork_in_tx(
                    tx,
                    mid,
                    Some(&banner_url),
                    Some(&logo_url),
                    false,
                    now,
                )
                .await
            })
        })
        .await
        .unwrap();
    rt.db
        .write_tx_retry(|tx| {
            Box::pin(async move {
                sync_media_item_extra_artwork_in_tx(tx, mid, None, None, false, now).await
            })
        })
        .await
        .unwrap();

    let revs = load_media_artwork_revs_conn(rt.db.read().conn(), &[mid])
        .await
        .unwrap();
    let entry = revs.get(&mid).expect("banner & clearlogo rows preserved");
    assert_eq!(entry.banner_url.as_deref(), Some(banner_url.as_str()));
    assert_eq!(entry.clearlogo_url.as_deref(), Some(logo_url.as_str()));

    ArtworkService::spawn_worker(rt.clone());
    let banner = rt
        .artwork
        .serve_media_artwork(mid, ArtworkKind::Banner, ArtworkVariant::H70)
        .await
        .unwrap()
        .expect("banner-70 cached");
    assert_eq!(banner.content_type, "image/jpeg");
    assert!(banner.bytes.starts_with(&[0xFF, 0xD8]));

    let logo = rt
        .artwork
        .serve_media_artwork(mid, ArtworkKind::Clearlogo, ArtworkVariant::Full)
        .await
        .unwrap()
        .expect("clearlogo png cached");
    assert_eq!(logo.content_type, "image/png");
    assert!(logo.bytes.starts_with(b"\x89PNG"));

    // Rematch with clear_missing = true deletes both extra artwork rows.
    rt.db
        .write_tx_retry(|tx| {
            Box::pin(async move {
                sync_media_item_extra_artwork_in_tx(tx, mid, None, None, true, now).await
            })
        })
        .await
        .unwrap();
    let remaining = media_artwork::Entity::find()
        .filter(media_artwork::Column::MediaItemId.eq(mid))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(remaining.is_empty(), "rematch must clear missing extra artwork");

    // Proxy HMAC signing, allowlist enforcement, tampering, filename binding & key rotation.
    let old_key = SecretKey::from_bytes([0x11; 32], SecretKeySource::Ephemeral);
    let new_key = SecretKey::from_bytes([0x22; 32], SecretKeySource::Ephemeral);
    let rotating = new_key.clone().with_previous(old_key.clone());

    let tmdb_url = "https://image.tmdb.org/t/p/w500/abc123.jpg";
    let tvdb_url = "https://artworks.thetvdb.com/banners/posters/123.jpg";
    let token = proxy::sign_proxy_token(&old_key, tmdb_url, "poster.jpg").expect("sign tmdb");
    assert_eq!(token, token.to_ascii_lowercase(), "token must be lowercase hex");
    assert_eq!(
        proxy::verify_proxy_token(&old_key, &token, "POSTER.JPG").as_deref(),
        Some(tmdb_url)
    );
    assert!(proxy::verify_proxy_token(&old_key, &token, "fanart.jpg").is_none());
    let mut tampered = token.clone();
    tampered.replace_range(0..1, if tampered.starts_with('0') { "1" } else { "0" });
    assert!(proxy::verify_proxy_token(&old_key, &tampered, "poster.jpg").is_none());
    assert!(proxy::verify_proxy_token(&new_key, &token, "poster.jpg").is_none());
    assert_eq!(
        proxy::verify_proxy_token(&rotating, &token, "poster.jpg").as_deref(),
        Some(tmdb_url)
    );
    // v2 token format includes expiry bucket and rejects expired timestamps.
    assert_eq!(token.split('-').count(), 3, "v2 proxy token must have 3 segments");
    let expired_token =
        proxy::sign_proxy_token_with_exp(&old_key, tmdb_url, "poster.jpg", 1_700_000_000)
            .expect("sign expired");
    assert!(proxy::verify_proxy_token_at(&old_key, &expired_token, "poster.jpg", 1_700_000_000).is_none());
    assert_eq!(
        proxy::verify_proxy_token_at(&old_key, &expired_token, "poster.jpg", 1_699_999_999).as_deref(),
        Some(tmdb_url)
    );
    assert!(proxy::sign_proxy_token(&old_key, tvdb_url, "poster.jpg").is_some());
    assert!(
        proxy::sign_proxy_token(&old_key, "https://evil.example.com/p.jpg", "poster.jpg").is_none()
    );
    assert!(
        proxy::sign_proxy_token(&old_key, "https://image.tmdb.org/t/p/../secret.jpg", "poster.jpg")
            .is_none()
    );
    assert!(
        proxy::sign_proxy_token(&old_key, "https://image.tmdb.org/t/p/w500/a.jpg?x=1", "poster.jpg")
            .is_none()
    );

    rt.shutdown_gracefully(std::time::Duration::from_secs(2)).await;
}


#[tokio::test]
async fn sidecar_artwork_export_movies_standalone_series_permissions_and_safety() {
    use marquee_domain::naming::MediaManagementConfig;
    use marquee_domain::{
        EpisodeOrdering, MediaType, MinimumAvailability, MonitorNewItems, MonitorPreset,
        ScanLabelMode, ScanProfileMode, SeriesType, SourceKind,
    };

    use crate::{
        CreateLibraryInput, CreateVersionTargetInput, ImportFileRequest, ImportMode,
        UpsertSeasonInput, UpsertSeriesInput,
    };

    let (dir, rt) = test_runtime_with_dir().await;
    let media_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    for path_name in [
        "/poster.jpg",
        "/fanart.jpg",
        "/banner.jpg",
        "/clearlogo.png",
        "/s0.jpg",
        "/s1.jpg",
    ] {
        Mock::given(method("GET"))
            .and(path(path_name))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TINY_JPEG))
            .mount(&server)
            .await;
    }

    let movies_root = media_dir.path().join("movies");
    let tv_root = media_dir.path().join("tv");
    let downloads_dir = media_dir.path().join("downloads");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();
    std::fs::create_dir_all(&downloads_dir).unwrap();

    let movie_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Sidecar".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Sidecar".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let movie_rf_id = movie_lib.root_folders[0].id;
    let tv_rf_id = tv_lib.root_folders[0].id;

    // 1. Dedicated movie folder: export on process_artwork_row + permissions + overwrite + symlink safety.
    let movie_folder = movies_root.join("Sidecar Movie (2025)");
    std::fs::create_dir_all(&movie_folder).unwrap();
    let poster_url = format!("{}/poster.jpg", server.uri());
    let fanart_url = format!("{}/fanart.jpg", server.uri());
    let banner_url = format!("{}/banner.jpg", server.uri());
    let logo_url = format!("{}/clearlogo.png", server.uri());
    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Sidecar Movie".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: Some(poster_url.clone()),
            backdrop_url: Some(fanart_url.clone()),
            runtime_mins: Some(110),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "555001".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let mid = movie.id.as_i64();
    let now = Utc::now().fixed_offset();
    rt.db
        .write_tx_retry(|tx| {
            let banner_url = banner_url.clone();
            let logo_url = logo_url.clone();
            Box::pin(async move {
                sync_media_item_extra_artwork_in_tx(
                    tx,
                    mid,
                    Some(&banner_url),
                    Some(&logo_url),
                    false,
                    now,
                )
                .await
            })
        })
        .await
        .unwrap();
    let movie_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: movie_lib.id,
            root_folder_id: movie_rf_id,
            label: "Default".to_string(),
            folder_path: "Sidecar Movie (2025)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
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

    // Enable sidecars + chmod_file=640 + overwrite=false.
    let mut cfg = MediaManagementConfig::preset_trash();
    cfg.metadata_artwork_enabled = true;
    cfg.metadata_artwork_movies = true;
    cfg.metadata_artwork_series = true;
    cfg.metadata_artwork_seasons = true;
    cfg.metadata_artwork_overwrite = false;
    cfg.set_permissions = true;
    cfg.chmod_file = "640".to_string();
    cfg.use_ffprobe = false;
    cfg.minimum_free_space_mb = 0;
    cfg.read_only_mode = false;
    rt.importer.update_media_management_config(cfg.clone()).await.unwrap();

    // Drive process_artwork_row directly (avoiding background drain races while toggling config).
    let movie_art_rows = media_artwork::Entity::find()
        .filter(media_artwork::Column::MediaItemId.eq(mid))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    let poster_row = movie_art_rows
        .iter()
        .find(|r| r.kind == "poster")
        .cloned()
        .expect("poster media_artwork row");

    let cancel = CancellationToken::new();
    // Read-only mode must block all sidecar writes while still allowing local cache fill.
    let mut ro_cfg = cfg.clone();
    ro_cfg.read_only_mode = true;
    rt.importer.update_media_management_config(ro_cfg).await.unwrap();
    assert_eq!(
        rt.artwork.process_artwork_row(poster_row, &cancel, true).await.unwrap(),
        sync::ProcessRowOutcome::Cached
    );
    assert!(!movie_folder.join("poster.jpg").exists(), "read_only_mode must block sidecar write");

    // Re-enable writes; process remaining artwork rows so process_artwork_row exports sidecars.
    rt.importer.update_media_management_config(cfg.clone()).await.unwrap();
    for kind in ["fanart", "banner", "clearlogo"] {
        let row = movie_art_rows
            .iter()
            .find(|r| r.kind == kind)
            .cloned()
            .expect("extra movie media_artwork row");
        assert_eq!(
            rt.artwork.process_artwork_row(row, &cancel, true).await.unwrap(),
            sync::ProcessRowOutcome::Cached
        );
    }
    assert!(movie_folder.join("fanart.jpg").exists());
    assert!(movie_folder.join("banner.jpg").exists());
    let logo_bytes = std::fs::read(movie_folder.join("clearlogo.png")).unwrap();
    assert!(logo_bytes.starts_with(b"\x89PNG"));
    assert!(std::fs::read(movie_folder.join("fanart.jpg")).unwrap().starts_with(&[0xFF, 0xD8]));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(movie_folder.join("fanart.jpg"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o640);
    }

    // overwrite = false preserves user-custom poster.jpg.
    let custom_poster = b"custom-user-poster";
    std::fs::write(movie_folder.join("poster.jpg"), custom_poster).unwrap();
    rt.artwork
        .export_import_sidecars(
            &cfg,
            mid,
            "movie",
            &movies_root,
            "Sidecar Movie (2025)",
            None,
        )
        .await;
    assert_eq!(std::fs::read(movie_folder.join("poster.jpg")).unwrap(), custom_poster);

    // overwrite = true replaces changed bytes and skips identical bytes cleanly.
    let mut overwrite_cfg = cfg.clone();
    overwrite_cfg.metadata_artwork_overwrite = true;
    rt.importer
        .update_media_management_config(overwrite_cfg.clone())
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let s1 = rt.artwork.export_all_cached_sidecars(&cancel).await.unwrap();
    assert_eq!(s1.written, 1, "only custom poster.jpg should be rewritten");
    assert!(std::fs::read(movie_folder.join("poster.jpg")).unwrap().starts_with(&[0xFF, 0xD8]));
    let s2 = rt.artwork.export_all_cached_sidecars(&cancel).await.unwrap();
    assert_eq!(s2.written, 0, "identical bytes must be skipped as unchanged");

    // Symlink destination must be refused without overwriting link target.
    #[cfg(unix)]
    {
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"do-not-touch").unwrap();
        let sym_dest = movie_folder.join("poster.jpg");
        std::fs::remove_file(&sym_dest).unwrap();
        std::os::unix::fs::symlink(&victim, &sym_dest).unwrap();
        let s3 = rt.artwork.export_all_cached_sidecars(&cancel).await.unwrap();
        assert!(s3.failed >= 1, "symlink sidecar destination must fail validation");
        assert_eq!(std::fs::read(&victim).unwrap(), b"do-not-touch");
        std::fs::remove_file(&sym_dest).unwrap();
    }

    // 2. Standalone movie directly in root folder: stem-prefixed sidecars, NEVER bare poster.jpg in root.
    let standalone_movie_file = movies_root.join("SoloFilm.2025.mkv");
    std::fs::write(&standalone_movie_file, b"video").unwrap();
    rt.artwork
        .export_import_sidecars(
            &overwrite_cfg,
            mid,
            "movie",
            &movies_root,
            "SoloFilm.2025.mkv",
            Some(&standalone_movie_file),
        )
        .await;
    assert!(movies_root.join("SoloFilm.2025-poster.jpg").exists());
    assert!(movies_root.join("SoloFilm.2025-fanart.jpg").exists());
    assert!(movies_root.join("SoloFilm.2025-clearlogo.png").exists());
    assert!(!movies_root.join("poster.jpg").exists(), "never write bare poster.jpg in library root");

    // 3. End-to-end ImportService::import_file writes sidecars alongside the imported movie file.
    let _ = std::fs::remove_file(movie_folder.join("poster.jpg"));
    let src_video = downloads_dir.join("Sidecar.Movie.2025.1080p.WEB-DL.mkv");
    std::fs::write(&src_video, b"fake-video-content").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src_video,
            version_target_id: movie_target.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Sidecar.Movie.2025.1080p.WEB-DL".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert!(movie_folder.join("poster.jpg").exists(), "import_file must export poster.jpg");
    assert!(movie_folder.join("fanart.jpg").exists(), "import_file must export fanart.jpg");

    // 4. TV series + seasons export (bulk backfill) & skip missing target folders silently.
    let show_dir = tv_root.join("Sidecar Show (2024)");
    std::fs::create_dir_all(&show_dir).unwrap();
    let series = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Sidecar Show".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: Some(poster_url.clone()),
            backdrop_url: Some(fanart_url.clone()),
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "777001".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let sid = series.id.as_i64();
    rt.db
        .write_tx_retry(|tx| {
            let banner_url = banner_url.clone();
            let logo_url = logo_url.clone();
            Box::pin(async move {
                sync_media_item_extra_artwork_in_tx(
                    tx,
                    sid,
                    Some(&banner_url),
                    Some(&logo_url),
                    false,
                    now,
                )
                .await
            })
        })
        .await
        .unwrap();
    rt.catalog
        .sync_seasons_and_episodes(
            series.id,
            vec![
                UpsertSeasonInput {
                    season_number: 0,
                    name: Some("Specials".to_string()),
                    overview: None,
                    poster_url: Some(format!("{}/s0.jpg", server.uri())),
                    air_date: None,
                    episodes: vec![],
                },
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".to_string()),
                    overview: None,
                    poster_url: Some(format!("{}/s1.jpg", server.uri())),
                    air_date: None,
                    episodes: vec![],
                },
            ],
            None,
        )
        .await
        .unwrap();
    rt.targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series.id,
            library_id: tv_lib.id,
            root_folder_id: tv_rf_id,
            label: "Default".to_string(),
            folder_path: "Sidecar Show (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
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
    let missing_folder = tv_root.join("Does Not Exist Yet (2024)");
    rt.targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series.id,
            library_id: tv_lib.id,
            root_folder_id: tv_rf_id,
            label: "4K".to_string(),
            folder_path: "Does Not Exist Yet (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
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

    // Cache series + season artwork rows with sidecars disabled, then bulk-backfill.
    rt.importer.update_media_management_config(MediaManagementConfig {
        metadata_artwork_enabled: false,
        ..overwrite_cfg.clone()
    }).await.unwrap();
    let tv_media_rows = media_artwork::Entity::find()
        .filter(media_artwork::Column::MediaItemId.eq(sid))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(tv_media_rows.len(), 4);
    for row in tv_media_rows {
        assert_eq!(
            rt.artwork.process_artwork_row(row, &cancel, true).await.unwrap(),
            sync::ProcessRowOutcome::Cached
        );
    }
    let season_ids: Vec<i64> = seasons::Entity::find()
        .filter(seasons::Column::MediaItemId.eq(sid))
        .all(rt.db.read().conn())
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    let tv_season_rows = media_artwork::Entity::find()
        .filter(media_artwork::Column::SeasonId.is_in(season_ids))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(tv_season_rows.len(), 2);
    for row in tv_season_rows {
        assert_eq!(
            rt.artwork.process_artwork_row(row, &cancel, true).await.unwrap(),
            sync::ProcessRowOutcome::Cached
        );
    }
    assert!(!show_dir.join("season01-poster.jpg").exists());

    rt.importer.update_media_management_config(overwrite_cfg).await.unwrap();
    let tv_backfill = rt.artwork.export_all_cached_sidecars(&cancel).await.unwrap();
    assert!(tv_backfill.written >= 6);
    assert!(show_dir.join("poster.jpg").exists());
    assert!(show_dir.join("fanart.jpg").exists());
    assert!(show_dir.join("banner.jpg").exists());
    assert!(show_dir.join("clearlogo.png").exists());
    assert!(show_dir.join("season-specials-poster.jpg").exists());
    assert!(show_dir.join("season01-poster.jpg").exists());
    assert!(!missing_folder.exists(), "bulk sidecar export must never create missing folders");

    rt.shutdown_gracefully(std::time::Duration::from_secs(2)).await;
}


#[tokio::test]
async fn public_only_blocks_loopback_and_eviction_backoff_backfill_requeue_work() {
    use marquee_integrations::{ArtworkFetchPolicy, fetch_and_process_artwork_with_policy};
    use sea_orm::{ActiveModelTrait, Set};

    let (_dir, rt) = test_runtime_with_dir().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/poster.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TINY_JPEG))
        .mount(&server)
        .await;
    let poster_url = format!("{}/poster.jpg", server.uri());

    // 1. ArtworkFetchPolicy::PublicOnly must reject loopback URLs.
    let res = fetch_and_process_artwork_with_policy(
        &rt.http_factory,
        &rt.http_resilience,
        &rt.artwork.inner.decode_semaphore,
        &poster_url,
        ArtworkKind::Poster,
        ArtworkFetchPolicy::PublicOnly,
        &CancellationToken::new(),
    )
    .await;
    assert!(res.is_err(), "PublicOnly must block loopback artwork URL");

    // 2. Backfill missing rows when media_artwork slot is removed.
    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Eviction Backfill Film".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: Some(poster_url.clone()),
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "888001".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let mid = movie.id.as_i64();
    let cancel = CancellationToken::new();

    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                media_artwork::Entity::delete_many()
                    .filter(media_artwork::Column::MediaItemId.eq(mid))
                    .exec(tx)
                    .await
            })
        })
        .await
        .unwrap();
    let backfilled = rt.artwork.backfill_missing_rows(false, &cancel).await.unwrap();
    assert_eq!(backfilled, 1, "backfill should recreate missing poster slot");

    let row = media_artwork::Entity::find()
        .filter(media_artwork::Column::MediaItemId.eq(mid))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("backfilled poster row");
    assert_eq!(
        rt.artwork.process_artwork_row(row.clone(), &cancel, true).await.unwrap(),
        sync::ProcessRowOutcome::Cached
    );

    // 3. requeue_missing_files flips cached rows whose Full file vanished back to pending.
    let full_path = rt.artwork.cache_dir().join(storage::media_variant_rel(
        mid,
        ArtworkKind::Poster,
        ArtworkVariant::Full,
    ));
    assert!(full_path.exists());
    std::fs::remove_file(&full_path).unwrap();
    let requeued = rt.artwork.requeue_missing_files(&cancel).await.unwrap();
    assert_eq!(requeued, 1);
    let after_requeue = media_artwork::Entity::find_by_id(row.id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_requeue.state, "pending");

    // Re-cache, inflate bytes above 1 MiB, and verify enforce_soft_max_mb transitions to 'evicted'.
    assert_eq!(
        rt.artwork.process_artwork_row(after_requeue, &cancel, true).await.unwrap(),
        sync::ProcessRowOutcome::Cached
    );
    let cached_row = media_artwork::Entity::find_by_id(row.id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                let mut inflated: media_artwork::ActiveModel = cached_row.into();
                inflated.byte_size = Set(2 * 1024 * 1024);
                inflated.update(tx).await
            })
        })
        .await
        .unwrap();

    let evicted = rt.artwork.enforce_soft_max_mb(1, &cancel).await.unwrap();
    assert_eq!(evicted, 1);
    let evicted_row = media_artwork::Entity::find_by_id(row.id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evicted_row.state, "evicted");

    // On-demand serve_media_artwork re-hydrates 'evicted' rows when worker is running.
    ArtworkService::spawn_worker(rt.clone());
    let rehydrated = rt
        .artwork
        .serve_media_artwork(mid, ArtworkKind::Poster, ArtworkVariant::W250)
        .await
        .unwrap()
        .expect("evicted artwork must re-hydrate on demand");
    assert_eq!(rehydrated.content_type, "image/jpeg");

    // 4. serve_media_artwork respects failed + future next_retry_at backoff.
    let failed_row = media_artwork::Entity::find_by_id(row.id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                let mut failed_am: media_artwork::ActiveModel = failed_row.into();
                failed_am.state = Set("failed".to_string());
                failed_am.next_retry_at =
                    Set(Some((Utc::now() + chrono::Duration::hours(2)).fixed_offset()));
                failed_am.update(tx).await
            })
        })
        .await
        .unwrap();
    let backoff_res = rt
        .artwork
        .serve_media_artwork(mid, ArtworkKind::Poster, ArtworkVariant::W250)
        .await
        .unwrap();
    assert!(backoff_res.is_none(), "serve_media_artwork must honor failed backoff");

    // 5. export_import_sidecars ignores stale disk files when DB state != 'cached'.
    let media_dir = TempDir::new().unwrap();
    let movie_folder = media_dir.path().join("Stale Sidecar (2025)");
    std::fs::create_dir_all(&movie_folder).unwrap();
    let mut cfg = marquee_domain::naming::MediaManagementConfig::preset_trash();
    cfg.metadata_artwork_enabled = true;
    cfg.metadata_artwork_movies = true;
    cfg.metadata_artwork_overwrite = true;
    cfg.read_only_mode = false;
    rt.artwork
        .export_import_sidecars(&cfg, mid, "movie", media_dir.path(), "Stale Sidecar (2025)", None)
        .await;
    assert!(
        !movie_folder.join("poster.jpg").exists(),
        "stale non-cached DB row must not export sidecar"
    );

    // 6. Proxy cache invalidates on clear_cache and disables when artwork_cache_enabled = false.
    let tmdb_url = "https://image.tmdb.org/t/p/w500/cache_invalidation.jpg";
    let token = proxy::sign_proxy_token(&rt.secret_key, tmdb_url, "poster.jpg").unwrap();
    let cache_key = format!("{tmdb_url}:jpg");
    rt.artwork
        .inner
        .proxy_cache
        .insert(
            cache_key.clone(),
            Arc::new(ServedArtwork {
                bytes: TINY_JPEG.to_vec(),
                content_type: "image/jpeg",
                etag: "\"proxy-test\"".to_string(),
                content_hash: "001122334455".to_string(),
                updated_at: Utc::now(),
            }),
        )
        .await;
    assert!(
        rt.artwork
            .serve_proxy_artwork(&token, "poster.jpg", "user:1")
            .await
            .unwrap()
            .is_some()
    );

    // clear_cache must invalidate proxy_cache.
    rt.artwork.clear_cache().await.unwrap();
    assert!(rt.artwork.inner.proxy_cache.get(&cache_key).await.is_none());

    // Disabled artwork_cache_enabled must disable proxy serving even on warm cache.
    rt.artwork
        .inner
        .proxy_cache
        .insert(
            cache_key,
            Arc::new(ServedArtwork {
                bytes: TINY_JPEG.to_vec(),
                content_type: "image/jpeg",
                etag: "\"proxy-test\"".to_string(),
                content_hash: "001122334455".to_string(),
                updated_at: Utc::now(),
            }),
        )
        .await;
    let mut meta = rt.settings.get_metadata().await.unwrap().settings;
    meta.artwork_cache_enabled = false;
    rt.settings
        .update_metadata(crate::settings::UpdateMetadataSettingsInput {
            settings: meta,
            tmdb_api_key: None,
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .unwrap();
    assert!(
        rt.artwork
            .serve_proxy_artwork(&token, "poster.jpg", "user:1")
            .await
            .unwrap()
            .is_none(),
        "proxy serve must return None when artwork_cache_enabled is false"
    );

    rt.shutdown_gracefully(std::time::Duration::from_secs(2)).await;
}

#[tokio::test]
async fn sidecar_clamps_long_standalone_stem_and_rejects_symlink_root() {
    let (dir, rt) = test_runtime_with_dir().await;
    let media_root = dir.path().join("movies");
    std::fs::create_dir_all(&media_root).unwrap();
    let long_stem = "A".repeat(250);
    let movie_file = media_root.join(format!("{long_stem}.mkv"));
    std::fs::write(&movie_file, b"video").unwrap();

    // Seed a cached poster variant under media_cover/media/1/poster.jpg.
    let rel = storage::media_variant_rel(1, ArtworkKind::Poster, ArtworkVariant::Full);
    storage::write_variants_atomic(
        rt.artwork.cache_dir(),
        &storage::owner_rel_dir_for_media(1),
        ArtworkKind::Poster,
        &[marquee_integrations::ProcessedArtworkVariant {
            variant: ArtworkVariant::Full,
            bytes: TINY_JPEG.to_vec(),
        }],
    )
    .unwrap();

    let opts = sidecar::OwnedSidecarPerms::from_config(
        &marquee_domain::naming::MediaManagementConfig {
            metadata_artwork_enabled: true,
            metadata_artwork_movies: true,
            metadata_artwork_overwrite: true,
            ..Default::default()
        },
    );
    let items = vec![sidecar::SidecarItem {
        cache_rel: rel.clone(),
        slot: sidecar::SidecarSlot::Media(ArtworkKind::Poster),
    }];
    let summary = sidecar::export_items_into_target(
        rt.artwork.cache_dir(),
        &media_root,
        &format!("{long_stem}.mkv"),
        Some(&movie_file),
        &items,
        &opts,
    );
    assert_eq!(summary.written, 1, "clamped standalone sidecar must succeed without ENAMETOOLONG");
    assert_eq!(summary.failed, 0);
    // Verify emitted filename length is <= 255 bytes.
    let poster_files: Vec<_> = std::fs::read_dir(&media_root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with("-poster.jpg"))
        .collect();
    assert_eq!(poster_files.len(), 1);
    assert!(
        poster_files[0].len() <= 255,
        "standalone sidecar filename len {} exceeds NAME_MAX 255",
        poster_files[0].len()
    );

    // M3: symlinked root_path must be rejected.
    #[cfg(unix)]
    {
        let symlink_root = dir.path().join("movies-link");
        std::os::unix::fs::symlink(&media_root, &symlink_root).unwrap();
        let sym_dest = symlink_root.join("poster.jpg");
        let err = sidecar::write_sidecar_artwork_atomic(
            rt.artwork.cache_dir(),
            &rel,
            &symlink_root,
            &sym_dest,
            &opts,
        )
        .expect_err("symlinked root_path must be rejected");
        assert!(err.to_string().contains("symlink"), "{err}");
    }

    rt.shutdown_gracefully(std::time::Duration::from_secs(2)).await;
}

#[tokio::test]
async fn requeue_detects_missing_resized_variant_skips_evicted_and_eviction_checks_hash() {
    use sea_orm::{ActiveModelTrait, Set};
    let (_dir, rt) = test_runtime_with_dir().await;
    let movie = rt
        .catalog
        .upsert_movie(crate::catalog::UpsertMovieInput {
            title: "Wave 12B2 Film".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: Some("https://img.example/poster1.jpg".to_string()),
            backdrop_url: Some("https://img.example/fanart1.jpg".to_string()),
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(marquee_domain::ExternalIdProvider::TmdbMovie, "881202".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    // Seed Full + W500 + W250 on disk for Poster, and mark row cached.
    let dir_rel = storage::owner_rel_dir_for_media(movie.id.as_i64());
    storage::write_variants_atomic(
        rt.artwork.cache_dir(),
        &dir_rel,
        ArtworkKind::Poster,
        &ArtworkVariant::variants_for_kind(ArtworkKind::Poster)
            .iter()
            .map(|&variant| marquee_integrations::ProcessedArtworkVariant {
                variant,
                bytes: TINY_JPEG.to_vec(),
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();

    let now = Utc::now().fixed_offset();
    let (poster_row_id, fanart_row_id) = rt
        .db
        .write_tx_retry(|tx| {
            let mid = movie.id.as_i64();
            Box::pin(async move {
                let p = media_artwork::Entity::find()
                    .filter(media_artwork::Column::MediaItemId.eq(mid))
                    .filter(media_artwork::Column::Kind.eq("poster"))
                    .one(tx)
                    .await?
                    .expect("poster slot");
                let f = media_artwork::Entity::find()
                    .filter(media_artwork::Column::MediaItemId.eq(mid))
                    .filter(media_artwork::Column::Kind.eq("fanart"))
                    .one(tx)
                    .await?
                    .expect("fanart slot");
                let pid = p.id;
                let fid = f.id;
                let mut pa: media_artwork::ActiveModel = p.into();
                pa.state = Set("cached".to_string());
                pa.content_hash = Set(Some("abc123".to_string()));
                pa.byte_size = Set(512);
                pa.cached_at = Set(Some(now));
                pa.update(tx).await?;
                let mut fa: media_artwork::ActiveModel = f.into();
                fa.state = Set("evicted".to_string());
                fa.byte_size = Set(0);
                fa.update(tx).await?;
                Ok::<_, CoreError>((pid, fid))
            })
        })
        .await
        .unwrap();

    // Verify stats() succeeds and counts cached + byte_size accurately.
    let stats = rt.artwork.stats().await.unwrap();
    assert_eq!(stats.cached_items, 1);
    assert_eq!(stats.total_bytes, 512);

    // Delete ONLY the resized W250 variant (keep Full intact).
    let w250_rel = storage::media_variant_rel(movie.id.as_i64(), ArtworkKind::Poster, ArtworkVariant::W250);
    std::fs::remove_file(rt.artwork.cache_dir().join(w250_rel)).unwrap();

    let requeued = rt
        .artwork
        .requeue_missing_files(&CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(requeued, 1, "missing resized variant must requeue cached row");

    let poster_after = media_artwork::Entity::find_by_id(poster_row_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(poster_after.state, "pending");
    assert_eq!(poster_after.byte_size, 0);
    assert_eq!(poster_after.content_hash, None);

    let fanart_after = media_artwork::Entity::find_by_id(fanart_row_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fanart_after.state, "evicted", "evicted rows must remain untouched");

    // Verify enforce_soft_max_mb transitions over-budget cached rows to 'evicted' on DB first.
    let evicted = rt
        .db
        .write_tx_retry(|tx| {
            Box::pin(async move {
                let p = media_artwork::Entity::find_by_id(poster_row_id)
                    .one(tx)
                    .await?
                    .expect("poster row");
                let mut pa: media_artwork::ActiveModel = p.into();
                pa.state = Set("cached".to_string());
                pa.content_hash = Set(Some("abc123".to_string()));
                pa.byte_size = Set(2 * 1024 * 1024);
                pa.cached_at = Set(Some(now));
                pa.update(tx).await?;
                Ok::<_, CoreError>(())
            })
        })
        .await;
    evicted.unwrap();
    let evicted_cnt = rt
        .artwork
        .enforce_soft_max_mb(1, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(evicted_cnt, 1, "over-cap cached row must be evicted");
    let poster_evicted = media_artwork::Entity::find_by_id(poster_row_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(poster_evicted.state, "evicted");
    assert_eq!(poster_evicted.byte_size, 0);

    // Verify chunked clear_cache resets rows cleanly and bumps cache_epoch twice.
    let epoch_before = rt.artwork.inner.cache_epoch.load(std::sync::atomic::Ordering::Acquire);
    let cleared = rt.artwork.clear_cache().await.unwrap();
    let epoch_after = rt.artwork.inner.cache_epoch.load(std::sync::atomic::Ordering::Acquire);
    assert_eq!(cleared, 2);
    assert!(epoch_after >= epoch_before + 2);

    rt.shutdown_gracefully(std::time::Duration::from_secs(2)).await;
}

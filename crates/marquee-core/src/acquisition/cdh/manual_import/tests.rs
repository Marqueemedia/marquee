//! Integration tests for `acquisition::cdh::manual_import`.
//!
//! Covers cross-target claim cleanup, wildcard remote path mappings, Usenet move vs torrent
//! `ImportedSeeding`, offline multi-file packs, and zero-claim moved packs.

use std::sync::Arc;

use chrono::Utc;
use marquee_db::entities::{
    active_download_claims, download_clients, episodes, libraries, media_items,
    remote_path_mappings, root_folders, seasons, tracked_downloads, version_targets,
};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{DownloadState, EpisodeId, TrackedDownloadId, VersionTargetId};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use crate::{AppRuntime, SecretKey};

#[tokio::test]
async fn manual_import_cross_target_deletes_both_original_and_requested_target_claims() {
    let dir = tempfile::TempDir::new().unwrap();
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("manual_cross_target.db").display()
    );
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));

    let mut media_cfg = MediaManagementConfig::preset_trash();
    media_cfg.use_ffprobe = false;
    rt.importer
        .update_media_management_config(media_cfg)
        .await
        .unwrap();

    let lib_root = dir.path().join("tv_lib");
    let dl_root = dir.path().join("downloads");
    std::fs::create_dir_all(&lib_root).unwrap();
    std::fs::create_dir_all(&dl_root).unwrap();
    let src_file = dl_root.join("Show.S01E01.1080p.WEB-DL.mkv");
    std::fs::write(&src_file, b"episode-video-bytes").unwrap();

    let now = Utc::now().fixed_offset();
    let lib_root_str = lib_root.to_string_lossy().to_string();
    let dl_root_str = dl_root.to_string_lossy().to_string();

    let (td_id, target_b_id, ep_id) = db
        .write_tx(|tx| {
            let lib_root_str = lib_root_str.clone();
            let dl_root_str = dl_root_str.clone();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("TV".to_string()),
                    media_type: Set("series".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(lib_root_str),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let media = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Show".to_string()),
                    sort_title: Set("show".to_string()),
                    year: Set(Some(2025)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(media.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep = episodes::ActiveModel {
                    media_item_id: Set(media.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("Pilot".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target_a = version_targets::ActiveModel {
                    media_item_id: Set(media.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set("Show (2025) [1080p]".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target_b = version_targets::ActiveModel {
                    media_item_id: Set(media.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("4K".to_string()),
                    folder_path: Set("Show (2025) [4K]".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let client = download_clients::ActiveModel {
                    name: Set("BH".to_string()),
                    client_type: Set("torrent_blackhole".to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set(dl_root_str.clone()),
                    seed_relocate_path: Set(Some(dl_root_str)),
                    priority: Set(1),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    add_paused: Set(false),
                    ignore_tls_errors: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(media.id)),
                    version_target_id: Set(Some(target_a.id)),
                    client_id: Set(Some(client.id)),
                    external_id: Set(Some("Show.S01E01.1080p.WEB-DL".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Show.S01E01.1080p.WEB-DL".to_string()),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                active_download_claims::ActiveModel {
                    claim_key: Set(format!("target:{}:ep:{}", target_a.id, ep.id)),
                    tracked_download_id: Set(td.id),
                    created_at: Set(now),
                }
                .insert(tx)
                .await?;

                Ok::<_, crate::error::CoreError>((td.id, target_b.id, ep.id))
            })
        })
        .await
        .unwrap();

    rt.acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            src_file,
            VersionTargetId::new(target_b_id),
            vec![EpisodeId::new(ep_id)],
        )
        .await
        .unwrap();

    let td_after = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_after.state, DownloadState::Imported.as_str());

    let rem_claims = active_download_claims::Entity::find()
        .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
        .all(db.read().conn())
        .await
        .unwrap();
    assert!(rem_claims.is_empty());
}

#[tokio::test]
async fn manual_import_honors_wildcard_rpm_usenet_move_and_torrent_imported_seeding() {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let dir = tempfile::TempDir::new().unwrap();
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("manual_rpm_seeding.db").display()
    );
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));

    let mut media_cfg = MediaManagementConfig::preset_trash();
    media_cfg.use_ffprobe = false;
    media_cfg.use_hardlinks = true;
    rt.importer
        .update_media_management_config(media_cfg)
        .await
        .unwrap();

    let lib_root = dir.path().join("movies_lib");
    let local_dl_root = dir.path().join("mapped_dl");
    std::fs::create_dir_all(&lib_root).unwrap();
    std::fs::create_dir_all(&local_dl_root).unwrap();

    let usenet_src = local_dl_root.join("Usenet.Movie.2025.1080p.WEB-DL.mkv");
    let torrent_src = local_dl_root.join("Torrent.Movie.2025.1080p.WEB-DL.mkv");
    std::fs::write(&usenet_src, b"usenet-video-data").unwrap();
    std::fs::write(&torrent_src, b"torrent-video-data").unwrap();

    let qbit_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "name": "Torrent.Movie.2025.1080p.WEB-DL",
                "state": "uploading",
                "size": 1000,
                "amount_left": 0,
                "progress": 1.0,
                "ratio": 0.1,
                "seeding_time": 60,
                "content_path": "/remote/dl/Torrent.Movie.2025.1080p.WEB-DL.mkv"
            }
        ])))
        .mount(&qbit_srv)
        .await;

    let now = Utc::now().fixed_offset();
    let lib_root_str = lib_root.to_string_lossy().to_string();
    let local_dl_str = local_dl_root.to_string_lossy().to_string();
    let qbit_uri = qbit_srv.uri();

    let (usenet_td_id, torrent_td_id, target_a_id, target_b_id) = db
        .write_tx(|tx| {
            let lib_root_str = lib_root_str.clone();
            let local_dl_str = local_dl_str.clone();
            let qbit_uri = qbit_uri.clone();
            Box::pin(async move {
                remote_path_mappings::ActiveModel {
                    host: Set("*".to_string()),
                    remote_path: Set("/remote/dl".to_string()),
                    local_path: Set(local_dl_str),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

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
                    path: Set(lib_root_str),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let m1 = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Usenet Movie".to_string()),
                    sort_title: Set("usenet movie".to_string()),
                    year: Set(Some(2025)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let t1 = version_targets::ActiveModel {
                    media_item_id: Set(m1.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Usenet Movie (2025)".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let m2 = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Torrent Movie".to_string()),
                    sort_title: Set("torrent movie".to_string()),
                    year: Set(Some(2025)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let t2 = version_targets::ActiveModel {
                    media_item_id: Set(m2.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Torrent Movie (2025)".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let sab_client = download_clients::ActiveModel {
                    name: Set("SAB".to_string()),
                    client_type: Set("sabnzbd".to_string()),
                    protocol: Set("usenet".to_string()),
                    base_url: Set("http://sab.local:8080".to_string()),
                    priority: Set(1),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    add_paused: Set(false),
                    ignore_tls_errors: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let qbit_client = download_clients::ActiveModel {
                    name: Set("qBit".to_string()),
                    client_type: Set("qbittorrent".to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set(qbit_uri),
                    priority: Set(2),
                    enabled: Set(true),
                    remove_completed: Set(true),
                    remove_failed: Set(false),
                    add_paused: Set(false),
                    ignore_tls_errors: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let td_usenet = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(m1.id)),
                    version_target_id: Set(Some(t1.id)),
                    client_id: Set(Some(sab_client.id)),
                    protocol: Set("usenet".to_string()),
                    release_title: Set("Usenet.Movie.2025.1080p.WEB-DL".to_string()),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let td_torrent = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(m2.id)),
                    version_target_id: Set(Some(t2.id)),
                    client_id: Set(Some(qbit_client.id)),
                    external_id: Set(Some(
                        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                    )),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Torrent.Movie.2025.1080p.WEB-DL".to_string()),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                Ok::<_, crate::error::CoreError>((td_usenet.id, td_torrent.id, t1.id, t2.id))
            })
        })
        .await
        .unwrap();

    let usenet_res = rt
        .acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(usenet_td_id),
            usenet_src.clone(),
            VersionTargetId::new(target_a_id),
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(
        usenet_res.transfer_outcome,
        crate::media_fs::TransferOutcome::Moved
    );
    assert!(!usenet_src.exists());

    let torrent_res = rt
        .acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(torrent_td_id),
            torrent_src.clone(),
            VersionTargetId::new(target_b_id),
            vec![],
        )
        .await
        .unwrap();
    assert!(torrent_src.exists());
    assert!(torrent_res.destination_path.exists());

    let td_torrent_after = tracked_downloads::Entity::find_by_id(torrent_td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        td_torrent_after.state,
        DownloadState::ImportedSeeding.as_str()
    );
}

#[tokio::test]
async fn manual_import_without_live_item_preserves_remaining_pack_claims_until_last_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("manual_pack_offline.db").display()
    );
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
    let mut media_cfg = MediaManagementConfig::preset_trash();
    media_cfg.use_ffprobe = false;
    rt.importer
        .update_media_management_config(media_cfg)
        .await
        .unwrap();

    let lib_root = dir.path().join("series_lib");
    let dl_dir = dir.path().join("dl_pack");
    std::fs::create_dir_all(&lib_root).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();
    let ep1_src = dl_dir.join("Show.S01E01.1080p.WEB-DL.mkv");
    let ep2_src = dl_dir.join("Show.S01E02.1080p.WEB-DL.mkv");
    std::fs::write(&ep1_src, b"ep1-bytes").unwrap();
    std::fs::write(&ep2_src, b"ep2-bytes").unwrap();

    rt.acquisition
        .create_remote_path_mapping(crate::SaveRemotePathMappingInput {
            host: "*".to_string(),
            remote_path: dl_dir.to_string_lossy().to_string(),
            local_path: dl_dir.to_string_lossy().to_string(),
        })
        .await
        .unwrap();

    let now = Utc::now().fixed_offset();
    let lib_root_str = lib_root.to_string_lossy().to_string();
    let (td_id, target_id, ep1_id, ep2_id) = rt
        .db
        .write_tx(|tx| {
            let lib_root_str = lib_root_str.clone();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Series".to_string()),
                    media_type: Set("series".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(lib_root_str),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let show = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Pack Show".to_string()),
                    sort_title: Set("pack show".to_string()),
                    year: Set(Some(2025)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(show.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("One".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(2),
                    title: Set(Some("Two".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(show.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Pack Show (2025)".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let client = download_clients::ActiveModel {
                    name: Set("OfflineSAB".to_string()),
                    client_type: Set("sabnzbd".to_string()),
                    protocol: Set("usenet".to_string()),
                    base_url: Set("http://127.0.0.1:1".to_string()),
                    priority: Set(1),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    add_paused: Set(false),
                    ignore_tls_errors: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(show.id)),
                    version_target_id: Set(Some(target.id)),
                    client_id: Set(Some(client.id)),
                    external_id: Set(Some("SABnzbd_nzo_offline".to_string())),
                    protocol: Set("usenet".to_string()),
                    release_title: Set("Pack.Show.S01.1080p.WEB-DL".to_string()),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for eid in [ep1.id, ep2.id] {
                    active_download_claims::ActiveModel {
                        claim_key: Set(format!("target:{}:ep:{eid}", target.id)),
                        tracked_download_id: Set(td.id),
                        created_at: Set(now),
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<_, crate::error::CoreError>((td.id, target.id, ep1.id, ep2.id))
            })
        })
        .await
        .unwrap();

    rt.acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            ep1_src,
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep1_id)],
        )
        .await
        .unwrap();
    let td_mid = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_mid.state, DownloadState::NeedsManualImport.as_str());
    let claims_mid = active_download_claims::Entity::find()
        .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
        .all(db.read().conn())
        .await
        .unwrap();
    assert_eq!(claims_mid.len(), 1);
    assert_eq!(
        claims_mid[0].claim_key,
        format!("target:{target_id}:ep:{ep2_id}")
    );

    rt.acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            ep2_src,
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep2_id)],
        )
        .await
        .unwrap();
    let td_after = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_after.state, DownloadState::Imported.as_str());
    let claims_after = active_download_claims::Entity::find()
        .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
        .all(db.read().conn())
        .await
        .unwrap();
    assert!(claims_after.is_empty());
}

#[tokio::test]
async fn manual_import_zero_claim_moved_pack_stays_needs_manual_until_last_file() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("manual_import_zero_claim_pack.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let secret = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
    let rt = crate::AppRuntime::new(db.clone(), secret);

    let mut mm_cfg = rt.importer.get_media_management_config().await.unwrap();
    mm_cfg.use_hardlinks = false;
    mm_cfg.use_ffprobe = false;
    rt.importer
        .update_media_management_config(mm_cfg)
        .await
        .unwrap();

    let lib_root = dir.path().join("tv_lib");
    let dl_dir = dir.path().join("dl_pack");
    std::fs::create_dir_all(&lib_root).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();
    let ep1_src = dl_dir.join("Zero.Claim.S01E01.1080p.WEB-DL.mkv");
    let ep2_src = dl_dir.join("Zero.Claim.S01E02.1080p.WEB-DL.mkv");
    std::fs::write(&ep1_src, b"ep1-video-bytes").unwrap();
    std::fs::write(&ep2_src, b"ep2-video-bytes").unwrap();

    rt.acquisition
        .create_remote_path_mapping(crate::SaveRemotePathMappingInput {
            host: "*".to_string(),
            remote_path: dl_dir.to_string_lossy().to_string(),
            local_path: dl_dir.to_string_lossy().to_string(),
        })
        .await
        .unwrap();

    let now = Utc::now().fixed_offset();
    let (td_id, target_id, ep1_id, ep2_id) = db
        .write_tx(|tx| {
            let root_str = lib_root.to_string_lossy().to_string();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Series".to_string()),
                    media_type: Set("series".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(root_str),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let show = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Zero Claim".to_string()),
                    sort_title: Set("zero claim".to_string()),
                    year: Set(Some(2025)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(show.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("One".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(2),
                    title: Set(Some("Two".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(show.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Zero Claim (2025)".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let client = download_clients::ActiveModel {
                    name: Set("OfflineSABZeroClaim".to_string()),
                    client_type: Set("sabnzbd".to_string()),
                    protocol: Set("usenet".to_string()),
                    base_url: Set("http://127.0.0.1:1".to_string()),
                    priority: Set(1),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    add_paused: Set(false),
                    ignore_tls_errors: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(show.id)),
                    version_target_id: Set(Some(target.id)),
                    client_id: Set(Some(client.id)),
                    external_id: Set(Some("SABnzbd_nzo_zero_claim".to_string())),
                    protocol: Set("usenet".to_string()),
                    release_title: Set("Zero.Claim.S01.1080p.WEB-DL".to_string()),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>((td.id, target.id, ep1.id, ep2.id))
            })
        })
        .await
        .unwrap();

    rt.acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            ep1_src,
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep1_id)],
        )
        .await
        .unwrap();
    let td_mid = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_mid.state, DownloadState::NeedsManualImport.as_str());
    assert!(ep2_src.exists());

    rt.acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            ep2_src,
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep2_id)],
        )
        .await
        .unwrap();
    let td_after = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_after.state, DownloadState::Imported.as_str());
}

#[tokio::test]
async fn manual_import_keep_open_keeps_torrent_pack_open_until_final_file() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("manual_import_keep_open.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));

    let mut mm_cfg = MediaManagementConfig::preset_trash();
    mm_cfg.use_hardlinks = true;
    mm_cfg.use_ffprobe = false;
    rt.importer
        .update_media_management_config(mm_cfg)
        .await
        .unwrap();

    let lib_root = dir.path().join("tv_lib");
    let dl_dir = dir.path().join("dl_pack");
    std::fs::create_dir_all(&lib_root).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();
    let ep1_src = dl_dir.join("Batch.S01E01.1080p.WEB-DL.mkv");
    let ep2_src = dl_dir.join("Batch.S01E02.1080p.WEB-DL.mkv");
    std::fs::write(&ep1_src, b"ep1-video").unwrap();
    std::fs::write(&ep2_src, b"ep2-video").unwrap();

    rt.acquisition
        .create_remote_path_mapping(crate::SaveRemotePathMappingInput {
            host: "*".to_string(),
            remote_path: dl_dir.to_string_lossy().to_string(),
            local_path: dl_dir.to_string_lossy().to_string(),
        })
        .await
        .unwrap();

    let now = Utc::now().fixed_offset();
    let (td_id, target_id, ep1_id, ep2_id) = db
        .write_tx(|tx| {
            let root_str = lib_root.to_string_lossy().to_string();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Series".to_string()),
                    media_type: Set("series".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(root_str),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let show = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Batch".to_string()),
                    sort_title: Set("batch".to_string()),
                    year: Set(Some(2025)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(show.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("One".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(2),
                    title: Set(Some("Two".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(show.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Batch (2025)".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let client = download_clients::ActiveModel {
                    name: Set("OfflineQbit".to_string()),
                    client_type: Set("qbittorrent".to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set("http://127.0.0.1:1".to_string()),
                    priority: Set(1),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    add_paused: Set(false),
                    ignore_tls_errors: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(show.id)),
                    version_target_id: Set(Some(target.id)),
                    client_id: Set(Some(client.id)),
                    external_id: Set(Some("cccccccccccccccccccccccccccccccccccccccc".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Batch.S01.1080p.WEB-DL".to_string()),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>((td.id, target.id, ep1.id, ep2.id))
            })
        })
        .await
        .unwrap();

    rt.acquisition
        .manual_import_tracked_download_with_options(
            TrackedDownloadId::new(td_id),
            ep1_src,
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep1_id)],
            true,
        )
        .await
        .unwrap();
    let td_mid = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_mid.state, DownloadState::NeedsManualImport.as_str());

    rt.acquisition
        .manual_import_tracked_download_with_options(
            TrackedDownloadId::new(td_id),
            ep2_src,
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep2_id)],
            false,
        )
        .await
        .unwrap();
    let td_after = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_after.state, DownloadState::Imported.as_str());
}

#[tokio::test]
async fn manual_import_uses_same_host_sibling_queue_roots_when_item_aged_out() {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let dir = tempfile::tempdir().unwrap();
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("manual_same_host.db").display()
    );
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
    let mut mm_cfg = MediaManagementConfig::preset_trash();
    mm_cfg.use_ffprobe = false;
    rt.importer
        .update_media_management_config(mm_cfg)
        .await
        .unwrap();

    let lib_root = dir.path().join("movies_lib");
    let same_host_dl = dir.path().join("downloads");
    std::fs::create_dir_all(&lib_root).unwrap();
    std::fs::create_dir_all(&same_host_dl).unwrap();
    let aged_out_src = same_host_dl.join("Aged.Movie.2025.1080p.WEB-DL.mkv");
    std::fs::write(&aged_out_src, b"aged-video").unwrap();
    let sibling_live_path = same_host_dl.join("Other.Movie.2025.mkv");

    let qbit_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "name": "Other.Movie.2025",
                "state": "uploading",
                "size": 1000,
                "amount_left": 0,
                "progress": 1.0,
                "content_path": sibling_live_path.to_string_lossy().to_string()
            }
        ])))
        .mount(&qbit_srv)
        .await;

    let now = Utc::now().fixed_offset();
    let (td_id, target_id) = db
        .write_tx(|tx| {
            let root_str = lib_root.to_string_lossy().to_string();
            let qbit_uri = qbit_srv.uri();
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
                    path: Set(root_str),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let m = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Aged Movie".to_string()),
                    sort_title: Set("aged movie".to_string()),
                    year: Set(Some(2025)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(m.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Aged Movie (2025)".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let client = download_clients::ActiveModel {
                    name: Set("SameHostQbit".to_string()),
                    client_type: Set("qbittorrent".to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set(qbit_uri),
                    priority: Set(1),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    add_paused: Set(false),
                    ignore_tls_errors: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(m.id)),
                    version_target_id: Set(Some(target.id)),
                    client_id: Set(Some(client.id)),
                    external_id: Set(Some("dddddddddddddddddddddddddddddddddddddddd".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Aged.Movie.2025.1080p.WEB-DL".to_string()),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>((td.id, target.id))
            })
        })
        .await
        .unwrap();

    let imported = rt
        .acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            aged_out_src,
            VersionTargetId::new(target_id),
            vec![],
        )
        .await
        .unwrap();
    assert!(imported.destination_path.exists());
}

#[tokio::test]
async fn manual_import_zero_claim_torrent_pack_protects_unimported_episode_even_without_keep_open() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("manual_import_zero_claim_torrent.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));

    let mut mm_cfg = MediaManagementConfig::preset_trash();
    mm_cfg.use_hardlinks = false;
    mm_cfg.use_ffprobe = false;
    rt.importer
        .update_media_management_config(mm_cfg)
        .await
        .unwrap();

    let lib_root = dir.path().join("tv_lib");
    let dl_dir = dir.path().join("torrent_pack");
    std::fs::create_dir_all(&lib_root).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();
    let ep1_src = dl_dir.join("SeedPack.S01E01.1080p.WEB-DL.mkv");
    let ep2_src = dl_dir.join("SeedPack.S01E02.1080p.WEB-DL.mkv");
    std::fs::write(&ep1_src, b"ep1-torrent-bytes").unwrap();
    std::fs::write(&ep2_src, b"ep2-torrent-bytes").unwrap();

    rt.acquisition
        .create_remote_path_mapping(crate::SaveRemotePathMappingInput {
            host: "*".to_string(),
            remote_path: dl_dir.to_string_lossy().to_string(),
            local_path: dl_dir.to_string_lossy().to_string(),
        })
        .await
        .unwrap();

    let now = Utc::now().fixed_offset();
    let (td_id, target_id, ep1_id, ep2_id) = db
        .write_tx(|tx| {
            let root_str = lib_root.to_string_lossy().to_string();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Series".to_string()),
                    media_type: Set("series".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(root_str),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let show = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("SeedPack".to_string()),
                    sort_title: Set("seedpack".to_string()),
                    year: Set(Some(2025)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(show.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("One".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(2),
                    title: Set(Some("Two".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(show.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("SeedPack (2025)".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let client = download_clients::ActiveModel {
                    name: Set("OfflineTorrentRemove".to_string()),
                    client_type: Set("torrent_blackhole".to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set("http://127.0.0.1:1".to_string()),
                    priority: Set(1),
                    enabled: Set(true),
                    remove_completed: Set(true),
                    remove_failed: Set(false),
                    add_paused: Set(false),
                    ignore_tls_errors: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(show.id)),
                    version_target_id: Set(Some(target.id)),
                    client_id: Set(Some(client.id)),
                    external_id: Set(Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("SeedPack.S01.1080p.WEB-DL".to_string()),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>((td.id, target.id, ep1.id, ep2.id))
            })
        })
        .await
        .unwrap();

    // First import with keep_open = false MUST stay NeedsManualImport because ep2 is unimported.
    rt.acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            ep1_src.clone(),
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep1_id)],
        )
        .await
        .unwrap();
    let td_mid = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_mid.state, DownloadState::NeedsManualImport.as_str());
    assert!(ep2_src.exists());

    // Re-importing ep1 as ep2 (different destination relative_path!) STILL leaves ep2_src unimported
    // because deduplication tracks source_path, not destination relative_path.
    rt.acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            ep1_src,
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep2_id)],
        )
        .await
        .unwrap();
    let td_re = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_re.state, DownloadState::NeedsManualImport.as_str());
    assert!(ep2_src.exists());

    // Importing ep2 completes the pack and finalizes cleanly to Imported.
    rt.acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            ep2_src,
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep2_id)],
        )
        .await
        .unwrap();
    let td_after = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_after.state, DownloadState::Imported.as_str());
}

#[tokio::test]
async fn manual_import_nested_usenet_pack_with_offline_client_preserves_other_episode_claims() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("manual_import_nested_usenet.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));

    let mut mm_cfg = MediaManagementConfig::preset_trash();
    mm_cfg.use_hardlinks = false;
    mm_cfg.use_ffprobe = false;
    rt.importer
        .update_media_management_config(mm_cfg)
        .await
        .unwrap();

    let lib_root = dir.path().join("tv_lib");
    let dl_dir = dir.path().join("usenet_pack");
    let ep1_dir = dl_dir.join("Ep01");
    let ep2_dir = dl_dir.join("Ep02");
    std::fs::create_dir_all(&lib_root).unwrap();
    std::fs::create_dir_all(&ep1_dir).unwrap();
    std::fs::create_dir_all(&ep2_dir).unwrap();
    let ep1_src = ep1_dir.join("Nested.S01E01.1080p.WEB-DL.mkv");
    let ep2_src = ep2_dir.join("Nested.S01E02.1080p.WEB-DL.mkv");
    std::fs::write(&ep1_src, b"nested-ep1").unwrap();
    std::fs::write(&ep2_src, b"nested-ep2").unwrap();

    rt.acquisition
        .create_remote_path_mapping(crate::SaveRemotePathMappingInput {
            host: "*".to_string(),
            remote_path: dl_dir.to_string_lossy().to_string(),
            local_path: dl_dir.to_string_lossy().to_string(),
        })
        .await
        .unwrap();

    let now = Utc::now().fixed_offset();
    let (td_id, target_id, ep1_id, ep2_id) = db
        .write_tx(|tx| {
            let root_str = lib_root.to_string_lossy().to_string();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Series".to_string()),
                    media_type: Set("series".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(root_str),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let show = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Nested".to_string()),
                    sort_title: Set("nested".to_string()),
                    year: Set(Some(2025)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(show.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("One".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(2),
                    title: Set(Some("Two".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(show.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Nested (2025)".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let client = download_clients::ActiveModel {
                    name: Set("OfflineSABNested".to_string()),
                    client_type: Set("sabnzbd".to_string()),
                    protocol: Set("usenet".to_string()),
                    base_url: Set("http://127.0.0.1:1".to_string()),
                    priority: Set(1),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    add_paused: Set(false),
                    ignore_tls_errors: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(show.id)),
                    version_target_id: Set(Some(target.id)),
                    client_id: Set(Some(client.id)),
                    external_id: Set(Some("SABnzbd_nzo_nested".to_string())),
                    protocol: Set("usenet".to_string()),
                    release_title: Set("Nested.S01.1080p.WEB-DL".to_string()),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for eid in [ep1.id, ep2.id] {
                    active_download_claims::ActiveModel {
                        claim_key: Set(format!("target:{}:ep:{eid}", target.id)),
                        tracked_download_id: Set(td.id),
                        created_at: Set(now),
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<_, crate::error::CoreError>((td.id, target.id, ep1.id, ep2.id))
            })
        })
        .await
        .unwrap();

    // Ep01 subfolder contains only Ep01 and live_item == None; ep2's claim MUST survive.
    rt.acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            ep1_src,
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep1_id)],
        )
        .await
        .unwrap();
    let td_mid = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_mid.state, DownloadState::NeedsManualImport.as_str());
    let claims_mid = active_download_claims::Entity::find()
        .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
        .all(db.read().conn())
        .await
        .unwrap();
    assert_eq!(claims_mid.len(), 1);
    assert_eq!(
        claims_mid[0].claim_key,
        format!("target:{target_id}:ep:{ep2_id}")
    );
    assert!(ep2_src.exists());

    // Importing ep2 clears the last claim and transitions to Imported.
    rt.acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(td_id),
            ep2_src,
            VersionTargetId::new(target_id),
            vec![EpisodeId::new(ep2_id)],
        )
        .await
        .unwrap();
    let td_after = tracked_downloads::Entity::find_by_id(td_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_after.state, DownloadState::Imported.as_str());
    let claims_after = active_download_claims::Entity::find()
        .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
        .all(db.read().conn())
        .await
        .unwrap();
    assert!(claims_after.is_empty());
}

//! Unit and integration tests for fail-closed orphan `/downloads` scanning, `nlink` accounting,
//! manual deletion re-verification, and `/system/health` threshold alerts.

use std::path::Path;
use std::time::{Duration as StdDuration, SystemTime};

use chrono::Utc;
use marquee_db::entities::{download_clients, libraries, root_folders};
use marquee_domain::DownloadClientType;
use sea_orm::{ActiveModelTrait, Set};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::crypto::{SecretKey, SecretKeySource};
use crate::runtime::AppRuntime;
use crate::settings::AutomationSettings;

async fn setup_orphan_runtime(db_name: &str) -> (TempDir, AppRuntime) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(db_name);
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = std::sync::Arc::new(SecretKey::ephemeral_for_tests());
    let rt = AppRuntime::with_options(
        pools,
        key,
        SecretKeySource::Ephemeral,
        marquee_integrations::HttpClientFactory::new_default(),
        data_dir,
    );
    (dir, rt)
}

fn backdate_mtime(p: &Path, hours_ago: u64) {
    let target = SystemTime::now() - StdDuration::from_secs(hours_ago * 3600);
    let f = if p.is_dir() {
        std::fs::File::open(p).unwrap()
    } else {
        std::fs::File::options().write(true).open(p).unwrap()
    };
    f.set_modified(target).unwrap();
}

#[tokio::test]
async fn orphan_scan_enforces_root_disjointness_and_fail_closed_client_gate() {
    let (dir, rt) = setup_orphan_runtime("orphan_guards.db").await;
    let media_root = dir.path().join("media");
    let dl_root = dir.path().join("downloads");
    let recycle_dir = dir.path().join("recycle");
    std::fs::create_dir_all(&media_root).unwrap();
    std::fs::create_dir_all(&dl_root).unwrap();
    std::fs::create_dir_all(&recycle_dir).unwrap();

    let now = Utc::now().fixed_offset();
    let media_str = media_root.to_string_lossy().to_string();
    rt.db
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
                root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(media_str),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();

    let mut media_cfg = crate::media_fs::load_media_management_config(&rt.config_store)
        .await
        .unwrap();
    media_cfg.recycle_bin_path = Some(recycle_dir.to_string_lossy().to_string());
    rt.config_store
        .set_json(
            crate::media_fs::CONFIG_KEY_MEDIA_MANAGEMENT,
            &media_cfg,
            1,
        )
        .await
        .unwrap();

    // Disjointness guard rejects library root, its ancestor, recycle bin, and data_dir.
    assert!(
        rt.acquisition
            .validate_single_orphan_scan_root(&media_root.to_string_lossy())
            .await
            .is_err()
    );
    assert!(
        rt.acquisition
            .validate_single_orphan_scan_root(&dir.path().to_string_lossy())
            .await
            .is_err()
    );
    assert!(
        rt.acquisition
            .validate_single_orphan_scan_root(&recycle_dir.to_string_lossy())
            .await
            .is_err()
    );
    assert!(
        rt.acquisition
            .validate_single_orphan_scan_root(&dir.path().join("data").to_string_lossy())
            .await
            .is_err()
    );
    assert!(
        rt.acquisition
            .validate_single_orphan_scan_root(&dl_root.to_string_lossy())
            .await
            .is_ok()
    );

    // Mount an unhealthy download client returning 500 -> scan MUST abort fail-closed!
    let bad_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&bad_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&bad_srv)
        .await;

    let bad_uri = bad_srv.uri();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                download_clients::ActiveModel {
                    name: Set("Broken qBit".to_string()),
                    client_type: Set(DownloadClientType::Qbittorrent.as_str().to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set(bad_uri),
                    priority: Set(1),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();

    rt.settings
        .update_automation(AutomationSettings {
            orphan_scan_roots: vec![dl_root.to_string_lossy().to_string()],
            min_orphan_age_hours: 6,
            ..Default::default()
        })
        .await
        .unwrap();

    let scan_err = rt
        .acquisition
        .scan_orphan_downloads(CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        scan_err.to_string().contains("fail-closed"),
        "expected fail-closed abort, got: {scan_err}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn orphan_scan_reports_nlink_reclaimable_excludes_active_and_deletes_selected_safely() {
    let (dir, rt) = setup_orphan_runtime("orphan_scan_delete.db").await;
    let media_dir = dir.path().join("media");
    let dl_root = dir.path().join("downloads");
    std::fs::create_dir_all(&media_dir).unwrap();
    std::fs::create_dir_all(&dl_root).unwrap();

    // 1. Active torrent file (must be excluded)
    let active_file = dl_root.join("Active.Seed.2026.mkv");
    std::fs::write(&active_file, vec![b'a'; 2048]).unwrap();
    backdate_mtime(&active_file, 100);

    // 2. Fresh orphan (< 48h old -> must be excluded)
    let fresh_file = dl_root.join("Fresh.Download.2026.mkv");
    std::fs::write(&fresh_file, vec![b'f'; 2048]).unwrap();

    // 3. True disk orphan (nlink == 1, > 48h old -> reclaimable_bytes == 4096)
    let true_orphan = dl_root.join("Leaked.Orphan.2024.mkv");
    std::fs::write(&true_orphan, vec![b'o'; 4096]).unwrap();
    backdate_mtime(&true_orphan, 72);

    // 4. Hardlinked orphan (nlink == 2 into /media, > 48h old -> reclaimable_bytes == 0, is_hardlinked == true)
    let media_copy = media_dir.join("Library.Movie.2024.mkv");
    std::fs::write(&media_copy, vec![b'h'; 8192]).unwrap();
    let hardlinked_orphan = dl_root.join("Hardlinked.Leftover.2024.mkv");
    std::fs::hard_link(&media_copy, &hardlinked_orphan).unwrap();
    backdate_mtime(&hardlinked_orphan, 72);

    // 5. Symlink inside /downloads -> must never be flagged or deleted
    let sym_target = media_dir.join("SymlinkTarget.mkv");
    std::fs::write(&sym_target, b"keep").unwrap();
    let symlink_entry = dl_root.join("Escape.Symlink.mkv");
    std::os::unix::fs::symlink(&sym_target, &symlink_entry).unwrap();

    let qbit_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit_srv)
        .await;
    let active_str = active_file.to_string_lossy().to_string();
    let dl_str = dl_root.to_string_lossy().to_string();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "name": "Active.Seed.2026.mkv",
                "category": "movies",
                "state": "uploading",
                "size": 2048,
                "amount_left": 0,
                "progress": 1.0,
                "dlspeed": 0,
                "content_path": active_str,
                "save_path": dl_str
            }
        ])))
        .mount(&qbit_srv)
        .await;

    let now = Utc::now().fixed_offset();
    let qbit_uri = qbit_srv.uri();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                download_clients::ActiveModel {
                    name: Set("Healthy qBit".to_string()),
                    client_type: Set(DownloadClientType::Qbittorrent.as_str().to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set(qbit_uri),
                    priority: Set(1),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();

    rt.settings
        .update_automation(AutomationSettings {
            orphan_scan_roots: vec![dl_str.clone()],
            min_orphan_age_hours: 48,
            orphan_health_threshold_gb: 0,
            ..Default::default()
        })
        .await
        .unwrap();

    let report = rt
        .acquisition
        .scan_orphan_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(report.clients_checked, 1);
    assert_eq!(report.entries.len(), 2, "got {:?}", report.entries);

    let leaked = report
        .entries
        .iter()
        .find(|e| e.name == "Leaked.Orphan.2024.mkv")
        .expect("true orphan flagged");
    assert_eq!(leaked.size_bytes, 4096);
    assert_eq!(leaked.reclaimable_bytes, 4096);
    assert!(!leaked.is_hardlinked);

    let hl = report
        .entries
        .iter()
        .find(|e| e.name == "Hardlinked.Leftover.2024.mkv")
        .expect("hardlinked orphan flagged");
    assert_eq!(hl.size_bytes, 8192);
    assert_eq!(hl.reclaimable_bytes, 0);
    assert!(hl.is_hardlinked);

    assert_eq!(report.total_reclaimable_bytes, 4096);
    assert_eq!(report.total_hardlinked_entries, 1);

    // Deleting active file, symlink, and true orphan together: only true orphan is deleted.
    let outcome = rt
        .acquisition
        .delete_selected_orphans(vec![
            true_orphan.to_string_lossy().to_string(),
            hardlinked_orphan.to_string_lossy().to_string(),
            active_file.to_string_lossy().to_string(),
            symlink_entry.to_string_lossy().to_string(),
        ])
        .await
        .unwrap();
    assert_eq!(outcome.deleted_paths.len(), 2);
    assert_eq!(outcome.freed_bytes, 4096);
    assert_eq!(outcome.unlinked_bytes, 4096 + 8192);
    assert_eq!(outcome.failed.len(), 2);
    assert!(!true_orphan.exists());
    assert!(!hardlinked_orphan.exists());
    assert!(media_copy.exists(), "library hardlink target must survive");
    assert!(active_file.exists(), "active client file must survive");
    assert!(sym_target.exists(), "symlink target must survive");
}

#[cfg(unix)]
#[tokio::test]
async fn orphan_scan_protects_needs_manual_child_single_file_mkv_refuses_intra_root_symlink_and_dedups_hardlinks()
{
    use marquee_db::entities::tracked_downloads;

    let (dir, rt) = setup_orphan_runtime("orphan_audit_regressions.db").await;
    let dl_root = dir.path().join("downloads");
    let movies_cat = dl_root.join("movies");
    let protected_child = movies_cat.join("Rare.Film.2026.1080p-GRP");
    let real_orphan_in_cat = movies_cat.join("Old.Unused.2020");
    std::fs::create_dir_all(&protected_child).unwrap();
    std::fs::create_dir_all(&real_orphan_in_cat).unwrap();
    let protected_video = protected_child.join("rare.film.mkv");
    std::fs::write(&protected_video, vec![b'p'; 1024]).unwrap();
    backdate_mtime(&protected_video, 100);
    let old_video = real_orphan_in_cat.join("old.mkv");
    std::fs::write(&old_video, vec![b'x'; 2048]).unwrap();
    backdate_mtime(&old_video, 100);
    backdate_mtime(&real_orphan_in_cat, 100);

    // Single-file `.mkv` whose release_title omits `.mkv`.
    let single_file = dl_root.join("Single.File.Manual.2026.1080p-FLUX.mkv");
    std::fs::write(&single_file, vec![b'm'; 3072]).unwrap();
    backdate_mtime(&single_file, 100);

    // Intra-root symlink pointing to a real directory inside `dl_root`.
    let target_dir = dl_root.join("Keep.Target.2024");
    std::fs::create_dir_all(&target_dir).unwrap();
    let target_file = target_dir.join("keep.mkv");
    std::fs::write(&target_file, vec![b'k'; 512]).unwrap();
    backdate_mtime(&target_file, 100);
    let intra_symlink = dl_root.join("Link.To.Target.2024");
    std::os::unix::fs::symlink(&target_dir, &intra_symlink).unwrap();

    // Intra-directory hardlink pair (`nlink == 2`, both links live inside the same orphan dir).
    let intra_hl_dir = dl_root.join("Intra.Hardlink.Orphan.2023");
    std::fs::create_dir_all(&intra_hl_dir).unwrap();
    let hl_a = intra_hl_dir.join("a.mkv");
    let hl_b = intra_hl_dir.join("b.mkv");
    std::fs::write(&hl_a, vec![b'd'; 4096]).unwrap();
    std::fs::hard_link(&hl_a, &hl_b).unwrap();
    backdate_mtime(&hl_a, 100);
    backdate_mtime(&intra_hl_dir, 100);

    let now = Utc::now().fixed_offset();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                tracked_downloads::ActiveModel {
                    release_title: Set("Rare.Film.2026.1080p-GRP".to_string()),
                    protocol: Set("usenet".to_string()),
                    state: Set("needs_manual_import".to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                tracked_downloads::ActiveModel {
                    release_title: Set("Single.File.Manual.2026.1080p-FLUX".to_string()),
                    protocol: Set("usenet".to_string()),
                    state: Set("needs_manual_import".to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();

    rt.settings
        .update_automation(AutomationSettings {
            orphan_scan_roots: vec![dl_root.to_string_lossy().to_string()],
            min_orphan_age_hours: 48,
            orphan_health_threshold_gb: 0,
            ..Default::default()
        })
        .await
        .unwrap();

    let report = rt
        .acquisition
        .scan_orphan_downloads(CancellationToken::new())
        .await
        .unwrap();

    let names: Vec<&str> = report.entries.iter().map(|e| e.name.as_str()).collect();
    assert!(
        !names.contains(&"movies"),
        "category subfolder containing NeedsManualImport child must be descended, not rolled up: {names:?}"
    );
    assert!(
        !names.contains(&"Rare.Film.2026.1080p-GRP"),
        "protected child must be excluded: {names:?}"
    );
    assert!(
        names.contains(&"Old.Unused.2020"),
        "unrelated sibling inside descended category dir should still be flagged: {names:?}"
    );
    assert!(
        !names.contains(&"Single.File.Manual.2026.1080p-FLUX.mkv"),
        "single-file .mkv matching release_title stem must be excluded: {names:?}"
    );
    assert!(
        !names.contains(&"Link.To.Target.2024"),
        "intra-root symlink must never be flagged: {names:?}"
    );

    let intra = report
        .entries
        .iter()
        .find(|e| e.name == "Intra.Hardlink.Orphan.2023")
        .expect("intra-directory hardlink orphan flagged");
    assert_eq!(
        intra.size_bytes, 4096,
        "intra-directory hardlink must not double-count size_bytes"
    );
    assert_eq!(
        intra.reclaimable_bytes, 4096,
        "all nlink copies live inside orphan dir so bytes ARE reclaimable"
    );
    assert!(!intra.is_hardlinked);
    assert_eq!(intra.hardlinked_file_count, 0);

    // Explicitly passing the intra-root symlink or category folder containing protected child to delete must fail closed!
    let outcome = rt
        .acquisition
        .delete_selected_orphans(vec![
            intra_symlink.to_string_lossy().to_string(),
            movies_cat.to_string_lossy().to_string(),
        ])
        .await
        .unwrap();
    assert!(
        outcome.deleted_paths.is_empty(),
        "expected both deletions refused, got {:?}",
        outcome.deleted_paths
    );
    assert_eq!(outcome.failed.len(), 2);
    assert!(
        target_dir.exists() && target_file.exists(),
        "intra-root symlink target must NOT be deleted"
    );
    assert!(
        protected_child.exists() && protected_video.exists(),
        "NeedsManualImport child inside category folder must NOT be deleted"
    );
}

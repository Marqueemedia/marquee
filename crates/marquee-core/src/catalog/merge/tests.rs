//! Unit tests for `catalog::merge` episode remapping, label preservation, and active-download guards.

use super::*;
use marquee_db::entities::{
    active_download_claims, activity_history_episodes, download_blocklist_episodes, episodes,
    libraries, pending_delayed_grab_episodes, root_folders, seasons, tracked_download_episodes,
};

#[tokio::test]
async fn merge_series_remaps_episode_links_claims_and_cancels_unmapped_holds() {
    let dir = tempfile::TempDir::new().unwrap();
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("merge_series.db").display()
    );
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let now_utc = Utc::now();
    let now = now_utc.fixed_offset();

    let (
        src_id,
        dst_id,
        dst_ep1_id,
        hist_mapped_id,
        hist_unmapped_id,
        bl_id,
        td_id,
        pg_dest_id,
        pg_mapped_id,
        pg_unmapped_id,
        target_id,
    ) = db
        .write_tx(|tx| {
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
                    path: Set("/tv".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let src = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Src Show".to_string()),
                    sort_title: Set("src show".to_string()),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let dst = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Dst Show".to_string()),
                    sort_title: Set("dst show".to_string()),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let src_s1 = seasons::ActiveModel {
                    media_item_id: Set(src.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let dst_s1 = seasons::ActiveModel {
                    media_item_id: Set(dst.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let src_ep1 = episodes::ActiveModel {
                    media_item_id: Set(src.id),
                    season_id: Set(src_s1.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let src_ep2 = episodes::ActiveModel {
                    media_item_id: Set(src.id),
                    season_id: Set(src_s1.id),
                    season_number: Set(1),
                    episode_number: Set(2),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let dst_ep1 = episodes::ActiveModel {
                    media_item_id: Set(dst.id),
                    season_id: Set(dst_s1.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(src.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Show".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(src.id)),
                    version_target_id: Set(Some(vt.id)),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Show.S01E01".to_string()),
                    state: Set("downloading".to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                tracked_download_episodes::ActiveModel {
                    tracked_download_id: Set(td.id),
                    episode_id: Set(src_ep1.id),
                }
                .insert(tx)
                .await?;
                active_download_claims::ActiveModel {
                    claim_key: Set(format!("target:{}:ep:{}", vt.id, src_ep1.id)),
                    tracked_download_id: Set(td.id),
                    created_at: Set(now),
                }
                .insert(tx)
                .await?;
                active_download_claims::ActiveModel {
                    claim_key: Set(format!("target:{}:ep:{}", vt.id, src_ep2.id)),
                    tracked_download_id: Set(td.id),
                    created_at: Set(now),
                }
                .insert(tx)
                .await?;
                let hist_mapped = activity_history::ActiveModel {
                    event_type: Set("grabbed".to_string()),
                    media_item_id: Set(Some(src.id)),
                    version_target_id: Set(Some(vt.id)),
                    episode_id: Set(Some(src_ep1.id)),
                    source_title: Set("Show.S01E01".to_string()),
                    details_json: Set("{}".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                activity_history_episodes::ActiveModel {
                    activity_history_id: Set(hist_mapped.id),
                    episode_id: Set(src_ep1.id),
                }
                .insert(tx)
                .await?;
                let hist_unmapped = activity_history::ActiveModel {
                    event_type: Set("grabbed".to_string()),
                    media_item_id: Set(Some(src.id)),
                    version_target_id: Set(Some(vt.id)),
                    episode_id: Set(Some(src_ep2.id)),
                    source_title: Set("Show.S01E02".to_string()),
                    details_json: Set("{}".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let bl = download_blocklist::ActiveModel {
                    media_item_id: Set(Some(src.id)),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Bad.S01E01".to_string()),
                    reason: Set("bad".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                download_blocklist_episodes::ActiveModel {
                    blocklist_id: Set(bl.id),
                    episode_id: Set(src_ep1.id),
                }
                .insert(tx)
                .await?;
                let dst_vt = version_targets::ActiveModel {
                    media_item_id: Set(dst.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("4K".to_string()),
                    folder_path: Set("Dst Show 4K".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let pg_dest = pending_delayed_grabs::ActiveModel {
                    media_item_id: Set(dst.id),
                    version_target_id: Set(dst_vt.id),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Dst.Hold.2160p.S01E01".to_string()),
                    download_url_enc: Set("enc".to_string()),
                    reason: Set("delay".to_string()),
                    published_at: Set(now),
                    grab_after_at: Set(now),
                    state: Set("pending".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                pending_delayed_grab_episodes::ActiveModel {
                    pending_grab_id: Set(pg_dest.id),
                    episode_id: Set(dst_ep1.id),
                }
                .insert(tx)
                .await?;
                let pg_mapped = pending_delayed_grabs::ActiveModel {
                    media_item_id: Set(src.id),
                    version_target_id: Set(vt.id),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Hold.S01E01".to_string()),
                    download_url_enc: Set("enc".to_string()),
                    reason: Set("delay".to_string()),
                    published_at: Set(now),
                    grab_after_at: Set(now),
                    state: Set("pending".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                pending_delayed_grab_episodes::ActiveModel {
                    pending_grab_id: Set(pg_mapped.id),
                    episode_id: Set(src_ep1.id),
                }
                .insert(tx)
                .await?;
                let pg_unmapped = pending_delayed_grabs::ActiveModel {
                    media_item_id: Set(src.id),
                    version_target_id: Set(vt.id),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Hold.S01E02".to_string()),
                    download_url_enc: Set("enc".to_string()),
                    reason: Set("delay".to_string()),
                    published_at: Set(now),
                    grab_after_at: Set(now),
                    state: Set("pending".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                pending_delayed_grab_episodes::ActiveModel {
                    pending_grab_id: Set(pg_unmapped.id),
                    episode_id: Set(src_ep2.id),
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((
                    src.id,
                    dst.id,
                    dst_ep1.id,
                    hist_mapped.id,
                    hist_unmapped.id,
                    bl.id,
                    td.id,
                    pg_dest.id,
                    pg_mapped.id,
                    pg_unmapped.id,
                    vt.id,
                ))
            })
        })
        .await
        .unwrap();

    db.write_tx(|tx| {
        Box::pin(async move {
            merge_media_items_in_tx(
                tx,
                MediaItemId::new(src_id),
                MediaItemId::new(dst_id),
                None,
                now_utc,
                &[],
            )
            .await
        })
    })
    .await
    .unwrap();

    let conn = db.read().conn();
    assert_eq!(
        activity_history::Entity::find_by_id(hist_mapped_id)
            .one(conn)
            .await
            .unwrap()
            .unwrap()
            .episode_id,
        Some(dst_ep1_id)
    );
    assert_eq!(
        activity_history::Entity::find_by_id(hist_unmapped_id)
            .one(conn)
            .await
            .unwrap()
            .unwrap()
            .episode_id,
        None
    );
    assert_eq!(
        activity_history_episodes::Entity::find()
            .filter(activity_history_episodes::Column::ActivityHistoryId.eq(hist_mapped_id))
            .all(conn)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.episode_id)
            .collect::<Vec<_>>(),
        vec![dst_ep1_id]
    );
    assert_eq!(
        download_blocklist_episodes::Entity::find()
            .filter(download_blocklist_episodes::Column::BlocklistId.eq(bl_id))
            .all(conn)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.episode_id)
            .collect::<Vec<_>>(),
        vec![dst_ep1_id]
    );
    assert_eq!(
        tracked_download_episodes::Entity::find()
            .filter(tracked_download_episodes::Column::TrackedDownloadId.eq(td_id))
            .all(conn)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.episode_id)
            .collect::<Vec<_>>(),
        vec![dst_ep1_id]
    );
    assert_eq!(
        active_download_claims::Entity::find()
            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
            .all(conn)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.claim_key)
            .collect::<Vec<_>>(),
        vec![format!("target:{target_id}:ep:{dst_ep1_id}")]
    );
    assert!(pg_dest_id < pg_mapped_id);
    let pg_d = pending_delayed_grabs::Entity::find_by_id(pg_dest_id)
        .one(conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pg_d.state, "pending");
    let pg_m = pending_delayed_grabs::Entity::find_by_id(pg_mapped_id)
        .one(conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pg_m.state, "pending");
    assert_eq!(
        pending_delayed_grab_episodes::Entity::find()
            .filter(pending_delayed_grab_episodes::Column::PendingGrabId.eq(pg_mapped_id))
            .all(conn)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.episode_id)
            .collect::<Vec<_>>(),
        vec![dst_ep1_id]
    );
    let pg_u = pending_delayed_grabs::Entity::find_by_id(pg_unmapped_id)
        .one(conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pg_u.state, "cancelled");
}

#[tokio::test]
async fn merge_preserves_non_colliding_source_label_and_blocks_active_import() {
    let dir = tempfile::TempDir::new().unwrap();
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("merge_guards.db").display()
    );
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let now_utc = Utc::now();
    let now = now_utc.fixed_offset();

    let (src_id, dst_id, src_t1, src_t2, td_id) = db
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
                    path: Set("/movies".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let src = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Src Movie".to_string()),
                    sort_title: Set("src movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let dst = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Dst Movie".to_string()),
                    sort_title: Set("dst movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                version_targets::ActiveModel {
                    media_item_id: Set(dst.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Dst Movie".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let t1 = version_targets::ActiveModel {
                    media_item_id: Set(src.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Src Movie 1".to_string()),
                    best_resolution: Set(Some("1080p".to_string())),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let t2 = version_targets::ActiveModel {
                    media_item_id: Set(src.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set("Src Movie 2".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(src.id)),
                    version_target_id: Set(Some(t1.id)),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Src.Movie.1080p".to_string()),
                    state: Set("importing".to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((src.id, dst.id, t1.id, t2.id, td.id))
            })
        })
        .await
        .unwrap();

    // Active `importing` download must block merge with Conflict.
    let err = db
        .write_tx(|tx| {
            Box::pin(async move {
                merge_media_items_in_tx(
                    tx,
                    MediaItemId::new(src_id),
                    MediaItemId::new(dst_id),
                    None,
                    now_utc,
                    &[],
                )
                .await
            })
        })
        .await
        .expect_err("merge must reject active importing download");
    assert!(matches!(err, CoreError::Conflict(_)), "got {err:?}");

    // Transition download out of active state; merge succeeds and t2 keeps its "1080p" label.
    db.write_tx(|tx| {
        Box::pin(async move {
            tracked_downloads::Entity::update_many()
                .col_expr(tracked_downloads::Column::State, Expr::value("downloading"))
                .filter(tracked_downloads::Column::Id.eq(td_id))
                .exec(tx)
                .await?;
            merge_media_items_in_tx(
                tx,
                MediaItemId::new(src_id),
                MediaItemId::new(dst_id),
                None,
                now_utc,
                &[],
            )
            .await
        })
    })
    .await
    .unwrap();

    let conn = db.read().conn();
    let t1_after = version_targets::Entity::find_by_id(src_t1)
        .one(conn)
        .await
        .unwrap()
        .unwrap();
    let t2_after = version_targets::Entity::find_by_id(src_t2)
        .one(conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(t2_after.label, "1080p", "t1 must not steal t2's label");
    assert_ne!(t1_after.label, "Default");
    assert_ne!(t1_after.label, "1080p");
}

#[tokio::test]
async fn pg_concurrent_merge_and_add_target_no_cascade_loss_or_deadlock() {
    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };
    let (iso_url, db_name) = marquee_db::create_isolated_postgres_test_db(&pg_url, "merge_add")
        .await
        .expect("create isolated pg db");
    let db = crate::connect_migrate_and_bootstrap(&iso_url)
        .await
        .expect("connect and migrate pg");
    let rt = Arc::new(crate::AppRuntime::new(
        db.clone(),
        Arc::new(crate::SecretKey::ephemeral_for_tests()),
    ));
    let dir = tempfile::tempdir().expect("tempdir");
    let rf_dir = dir.path().join("movies");
    std::fs::create_dir_all(&rf_dir).unwrap();
    let lib = rt
        .libraries
        .create(crate::CreateLibraryInput {
            name: "PG Merge Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: marquee_domain::MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf = rt
        .libraries
        .add_root_folder(lib.id, &rf_dir.to_string_lossy(), true)
        .await
        .unwrap();
    let now = Utc::now().fixed_offset();
    let (src_id, dst_id) = db
        .write_tx(|tx| {
            Box::pin(async move {
                let src = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("PG Src".to_string()),
                    sort_title: Set("pg src".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let dst = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("PG Dst".to_string()),
                    sort_title: Set("pg dst".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                version_targets::ActiveModel {
                    media_item_id: Set(src.id),
                    library_id: Set(lib.id.as_i64()),
                    root_folder_id: Set(rf.id.as_i64()),
                    label: Set("1080p".to_string()),
                    folder_path: Set("PG Src (2024)".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((MediaItemId::new(src.id), MediaItemId::new(dst.id)))
            })
        })
        .await
        .unwrap();

    let (merge_res, add_src_res, add_dst_res) = tokio::join!(
        db.write_tx_retry(|tx| {
            Box::pin(async move {
                merge_media_items_in_tx(tx, src_id, dst_id, None, Utc::now(), &[]).await
            })
        }),
        rt.targets.create_target(crate::CreateVersionTargetInput {
            media_item_id: src_id,
            library_id: lib.id,
            root_folder_id: rf.id,
            label: "4K".to_string(),
            folder_path: "PG Src 4K (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: marquee_domain::MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: marquee_domain::SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        }),
        rt.targets.create_target(crate::CreateVersionTargetInput {
            media_item_id: dst_id,
            library_id: lib.id,
            root_folder_id: rf.id,
            label: "1080p".to_string(),
            folder_path: "PG Dst 1080p (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: marquee_domain::MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: marquee_domain::SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        }),
    );

    merge_res.expect("merge must succeed without deadlock or 23505");
    let expected_total = 1
        + usize::from(add_src_res.is_ok())
        + usize::from(add_dst_res.is_ok());
    for err_str in [
        add_src_res.err().map(|e| e.to_string()),
        add_dst_res.err().map(|e| e.to_string()),
    ]
    .into_iter()
    .flatten()
    {
        assert!(
            !err_str.contains("40P01") && !err_str.to_ascii_lowercase().contains("deadlock"),
            "unexpected PG deadlock: {err_str}"
        );
    }

    let final_count = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(dst_id.as_i64()))
        .count(db.read().conn())
        .await
        .unwrap() as usize;
    assert_eq!(
        final_count, expected_total,
        "no target created before merge may be silently lost to ON DELETE CASCADE"
    );

    drop(rt);
    db.close_gracefully().await;
    marquee_db::drop_isolated_postgres_test_db(&pg_url, &db_name)
        .await
        .expect("drop isolated pg db");
}

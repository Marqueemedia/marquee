//! Unit and SQLite integration tests for `marquee-core::subtitles` Wave S1 inventory,
//! lifecycle hook synchronization, rename path rewriting, and atomic sidecar writes.

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use tempfile::TempDir;

use marquee_db::entities::{libraries, media_files, media_items, media_subtitles, root_folders, version_targets};
use marquee_domain::{MediaFileId, VersionTargetId};
use marquee_integrations::mediainfo::{ProbedMediaInfo, ProbedSubtitleStream};

use crate::hooks::FileLifecycleHook;

use super::{
    DiscoveredSidecarSubtitle, SubtitleFileLifecycleHook, discover_sidecar_subtitles_for_video,
    parse_sidecar_subtitle_tags, rewrite_sidecar_rel_path_for_move, sync_media_file_subtitles_tx,
    write_subtitle_atomic,
};

#[test]
fn parses_compound_subtitle_sidecar_tags_and_rejects_unrelated_files() {
    let en = parse_sidecar_subtitle_tags("Movie.2024", "Movie.2024.en.srt").unwrap();
    assert_eq!(en.language, "en");
    assert_eq!(en.format, "srt");
    assert!(!en.forced);
    assert!(!en.hearing_impaired);
    assert_eq!(en.suffix, ".en.srt");

    let pt = parse_sidecar_subtitle_tags("Movie.2024", "Movie.2024.pt-BR.forced.srt").unwrap();
    assert_eq!(pt.language, "pt-BR");
    assert!(pt.forced);
    assert!(!pt.hearing_impaired);

    let sdh = parse_sidecar_subtitle_tags("Movie.2024", "Movie.2024.eng.sdh.ass").unwrap();
    assert_eq!(sdh.language, "en");
    assert_eq!(sdh.format, "ass");
    assert!(sdh.hearing_impaired);

    let en_hi = parse_sidecar_subtitle_tags("Movie.2024", "Movie.2024.en.hi.vtt").unwrap();
    assert_eq!(en_hi.language, "en");
    assert_eq!(en_hi.format, "vtt");
    assert!(en_hi.hearing_impaired);

    let bare_hi = parse_sidecar_subtitle_tags("Movie.2024", "Movie.2024.hi.srt").unwrap();
    assert_eq!(bare_hi.language, "hi");
    assert!(!bare_hi.hearing_impaired);

    let untagged = parse_sidecar_subtitle_tags("Movie.2024", "Movie.2024.srt").unwrap();
    assert_eq!(untagged.language, "und");
    assert_eq!(untagged.format, "srt");

    // Rejects longer sibling stems, non-subtitle extensions, and bogus middle tags.
    assert!(parse_sidecar_subtitle_tags("Movie", "Movie2.en.srt").is_none());
    assert!(parse_sidecar_subtitle_tags("Movie", "Movie.Director.Cut.srt").is_none());
    assert!(parse_sidecar_subtitle_tags("Movie", "Movie.en.nfo").is_none());
}

#[test]
fn rewrites_sidecar_paths_across_moves_preserving_tags_and_subs_subdir() {
    assert_eq!(
        rewrite_sidecar_rel_path_for_move(
            "Season 01/Show S01E01.en.forced.srt",
            "Season 01/Show S01E01.mkv",
            "Season 01/Show - S01E01 - Pilot.mkv",
        )
        .as_deref(),
        Some("Season 01/Show - S01E01 - Pilot.en.forced.srt")
    );
    assert_eq!(
        rewrite_sidecar_rel_path_for_move(
            "Subs/Movie.pt-BR.sdh.srt",
            "Movie.mkv",
            "Movie (2024).mkv",
        )
        .as_deref(),
        Some("Subs/Movie (2024).pt-BR.sdh.srt")
    );
    assert!(
        rewrite_sidecar_rel_path_for_move(
            "Other/Movie.en.srt",
            "Movie.mkv",
            "Movie (2024).mkv",
        )
        .is_none()
    );
}

#[tokio::test]
async fn discovers_sibling_and_subs_dir_sidecars_skipping_symlinks_and_longer_video_stems() {
    let root = TempDir::new().unwrap();
    let target = root.path().join("Movie");
    let subs = target.join("Subs");
    std::fs::create_dir_all(&subs).unwrap();

    std::fs::write(target.join("Movie.mkv"), b"vid").unwrap();
    std::fs::write(target.join("Movie.Part2.mkv"), b"vid2").unwrap();
    std::fs::write(target.join("Movie.en.srt"), b"1").unwrap();
    std::fs::write(target.join("Movie.Part2.en.srt"), b"2").unwrap();
    std::fs::write(subs.join("Movie.es.forced.srt"), b"3").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            target.join("Movie.en.srt"),
            target.join("Movie.fr.srt"),
        )
        .unwrap();
    }

    let found = discover_sidecar_subtitles_for_video(root.path(), &target, "Movie.mkv")
        .await
        .expect("discover sidecars");
    let paths: Vec<&str> = found.iter().map(|s| s.relative_path.as_str()).collect();
    assert_eq!(paths, vec!["Movie.en.srt", "Subs/Movie.es.forced.srt"]);
}

#[tokio::test]
async fn lifecycle_hook_syncs_embedded_rewrites_on_relocate_and_preserves_provider_sidecars() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sub_inventory.sqlite");
    let url = marquee_db::pools::sqlite_url_for_path(&db_path);
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    let probed = ProbedMediaInfo {
        resolution: Some("1080p".to_string()),
        video_codec: Some("HEVC".to_string()),
        subtitle_streams: vec![
            ProbedSubtitleStream {
                stream_index: 2,
                subtitle_index: 0,
                format: "srt".to_string(),
                language: Some("eng".to_string()),
                is_text: true,
                ..Default::default()
            },
            ProbedSubtitleStream {
                stream_index: 3,
                subtitle_index: 1,
                format: "pgs".to_string(),
                language: Some("fra".to_string()),
                is_forced: true,
                is_text: false,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let probed_json = serde_json::to_string(&probed).unwrap();

    let (target_id, file_id) = pools
        .write_tx(|tx| {
            let probed_json = probed_json.clone();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Subs Test Lib".to_string()),
                    media_type: Set("movie".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    is_default: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/media/subs".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Dune".to_string()),
                    sort_title: Set("dune".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set("Dune (2021)".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("pinned".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let file = media_files::ActiveModel {
                    version_target_id: Set(target.id),
                    relative_path: Set("Dune.mkv".to_string()),
                    size_bytes: Set(4096),
                    media_info_json: Set(Some(probed_json)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((target.id, file.id))
            })
        })
        .await
        .unwrap();

    let hook = SubtitleFileLifecycleHook::new();

    // 1. Scanner discovery hook inserts embedded streams from `media_info_json`.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                hook.on_file_discovered_tx(
                    tx,
                    VersionTargetId::new(target_id),
                    MediaFileId::new(file_id),
                )
                .await?;
                // Seed a provider subtitle + a generic sidecar that will vanish.
                media_subtitles::ActiveModel {
                    media_file_id: Set(file_id),
                    source: Set("provider".to_string()),
                    relative_path: Set(Some("Dune.en.forced.srt".to_string())),
                    language: Set("en".to_string()),
                    format: Set("srt".to_string()),
                    forced: Set(true),
                    hearing_impaired: Set(false),
                    provider_type: Set(Some("opensubtitles".to_string())),
                    provider_sub_id: Set(Some("os-99".to_string())),
                    match_score: Set(Some(120)),
                    is_upgradeable: Set(false),
                    timing_synced: Set(true),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_subtitles::ActiveModel {
                    media_file_id: Set(file_id),
                    source: Set("sidecar".to_string()),
                    relative_path: Set(Some("Dune.de.srt".to_string())),
                    language: Set("de".to_string()),
                    format: Set("srt".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set(false),
                    is_upgradeable: Set(false),
                    timing_synced: Set(false),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();

    // 2. Sidecar reconciliation preserves `provider` provenance & score, prunes vanished `de`,
    //    and adds newly discovered `Subs/Dune.es.srt`.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let disk = vec![
                    DiscoveredSidecarSubtitle {
                        relative_path: "Dune.en.forced.srt".to_string(),
                        language: "en".to_string(),
                        format: "srt".to_string(),
                        forced: true,
                        hearing_impaired: false,
                    },
                    DiscoveredSidecarSubtitle {
                        relative_path: "Subs/Dune.es.srt".to_string(),
                        language: "es".to_string(),
                        format: "srt".to_string(),
                        forced: false,
                        hearing_impaired: false,
                    },
                ];
                sync_media_file_subtitles_tx(tx, MediaFileId::new(file_id), None, Some(&disk), now)
                    .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();

    // 3. Relocate hook rewrites both external sidecar paths when organize renames `Dune.mkv`.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                SubtitleFileLifecycleHook::new()
                    .on_file_relocated_tx(
                        tx,
                        MediaFileId::new(file_id),
                        "Dune.mkv",
                        "Dune (2021).mkv",
                    )
                    .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();

    let rows = media_subtitles::Entity::find()
        .filter(media_subtitles::Column::MediaFileId.eq(file_id))
        .order_by_asc(media_subtitles::Column::Source)
        .all(pools.read().conn())
        .await
        .unwrap();
    assert_eq!(rows.len(), 4);
    let prov = rows.iter().find(|r| r.source == "provider").unwrap();
    assert_eq!(prov.relative_path.as_deref(), Some("Dune (2021).en.forced.srt"));
    assert_eq!(prov.match_score, Some(120));
    assert_eq!(prov.provider_type.as_deref(), Some("opensubtitles"));
    let es = rows.iter().find(|r| r.source == "sidecar").unwrap();
    assert_eq!(es.relative_path.as_deref(), Some("Subs/Dune (2021).es.srt"));

    pools.close_gracefully().await;
}

#[test]
fn write_subtitle_atomic_respects_noreplace_and_refuses_symlinks() {
    let root = TempDir::new().unwrap();
    let dest = root.path().join("Movie.en.forced.srt");

    write_subtitle_atomic(root.path(), &dest, b"1\n00:00:01,000 --> 00:00:02,000\nHi\n", false, None, None)
        .expect("initial write");
    let conflict = write_subtitle_atomic(root.path(), &dest, b"clobber", false, None, None);
    assert!(matches!(conflict, Err(crate::error::CoreError::Conflict(_))));
    assert!(String::from_utf8(std::fs::read(&dest).unwrap()).unwrap().contains("Hi"));

    write_subtitle_atomic(root.path(), &dest, b"updated", true, None, None).expect("overwrite");
    assert_eq!(std::fs::read(&dest).unwrap(), b"updated");

    #[cfg(unix)]
    {
        let link = root.path().join("Movie.fr.srt");
        std::os::unix::fs::symlink(&dest, &link).unwrap();
        let sym_err = write_subtitle_atomic(root.path(), &link, b"evil", true, None, None);
        assert!(sym_err.is_err());
    }
}

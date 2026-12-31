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

fn build_test_subtitle_service(
    pools: marquee_db::DbPools,
    data_dir: &std::path::Path,
) -> (
    super::SubtitleService,
    crate::system::SystemService,
    crate::requests::RequestService,
) {
    use std::sync::Arc;
    use tokio::sync::Semaphore;

    let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
    let cfg = crate::config_store::ConfigStore::new(pools.clone(), key.clone());
    let events = crate::events::EventBus::new();
    let http_factory = marquee_integrations::http::HttpClientFactory::new_default();
    let resilience = marquee_integrations::resilience::HttpResilience::new();
    let settings = crate::settings::SettingsService::new(cfg.clone(), http_factory.clone());
    let jobs = crate::jobs::JobEngine::new(pools.clone(), events.clone());
    let quality = crate::quality::QualityService::new(pools.clone())
        .with_jobs(jobs.clone())
        .with_config_store(cfg.clone());
    let routing = crate::routing::RoutingService::new(pools.clone(), cfg.clone(), quality.clone());
    let catalog = crate::catalog::CatalogService::new(pools.clone(), events.clone());
    let targets = crate::targets::TargetService::new(
        pools.clone(),
        quality,
        cfg.clone(),
        events.clone(),
    );
    let requests = crate::requests::RequestService::new(
        pools.clone(),
        cfg.clone(),
        catalog,
        targets,
        routing,
        settings.clone(),
        jobs.clone(),
        events.clone(),
    );
    let subs = super::SubtitleService::new(
        pools.clone(),
        key,
        cfg.clone(),
        http_factory,
        resilience,
        events,
        Arc::new(Semaphore::new(2)),
    )
    .with_jobs(jobs)
    .with_issue_hook(Arc::new(requests.clone()));

    let sys = crate::system::SystemService::new(
        pools,
        cfg,
        settings,
        Utc::now(),
        crate::crypto::SecretKeySource::Ephemeral,
        data_dir.to_path_buf(),
    )
    .with_subtitle_health_lookup(Arc::new(subs.clone()));
    (subs, sys, requests)
}

async fn seed_movie_fixture(
    pools: &marquee_db::DbPools,
    title: &str,
    audio_languages: Option<&str>,
    media_info_json: Option<&str>,
) -> (i64, i64, i64, i64) {
    let now = Utc::now().fixed_offset();
    let title = title.to_string();
    let audio_languages = audio_languages.map(str::to_string);
    let media_info_json = media_info_json.map(str::to_string);
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set(format!("Movies-{title}")),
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
                    path: Set(format!("/tmp/marquee-sub-test-{title}")),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set(title.clone()),
                    sort_title: Set(title.to_lowercase()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set(title.clone()),
                    monitored: Set(true),
                    minimum_availability: Set("released".to_string()),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("pinned".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let mf = media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set(format!("{title}.mkv")),
                    size_bytes: Set(1_000_000),
                    audio_languages: Set(audio_languages),
                    media_info_json: Set(media_info_json),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((lib.id, item.id, vt.id, mf.id))
            })
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn provider_crud_enforces_aad_and_origin_bound_secret_anti_exfiltration() {
    use marquee_domain::enums::SubtitleProviderType;
    use secrecy::SecretString;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sub_prov.sqlite");
    let pools = crate::connect_migrate_and_bootstrap(&format!("sqlite://{}?mode=rwc", db_path.display()))
        .await
        .unwrap();
    let (subs, sys, _) = build_test_subtitle_service(pools.clone(), dir.path());

    // Requires API key for OpenSubtitles.
    let err = subs
        .create_provider(super::SaveSubtitleProviderInput {
            name: "OS-Main".to_string(),
            provider_type: SubtitleProviderType::OpenSubtitles,
            enabled: true,
            priority: 10,
            base_url: Some("https://api.opensubtitles.com/api/v1".to_string()),
            username: Some("alice".to_string()),
            api_key: None,
            password: None,
            clear_api_key: false,
            clear_password: false,
            allow_insecure_tls: false,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, crate::error::CoreError::Validation { .. }));

    let created = subs
        .create_provider(super::SaveSubtitleProviderInput {
            name: "OS-Main".to_string(),
            provider_type: SubtitleProviderType::OpenSubtitles,
            enabled: true,
            priority: 10,
            base_url: Some("https://api.opensubtitles.com/api/v1".to_string()),
            username: Some("alice".to_string()),
            api_key: Some(SecretString::from("super-secret-key")),
            password: Some(SecretString::from("super-secret-pw")),
            clear_api_key: false,
            clear_password: false,
            allow_insecure_tls: false,
        })
        .await
        .unwrap();
    assert!(created.has_api_key);
    assert!(created.has_password);

    // Changing origin without re-entering credentials must fail.
    let origin_err = subs
        .update_provider(
            created.id,
            super::SaveSubtitleProviderInput {
                name: "OS-Main".to_string(),
                provider_type: SubtitleProviderType::OpenSubtitles,
                enabled: true,
                priority: 10,
                base_url: Some("https://evil.example/api/v1".to_string()),
                username: Some("alice".to_string()),
                api_key: None,
                password: None,
                clear_api_key: false,
                clear_password: false,
                allow_insecure_tls: false,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(origin_err, crate::error::CoreError::Validation { .. }));

    // Downgrading allow_insecure_tls without re-entering credentials must fail.
    let tls_err = subs
        .test_provider(super::TestSubtitleProviderInput {
            provider_id: Some(created.id),
            provider_type: SubtitleProviderType::OpenSubtitles,
            base_url: Some("https://api.opensubtitles.com/api/v1".to_string()),
            username: None,
            api_key: None,
            password: None,
            clear_api_key: false,
            clear_password: false,
            allow_insecure_tls: true,
        })
        .await
        .unwrap_err();
    assert!(matches!(tls_err, crate::error::CoreError::Validation { .. }));

    // Simulate quota exhaustion & check SystemService::health() reports SubtitleProviderCheck.
    let future = (Utc::now() + chrono::Duration::hours(4)).fixed_offset();
    let created_id = created.id;
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let row = marquee_db::entities::subtitle_providers::Entity::find_by_id(created_id)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: marquee_db::entities::subtitle_providers::ActiveModel = row.into();
                am.quota_remaining = Set(Some(0));
                am.quota_reset_at = Set(Some(future));
                am.update(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let health = sys.health().await.unwrap();
    assert!(health.iter().any(|h| {
        h.source == "SubtitleProviderCheck" && h.message.contains("OS-Main") && h.message.contains("quota")
    }));

    subs.delete_provider(created.id).await.unwrap();
    assert!(subs.list_providers().await.unwrap().is_empty());
    pools.close_gracefully().await;
}

#[tokio::test]
async fn subtitle_issue_hook_auto_resolves_only_subtitle_issues() {
    use crate::hooks::SubtitleIssueHook;
    use marquee_db::entities::media_issues;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sub_issues.sqlite");
    let pools = crate::connect_migrate_and_bootstrap(&format!("sqlite://{}?mode=rwc", db_path.display()))
        .await
        .unwrap();
    let (_, _, requests) = build_test_subtitle_service(pools.clone(), dir.path());
    let (_, item_id, vt_id, file_id) =
        seed_movie_fixture(&pools, "IssueFilm", Some("en"), None).await;
    let now = Utc::now().fixed_offset();

    let (sub_issue, video_issue) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let s = media_issues::ActiveModel {
                    media_item_id: Set(item_id),
                    version_target_id: Set(Some(vt_id)),
                    media_file_id: Set(Some(file_id)),
                    category: Set("subtitle".to_string()),
                    status: Set("open".to_string()),
                    description: Set("Out of sync".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let v = media_issues::ActiveModel {
                    media_item_id: Set(item_id),
                    version_target_id: Set(Some(vt_id)),
                    media_file_id: Set(Some(file_id)),
                    category: Set("video".to_string()),
                    status: Set("open".to_string()),
                    description: Set("Macroblocking".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((s, v))
            })
        })
        .await
        .unwrap();

    let events = pools
        .write_tx_retry(|tx| {
            let requests = requests.clone();
            Box::pin(async move {
                requests
                    .auto_resolve_subtitle_issues_tx(
                        tx,
                        MediaFileId::new(file_id),
                        VersionTargetId::new(vt_id),
                        "Subtitle replaced",
                    )
                    .await
            })
        })
        .await
        .unwrap();
    assert_eq!(events.len(), 1);

    let sub_after = media_issues::Entity::find_by_id(sub_issue.id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    let vid_after = media_issues::Entity::find_by_id(video_issue.id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sub_after.status, "resolved");
    assert_eq!(vid_after.status, "open");

    pools.close_gracefully().await;
}

#[tokio::test]
async fn profiles_inheritance_bulk_validation_and_wanted_missing_work_end_to_end() {
    use marquee_domain::enums::{HearingImpairedPolicy, HiTagStyle, SubtitleAssignmentScope};
    use marquee_domain::{LibraryId, MediaItemId};

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sub_prof.sqlite");
    let pools = crate::connect_migrate_and_bootstrap(&format!("sqlite://{}?mode=rwc", db_path.display()))
        .await
        .unwrap();
    let (subs, _, _) = build_test_subtitle_service(pools.clone(), dir.path());

    // Duplicate (lang, forced) rejected.
    let dup_err = subs
        .create_profile(super::SaveSubtitleProfileInput {
            name: "Bad".to_string(),
            ignore_embedded_pgs: true,
            skip_hardcoded_subs: true,
            auto_sync_timing: true,
            strip_sdh_when_standard: false,
            upgrade_until_score: 100,
            upgrade_window_days: 30,
            hi_tag_style: HiTagStyle::Sdh,
            mark_default_flag: false,
            utf8_bom: false,
            items: vec![
                super::SaveSubtitleProfileItemInput {
                    language: "eng".to_string(),
                    forced: false,
                    hearing_impaired: HearingImpairedPolicy::Exclude,
                    only_when_audio_mismatch: true,
                    min_score: 70,
                },
                super::SaveSubtitleProfileItemInput {
                    language: "en".to_string(),
                    forced: false,
                    hearing_impaired: HearingImpairedPolicy::Any,
                    only_when_audio_mismatch: false,
                    min_score: 70,
                },
            ],
        })
        .await
        .unwrap_err();
    assert!(matches!(dup_err, crate::error::CoreError::Validation { .. }));

    let prof_lib = subs
        .create_profile(super::SaveSubtitleProfileInput {
            name: "English-Mismatch".to_string(),
            ignore_embedded_pgs: true,
            skip_hardcoded_subs: true,
            auto_sync_timing: true,
            strip_sdh_when_standard: false,
            upgrade_until_score: 100,
            upgrade_window_days: 30,
            hi_tag_style: HiTagStyle::Sdh,
            mark_default_flag: false,
            utf8_bom: false,
            items: vec![super::SaveSubtitleProfileItemInput {
                language: "en".to_string(),
                forced: false,
                hearing_impaired: HearingImpairedPolicy::Exclude,
                only_when_audio_mismatch: true,
                min_score: 70,
            }],
        })
        .await
        .unwrap();
    let prof_item = subs
        .create_profile(super::SaveSubtitleProfileInput {
            name: "Spanish-Only".to_string(),
            ignore_embedded_pgs: true,
            skip_hardcoded_subs: true,
            auto_sync_timing: true,
            strip_sdh_when_standard: false,
            upgrade_until_score: 100,
            upgrade_window_days: 30,
            hi_tag_style: HiTagStyle::Sdh,
            mark_default_flag: false,
            utf8_bom: false,
            items: vec![super::SaveSubtitleProfileItemInput {
                language: "es".to_string(),
                forced: false,
                hearing_impaired: HearingImpairedPolicy::Any,
                only_when_audio_mismatch: false,
                min_score: 70,
            }],
        })
        .await
        .unwrap();

    let (lib_id, item_id, vt_id, file_id) =
        seed_movie_fixture(&pools, "Parasite", Some("ko"), None).await;
    let (_, _, vt_en_id, file_en_id) =
        seed_movie_fixture(&pools, "EnglishFilm", Some("en"), None).await;

    // Library-level assignment applies to Parasite; Korean audio != English -> missing `en`.
    subs.set_library_assignment(
        LibraryId::new(lib_id),
        super::SetSubtitleAssignmentInput {
            subtitle_profile_id: Some(prof_lib.id),
            disabled: false,
            clear: false,
        },
    )
    .await
    .unwrap();
    // PGS embedded track must be ignored when ignore_embedded_pgs = true.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                media_subtitles::ActiveModel {
                    media_file_id: Set(file_id),
                    source: Set("embedded".to_string()),
                    stream_index: Set(Some(2)),
                    relative_path: Set(None),
                    language: Set("en".to_string()),
                    format: Set("pgs".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set(false),
                    is_upgradeable: Set(false),
                    timing_synced: Set(false),
                    discovered_at: Set(Utc::now().fixed_offset()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let wanted = subs
        .list_wanted_missing(super::SubtitleWantedQuery {
            page: 1,
            page_size: 25,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(wanted.total, 1);
    assert_eq!(wanted.items[0].media_file_id.as_i64(), file_id);
    assert_eq!(wanted.items[0].missing_slots[0].language, "en");

    // Item-level override supersedes library-level.
    subs.set_media_item_assignment(
        MediaItemId::new(item_id),
        super::SetSubtitleAssignmentInput {
            subtitle_profile_id: Some(prof_item.id),
            disabled: false,
            clear: false,
        },
    )
    .await
    .unwrap();
    let f_view = subs.get_file_subtitles(MediaFileId::new(file_id)).await.unwrap();
    assert_eq!(
        f_view.effective_profile.source_scope,
        Some(SubtitleAssignmentScope::MediaItem)
    );
    assert_eq!(
        f_view.effective_profile.profile.as_ref().unwrap().name,
        "Spanish-Only"
    );

    // Explicit target-level `disabled` blocks parent inheritance.
    subs.set_target_assignment(
        VersionTargetId::new(vt_id),
        super::SetSubtitleAssignmentInput {
            subtitle_profile_id: None,
            disabled: true,
            clear: false,
        },
    )
    .await
    .unwrap();
    let wanted_disabled = subs
        .list_wanted_missing(super::SubtitleWantedQuery {
            page: 1,
            page_size: 25,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(wanted_disabled.total, 0);

    // 4-case bulk target assignment validation: empty, duplicate, non-existent, valid.
    assert!(matches!(
        subs.bulk_set_target_assignments(super::BulkSetSubtitleAssignmentInput {
            target_ids: vec![],
            subtitle_profile_id: Some(prof_lib.id),
            disabled: false,
            clear: false,
        })
        .await,
        Err(crate::error::CoreError::Validation { .. })
    ));
    assert!(matches!(
        subs.bulk_set_target_assignments(super::BulkSetSubtitleAssignmentInput {
            target_ids: vec![VersionTargetId::new(vt_id), VersionTargetId::new(vt_id)],
            subtitle_profile_id: Some(prof_lib.id),
            disabled: false,
            clear: false,
        })
        .await,
        Err(crate::error::CoreError::Validation { .. })
    ));
    assert!(matches!(
        subs.bulk_set_target_assignments(super::BulkSetSubtitleAssignmentInput {
            target_ids: vec![VersionTargetId::new(999_999_999)],
            subtitle_profile_id: Some(prof_lib.id),
            disabled: false,
            clear: false,
        })
        .await,
        Err(crate::error::CoreError::NotFound(_))
    ));
    let bulk_ok = subs
        .bulk_set_target_assignments(super::BulkSetSubtitleAssignmentInput {
            target_ids: vec![VersionTargetId::new(vt_en_id)],
            subtitle_profile_id: Some(prof_lib.id),
            disabled: false,
            clear: false,
        })
        .await
        .unwrap();
    assert_eq!(bulk_ok.updated_count, 1);

    // EnglishFilm already has `en` audio -> `only_when_audio_mismatch` skips `en` slot!
    let wanted_en = subs
        .list_wanted_missing(super::SubtitleWantedQuery {
            page: 1,
            page_size: 25,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!wanted_en.items.iter().any(|i| i.media_file_id.as_i64() == file_en_id));

    pools.close_gracefully().await;
}

#[test]
fn embedded_hi_track_does_not_satisfy_exclude_slot_even_with_strip_sdh() {
    use marquee_domain::enums::{HearingImpairedPolicy, HiTagStyle};

    let now = Utc::now().fixed_offset();
    let file = media_files::Model {
        id: 1,
        version_target_id: 1,
        relative_path: "Movie.mkv".to_string(),
        size_bytes: 1_000_000,
        part_number: None,
        resolution: None,
        video_codec: None,
        hdr_format: None,
        audio_codec: None,
        audio_channels: None,
        audio_languages: Some("ko".to_string()),
        subtitle_languages: None,
        release_group: None,
        quality_source: None,
        quality_tier: None,
        custom_format_score: None,
        edition: None,
        original_filename: None,
        indexer_flags_json: None,
        revision: None,
        media_info_json: None,
        discovered_at: now,
    };
    let profile = super::SubtitleProfileView {
        id: 1,
        name: "No-HI".to_string(),
        ignore_embedded_pgs: true,
        skip_hardcoded_subs: true,
        auto_sync_timing: true,
        strip_sdh_when_standard: true,
        upgrade_until_score: 100,
        upgrade_window_days: 30,
        hi_tag_style: HiTagStyle::Sdh,
        mark_default_flag: false,
        utf8_bom: false,
        items: vec![super::SubtitleProfileItemView {
            id: 1,
            language: "en".to_string(),
            forced: false,
            hearing_impaired: HearingImpairedPolicy::Exclude,
            only_when_audio_mismatch: true,
            min_score: 70,
        }],
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    let hi_sub = media_subtitles::Model {
        id: 1,
        media_file_id: 1,
        source: "embedded".to_string(),
        stream_index: Some(2),
        relative_path: None,
        language: "en".to_string(),
        format: "srt".to_string(),
        forced: false,
        hearing_impaired: true,
        provider_type: None,
        provider_sub_id: None,
        match_score: None,
        is_upgradeable: false,
        timing_synced: false,
        discovered_at: now,
    };
    let missing = super::SubtitleService::evaluate_missing_slots(
        &file,
        &profile,
        &[hi_sub],
        Utc::now(),
    );
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].language, "en");
    assert!(!missing[0].is_upgrade);
}

#[test]
fn skip_hardcoded_subs_gates_renamed_korsub_but_not_title_hc() {
    use marquee_domain::enums::{HearingImpairedPolicy, HiTagStyle};

    let now = Utc::now().fixed_offset();
    let renamed_korsub = media_files::Model {
        id: 1,
        version_target_id: 1,
        relative_path: "Parasite (2019)/Parasite (2019) - 1080p.mkv".to_string(),
        size_bytes: 1_000_000,
        part_number: None,
        resolution: None,
        video_codec: None,
        hdr_format: None,
        audio_codec: None,
        audio_channels: None,
        audio_languages: Some("ko".to_string()),
        subtitle_languages: None,
        release_group: None,
        quality_source: None,
        quality_tier: None,
        custom_format_score: None,
        edition: None,
        original_filename: Some("Parasite.2019.1080p.KORSUB.HDRip.x264.mkv".to_string()),
        indexer_flags_json: None,
        revision: None,
        media_info_json: None,
        discovered_at: now,
    };
    let clean_hc_title = media_files::Model {
        id: 2,
        relative_path: "The HC Story (2024)/The HC Story (2024).mkv".to_string(),
        original_filename: Some("The.HC.Story.2024.1080p.WEB-DL.mkv".to_string()),
        ..renamed_korsub.clone()
    };
    let mut profile = super::SubtitleProfileView {
        id: 1,
        name: "Skip HC".to_string(),
        ignore_embedded_pgs: true,
        skip_hardcoded_subs: true,
        auto_sync_timing: true,
        strip_sdh_when_standard: false,
        upgrade_until_score: 100,
        upgrade_window_days: 30,
        hi_tag_style: HiTagStyle::Sdh,
        mark_default_flag: false,
        utf8_bom: false,
        items: vec![super::SubtitleProfileItemView {
            id: 1,
            language: "en".to_string(),
            forced: false,
            hearing_impaired: HearingImpairedPolicy::Exclude,
            only_when_audio_mismatch: true,
            min_score: 70,
        }],
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };

    assert!(
        super::SubtitleService::evaluate_missing_slots(&renamed_korsub, &profile, &[], Utc::now())
            .is_empty(),
        "renamed KORSUB release must be skipped when skip_hardcoded_subs=true"
    );
    assert_eq!(
        super::SubtitleService::evaluate_missing_slots(&clean_hc_title, &profile, &[], Utc::now())
            .len(),
        1,
        "title containing HC before year must not be skipped"
    );

    profile.skip_hardcoded_subs = false;
    let missing_when_disabled =
        super::SubtitleService::evaluate_missing_slots(&renamed_korsub, &profile, &[], Utc::now());
    assert_eq!(missing_when_disabled.len(), 1);
    assert_eq!(missing_when_disabled[0].language, "en");
}

#[tokio::test]
async fn skip_hardcoded_subs_profile_roundtrip_and_wanted_filter() {
    use marquee_domain::LibraryId;
    use marquee_domain::enums::{HearingImpairedPolicy, HiTagStyle};

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sub_skip_hc.sqlite");
    let pools =
        crate::connect_migrate_and_bootstrap(&format!("sqlite://{}?mode=rwc", db_path.display()))
            .await
            .unwrap();
    let (subs, _, _) = build_test_subtitle_service(pools.clone(), dir.path());

    let profile = subs
        .create_profile(super::SaveSubtitleProfileInput {
            name: "English HC Toggle".to_string(),
            ignore_embedded_pgs: true,
            skip_hardcoded_subs: true,
            auto_sync_timing: true,
            strip_sdh_when_standard: false,
            upgrade_until_score: 100,
            upgrade_window_days: 30,
            hi_tag_style: HiTagStyle::Sdh,
            mark_default_flag: false,
            utf8_bom: false,
            items: vec![super::SaveSubtitleProfileItemInput {
                language: "en".to_string(),
                forced: false,
                hearing_impaired: HearingImpairedPolicy::Exclude,
                only_when_audio_mismatch: true,
                min_score: 70,
            }],
        })
        .await
        .unwrap();
    assert!(profile.skip_hardcoded_subs);

    let (lib_id, _, _, file_id) =
        seed_movie_fixture(&pools, "HardsubMovie", Some("ko"), None).await;
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let f = media_files::Entity::find_by_id(file_id)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: media_files::ActiveModel = f.into();
                am.original_filename =
                    Set(Some("Hardsub.Movie.2024.1080p.KORSUB.HDRip.mkv".to_string()));
                am.update(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    subs.set_library_assignment(
        LibraryId::new(lib_id),
        super::SetSubtitleAssignmentInput {
            subtitle_profile_id: Some(profile.id),
            disabled: false,
            clear: false,
        },
    )
    .await
    .unwrap();

    let wanted_skipped = subs
        .list_wanted_missing(super::SubtitleWantedQuery {
            page: 1,
            page_size: 25,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(wanted_skipped.total, 0);

    let updated = subs
        .update_profile(
            profile.id,
            super::SaveSubtitleProfileInput {
                name: "English HC Toggle".to_string(),
                ignore_embedded_pgs: true,
                skip_hardcoded_subs: false,
                auto_sync_timing: true,
                strip_sdh_when_standard: false,
                upgrade_until_score: 100,
                upgrade_window_days: 30,
                hi_tag_style: HiTagStyle::Sdh,
                mark_default_flag: false,
                utf8_bom: false,
                items: vec![super::SaveSubtitleProfileItemInput {
                    language: "en".to_string(),
                    forced: false,
                    hearing_impaired: HearingImpairedPolicy::Exclude,
                    only_when_audio_mismatch: true,
                    min_score: 70,
                }],
            },
        )
        .await
        .unwrap();
    assert!(!updated.skip_hardcoded_subs);

    let wanted_included = subs
        .list_wanted_missing(super::SubtitleWantedQuery {
            page: 1,
            page_size: 25,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(wanted_included.total, 1);
    assert_eq!(wanted_included.items[0].media_file_id.as_i64(), file_id);

    pools.close_gracefully().await;
}

async fn seed_movie_fixture_with_root(
    pools: &marquee_db::DbPools,
    title: &str,
    root_path: &std::path::Path,
    audio_languages: Option<&str>,
) -> (i64, i64, i64, i64) {
    let now = Utc::now().fixed_offset();
    let title = title.to_string();
    let root_str = root_path.to_string_lossy().to_string();
    let audio_languages = audio_languages.map(str::to_string);
    let target_dir = root_path.join(&title);
    std::fs::create_dir_all(&target_dir).unwrap();
    std::fs::write(target_dir.join(format!("{title}.mkv")), b"fake-video").unwrap();

    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set(format!("Movies-{title}")),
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
                    path: Set(root_str),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set(title.clone()),
                    sort_title: Set(title.to_lowercase()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set(title.clone()),
                    monitored: Set(true),
                    minimum_availability: Set("released".to_string()),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("pinned".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let mf = media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set(format!("{title}.mkv")),
                    size_bytes: Set(10),
                    audio_languages: Set(audio_languages),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((lib.id, item.id, vt.id, mf.id))
            })
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn manual_upload_delete_blocklist_replace_and_backfill_work_end_to_end() {
    use marquee_domain::enums::{SubtitleFormat, SubtitleHistoryAction, SubtitleSource};
    use tokio_util::sync::CancellationToken;

    let dir = TempDir::new().unwrap();
    let media_root = dir.path().join("media");
    let db_path = dir.path().join("sub_engine.sqlite");
    let pools =
        crate::connect_migrate_and_bootstrap(&format!("sqlite://{}?mode=rwc", db_path.display()))
            .await
            .unwrap();
    let (subs, _, _) = build_test_subtitle_service(pools.clone(), dir.path());
    let (lib_id, item_id, _vt_id, file_id) =
        seed_movie_fixture_with_root(&pools, "BladeRunner", &media_root, Some("en")).await;

    // Seed an existing external sidecar on disk so backfill discovers it.
    let sidecar_on_disk = media_root.join("BladeRunner/BladeRunner.fr.srt");
    std::fs::write(
        &sidecar_on_disk,
        "1\n00:00:01,000 --> 00:00:02,000\nBonjour\n",
    )
    .unwrap();
    let backfill = subs
        .run_inventory_backfill(
            Some(marquee_domain::LibraryId::new(lib_id)),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(backfill.files_scanned, 1);
    assert_eq!(backfill.sidecars_discovered, 1);

    // Reject oversized (> 2 MiB) upload and malformed SRT.
    let too_big = subs
        .upload_manual_subtitle(
            MediaFileId::new(file_id),
            super::ManualUploadSubtitleInput {
                language: "en".to_string(),
                format: SubtitleFormat::Srt,
                forced: false,
                hearing_impaired: false,
                filename: Some("big.srt".to_string()),
                raw_bytes: vec![b'a'; super::MAX_MANUAL_SUBTITLE_UPLOAD_BYTES + 1],
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(too_big, crate::error::CoreError::Validation { .. }));

    let invalid = subs
        .upload_manual_subtitle(
            MediaFileId::new(file_id),
            super::ManualUploadSubtitleInput {
                language: "en".to_string(),
                format: SubtitleFormat::Srt,
                forced: false,
                hearing_impaired: false,
                filename: Some("bad.srt".to_string()),
                raw_bytes: b"not a subtitle file at all".to_vec(),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(invalid, crate::error::CoreError::Validation { .. }));

    // Valid upload writes sidecar inside target root and logs `uploaded` history.
    let valid_srt = b"1\n00:00:01,000 --> 00:00:03,000\nHello world\n<script>alert(1)</script>\n";
    let uploaded = subs
        .upload_manual_subtitle(
            MediaFileId::new(file_id),
            super::ManualUploadSubtitleInput {
                language: "eng".to_string(),
                format: SubtitleFormat::Srt,
                forced: false,
                hearing_impaired: false,
                filename: Some("manual.srt".to_string()),
                raw_bytes: valid_srt.to_vec(),
            },
        )
        .await
        .unwrap();
    assert_eq!(uploaded.source, SubtitleSource::Manual);
    assert_eq!(uploaded.language, "en");
    let written_path = media_root
        .join("BladeRunner")
        .join(uploaded.relative_path.as_deref().unwrap());
    let written_text = std::fs::read_to_string(&written_path).unwrap();
    assert!(written_text.contains("Hello world"));
    assert!(!written_text.contains("<script>"));

    // Delete external subtitle removes file and DB row.
    subs.delete_subtitle(uploaded.id).await.unwrap();
    assert!(!written_path.exists());

    // Refuse deleting embedded tracks.
    let emb = pools
        .write_tx(|tx| {
            Box::pin(async move {
                media_subtitles::ActiveModel {
                    media_file_id: Set(file_id),
                    source: Set("embedded".to_string()),
                    stream_index: Set(Some(2)),
                    relative_path: Set(None),
                    language: Set("en".to_string()),
                    format: Set("srt".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set(false),
                    is_upgradeable: Set(false),
                    timing_synced: Set(false),
                    discovered_at: Set(Utc::now().fixed_offset()),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await
        .unwrap();
    assert!(matches!(
        subs.delete_subtitle(emb.id).await,
        Err(crate::error::CoreError::Validation { .. })
    ));

    // Blocklist & replace inserts into `subtitle_blocklist` and deletes sidecar.
    let prov_sub = pools
        .write_tx(|tx| {
            let rel = "BladeRunner.es.srt".to_string();
            Box::pin(async move {
                media_subtitles::ActiveModel {
                    media_file_id: Set(file_id),
                    source: Set("provider".to_string()),
                    stream_index: Set(None),
                    relative_path: Set(Some(rel)),
                    language: Set("es".to_string()),
                    format: Set("srt".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set(false),
                    provider_type: Set(Some("opensubtitles".to_string())),
                    provider_sub_id: Set(Some("os-999".to_string())),
                    match_score: Set(Some(92)),
                    is_upgradeable: Set(true),
                    timing_synced: Set(false),
                    discovered_at: Set(Utc::now().fixed_offset()),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await
        .unwrap();
    std::fs::write(media_root.join("BladeRunner/BladeRunner.es.srt"), b"hola").unwrap();
    let _ = subs
        .blocklist_and_replace_subtitle(prov_sub.id, Some("Out of sync".to_string()), true)
        .await
        .unwrap();
    assert!(!media_root.join("BladeRunner/BladeRunner.es.srt").exists());
    let bl = subs.list_blocklist(Some(MediaFileId::new(file_id)), 50).await.unwrap();
    assert_eq!(bl.len(), 1);
    assert_eq!(bl[0].provider_sub_id, "os-999");

    let hist = subs
        .list_history(Some(marquee_domain::MediaItemId::new(item_id)), None, 50)
        .await
        .unwrap();
    assert!(hist.iter().any(|h| h.action == SubtitleHistoryAction::Uploaded));
    assert!(hist.iter().any(|h| h.action == SubtitleHistoryAction::Deleted));
    assert!(hist.iter().any(|h| h.action == SubtitleHistoryAction::Blocklisted));

    // Read-Only Safe Mode blocks subtitle uploads.
    let mut mm = crate::media_fs::load_media_management_config(&subs.config_store)
        .await
        .unwrap();
    mm.read_only_mode = true;
    crate::media_fs::save_media_management_config(&subs.config_store, mm)
        .await
        .unwrap();
    assert!(matches!(
        subs.upload_manual_subtitle(
            MediaFileId::new(file_id),
            super::ManualUploadSubtitleInput {
                language: "en".to_string(),
                format: SubtitleFormat::Srt,
                forced: false,
                hearing_impaired: false,
                filename: None,
                raw_bytes: valid_srt.to_vec(),
            },
        )
        .await,
        Err(crate::error::CoreError::Forbidden(_))
    ));

    pools.close_gracefully().await;
}

#[tokio::test]
async fn fix_subtitle_issue_enforces_perms_and_enqueues_remediation() {
    use marquee_db::entities::media_issues;
    use std::collections::BTreeSet;

    let dir = TempDir::new().unwrap();
    let media_root = dir.path().join("media");
    let db_path = dir.path().join("sub_fix.sqlite");
    let pools =
        crate::connect_migrate_and_bootstrap(&format!("sqlite://{}?mode=rwc", db_path.display()))
            .await
            .unwrap();
    let (subs, _, _) = build_test_subtitle_service(pools.clone(), dir.path());
    let (_, item_id, vt_id, file_id) =
        seed_movie_fixture_with_root(&pools, "Arrival", &media_root, Some("en")).await;
    let now = Utc::now().fixed_offset();

    let auth = crate::auth::AuthService::new(pools.clone());
    let iam = crate::iam::IamService::new(pools.clone(), auth);
    let created_user = iam
        .create_user(
            crate::iam::CreateUserInput {
                username: "sub_mgr".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPass123!")),
                role_ids: vec![],
                disabled: false,
            },
            None,
            crate::auth::AuditContext::default(),
        )
        .await
        .unwrap();
    let issue_id = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let iss = media_issues::ActiveModel {
                    media_item_id: Set(item_id),
                    version_target_id: Set(Some(vt_id)),
                    media_file_id: Set(Some(file_id)),
                    category: Set("subtitle".to_string()),
                    status: Set("open".to_string()),
                    description: Set("Missing English subs".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(iss.id)
            })
        })
        .await
        .unwrap();

    let actor_no_perm = crate::auth::AuthPrincipal {
        user_id: created_user.id,
        username: "sub_mgr".to_string(),
        email: None,
        roles: vec![],
        permissions: BTreeSet::new(),
        auth_method: crate::auth::AuthMethod::Session,
        api_key_id: None,
        session_token_hash: None,
        session_provider: None,
        session_subject: None,
        credential_expires_at: None,
        auth_epoch: 0,
    };
    let denied = subs
        .fix_subtitle_issue(
            &actor_no_perm,
            issue_id,
            super::FixSubtitleIssueInput {
                action: "replace".to_string(),
                language: Some("en".to_string()),
                blocklist_current: true,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(denied, crate::error::CoreError::Forbidden(_)));

    // Grant requests.manage via Core IAM service contract (keeps sidecar boundary pure).
    iam.set_user_permission_overrides(
        created_user.id,
        vec![crate::iam::PermissionOverrideInput {
            permission: "requests.manage".to_string(),
            effect: marquee_domain::PermissionEffect::Grant,
        }],
        None,
        crate::auth::AuditContext::default(),
    )
    .await
    .unwrap();

    let res = subs
        .fix_subtitle_issue(
            &actor_no_perm,
            issue_id,
            super::FixSubtitleIssueInput {
                action: "replace".to_string(),
                language: Some("en".to_string()),
                blocklist_current: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(res.media_file_id.as_i64(), file_id);
    assert!(res.job_id.is_some());

    let iss_after = media_issues::Entity::find_by_id(issue_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(iss_after.status, "remediating");
    assert_eq!(iss_after.remediation_kind.as_deref(), Some("fix_subtitles"));

    pools.close_gracefully().await;
}

#[tokio::test]
async fn audit_hardening_issue_auto_resolve_provider_type_guard_sync_validation_and_reason_bound() {
    use marquee_db::entities::{
        episodes, media_file_episodes, media_issues,
    };
    use marquee_domain::enums::{MediaType, SubtitleFormat, SubtitleProviderType};
    use crate::hooks::SubtitleIssueHook;
    use crate::subtitles::{SaveSubtitleProviderInput, TestSubtitleProviderInput};

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("audit_sub.db");
    let pools =
        crate::connect_migrate_and_bootstrap(&format!("sqlite://{}?mode=rwc", db_path.display()))
            .await
            .unwrap();

    let now = Utc::now().fixed_offset();
    let (lib_id, item_id, vt_id, file1_id, ep1_id, ep2_id, root_path, target_dir) = pools
        .write_tx(|tx| {
            let root_p = tmp.path().join("tv");
            std::fs::create_dir_all(root_p.join("Show/Subs")).unwrap();
            let vid = root_p.join("Show/Show.S01E01.mkv");
            std::fs::write(&vid, b"video").unwrap();
            std::fs::write(root_p.join("Show/Show.S01E01.en.srt"), b"1\n00:00:01,000 --> 00:00:02,000\nHi\n").unwrap();
            std::fs::write(root_p.join("Show/Subs/Show.S01E01.es.srt"), b"1\n00:00:01,000 --> 00:00:02,000\nHola\n").unwrap();
            let td = root_p.join("Show");
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("TV".to_string()),
                    media_type: Set("series".to_string()),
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
                .await
                .unwrap();
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(root_p.to_string_lossy().to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                let item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Show".to_string()),
                    sort_title: Set("show".to_string()),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Show".to_string()),
                    monitored: Set(true),
                    minimum_availability: Set("released".to_string()),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    use_season_folders: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                let s1 = marquee_db::entities::seasons::ActiveModel {
                    media_item_id: Set(item.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                let s2 = marquee_db::entities::seasons::ActiveModel {
                    media_item_id: Set(item.id),
                    season_number: Set(2),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(item.id),
                    season_id: Set(s1.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(item.id),
                    season_id: Set(s2.id),
                    season_number: Set(2),
                    episode_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                let f1 = media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set("Show.S01E01.mkv".to_string()),
                    size_bytes: Set(5),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                media_file_episodes::ActiveModel {
                    media_file_id: Set(f1.id),
                    episode_id: Set(ep1.id),
                }
                .insert(tx)
                .await
                .unwrap();
                Ok::<_, crate::error::CoreError>((lib.id, item.id, vt.id, f1.id, ep1.id, ep2.id, root_p, td))
            })
        })
        .await
        .unwrap();

    // 1. Unscoped single-target subtitle issue persists target/file on remediating and
    //    season-2 issue does NOT falsely resolve when season-1 subtitle updates.
    let (unscoped_issue_id, s2_issue_id, sub_ext_id, sub_emb_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let u = media_issues::ActiveModel {
                    media_item_id: Set(item_id),
                    version_target_id: Set(None),
                    media_file_id: Set(None),
                    category: Set("subtitle".to_string()),
                    status: Set("open".to_string()),
                    description: Set("Missing sub".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                let s2 = media_issues::ActiveModel {
                    media_item_id: Set(item_id),
                    version_target_id: Set(Some(vt_id)),
                    season_number: Set(Some(2)),
                    media_file_id: Set(None),
                    category: Set("subtitle".to_string()),
                    status: Set("open".to_string()),
                    description: Set("Season 2 bad sub".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                let ext = media_subtitles::ActiveModel {
                    media_file_id: Set(file1_id),
                    source: Set("sidecar".to_string()),
                    relative_path: Set(Some("Show.S01E01.en.srt".to_string())),
                    language: Set("en".to_string()),
                    format: Set("srt".to_string()),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                let emb = media_subtitles::ActiveModel {
                    media_file_id: Set(file1_id),
                    source: Set("embedded".to_string()),
                    stream_index: Set(Some(1)),
                    language: Set("en".to_string()),
                    format: Set("pgs".to_string()),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                Ok::<_, crate::error::CoreError>((u.id, s2.id, ext.id, emb.id))
            })
        })
        .await
        .unwrap();

    let _ = (lib_id, ep1_id, ep2_id, root_path, MediaType::Series, SubtitleFormat::Srt);
    let (subs, _, req_svc) = build_test_subtitle_service(pools.clone(), tmp.path());

    let target = req_svc.load_subtitle_issue_target(unscoped_issue_id).await.unwrap();
    pools
        .write_tx(|tx| {
            let r = req_svc.clone();
            let t = target.clone();
            Box::pin(async move {
                r.mark_subtitle_issue_remediating_tx(tx, &t, "working").await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();
    let u_mid = media_issues::Entity::find_by_id(unscoped_issue_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(u_mid.version_target_id, Some(vt_id));
    assert_eq!(u_mid.media_file_id, Some(file1_id));

    pools
        .write_tx(|tx| {
            let r = req_svc.clone();
            Box::pin(async move {
                r.auto_resolve_subtitle_issues_tx(
                    tx,
                    MediaFileId::new(file1_id),
                    VersionTargetId::new(vt_id),
                    "fixed",
                )
                .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();
    let u_after = media_issues::Entity::find_by_id(unscoped_issue_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    let s2_after = media_issues::Entity::find_by_id(s2_issue_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(u_after.status, "resolved");
    assert_eq!(s2_after.status, "open", "Season 2 issue must not resolve from Season 1 file");

    // 3. blocklist_and_replace_subtitle rejects >255-char reason BEFORE deleting file on disk.
    let err = subs
        .blocklist_and_replace_subtitle(sub_ext_id, Some("x".repeat(256)), false)
        .await
        .unwrap_err();
    assert!(matches!(err, crate::error::CoreError::Validation { .. }));
    assert!(target_dir.join("Show.S01E01.en.srt").exists(), "file must remain on disk");

    // 4. enqueue_sync_subtitle_timing rejects missing (404), embedded (400), and read-only (403).
    assert!(matches!(
        subs.enqueue_sync_subtitle_timing(999_999_999, None).await.unwrap_err(),
        crate::error::CoreError::NotFound(_)
    ));
    assert!(matches!(
        subs.enqueue_sync_subtitle_timing(sub_emb_id, None).await.unwrap_err(),
        crate::error::CoreError::Validation { .. }
    ));

    // 5. Provider credential reuse rejected on provider_type change.
    let created_prov = subs
        .create_provider(SaveSubtitleProviderInput {
            name: "OS-Guard".to_string(),
            provider_type: SubtitleProviderType::OpenSubtitles,
            enabled: true,
            priority: 10,
            base_url: Some("https://api.opensubtitles.com/api/v1".to_string()),
            username: None,
            api_key: Some("secret-key-123".to_string().into()),
            password: None,
            clear_api_key: false,
            clear_password: false,
            allow_insecure_tls: false,
        })
        .await
        .unwrap();
    assert!(matches!(
        subs.update_provider(
            created_prov.id,
            SaveSubtitleProviderInput {
                name: "OS-Guard".to_string(),
                provider_type: SubtitleProviderType::SubDl,
                enabled: true,
                priority: 10,
                base_url: Some("https://api.opensubtitles.com/api/v1".to_string()),
                username: None,
                api_key: None,
                password: None,
                clear_api_key: false,
                clear_password: false,
                allow_insecure_tls: false,
            },
        )
        .await
        .unwrap_err(),
        crate::error::CoreError::Validation { .. }
    ));
    assert!(matches!(
        subs.test_provider(TestSubtitleProviderInput {
            provider_id: Some(created_prov.id),
            provider_type: SubtitleProviderType::SubDl,
            base_url: None,
            username: None,
            api_key: None,
            password: None,
            clear_api_key: false,
            clear_password: false,
            allow_insecure_tls: false,
        })
        .await
        .unwrap_err(),
        crate::error::CoreError::Validation { .. }
    ));

    // Read-Only Safe Mode must reject enqueue_sync_subtitle_timing immediately with 403.
    let mut mm = crate::media_fs::load_media_management_config(&subs.config_store)
        .await
        .unwrap();
    mm.read_only_mode = true;
    crate::media_fs::save_media_management_config(&subs.config_store, mm)
        .await
        .unwrap();
    assert!(matches!(
        subs.enqueue_sync_subtitle_timing(sub_ext_id, None).await.unwrap_err(),
        crate::error::CoreError::Forbidden(_)
    ));

    pools.close_gracefully().await;
}

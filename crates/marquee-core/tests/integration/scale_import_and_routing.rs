use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use marquee_core::{
    AppRuntime, CreateLibraryInput, CreateRoutingRuleInput, CreateVersionTargetInput,
    EvaluateRoutingInput, ImportFileRequest, ImportMode, LibraryBrowseQuery, LibraryView,
    MoveCollisionAction, MoveTargetRequest, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
    ReconcilePreviewFilter, RootFolderView, SaveQualityProfileInput, UpdateVersionTargetInput,
    UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput, VersionsSettings,
};
use marquee_db::entities::{
    activity_history, episodes, media_file_episodes, media_files, outbox_events,
};
use marquee_domain::quality::QualityTierConfig;
use marquee_domain::{
    CollisionLevel, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId, HdrMatchMode,
    ImportConflictPolicy, MediaItemId, MediaType, MinimumAvailability, MonitorPreset, ProfileMode,
    QualityProfileId, RoutingConditions, RoutingMode, RoutingStage, ScanProfileMode, SeriesType,
    SourceKind, VersionFolderLayout, VirtualMediaType,
};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

async fn test_runtime(db_name: &str, use_hardlinks: bool) -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime_without_ffprobe(db_name, use_hardlinks).await
}

fn tier(name: &str) -> QualityTierConfig {
    QualityTierConfig {
        name: name.to_string(),
        allowed: true,
        min_mb_per_min: None,
        max_mb_per_min: None,
        group: None,
    }
}

async fn create_library_with_root(
    rt: &AppRuntime,
    dir: &TempDir,
    name: &str,
    folder_slug: &str,
    media_type: MediaType,
    default_profile: Option<QualityProfileId>,
    use_season_folders: bool,
) -> (LibraryView, RootFolderView) {
    let root_path = dir.path().join(folder_slug);
    std::fs::create_dir_all(&root_path).unwrap();
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: name.to_string(),
            media_type,
            default_quality_profile_id: default_profile,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: use_season_folders,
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
        .add_root_folder(lib.id, &root_path.to_string_lossy(), true)
        .await
        .unwrap();
    (lib, rf)
}

async fn create_profiles(
    rt: &AppRuntime,
) -> (
    QualityProfileId,
    QualityProfileId,
    QualityProfileId,
    QualityProfileId,
) {
    let movie_all = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "Movie 4K+1080p".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Remux-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                tier("Remux-2160p"),
                tier("WEBDL-2160p"),
                tier("Bluray-1080p"),
                tier("WEBDL-1080p"),
            ],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    let movie_1080 = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "Movie 1080p Only".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![tier("Bluray-1080p"), tier("WEBDL-1080p")],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    let tv_1080 = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "TV 1080p".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![tier("WEBDL-1080p"), tier("WEBDL-720p")],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    let tv_4k = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "TV 4K".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![tier("WEBDL-2160p")],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    (movie_all.id, movie_1080.id, tv_1080.id, tv_4k.id)
}

async fn genre_id_by_name(rt: &AppRuntime, name: &str) -> GenreId {
    rt.read_models
        .list_genres()
        .await
        .unwrap()
        .into_iter()
        .find(|(_, g)| g.eq_ignore_ascii_case(name))
        .map(|(id, _)| id)
        .unwrap_or_else(|| panic!("expected genre '{name}' to exist"))
}

async fn list_show_episodes(
    rt: &AppRuntime,
    media_item_id: MediaItemId,
) -> Vec<(EpisodeId, i32, i32)> {
    episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(media_item_id.as_i64()))
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(rt.db.read().conn())
        .await
        .unwrap()
        .into_iter()
        .map(|e| (EpisodeId::new(e.id), e.season_number, e.episode_number))
        .collect()
}

/// Full-scale end-to-end import of 3,000 movies and 50 TV shows (with multi-version
/// targets across and within libraries) exercising live multi-library routing rules,
/// single-hop import relocation, rollups, read models, and filesystem verification.
#[tokio::test]
async fn import_3000_movies_and_50_shows_with_multi_library_routing_and_versions() {
    let started = Instant::now();
    let (dir, rt) = test_runtime("scale_3000_movies_50_shows.sqlite", true).await;
    let (movie_all_prof, movie_1080_prof, tv_1080_prof, tv_4k_prof) = create_profiles(&rt).await;

    // 1. Create 8 libraries (5 Movie + 3 Series).
    let (mov_std, mov_std_rf) = create_library_with_root(
        &rt,
        &dir,
        "Movies",
        "movies-std",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_4k, mov_4k_rf) = create_library_with_root(
        &rt,
        &dir,
        "4K Movies",
        "movies-4k",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_kids, mov_kids_rf) = create_library_with_root(
        &rt,
        &dir,
        "Kids Movies",
        "movies-kids",
        MediaType::Movie,
        Some(movie_1080_prof),
        false,
    )
    .await;
    let (mov_anime, mov_anime_rf) = create_library_with_root(
        &rt,
        &dir,
        "Anime Movies",
        "movies-anime",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_special, mov_special_rf) = create_library_with_root(
        &rt,
        &dir,
        "Special Editions",
        "movies-special",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;

    let (tv_std, tv_std_rf) = create_library_with_root(
        &rt,
        &dir,
        "TV Shows",
        "tv-std",
        MediaType::Series,
        Some(tv_1080_prof),
        true,
    )
    .await;
    let (tv_4k, tv_4k_rf) = create_library_with_root(
        &rt,
        &dir,
        "4K TV Shows",
        "tv-4k",
        MediaType::Series,
        Some(tv_4k_prof),
        true,
    )
    .await;
    let (tv_anime, tv_anime_rf) = create_library_with_root(
        &rt,
        &dir,
        "Anime Series",
        "tv-anime",
        MediaType::Series,
        Some(tv_1080_prof),
        true,
    )
    .await;

    // Seed genres via a throwaway lookup item? Better: create the first movie with all
    // genres or upsert the genres naturally by seeding the first few items — let's seed
    // the genre rows by upserting Movie #1 first with all three genre names, or just
    // create a seed movie? Even cleaner: upsert Movie #0 with Drama, then create the
    // genre-based rules after seeding the three genre names via catalog upserts.
    // To keep exact count == 3,000, we upsert Movies 0, 1, 2 first (which represent
    // Animation, Family, Action/Drama) so their genres exist before creating the rules.
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();

    // Deterministic category buckets for 3,000 movies:
    //   0..200     -> Anime Movies (ja + Animation, 2160p HDR10 -> tests P10 beats P40!)
    //   200..500   -> Kids Movies (G/PG + Family, 1080p)
    //   500..750   -> Special Editions (Director's Cut / Extended / IMAX, 1080p/2160p)
    //   750..1500  -> 4K HDR Movies (2160p HDR10 / DV / HDR10+)
    //   1500..1650 -> 4K SDR Movies (2160p SDR -> stays in Movies, verifies HdrOnly!)
    //   1650..1750 -> Pinned 4K HDR Movies (RoutingMode::Pinned -> stays in Movies!)
    //   1750..3000 -> Standard 1080p Movies -> stays in Movies
    const TOTAL_MOVIES: usize = 3_000;
    const ANIME_END: usize = 200;
    const KIDS_END: usize = 500;
    const SPECIAL_END: usize = 750;
    const UHD_HDR_END: usize = 1_500;
    const UHD_SDR_END: usize = 1_650;
    const PINNED_END: usize = 1_750;

    // Pre-create one movie per genre bucket (indices 0, 200, 1750) so genres exist
    // before we register the genre-scoped routing rules.
    let mut movie_items = Vec::with_capacity(TOTAL_MOVIES);
    for i in 0..TOTAL_MOVIES {
        let year = 1980 + (i as i32 % 46);
        let (title, rating, lang, genres): (String, &str, &str, Vec<String>) = if i < ANIME_END {
            (
                format!("Anime Film {:04}", i + 1),
                "PG-13",
                "ja",
                vec!["Animation".to_string(), "Adventure".to_string()],
            )
        } else if i < KIDS_END {
            let r = if i % 2 == 0 { "G" } else { "PG" };
            (
                format!("Kids Film {:04}", i + 1),
                r,
                "en",
                vec!["Family".to_string(), "Animation".to_string()],
            )
        } else if i < SPECIAL_END {
            (
                format!("Special Film {:04}", i + 1),
                "R",
                "en",
                vec!["Sci-Fi".to_string(), "Action".to_string()],
            )
        } else if i < UHD_HDR_END {
            (
                format!("UltraHD Film {:04}", i + 1),
                "PG-13",
                "en",
                vec!["Action".to_string(), "Thriller".to_string()],
            )
        } else if i < UHD_SDR_END {
            (
                format!("UHD SDR Film {:04}", i + 1),
                "PG-13",
                "en",
                vec!["Drama".to_string()],
            )
        } else if i < PINNED_END {
            (
                format!("Pinned Film {:04}", i + 1),
                "R",
                "en",
                vec!["Crime".to_string()],
            )
        } else {
            (
                format!("Standard Film {:04}", i + 1),
                "PG-13",
                "en",
                vec!["Drama".to_string()],
            )
        };

        let item = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title,
                year: Some(year),
                overview: None,
                status: Some("Released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(115),
                content_rating: Some(rating.to_string()),
                original_language: Some(lang.to_string()),
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(ExternalIdProvider::TmdbMovie, format!("{}", 100_000 + i))],
                aliases: vec![],
                genres,
                synced_now: false,
            })
            .await
            .unwrap();
        movie_items.push((i, year, item));
    }

    let animation_genre = genre_id_by_name(&rt, "Animation").await;
    let family_genre = genre_id_by_name(&rt, "Family").await;

    // 2. Register priority-ordered multi-library routing rules.
    let rule_anime_mov = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Anime Movies".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_anime.id,
            target_root_folder_id: mov_anime_rf.id,
            default_label: Some("Anime".to_string()),
            conditions: RoutingConditions {
                genre_ids: vec![animation_genre],
                original_languages: vec!["ja".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let rule_kids_mov = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Kids Movies".to_string(),
            priority: Some(20),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_kids.id,
            target_root_folder_id: mov_kids_rf.id,
            default_label: Some("Kids".to_string()),
            conditions: RoutingConditions {
                genre_ids: vec![family_genre],
                content_ratings: vec!["G".to_string(), "PG".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let rule_special_mov = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Special Editions".to_string(),
            priority: Some(30),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_special.id,
            target_root_folder_id: mov_special_rf.id,
            default_label: Some("Special Edition".to_string()),
            conditions: RoutingConditions {
                edition_regex: Some("Director'?s Cut|Extended|IMAX".to_string()),
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let rule_4k_mov = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "4K HDR Movies".to_string(),
            priority: Some(40),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_4k.id,
            target_root_folder_id: mov_4k_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                resolutions: vec!["2160p".to_string()],
                hdr_mode: HdrMatchMode::HdrOnly,
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // Series rules (evaluated at Add/Reconcile stages).
    rt.routing
        .create_rule(CreateRoutingRuleInput {
            name: "Anime Series".to_string(),
            priority: Some(50),
            enabled: true,
            media_type: MediaType::Series,
            target_library_id: tv_anime.id,
            target_root_folder_id: tv_anime_rf.id,
            default_label: Some("Anime".to_string()),
            conditions: RoutingConditions {
                genre_ids: vec![animation_genre],
                original_languages: vec!["ja".to_string()],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    rt.routing
        .create_rule(CreateRoutingRuleInput {
            name: "4K TV Shows".to_string(),
            priority: Some(60),
            enabled: true,
            media_type: MediaType::Series,
            target_library_id: tv_4k.id,
            target_root_folder_id: tv_4k_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                quality_profile_ids: vec![tv_4k_prof],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // 3. Create initial targets in Standard Movies and import all 3,000 movies.
    let mut primary_movie_targets = Vec::with_capacity(TOTAL_MOVIES);
    for (i, year, item) in &movie_items {
        let folder = format!("{} ({})", item.title, year);
        let edition = if *i >= KIDS_END && *i < SPECIAL_END {
            match i % 3 {
                0 => Some("Director's Cut".to_string()),
                1 => Some("Extended".to_string()),
                _ => Some("IMAX".to_string()),
            }
        } else {
            None
        };

        let vt = rt
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: mov_std.id,
                root_folder_id: mov_std_rf.id,
                label: "Default".to_string(),
                folder_path: folder,
                quality_profile_id: Some(movie_all_prof),
                monitored: true,
                monitor_preset: MonitorPreset::All,
                edition: edition.clone(),
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                source_kind: SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
            })
            .await
            .unwrap();

        // Mark pinned bucket as RoutingMode::Pinned before import.
        if *i >= UHD_SDR_END && *i < PINNED_END {
            rt.targets
                .update_target(
                    vt.summary.id,
                    UpdateVersionTargetInput {
                        routing_mode: Some(RoutingMode::Pinned),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }

        let filename = if *i < ANIME_END {
            format!("Anime.Film.{:04}.{}.2160p.WEB-DL.HDR10.x265-GRP.mkv", i + 1, year)
        } else if *i < KIDS_END {
            format!("Kids.Film.{:04}.{}.1080p.BluRay.x264-GRP.mkv", i + 1, year)
        } else if *i < SPECIAL_END {
            let ed_tok = match i % 3 {
                0 => "Directors.Cut",
                1 => "Extended",
                _ => "IMAX",
            };
            format!(
                "Special.Film.{:04}.{}.{}.2160p.WEB-DL.HDR10.x265-GRP.mkv",
                i + 1,
                year,
                ed_tok
            )
        } else if *i < UHD_HDR_END {
            let hdr_tok = match i % 3 {
                0 => "HDR10",
                1 => "DV.HDR10",
                _ => "HDR10Plus",
            };
            format!(
                "UltraHD.Film.{:04}.{}.2160p.Remux.{}.HEVC-GRP.mkv",
                i + 1,
                year,
                hdr_tok
            )
        } else if *i < UHD_SDR_END {
            format!("UHD.SDR.Film.{:04}.{}.2160p.WEB-DL.x265-GRP.mkv", i + 1, year)
        } else if *i < PINNED_END {
            format!("Pinned.Film.{:04}.{}.2160p.WEB-DL.HDR10.x265-GRP.mkv", i + 1, year)
        } else {
            format!("Standard.Film.{:04}.{}.1080p.WEB-DL.x264-GRP.mkv", i + 1, year)
        };

        let src_path = dl_dir.join(&filename);
        std::fs::write(&src_path, format!("movie-payload-{i:04}").as_bytes()).unwrap();

        rt.importer
            .import_file(ImportFileRequest {
                source_path: src_path,
                version_target_id: vt.summary.id,
                episode_ids: vec![],
                mode: ImportMode::HardlinkOrCopy,
                replace_existing: true,
                tracked_download_id: None,
                source_title: Some(filename.trim_end_matches(".mkv").to_string()),
                protocol: None,
                indexer_name: None,
                download_client_name: None,
            })
            .await
            .unwrap();

        primary_movie_targets.push((*i, vt.summary.id));
    }

    // 4. Add 60 multi-version second movie targets:
    //    - 30 cross-library dual versions: 1080p version in Standard Movies for movies
    //      whose primary version was relocated to 4K Movies (indices 750..780).
    //    - 30 same-library dual versions: second labeled version in Standard Movies
    //      for standard movies (indices 1750..1780).
    for offset in 0..30 {
        let (idx, year, item) = &movie_items[SPECIAL_END + offset];
        let second_vt = rt
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: mov_std.id,
                root_folder_id: mov_std_rf.id,
                label: "1080p".to_string(),
                folder_path: format!("{} ({})", item.title, year),
                quality_profile_id: Some(movie_1080_prof),
                monitored: true,
                monitor_preset: MonitorPreset::All,
                edition: None,
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                source_kind: SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
            })
            .await
            .unwrap();
        let fname = format!(
            "UltraHD.Film.{:04}.{}.1080p.BluRay.x264-GRP.mkv",
            idx + 1,
            year
        );
        let src = dl_dir.join(&fname);
        std::fs::write(&src, format!("dual-cross-1080p-{offset}").as_bytes()).unwrap();
        rt.importer
            .import_file(ImportFileRequest {
                source_path: src,
                version_target_id: second_vt.summary.id,
                episode_ids: vec![],
                mode: ImportMode::HardlinkOrCopy,
                replace_existing: true,
                tracked_download_id: None,
                source_title: Some(fname.trim_end_matches(".mkv").to_string()),
                protocol: None,
                indexer_name: None,
                download_client_name: None,
            })
            .await
            .unwrap();
    }

    for offset in 0..30 {
        let (idx, year, item) = &movie_items[PINNED_END + offset];
        let second_vt = rt
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: mov_std.id,
                root_folder_id: mov_std_rf.id,
                label: "Theatrical".to_string(),
                folder_path: format!("{} ({}) [Theatrical]", item.title, year),
                quality_profile_id: Some(movie_1080_prof),
                monitored: true,
                monitor_preset: MonitorPreset::All,
                edition: Some("Theatrical".to_string()),
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                source_kind: SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
            })
            .await
            .unwrap();
        let fname = format!(
            "Standard.Film.{:04}.{}.Theatrical.1080p.BluRay.x264-GRP.mkv",
            idx + 1,
            year
        );
        let src = dl_dir.join(&fname);
        std::fs::write(&src, format!("dual-same-lib-{offset}").as_bytes()).unwrap();
        rt.importer
            .import_file(ImportFileRequest {
                source_path: src,
                version_target_id: second_vt.summary.id,
                episode_ids: vec![],
                mode: ImportMode::HardlinkOrCopy,
                replace_existing: true,
                tracked_download_id: None,
                source_title: Some(fname.trim_end_matches(".mkv").to_string()),
                protocol: None,
                indexer_name: None,
                download_client_name: None,
            })
            .await
            .unwrap();
    }

    // 5. Create & import 50 TV shows (2 seasons × 4 episodes = 8 episodes each = 400 base episodes),
    //    plus 10 cross-library 4K second versions on standard shows (+80 episodes = 480 episode imports).
    //    Every 5th standard show imports S01E01E02 as a single multi-episode file.
    const TOTAL_SHOWS: usize = 50;
    let mut expected_series_files: i64 = 0;

    for s in 0..TOTAL_SHOWS {
        let year = 2010 + (s as i32 % 16);
        let is_anime = s >= 40;
        let is_4k_primary = (30..40).contains(&s);
        let title = if is_anime {
            format!("Anime Show {:02}", s + 1)
        } else if is_4k_primary {
            format!("UltraHD Show {:02}", s + 1)
        } else {
            format!("Standard Show {:02}", s + 1)
        };

        let show = rt
            .catalog
            .upsert_series(UpsertSeriesInput {
                media_type: MediaType::Series,
                title: title.clone(),
                year: Some(year),
                overview: None,
                status: Some("Continuing".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(45),
                content_rating: Some("TV-14".to_string()),
                original_language: Some(if is_anime { "ja" } else { "en" }.to_string()),
                series_type: if is_anime {
                    SeriesType::Anime
                } else {
                    SeriesType::Standard
                },
                broadcast_type: None,
                network_name: Some("MockNet".to_string()),
                episode_ordering: EpisodeOrdering::TmdbAired,
                tmdb_episode_group_id: None,
                external_ids: vec![(ExternalIdProvider::TmdbTv, format!("{}", 500_000 + s))],
                aliases: vec![],
                genres: if is_anime {
                    vec!["Animation".to_string()]
                } else {
                    vec!["Drama".to_string()]
                },
                synced_now: false,
            })
            .await
            .unwrap();

        let seasons: Vec<UpsertSeasonInput> = (1..=2)
            .map(|sn| UpsertSeasonInput {
                season_number: sn,
                name: Some(format!("Season {sn}")),
                overview: None,
                poster_url: None,
                air_date: Some(format!("{year}-01-01")),
                episodes: (1..=4)
                    .map(|en| UpsertEpisodeInput {
                        episode_number: en,
                        absolute_number: if is_anime {
                            Some((sn - 1) * 4 + en)
                        } else {
                            None
                        },
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some(format!("Episode S{sn:02}E{en:02}")),
                        overview: None,
                        air_date: Some(format!("{year}-01-{:02}", en)),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    })
                    .collect(),
            })
            .collect();
        rt.catalog
            .sync_seasons_and_episodes(show.id, seasons, None)
            .await
            .unwrap();

        let all_eps = list_show_episodes(&rt, show.id).await;
        assert_eq!(all_eps.len(), 8);

        let (dest_lib_id, dest_rf_id, prof_id, label) = if is_anime {
            (tv_anime.id, tv_anime_rf.id, tv_1080_prof, "Anime")
        } else if is_4k_primary {
            (tv_4k.id, tv_4k_rf.id, tv_4k_prof, "4K")
        } else {
            (tv_std.id, tv_std_rf.id, tv_1080_prof, "Default")
        };

        let show_vt = rt
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: show.id,
                library_id: dest_lib_id,
                root_folder_id: dest_rf_id,
                label: label.to_string(),
                folder_path: format!("{title} ({year})"),
                quality_profile_id: Some(prof_id),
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

        let use_multi_ep = !is_anime && !is_4k_primary && s % 5 == 0;
        let quality_tok = if is_4k_primary {
            "2160p.WEB-DL.HDR10.x265"
        } else {
            "1080p.WEB-DL.x264"
        };

        let mut ep_idx = 0;
        while ep_idx < all_eps.len() {
            if use_multi_ep && ep_idx == 0 {
                let (e1_id, _, _) = all_eps[0];
                let (e2_id, _, _) = all_eps[1];
                let fname = format!(
                    "{}.S01E01E02.{}-GRP.mkv",
                    title.replace(' ', "."),
                    quality_tok
                );
                let src = dl_dir.join(&fname);
                std::fs::write(&src, format!("multi-ep-{s}").as_bytes()).unwrap();
                rt.importer
                    .import_file(ImportFileRequest {
                        source_path: src,
                        version_target_id: show_vt.summary.id,
                        episode_ids: vec![e1_id, e2_id],
                        mode: ImportMode::HardlinkOrCopy,
                        replace_existing: true,
                        tracked_download_id: None,
                        source_title: Some(fname.trim_end_matches(".mkv").to_string()),
                        protocol: None,
                        indexer_name: None,
                        download_client_name: None,
                    })
                    .await
                    .unwrap();
                expected_series_files += 1;
                ep_idx += 2;
            } else {
                let (ep_id, sn, en) = all_eps[ep_idx];
                let fname = format!(
                    "{}.S{:02}E{:02}.{}-GRP.mkv",
                    title.replace(' ', "."),
                    sn,
                    en,
                    quality_tok
                );
                let src = dl_dir.join(&fname);
                std::fs::write(&src, format!("ep-{s}-{ep_idx}").as_bytes()).unwrap();
                rt.importer
                    .import_file(ImportFileRequest {
                        source_path: src,
                        version_target_id: show_vt.summary.id,
                        episode_ids: vec![ep_id],
                        mode: ImportMode::HardlinkOrCopy,
                        replace_existing: true,
                        tracked_download_id: None,
                        source_title: Some(fname.trim_end_matches(".mkv").to_string()),
                        protocol: None,
                        indexer_name: None,
                        download_client_name: None,
                    })
                    .await
                    .unwrap();
                expected_series_files += 1;
                ep_idx += 1;
            }
        }

        // First 10 standard shows also get a cross-library 4K version target in 4K TV Shows.
        if s < 10 {
            let uhd_vt = rt
                .targets
                .create_target(CreateVersionTargetInput {
                    media_item_id: show.id,
                    library_id: tv_4k.id,
                    root_folder_id: tv_4k_rf.id,
                    label: "4K".to_string(),
                    folder_path: format!("{title} ({year})"),
                    quality_profile_id: Some(tv_4k_prof),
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
            for &(ep_id, sn, en) in &all_eps {
                let fname = format!(
                    "{}.S{:02}E{:02}.2160p.WEB-DL.HDR10.x265-GRP.mkv",
                    title.replace(' ', "."),
                    sn,
                    en,
                );
                let src = dl_dir.join(&fname);
                std::fs::write(&src, format!("ep4k-{s}-{}", ep_id.as_i64()).as_bytes()).unwrap();
                rt.importer
                    .import_file(ImportFileRequest {
                        source_path: src,
                        version_target_id: uhd_vt.summary.id,
                        episode_ids: vec![ep_id],
                        mode: ImportMode::HardlinkOrCopy,
                        replace_existing: true,
                        tracked_download_id: None,
                        source_title: Some(fname.trim_end_matches(".mkv").to_string()),
                        protocol: None,
                        indexer_name: None,
                        download_client_name: None,
                    })
                    .await
                    .unwrap();
                expected_series_files += 1;
            }
        }
    }

    // 6. Verify dashboard & aggregate counts.
    let dash = rt.read_models.dashboard().await.unwrap();
    assert_eq!(dash.total_libraries, 8);
    assert_eq!(dash.total_movies, 3_000);
    assert_eq!(dash.total_series + dash.total_anime, 50);
    assert_eq!(dash.total_targets, 3_000 + 60 + 50 + 10);
    assert_eq!(dash.total_files, 3_000 + 60 + expected_series_files);
    assert_eq!(dash.missing_monitored_movies, 0);
    assert_eq!(dash.missing_monitored_episodes, 0);
    assert!(dash.total_size_bytes > 0);

    // 7. Verify exact per-library routing distribution via ReadModelService::browse.
    let mut expected_by_lib = HashMap::new();
    expected_by_lib.insert(mov_anime.id, 200u64);
    expected_by_lib.insert(mov_kids.id, 300u64);
    expected_by_lib.insert(mov_special.id, 250u64);
    expected_by_lib.insert(mov_4k.id, 750u64);
    // Movies (Standard) = 150 (4K SDR) + 100 (Pinned 4K HDR) + 1250 (1080p) + 60 (second versions)
    expected_by_lib.insert(mov_std.id, 150 + 100 + 1_250 + 60);
    expected_by_lib.insert(tv_std.id, 30u64);
    expected_by_lib.insert(tv_4k.id, 10 + 10);
    expected_by_lib.insert(tv_anime.id, 10u64);

    for (lib_id, expected_total) in expected_by_lib {
        let page = rt
            .read_models
            .browse(LibraryBrowseQuery {
                library_id: Some(lib_id),
                page: Some(1),
                page_size: Some(25),
                include_facets: true,
                include_scrubber: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            page.total, expected_total,
            "unexpected target count in library {:?}",
            lib_id
        );
    }

    // 8. Spot-check routed_by_rule_id and real files on disk across all movie buckets.
    let checks: &[(usize, marquee_domain::LibraryId, Option<marquee_domain::RoutingRuleId>, &str)] = &[
        (0, mov_anime.id, Some(rule_anime_mov.id), &mov_anime_rf.path),
        (200, mov_kids.id, Some(rule_kids_mov.id), &mov_kids_rf.path),
        (500, mov_special.id, Some(rule_special_mov.id), &mov_special_rf.path),
        (750, mov_4k.id, Some(rule_4k_mov.id), &mov_4k_rf.path),
        (1500, mov_std.id, None, &mov_std_rf.path), // 4K SDR stays
        (1650, mov_std.id, None, &mov_std_rf.path), // Pinned 4K HDR stays
        (1750, mov_std.id, None, &mov_std_rf.path), // 1080p stays
    ];
    for (idx, expected_lib, expected_rule, expected_root) in checks {
        let vt_id = primary_movie_targets[*idx].1;
        let detail = rt.targets.get_target(vt_id).await.unwrap();
        assert_eq!(detail.summary.library_id, *expected_lib, "movie idx {idx}");
        assert_eq!(
            detail.summary.routed_by_rule_id, *expected_rule,
            "movie idx {idx}"
        );
        assert_eq!(detail.files.len(), 1);
        let disk_path = Path::new(expected_root)
            .join(&detail.summary.folder_path)
            .join(&detail.files[0].relative_path);
        assert!(disk_path.exists(), "missing file on disk: {:?}", disk_path);
    }

    // 9. Verify preview_reconcile reports zero drifted movie targets (all auto movies
    //    relocated on import in one hop, and pinned movies are excluded).
    let movie_drift = rt
        .routing
        .preview_reconcile(ReconcilePreviewFilter {
            library_id: None,
            media_type: Some(MediaType::Movie),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        movie_drift.is_empty(),
        "expected 0 drifted movies after import-time routing, found {}",
        movie_drift.len()
    );

    // 10. Verify multi-episode file links in DB (6 shows × 2 linked episodes on S01E01E02).
    let conn = rt.db.read().conn();
    let total_ep_links = media_file_episodes::Entity::find().count(conn).await.unwrap();
    assert_eq!(total_ep_links, 50 * 8 + 10 * 8);

    tracing::info!(
        elapsed_ms = started.elapsed().as_millis(),
        "Imported 3,000 movies (+60 second versions) and 50 shows (+10 4K versions)"
    );
}

/// Tests all three `ImportConflictPolicy` variants (`WarnKeepCurrent`,
/// `KeepBothDisambiguate`, `ReplaceExisting`) across `SharedFolder` and
/// `SeparateFolders` version layouts, including the 2+ sibling guard on `ReplaceExisting`.
#[tokio::test]
async fn multi_library_conflict_policies_and_folder_layout_permutations() {
    let (dir, rt) = test_runtime("routing_conflict_policies.sqlite", false).await;
    let (movie_all_prof, _, _, _) = create_profiles(&rt).await;
    let (mov_std, mov_std_rf) = create_library_with_root(
        &rt,
        &dir,
        "Movies",
        "movies-std",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_4k, mov_4k_rf) = create_library_with_root(
        &rt,
        &dir,
        "4K Movies",
        "movies-4k",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;

    let recycle_dir = dir.path().join("recycle");
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&recycle_dir).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();

    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.recycle_bin_path = Some(recycle_dir.to_string_lossy().to_string());
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let rule = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "4K HDR -> 4K Movies".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_4k.id,
            target_root_folder_id: mov_4k_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                resolutions: vec!["2160p".to_string()],
                hdr_mode: HdrMatchMode::HdrOnly,
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // Helper to create a movie with an existing sibling in 4K Movies and an incoming
    // target in Standard Movies.
    let setup_pair = |title: &'static str, tmdb: &'static str, year: i32| {
        let rt = rt.clone();
        let mov_std_id = mov_std.id;
        let mov_std_rf_id = mov_std_rf.id;
        let mov_4k_id = mov_4k.id;
        let mov_4k_rf_id = mov_4k_rf.id;
        let dl_dir = dl_dir.clone();
        async move {
            let item = rt
                .catalog
                .upsert_movie(UpsertMovieInput {
                    title: title.to_string(),
                    year: Some(year),
                    overview: None,
                    status: Some("Released".to_string()),
                    poster_url: None,
                    backdrop_url: None,
                    runtime_mins: Some(130),
                    content_rating: Some("PG-13".to_string()),
                    original_language: Some("en".to_string()),
                    collection_id: None,
                    in_cinemas_date: None,
                    digital_release_date: None,
                    physical_release_date: None,
                    external_ids: vec![(ExternalIdProvider::TmdbMovie, tmdb.to_string())],
                    aliases: vec![],
                    genres: vec![],
                    synced_now: false,
                })
                .await
                .unwrap();

            let folder = format!("{title} ({year})");
            let existing_4k = rt
                .targets
                .create_target(CreateVersionTargetInput {
                    media_item_id: item.id,
                    library_id: mov_4k_id,
                    root_folder_id: mov_4k_rf_id,
                    label: "4K".to_string(),
                    folder_path: folder.clone(),
                    quality_profile_id: Some(movie_all_prof),
                    monitored: true,
                    monitor_preset: MonitorPreset::All,
                    edition: None,
                    preferred_language: None,
                    minimum_availability: MinimumAvailability::Released,
                    use_season_folders: false,
                    source_kind: SourceKind::Manual,
                    tag_ids: vec![],
                    inherit_library_defaults: false,
                })
                .await
                .unwrap();

            let seed_src = dl_dir.join(format!(
                "{}.{}.2160p.WEB-DL.HDR10.x265-OLD.mkv",
                title.replace(' ', "."),
                year
            ));
            std::fs::write(&seed_src, b"existing-4k-sibling").unwrap();
            rt.importer
                .import_file(ImportFileRequest {
                    source_path: seed_src,
                    version_target_id: existing_4k.summary.id,
                    episode_ids: vec![],
                    mode: ImportMode::Copy,
                    replace_existing: true,
                    tracked_download_id: None,
                    source_title: None,
                    protocol: None,
                    indexer_name: None,
                    download_client_name: None,
                })
                .await
                .unwrap();

            let incoming = rt
                .targets
                .create_target(CreateVersionTargetInput {
                    media_item_id: item.id,
                    library_id: mov_std_id,
                    root_folder_id: mov_std_rf_id,
                    label: "Default".to_string(),
                    folder_path: folder,
                    quality_profile_id: Some(movie_all_prof),
                    monitored: true,
                    monitor_preset: MonitorPreset::All,
                    edition: None,
                    preferred_language: None,
                    minimum_availability: MinimumAvailability::Released,
                    use_season_folders: false,
                    source_kind: SourceKind::Manual,
                    tag_ids: vec![],
                    inherit_library_defaults: false,
                })
                .await
                .unwrap();

            (item, existing_4k.summary.id, incoming.summary.id)
        }
    };

    // 1. WarnKeepCurrent: keeps incoming in Standard Movies, leaves 4K sibling untouched.
    let (_m1, sib1, inc1) = setup_pair("Tenet", "577922", 2020).await;
    let src1 = dl_dir.join("Tenet.2020.2160p.Remux.HDR10.HEVC-NEW.mkv");
    std::fs::write(&src1, b"incoming-tenet-4k").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src1,
            version_target_id: inc1,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let inc1_after = rt.targets.get_target(inc1).await.unwrap();
    let sib1_after = rt.targets.get_target(sib1).await.unwrap();
    assert_eq!(inc1_after.summary.library_id, mov_std.id);
    assert_eq!(sib1_after.summary.library_id, mov_4k.id);
    assert_eq!(inc1_after.files.len(), 1);
    assert_eq!(sib1_after.files.len(), 1);

    // 2. KeepBothDisambiguate under SharedFolder.
    rt.routing
        .update_rule(
            rule.id,
            marquee_core::UpdateRoutingRuleInput {
                import_conflict_policy: Some(ImportConflictPolicy::KeepBothDisambiguate),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    rt.routing
        .update_settings(VersionsSettings {
            folder_layout: VersionFolderLayout::SharedFolder,
            default_label_from_library: true,
        })
        .await
        .unwrap();

    let (_m2, sib2, inc2) = setup_pair("Inception", "27205", 2010).await;
    let src2 = dl_dir.join("Inception.2010.2160p.Remux.DV.HDR10.HEVC-NEW.mkv");
    std::fs::write(&src2, b"incoming-inception-4k").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src2,
            version_target_id: inc2,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let inc2_after = rt.targets.get_target(inc2).await.unwrap();
    let sib2_after = rt.targets.get_target(sib2).await.unwrap();
    assert_eq!(inc2_after.summary.library_id, mov_4k.id);
    assert_ne!(
        inc2_after.summary.label, sib2_after.summary.label,
        "KeepBothDisambiguate must disambiguate label"
    );
    assert_eq!(
        inc2_after.summary.folder_path, sib2_after.summary.folder_path,
        "SharedFolder layout keeps same folder"
    );
    assert!(
        Path::new(&mov_4k_rf.path)
            .join(&sib2_after.summary.folder_path)
            .join(&sib2_after.files[0].relative_path)
            .exists()
    );
    assert!(
        Path::new(&mov_4k_rf.path)
            .join(&inc2_after.summary.folder_path)
            .join(&inc2_after.files[0].relative_path)
            .exists()
    );

    // 3. KeepBothDisambiguate under SeparateFolders.
    rt.routing
        .update_settings(VersionsSettings {
            folder_layout: VersionFolderLayout::SeparateFolders,
            default_label_from_library: true,
        })
        .await
        .unwrap();

    let (_m3, sib3, inc3) = setup_pair("Memento", "77", 2000).await;
    let src3 = dl_dir.join("Memento.2000.2160p.Remux.HDR10.HEVC-NEW.mkv");
    std::fs::write(&src3, b"incoming-memento-4k").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src3,
            version_target_id: inc3,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let inc3_after = rt.targets.get_target(inc3).await.unwrap();
    let sib3_after = rt.targets.get_target(sib3).await.unwrap();
    assert_eq!(inc3_after.summary.library_id, mov_4k.id);
    assert_ne!(
        inc3_after.summary.folder_path, sib3_after.summary.folder_path,
        "SeparateFolders layout must assign a distinct folder path"
    );
    assert!(
        Path::new(&mov_4k_rf.path)
            .join(&inc3_after.summary.folder_path)
            .join(&inc3_after.files[0].relative_path)
            .exists()
    );

    // 4. ReplaceExisting with 1 sibling -> atomically replaces sibling & recycles its file.
    rt.routing
        .update_rule(
            rule.id,
            marquee_core::UpdateRoutingRuleInput {
                import_conflict_policy: Some(ImportConflictPolicy::ReplaceExisting),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let (_m4, sib4, inc4) = setup_pair("Dunkirk", "374720", 2017).await;
    let sib4_before = rt.targets.get_target(sib4).await.unwrap();
    let old_sib4_disk = Path::new(&mov_4k_rf.path)
        .join(&sib4_before.summary.folder_path)
        .join(&sib4_before.files[0].relative_path);
    assert!(old_sib4_disk.exists());

    let src4 = dl_dir.join("Dunkirk.2017.2160p.Remux.HDR10.HEVC-UPGRADE.mkv");
    std::fs::write(&src4, b"incoming-dunkirk-remux").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src4,
            version_target_id: inc4,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let inc4_after = rt.targets.get_target(inc4).await.unwrap();
    assert_eq!(inc4_after.summary.library_id, mov_4k.id);
    assert!(
        rt.targets.get_target(sib4).await.is_err(),
        "replaced sibling target must be deleted"
    );
    assert!(
        !old_sib4_disk.exists(),
        "replaced sibling file should be recycled off library disk"
    );

    // 5. ReplaceExisting with 2+ siblings -> safely refuses to guess and keeps current library.
    let (m5, sib5_a, inc5) = setup_pair("Prestige", "1124", 2006).await;
    let _sib5_b = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: m5.id,
            library_id: mov_4k.id,
            root_folder_id: mov_4k_rf.id,
            label: "4K IMAX".to_string(),
            folder_path: "Prestige (2006) [IMAX]".to_string(),
            quality_profile_id: Some(movie_all_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: Some("IMAX".to_string()),
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let src5 = dl_dir.join("Prestige.2006.2160p.Remux.HDR10.HEVC-NEW.mkv");
    std::fs::write(&src5, b"incoming-prestige-4k").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src5,
            version_target_id: inc5,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let inc5_after = rt.targets.get_target(inc5).await.unwrap();
    assert_eq!(
        inc5_after.summary.library_id, mov_std.id,
        "ReplaceExisting must keep current library when 2+ siblings exist"
    );
    assert!(rt.targets.get_target(sib5_a).await.is_ok());
}

/// Tests routing rule condition matrix (priority, disabled fallthrough, reorder,
/// HDR modes & specific formats, edition regex, compound AND), upgrade + single-hop
/// relocation with recycle bin, and same-library multi-version upgrade isolation.
#[tokio::test]
async fn routing_rule_condition_matrix_and_upgrade_permutations() {
    let (dir, rt) = test_runtime("routing_condition_matrix.sqlite", false).await;
    let (movie_all_prof, movie_1080_prof, _, _) = create_profiles(&rt).await;

    let (mov_std, mov_std_rf) = create_library_with_root(
        &rt,
        &dir,
        "Movies",
        "movies-std",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_dv, mov_dv_rf) = create_library_with_root(
        &rt,
        &dir,
        "Dolby Vision 4K",
        "movies-dv",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_sdr4k, mov_sdr4k_rf) = create_library_with_root(
        &rt,
        &dir,
        "4K SDR",
        "movies-sdr4k",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_vip, mov_vip_rf) = create_library_with_root(
        &rt,
        &dir,
        "VIP French",
        "movies-vip",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;

    let recycle_dir = dir.path().join("recycle");
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&recycle_dir).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();
    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.recycle_bin_path = Some(recycle_dir.to_string_lossy().to_string());
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let tag_vip = rt.tags.create("vip").await.unwrap();

    // Seed a French Drama movie so "Drama" genre exists.
    let amelie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Amelie".to_string(),
            year: Some(2001),
            overview: None,
            status: Some("Released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(122),
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "194".to_string())],
            aliases: vec![],
            genres: vec!["Drama".to_string()],
            synced_now: false,
        })
        .await
        .unwrap();
    let drama_genre = genre_id_by_name(&rt, "Drama").await;

    // Rule P10: Compound AND (tag=vip AND genre=Drama AND lang=fr AND profile=movie_all_prof).
    let r_vip = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "VIP French Drama".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_vip.id,
            target_root_folder_id: mov_vip_rf.id,
            default_label: Some("VIP".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag_vip.id],
                genre_ids: vec![drama_genre],
                quality_profile_ids: vec![movie_all_prof],
                original_languages: vec!["fr".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // Rule P20: Specific HDR format (Dolby Vision only) + 2160p.
    let r_dv = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Dolby Vision 4K".to_string(),
            priority: Some(20),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_dv.id,
            target_root_folder_id: mov_dv_rf.id,
            default_label: Some("DV".to_string()),
            conditions: RoutingConditions {
                resolutions: vec!["2160p".to_string()],
                hdr_mode: HdrMatchMode::HdrOnly,
                hdr_formats: vec!["DV".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // Rule P30: 4K SDR only (HdrMatchMode::SdrOnly).
    let r_sdr4k = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "4K SDR Only".to_string(),
            priority: Some(30),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_sdr4k.id,
            target_root_folder_id: mov_sdr4k_rf.id,
            default_label: Some("4K SDR".to_string()),
            conditions: RoutingConditions {
                resolutions: vec!["2160p".to_string()],
                hdr_mode: HdrMatchMode::SdrOnly,
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // A. Compound AND: missing tag_vip fails P10 and falls through to P30 (4K SDR).
    let eval_missing_tag = rt
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Import,
            media_type: MediaType::Movie,
            media_item_id: Some(amelie.id),
            moving_target_id: None,
            tag_ids: vec![],
            genre_ids: vec![drama_genre],
            quality_profile_id: Some(movie_all_prof),
            has_file: true,
            file_resolution: Some("2160p".to_string()),
            file_hdr_format: None,
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            edition: None,
            proposed_folder_path: None,
            proposed_label: None,
        })
        .await
        .unwrap();
    assert_eq!(eval_missing_tag.evaluation.matched_rule_id, Some(r_sdr4k.id));
    assert!(
        eval_missing_tag.evaluation.trace[0]
            .failed_conditions
            .contains(&"tag_ids".to_string())
    );

    // B. With tag_vip present, P10 wins over P20 (DV) and P30 (SDR).
    let eval_all_present = rt
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Import,
            media_type: MediaType::Movie,
            media_item_id: Some(amelie.id),
            moving_target_id: None,
            tag_ids: vec![tag_vip.id],
            genre_ids: vec![drama_genre],
            quality_profile_id: Some(movie_all_prof),
            has_file: true,
            file_resolution: Some("2160p".to_string()),
            file_hdr_format: Some("DV HDR10".to_string()),
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            edition: None,
            proposed_folder_path: None,
            proposed_label: None,
        })
        .await
        .unwrap();
    assert_eq!(eval_all_present.evaluation.matched_rule_id, Some(r_vip.id));

    // C. Disabling P10 causes fallthrough to P20 (Dolby Vision).
    rt.routing
        .update_rule(
            r_vip.id,
            marquee_core::UpdateRoutingRuleInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let eval_disabled = rt
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Import,
            media_type: MediaType::Movie,
            media_item_id: Some(amelie.id),
            moving_target_id: None,
            tag_ids: vec![tag_vip.id],
            genre_ids: vec![drama_genre],
            quality_profile_id: Some(movie_all_prof),
            has_file: true,
            file_resolution: Some("2160p".to_string()),
            file_hdr_format: Some("DV HDR10".to_string()),
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            edition: None,
            proposed_folder_path: None,
            proposed_label: None,
        })
        .await
        .unwrap();
    assert_eq!(eval_disabled.evaluation.matched_rule_id, Some(r_dv.id));
    assert_eq!(
        eval_disabled.evaluation.trace[0].skipped_reason.as_deref(),
        Some("disabled")
    );

    // D. Plain HDR10 (without DV) matches NEITHER P20 (DV) NOR P30 (SdrOnly).
    let eval_hdr10_only = rt
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Import,
            media_type: MediaType::Movie,
            media_item_id: Some(amelie.id),
            moving_target_id: None,
            tag_ids: vec![],
            genre_ids: vec![drama_genre],
            quality_profile_id: Some(movie_all_prof),
            has_file: true,
            file_resolution: Some("2160p".to_string()),
            file_hdr_format: Some("HDR10".to_string()),
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            edition: None,
            proposed_folder_path: None,
            proposed_label: None,
        })
        .await
        .unwrap();
    assert_eq!(eval_hdr10_only.evaluation.matched_rule_id, None);

    // E. Upgrade + single-hop relocation: start with 1080p in Standard Movies, then upgrade
    //    to 2160p DV HDR10 -> old 1080p file recycled, target relocated to Dolby Vision 4K,
    //    dual outbox events emitted.
    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: amelie.id,
            library_id: mov_std.id,
            root_folder_id: mov_std_rf.id,
            label: "Default".to_string(),
            folder_path: "Amelie (2001)".to_string(),
            quality_profile_id: Some(movie_all_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let src_1080 = dl_dir.join("Amelie.2001.1080p.WEB-DL.x264-GRP.mkv");
    std::fs::write(&src_1080, b"amelie-1080p").unwrap();
    let res_1080 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: src_1080,
            version_target_id: vt.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert!(!res_1080.is_upgrade);
    assert_eq!(
        rt.targets.get_target(vt.summary.id).await.unwrap().summary.library_id,
        mov_std.id
    );
    let old_1080_disk = res_1080.destination_path.clone();
    assert!(old_1080_disk.exists());

    // Upgrade to 2160p DV HDR10.
    let src_dv = dl_dir.join("Amelie.2001.2160p.Remux.DV.HDR10.HEVC-GRP.mkv");
    std::fs::write(&src_dv, b"amelie-2160p-dv").unwrap();
    let res_dv = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: src_dv,
            version_target_id: vt.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert!(res_dv.is_upgrade);
    assert_eq!(res_dv.replaced_files.len(), 1);
    assert!(!old_1080_disk.exists(), "upgraded 1080p file must be retired");
    assert!(res_dv.destination_path.exists());

    let vt_after = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert_eq!(vt_after.summary.library_id, mov_dv.id);
    assert_eq!(vt_after.summary.routed_by_rule_id, Some(r_dv.id));

    let conn = rt.db.read().conn();
    let refreshes = outbox_events::Entity::find()
        .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH))
        .all(conn)
        .await
        .unwrap();
    assert!(
        refreshes.len() >= 3,
        "expected initial import + old-path delete + new-path import refreshes"
    );

    // F. Same-library multi-version upgrade isolation: two targets in Movies (1080p + Extended)
    //    sharing the same folder; upgrading 1080p leaves Extended completely untouched.
    let isolated = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "LotR Fellowship".to_string(),
            year: Some(2001),
            overview: None,
            status: Some("Released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(178),
            content_rating: Some("PG-13".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "120".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let vt_theatrical = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: isolated.id,
            library_id: mov_std.id,
            root_folder_id: mov_std_rf.id,
            label: "Theatrical".to_string(),
            folder_path: "LotR Fellowship (2001)".to_string(),
            quality_profile_id: Some(movie_1080_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: Some("Theatrical".to_string()),
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();
    let vt_extended = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: isolated.id,
            library_id: mov_std.id,
            root_folder_id: mov_std_rf.id,
            label: "Extended".to_string(),
            folder_path: "LotR Fellowship (2001)".to_string(),
            quality_profile_id: Some(movie_1080_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: Some("Extended".to_string()),
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let s_th_v1 = dl_dir.join("LotR.Fellowship.2001.Theatrical.1080p.WEB-DL.x264-V1.mkv");
    let s_ex_v1 = dl_dir.join("LotR.Fellowship.2001.Extended.1080p.BluRay.x264-V1.mkv");
    let s_th_v2 = dl_dir.join("LotR.Fellowship.2001.Theatrical.1080p.BluRay.x264-V2.mkv");
    std::fs::write(&s_th_v1, b"theatrical-v1").unwrap();
    std::fs::write(&s_ex_v1, b"extended-v1").unwrap();
    std::fs::write(&s_th_v2, b"theatrical-v2-upgrade").unwrap();

    let r_th1 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: s_th_v1,
            version_target_id: vt_theatrical.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    let r_ex1 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: s_ex_v1,
            version_target_id: vt_extended.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    let r_th2 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: s_th_v2,
            version_target_id: vt_theatrical.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    assert!(r_th2.is_upgrade);
    assert!(!r_th1.destination_path.exists());
    assert!(r_th2.destination_path.exists());
    assert!(
        r_ex1.destination_path.exists(),
        "upgrading Theatrical version must not disturb Extended version in shared folder"
    );
    assert_eq!(
        std::fs::read(&r_ex1.destination_path).unwrap(),
        b"extended-v1"
    );
}

/// Tests TV show multi-versioning across libraries, season-folder vs flat layouts,
/// sidecar import/relocation, Add-stage routing, mid-season non-relocation invariant,
/// retag suggestion vs auto-move, pinned exclusion, and reconcile + move_target.
#[tokio::test]
async fn series_multi_version_routing_retag_and_reconcile_permutations() {
    let (dir, rt) = test_runtime("series_multi_version_routing.sqlite", false).await;
    let (_, _, tv_1080_prof, tv_4k_prof) = create_profiles(&rt).await;

    let (tv_std, tv_std_rf) = create_library_with_root(
        &rt,
        &dir,
        "TV Shows",
        "tv-std",
        MediaType::Series,
        Some(tv_1080_prof),
        true,
    )
    .await;
    let (tv_4k, tv_4k_rf) = create_library_with_root(
        &rt,
        &dir,
        "4K TV Shows",
        "tv-4k",
        MediaType::Series,
        Some(tv_4k_prof),
        true,
    )
    .await;
    let (tv_kids, tv_kids_rf) = create_library_with_root(
        &rt,
        &dir,
        "Kids TV",
        "tv-kids",
        MediaType::Series,
        Some(tv_1080_prof),
        true,
    )
    .await;

    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();

    let tag_4k_suggest = rt.tags.create("tv-4k-suggest").await.unwrap();
    let tag_4k_auto = rt.tags.create("tv-4k-auto").await.unwrap();

    let r_kids = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Kids TV".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Series,
            target_library_id: tv_kids.id,
            target_root_folder_id: tv_kids_rf.id,
            default_label: Some("Kids".to_string()),
            conditions: RoutingConditions {
                content_ratings: vec!["TV-Y".to_string(), "TV-G".to_string()],
                ..Default::default()
            },
            relocate_on_import: true, // Series should still NOT relocate mid-season on import
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let r_suggest = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "TV 4K Suggest".to_string(),
            priority: Some(20),
            enabled: true,
            media_type: MediaType::Series,
            target_library_id: tv_4k.id,
            target_root_folder_id: tv_4k_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag_4k_suggest.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let r_auto = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "TV 4K Auto".to_string(),
            priority: Some(30),
            enabled: true,
            media_type: MediaType::Series,
            target_library_id: tv_4k.id,
            target_root_folder_id: tv_4k_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag_4k_auto.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: true,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // 1. Add-stage evaluation matches Kids TV for TV-Y rating.
    let add_eval = rt
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Add,
            media_type: MediaType::Series,
            media_item_id: None,
            moving_target_id: None,
            tag_ids: vec![],
            genre_ids: vec![],
            quality_profile_id: Some(tv_1080_prof),
            has_file: false,
            file_resolution: None,
            file_hdr_format: None,
            content_rating: Some("TV-Y".to_string()),
            original_language: Some("en".to_string()),
            edition: None,
            proposed_folder_path: None,
            proposed_label: None,
        })
        .await
        .unwrap();
    assert_eq!(add_eval.evaluation.matched_rule_id, Some(r_kids.id));
    assert_eq!(add_eval.evaluation.target_library_id, Some(tv_kids.id));

    // 2. Create a series with 2 episodes and 3 version targets:
    //    - vt_std:  TV Shows (season folders ON, Auto, TV-Y so Kids rule matches in Reconcile)
    //    - vt_4k:   4K TV Shows (season folders ON)
    //    - vt_flat: TV Shows (season folders OFF, Pinned)
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Bluey".to_string(),
            year: Some(2018),
            overview: None,
            status: Some("Continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(7),
            content_rating: Some("TV-Y".to_string()),
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("ABC Kids".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "82728".to_string())],
            aliases: vec![],
            genres: vec!["Family".to_string()],
            synced_now: false,
        })
        .await
        .unwrap();

    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2018-10-01".to_string()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Magic Xylophone".to_string()),
                        overview: None,
                        air_date: Some("2018-10-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(7),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Hospital".to_string()),
                        overview: None,
                        air_date: Some("2018-10-02".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(7),
                    },
                ],
            }],
            None,
        )
        .await
        .unwrap();
    let eps = list_show_episodes(&rt, show.id).await;
    assert_eq!(eps.len(), 2);

    let vt_std = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_std.id,
            root_folder_id: tv_std_rf.id,
            label: "1080p".to_string(),
            folder_path: "Bluey (2018)".to_string(),
            quality_profile_id: Some(tv_1080_prof),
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

    let vt_4k = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_4k.id,
            root_folder_id: tv_4k_rf.id,
            label: "4K".to_string(),
            folder_path: "Bluey (2018)".to_string(),
            quality_profile_id: Some(tv_4k_prof),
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

    let vt_flat = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_std.id,
            root_folder_id: tv_std_rf.id,
            label: "720p Flat".to_string(),
            folder_path: "Bluey (2018) [720p]".to_string(),
            quality_profile_id: Some(tv_1080_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();
    rt.targets
        .update_target(
            vt_flat.summary.id,
            UpdateVersionTargetInput {
                routing_mode: Some(RoutingMode::Pinned),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 3. Import E01 + .srt sidecar into vt_std -> must NOT relocate mid-season even though
    //    r_kids has relocate_on_import = true and matches TV-Y.
    let s1e1_std = dl_dir.join("Bluey.S01E01.1080p.WEB-DL.x264-GRP.mkv");
    let s1e1_srt = dl_dir.join("Bluey.S01E01.1080p.WEB-DL.x264-GRP.en.srt");
    std::fs::write(&s1e1_std, b"bluey-s01e01-1080p").unwrap();
    std::fs::write(&s1e1_srt, b"1\n00:00:01,000 --> 00:00:02,000\nHi!\n").unwrap();

    let imp_std = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: s1e1_std,
            version_target_id: vt_std.summary.id,
            episode_ids: vec![eps[0].0],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert_eq!(
        rt.targets.get_target(vt_std.summary.id).await.unwrap().summary.library_id,
        tv_std.id,
        "series import must never relocate mid-season"
    );
    assert!(
        imp_std.relative_path.contains("Season"),
        "expected season folder in relative_path: {}",
        imp_std.relative_path
    );

    // 4. Import multi-episode S01E01E02 into vt_4k and S01E01 into vt_flat (no season folder).
    let s1_4k = dl_dir.join("Bluey.S01E01E02.2160p.WEB-DL.HDR10.x265-GRP.mkv");
    std::fs::write(&s1_4k, b"bluey-s01e01e02-4k").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: s1_4k,
            version_target_id: vt_4k.summary.id,
            episode_ids: vec![eps[0].0, eps[1].0],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let s1_flat = dl_dir.join("Bluey.S01E01.720p.WEB-DL.x264-GRP.mkv");
    std::fs::write(&s1_flat, b"bluey-s01e01-720p").unwrap();
    let imp_flat = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: s1_flat,
            version_target_id: vt_flat.summary.id,
            episode_ids: vec![eps[0].0],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert!(
        !imp_flat.relative_path.contains("Season"),
        "flat target must not create season folders: {}",
        imp_flat.relative_path
    );

    // Verify independent rollups per version target.
    let d_std = rt.targets.get_target(vt_std.summary.id).await.unwrap();
    let d_4k = rt.targets.get_target(vt_4k.summary.id).await.unwrap();
    let d_flat = rt.targets.get_target(vt_flat.summary.id).await.unwrap();
    assert_eq!(d_std.summary.available_episode_count, 1);
    assert_eq!(d_4k.summary.available_episode_count, 2);
    assert_eq!(d_flat.summary.available_episode_count, 1);

    // 5. Reconcile preview detects vt_std (and vt_4k) drifted from Kids TV, while skipping pinned vt_flat.
    let preview = rt
        .routing
        .preview_reconcile(ReconcilePreviewFilter {
            library_id: None,
            media_type: Some(MediaType::Series),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(preview.iter().any(|p| p.version_target_id == vt_std.summary.id));
    assert!(
        !preview.iter().any(|p| p.version_target_id == vt_flat.summary.id),
        "pinned series target must not appear in reconcile preview"
    );

    // 6. Disable r_kids so tag-based retag rules can be exercised on vt_std.
    rt.routing
        .update_rule(
            r_kids.id,
            marquee_core::UpdateRoutingRuleInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Retag with suggestion-only tag -> returns suggestion with CollisionLevel::LibrarySibling (vt_4k is in tv_4k).
    let sug_res = rt
        .targets
        .update_target(
            vt_std.summary.id,
            UpdateVersionTargetInput {
                tag_ids: Some(vec![tag_4k_suggest.id]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let sug = sug_res.routing_suggestion.expect("expected suggestion");
    assert_eq!(sug.matched_rule_id, r_suggest.id);
    assert_eq!(sug.dest_library_id, tv_4k.id);
    assert_ne!(sug.collision_level, CollisionLevel::None);
    assert!(sug.auto_move_job_id.is_none());

    // Retag a fresh non-colliding show with auto_move_on_retag = true -> enqueues move job.
    let show2 = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("Continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: Some("TV-MA".to_string()),
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("Apple TV+".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "95396".to_string())],
            aliases: vec![],
            genres: vec!["Drama".to_string()],
            synced_now: false,
        })
        .await
        .unwrap();
    let vt_sev = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show2.id,
            library_id: tv_std.id,
            root_folder_id: tv_std_rf.id,
            label: "Default".to_string(),
            folder_path: "Severance (2022)".to_string(),
            quality_profile_id: Some(tv_1080_prof),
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
    let auto_res = rt
        .targets
        .update_target(
            vt_sev.summary.id,
            UpdateVersionTargetInput {
                tag_ids: Some(vec![tag_4k_auto.id]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let auto_sug = auto_res.routing_suggestion.expect("expected auto suggestion");
    assert_eq!(auto_sug.matched_rule_id, r_auto.id);
    assert!(auto_sug.auto_move_job_id.is_some());

    // 7. Execute cross-library move_target on vt_std -> Kids TV and verify episode file moves.
    let moved = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: vt_std.summary.id,
                dest_library_id: tv_kids.id,
                dest_root_folder_id: tv_kids_rf.id,
                dest_folder_path: None,
                new_label: Some("Kids".to_string()),
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: Some(Some(r_kids.id)),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(moved.new_library_id, tv_kids.id);
    assert_eq!(moved.files_moved, 1);

    let moved_detail = rt.targets.get_target(vt_std.summary.id).await.unwrap();
    assert!(
        Path::new(&tv_kids_rf.path)
            .join(&moved_detail.summary.folder_path)
            .join(&moved_detail.files[0].relative_path)
            .exists()
    );

    let conn = rt.db.read().conn();
    let reloc_events = activity_history::Entity::find()
        .filter(activity_history::Column::VersionTargetId.eq(vt_std.summary.id.as_i64()))
        .filter(activity_history::Column::EventType.eq("relocated"))
        .count(conn)
        .await
        .unwrap();
    assert_eq!(reloc_events, 1);
    assert_eq!(
        media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.eq(vt_std.summary.id.as_i64()))
            .count(conn)
            .await
            .unwrap(),
        1
    );
}

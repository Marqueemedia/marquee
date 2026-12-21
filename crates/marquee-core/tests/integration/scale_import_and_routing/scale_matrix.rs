//! Parameterized multi-library movie + series import, routing, and rollup matrix.
//!
//! Runs a fast 150-movie + 10-show matrix on every default/CI run (exercising all
//! 8 libraries, all 7 movie routing buckets, dual versions, and multi-episode files)
//! and preserves the full 3,000-movie + 50-show soak test under `#[ignore]`
//! (`cargo nextest run -P soak`).

use super::*;

#[derive(Clone, Copy)]
struct ScalePreset {
    db_name: &'static str,
    total_movies: usize,
    anime_end: usize,
    kids_end: usize,
    special_end: usize,
    uhd_hdr_end: usize,
    uhd_sdr_end: usize,
    pinned_end: usize,
    dual_cross_movies: usize,
    dual_same_movies: usize,
    total_shows: usize,
    uhd_show_start: usize,
    anime_show_start: usize,
    dual_cross_shows: usize,
}

impl ScalePreset {
    /// Fast CI/default scale exercising 100% of routing buckets, priority overrides,
    /// HDR/SDR filters, pinned exclusions, cross/same-library dual versions, and
    /// multi-episode imports in ~4–5 seconds.
    const fn standard() -> Self {
        Self {
            db_name: "scale_150_movies_10_shows.sqlite",
            total_movies: 150,
            anime_end: 10,
            kids_end: 25,
            special_end: 40,
            uhd_hdr_end: 75,
            uhd_sdr_end: 85,
            pinned_end: 95,
            dual_cross_movies: 6,
            dual_same_movies: 6,
            total_shows: 10,
            uhd_show_start: 6,
            anime_show_start: 8,
            dual_cross_shows: 2,
        }
    }

    /// Full 3,000-movie + 50-show soak benchmark (`cargo nextest run -P soak`).
    const fn soak_3000() -> Self {
        Self {
            db_name: "scale_3000_movies_50_shows.sqlite",
            total_movies: 3_000,
            anime_end: 200,
            kids_end: 500,
            special_end: 750,
            uhd_hdr_end: 1_500,
            uhd_sdr_end: 1_650,
            pinned_end: 1_750,
            dual_cross_movies: 30,
            dual_same_movies: 30,
            total_shows: 50,
            uhd_show_start: 30,
            anime_show_start: 40,
            dual_cross_shows: 10,
        }
    }
}

async fn run_multi_library_scale_matrix(preset: ScalePreset) {
    let started = Instant::now();
    let (dir, rt) = test_runtime(preset.db_name, true).await;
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

    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();

    // Deterministic category buckets:
    //   0..anime_end           -> Anime Movies (ja + Animation, 2160p HDR10 -> tests P10 beats P40!)
    //   anime_end..kids_end    -> Kids Movies (G/PG + Family, 1080p)
    //   kids_end..special_end  -> Special Editions (Director's Cut / Extended / IMAX)
    //   special_end..uhd_hdr   -> 4K HDR Movies (2160p HDR10 / DV / HDR10+)
    //   uhd_hdr..uhd_sdr       -> 4K SDR Movies (2160p SDR -> stays in Movies, verifies HdrOnly!)
    //   uhd_sdr..pinned_end    -> Pinned 4K HDR Movies (RoutingMode::Pinned -> stays in Movies!)
    //   pinned_end..total      -> Standard 1080p Movies -> stays in Movies
    let mut movie_items = Vec::with_capacity(preset.total_movies);
    for i in 0..preset.total_movies {
        let year = 1980 + (i as i32 % 46);
        let (title, rating, lang, genres): (String, &str, &str, Vec<String>) =
            if i < preset.anime_end {
                (
                    format!("Anime Film {:04}", i + 1),
                    "PG-13",
                    "ja",
                    vec!["Animation".to_string(), "Adventure".to_string()],
                )
            } else if i < preset.kids_end {
                let r = if i % 2 == 0 { "G" } else { "PG" };
                (
                    format!("Kids Film {:04}", i + 1),
                    r,
                    "en",
                    vec!["Family".to_string(), "Animation".to_string()],
                )
            } else if i < preset.special_end {
                (
                    format!("Special Film {:04}", i + 1),
                    "R",
                    "en",
                    vec!["Sci-Fi".to_string(), "Action".to_string()],
                )
            } else if i < preset.uhd_hdr_end {
                (
                    format!("UltraHD Film {:04}", i + 1),
                    "PG-13",
                    "en",
                    vec!["Action".to_string(), "Thriller".to_string()],
                )
            } else if i < preset.uhd_sdr_end {
                (
                    format!("UHD SDR Film {:04}", i + 1),
                    "PG-13",
                    "en",
                    vec!["Drama".to_string()],
                )
            } else if i < preset.pinned_end {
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

    // 3. Create initial targets in Standard Movies and import all movies.
    let mut primary_movie_targets = Vec::with_capacity(preset.total_movies);
    for (i, year, item) in &movie_items {
        let folder = format!("{} ({})", item.title, year);
        let edition = if *i >= preset.kids_end && *i < preset.special_end {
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
        if *i >= preset.uhd_sdr_end && *i < preset.pinned_end {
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

        let filename = if *i < preset.anime_end {
            format!("Anime.Film.{:04}.{}.2160p.WEB-DL.HDR10.x265-GRP.mkv", i + 1, year)
        } else if *i < preset.kids_end {
            format!("Kids.Film.{:04}.{}.1080p.BluRay.x264-GRP.mkv", i + 1, year)
        } else if *i < preset.special_end {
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
        } else if *i < preset.uhd_hdr_end {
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
        } else if *i < preset.uhd_sdr_end {
            format!("UHD.SDR.Film.{:04}.{}.2160p.WEB-DL.x265-GRP.mkv", i + 1, year)
        } else if *i < preset.pinned_end {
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

    // 4. Add multi-version second movie targets (cross-library + same-library duals).
    for offset in 0..preset.dual_cross_movies {
        let (idx, year, item) = &movie_items[preset.special_end + offset];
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

    for offset in 0..preset.dual_same_movies {
        let (idx, year, item) = &movie_items[preset.pinned_end + offset];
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

    // 5. Create & import TV shows (2 seasons × 4 episodes = 8 episodes each),
    //    plus cross-library 4K second versions on standard shows.
    //    Every 5th standard show imports S01E01E02 as a single multi-episode file.
    let mut expected_series_files: i64 = 0;

    for s in 0..preset.total_shows {
        let year = 2010 + (s as i32 % 16);
        let is_anime = s >= preset.anime_show_start;
        let is_4k_primary = (preset.uhd_show_start..preset.anime_show_start).contains(&s);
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

        // First `dual_cross_shows` standard shows also get a cross-library 4K version target.
        if s < preset.dual_cross_shows {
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
    let total_dual_movies = preset.dual_cross_movies + preset.dual_same_movies;
    let dash = rt.read_models.dashboard().await.unwrap();
    assert_eq!(dash.total_libraries, 8);
    assert_eq!(dash.total_movies, preset.total_movies as u64);
    assert_eq!(dash.total_series + dash.total_anime, preset.total_shows as u64);
    assert_eq!(
        dash.total_targets,
        (preset.total_movies + total_dual_movies + preset.total_shows + preset.dual_cross_shows)
            as u64
    );
    assert_eq!(
        dash.total_files,
        (preset.total_movies + total_dual_movies) as i64 + expected_series_files
    );
    assert_eq!(dash.missing_monitored_movies, 0);
    assert_eq!(dash.missing_monitored_episodes, 0);
    assert!(dash.total_size_bytes > 0);

    // 7. Verify exact per-library routing distribution via ReadModelService::browse.
    let mut expected_by_lib = HashMap::new();
    expected_by_lib.insert(mov_anime.id, preset.anime_end as u64);
    expected_by_lib.insert(mov_kids.id, (preset.kids_end - preset.anime_end) as u64);
    expected_by_lib.insert(
        mov_special.id,
        (preset.special_end - preset.kids_end) as u64,
    );
    expected_by_lib.insert(
        mov_4k.id,
        (preset.uhd_hdr_end - preset.special_end) as u64,
    );
    expected_by_lib.insert(
        mov_std.id,
        ((preset.total_movies - preset.uhd_hdr_end) + total_dual_movies) as u64,
    );
    expected_by_lib.insert(tv_std.id, preset.uhd_show_start as u64);
    expected_by_lib.insert(
        tv_4k.id,
        ((preset.anime_show_start - preset.uhd_show_start) + preset.dual_cross_shows) as u64,
    );
    expected_by_lib.insert(
        tv_anime.id,
        (preset.total_shows - preset.anime_show_start) as u64,
    );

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
        (
            preset.anime_end,
            mov_kids.id,
            Some(rule_kids_mov.id),
            &mov_kids_rf.path,
        ),
        (
            preset.kids_end,
            mov_special.id,
            Some(rule_special_mov.id),
            &mov_special_rf.path,
        ),
        (
            preset.special_end,
            mov_4k.id,
            Some(rule_4k_mov.id),
            &mov_4k_rf.path,
        ),
        (preset.uhd_hdr_end, mov_std.id, None, &mov_std_rf.path), // 4K SDR stays
        (preset.uhd_sdr_end, mov_std.id, None, &mov_std_rf.path), // Pinned 4K HDR stays
        (preset.pinned_end, mov_std.id, None, &mov_std_rf.path),  // 1080p stays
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

    // 9. Verify preview_reconcile reports zero drifted movie targets.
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

    // 10. Verify multi-episode file links in DB.
    let conn = rt.db.read().conn();
    let total_ep_links = media_file_episodes::Entity::find().count(conn).await.unwrap();
    assert_eq!(
        total_ep_links,
        (preset.total_shows * 8 + preset.dual_cross_shows * 8) as u64
    );

    tracing::info!(
        elapsed_ms = started.elapsed().as_millis(),
        movies = preset.total_movies,
        shows = preset.total_shows,
        "Imported multi-library movie & series matrix"
    );
}

/// Fast end-to-end multi-library routing & multi-version import matrix (150 movies +
/// 12 dual versions + 10 TV shows + 2 cross-library 4K versions) run in default & CI suites.
#[tokio::test]
async fn import_movies_and_shows_with_multi_library_routing_and_versions() {
    run_multi_library_scale_matrix(ScalePreset::standard()).await;
}

/// Full-scale soak benchmark importing 3,000 movies (+60 second versions) and 50 TV shows
/// (+10 4K versions). Run explicitly with `cargo nextest run -P soak --run-ignored only`.
#[tokio::test]
#[ignore = "3,000-movie soak benchmark; run with `cargo nextest run -P soak --run-ignored only`"]
async fn import_3000_movies_and_50_shows_with_multi_library_routing_and_versions() {
    run_multi_library_scale_matrix(ScalePreset::soak_3000()).await;
}

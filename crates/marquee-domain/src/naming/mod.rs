//! Media folder and filename rendering entry points backed by TRaSH/Arr-compatible templates.
//!
//! Owns `render_movie_folder`, `render_movie_filename`, `render_series_folder`,
//! `render_season_folder`, `render_episode_filename`, and `EpisodeFormatKind`, re-exporting
//! `config`, `previews`, `sanitize`, and `template`. Does *not* perform disk renames (`marquee-core::importer`).
//! Invariant: guarantees non-empty sanitized single-segment output with safe fallbacks and no duplicate extensions.

mod config;
mod previews;
mod sanitize;
mod template;

pub use config::{
    ColonReplacement, MediaManagementConfig, MultiEpisodeStyle, NamingContext, NamingPreviewSet,
    TokenDoc, token_reference,
};
pub use previews::generate_previews;
pub use sanitize::{sanitize_folder_path, sanitize_segment, truncate_filename_bytes};
pub use template::render_template;

use sanitize::{fallback_episode_name, fallback_title_year, sanitize_extension};

fn render_folder_levels(
    template: &str,
    config: &MediaManagementConfig,
    ctx: &NamingContext,
) -> String {
    let parts: Vec<String> = template
        .split('/')
        .filter_map(|raw_seg| {
            let trimmed = raw_seg.trim();
            if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
                return None;
            }
            let rendered = render_template(trimmed, config, ctx);
            let clean = sanitize_segment(&rendered, config);
            (!clean.is_empty()).then_some(clean)
        })
        .collect();
    if parts.is_empty() {
        fallback_title_year(&ctx.title, ctx.year, config)
    } else {
        parts.join("/")
    }
}

/// Render a movie folder path (supports multi-level templates separated by `/`).
/// Renders and sanitizes each template level independently so titles/collections containing `/`
/// cannot inject extra nested subdirectories.
pub fn render_movie_folder(config: &MediaManagementConfig, ctx: &NamingContext) -> String {
    render_folder_levels(&config.movie_folder_format, config, ctx)
}

fn append_extension(stem: String, ext: &str) -> String {
    if ext.is_empty() {
        return stem;
    }
    let suffix_len = ext.len() + 1;
    if stem.len() > suffix_len
        && stem.as_bytes()[stem.len() - suffix_len] == b'.'
        && stem.as_bytes()[stem.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
    {
        stem
    } else {
        format!("{stem}.{ext}")
    }
}

/// Render a movie file name (including `.ext`).
pub fn render_movie_filename(
    config: &MediaManagementConfig,
    ctx: &NamingContext,
    extension: &str,
) -> String {
    let ext = sanitize_extension(extension);
    let stem = if config.rename_movies {
        let rendered = render_template(&config.movie_file_format, config, ctx);
        let sanitized = sanitize_segment(&rendered, config);
        if sanitized.is_empty() {
            fallback_title_year(&ctx.title, ctx.year, config)
        } else {
            sanitized
        }
    } else {
        ctx.original_filename
            .as_deref()
            .map(crate::parser::strip_known_extension)
            .map(|s| sanitize_segment(s, config))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_title_year(&ctx.title, ctx.year, config))
    };

    append_extension(stem, &ext)
}

/// Render a series root folder path (supports multi-level templates separated by `/`).
/// Renders and sanitizes each template level independently so titles containing `/`
/// cannot inject extra nested subdirectories.
pub fn render_series_folder(config: &MediaManagementConfig, ctx: &NamingContext) -> String {
    render_folder_levels(&config.series_folder_format, config, ctx)
}

/// Render a season subfolder name (handles Season 0 -> Specials).
pub fn render_season_folder(config: &MediaManagementConfig, season_number: i32) -> String {
    let template = if season_number == 0 {
        &config.specials_folder_format
    } else {
        &config.season_folder_format
    };
    let ctx = NamingContext {
        season: Some(season_number),
        ..Default::default()
    };
    let rendered = render_template(template, config, &ctx);
    let sanitized = sanitize_segment(&rendered, config);
    if sanitized.is_empty() {
        if season_number == 0 {
            "Specials".to_string()
        } else {
            format!("Season {:02}", season_number.max(0))
        }
    } else {
        sanitized
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeFormatKind {
    Standard,
    Daily,
    Anime,
}

/// Render an episode filename (including `.ext`).
pub fn render_episode_filename(
    config: &MediaManagementConfig,
    ctx: &NamingContext,
    kind: EpisodeFormatKind,
    extension: &str,
) -> String {
    let ext = sanitize_extension(extension);
    let stem = if config.rename_episodes {
        let template = match kind {
            EpisodeFormatKind::Standard => &config.standard_episode_format,
            EpisodeFormatKind::Daily => &config.daily_episode_format,
            EpisodeFormatKind::Anime => &config.anime_episode_format,
        };
        let rendered = render_template(template, config, ctx);
        let sanitized = sanitize_segment(&rendered, config);
        if sanitized.is_empty() {
            fallback_episode_name(ctx, config)
        } else {
            sanitized
        }
    } else {
        ctx.original_filename
            .as_deref()
            .map(crate::parser::strip_known_extension)
            .map(|s| sanitize_segment(s, config))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_episode_name(ctx, config))
    };

    append_extension(stem, &ext)
}

#[cfg(test)]
mod tests {
    use super::template::make_title_the;
    use super::*;

    #[test]
    fn renders_trash_movie_with_smart_colon_and_omits_empty_tokens() {
        let cfg = MediaManagementConfig::preset_trash();
        let ctx = NamingContext {
            title: "Dune: Part Two".into(),
            year: Some(2024),
            tmdb_id: Some(693134),
            edition: None,
            quality_source: Some("REMUX".into()),
            resolution: Some("2160p".into()),
            video_codec: Some("HEVC".into()),
            hdr_format: Some("DV HDR10".into()),
            audio_codec: Some("TrueHD Atmos".into()),
            audio_channels: Some("7.1".into()),
            release_group: Some("FraMeSToR".into()),
            ..Default::default()
        };

        assert_eq!(
            render_movie_folder(&cfg, &ctx),
            "Dune - Part Two (2024) {tmdb-693134}"
        );
        assert_eq!(
            render_movie_filename(&cfg, &ctx, "mkv"),
            "Dune - Part Two (2024) [Remux-2160p][DV HDR10][TrueHD Atmos 7.1][HEVC]-FraMeSToR.mkv"
        );
    }

    #[test]
    fn omits_empty_release_group_empty_brackets_jellyfin_tmdb_and_nested_edition() {
        let cfg = MediaManagementConfig::preset_trash();
        let ctx = NamingContext {
            title: "Inception".into(),
            year: Some(2010),
            quality_source: Some("BluRay".into()),
            resolution: Some("1080p".into()),
            ..Default::default()
        };

        assert_eq!(
            render_movie_filename(&cfg, &ctx, "mkv"),
            "Inception (2010) [BluRay-1080p].mkv"
        );

        // Jellyfin preset omits `[tmdbid-]` when tmdb_id is None, keeps it when Some.
        let jf = MediaManagementConfig::preset_jellyfin();
        assert_eq!(render_movie_folder(&jf, &ctx), "Inception (2010)");
        let ctx_with_tmdb = NamingContext {
            tmdb_id: Some(27205),
            ..ctx.clone()
        };
        assert_eq!(
            render_movie_folder(&jf, &ctx_with_tmdb),
            "Inception (2010) [tmdbid-27205]"
        );

        // Multi-hyphen nested `{edition-cut-{Edition}}` omits cleanly when Edition is None.
        assert_eq!(
            render_template("{Movie Title} {edition-cut-{Edition}}", &cfg, &ctx),
            "Inception"
        );

        // Empty Episode Title must not leave dangling ` - [` before `[Quality Full]`.
        let ep_ctx = NamingContext {
            title: "Breaking Bad".into(),
            season: Some(1),
            episode: Some(1),
            episode_title: None,
            quality_source: Some("WEB-DL".into()),
            resolution: Some("1080p".into()),
            release_group: Some("NTb".into()),
            ..Default::default()
        };
        assert_eq!(
            render_episode_filename(&cfg, &ep_ctx, EpisodeFormatKind::Standard, "mkv"),
            "Breaking Bad - S01E01 [WEB-DL-1080p]-NTb.mkv"
        );
    }

    #[test]
    fn formats_all_multi_episode_styles() {
        let mut cfg = MediaManagementConfig::preset_plex();
        let ctx = NamingContext {
            title: "Breaking Bad".into(),
            season: Some(1),
            episode: Some(1),
            episodes: vec![1, 2, 3],
            episode_title: Some("Pilot".into()),
            ..Default::default()
        };

        cfg.multi_episode_style = MultiEpisodeStyle::PrefixedRange;
        assert_eq!(
            render_episode_filename(&cfg, &ctx, EpisodeFormatKind::Standard, "mkv"),
            "Breaking Bad - S01E01-E03 - Pilot.mkv"
        );

        cfg.multi_episode_style = MultiEpisodeStyle::Range;
        assert_eq!(
            render_episode_filename(&cfg, &ctx, EpisodeFormatKind::Standard, "mkv"),
            "Breaking Bad - S01E01-03 - Pilot.mkv"
        );

        cfg.multi_episode_style = MultiEpisodeStyle::Repeat;
        assert_eq!(
            render_episode_filename(&cfg, &ctx, EpisodeFormatKind::Standard, "mkv"),
            "Breaking Bad - S01E01E02E03 - Pilot.mkv"
        );

        cfg.multi_episode_style = MultiEpisodeStyle::Scene;
        assert_eq!(
            render_episode_filename(&cfg, &ctx, EpisodeFormatKind::Standard, "mkv"),
            "Breaking Bad - S01E01-E02-E03 - Pilot.mkv"
        );

        cfg.multi_episode_style = MultiEpisodeStyle::Extend;
        assert_eq!(
            render_episode_filename(&cfg, &ctx, EpisodeFormatKind::Standard, "mkv"),
            "Breaking Bad - S01E01-02-03 - Pilot.mkv"
        );

        cfg.multi_episode_style = MultiEpisodeStyle::Duplicate;
        assert_eq!(
            render_episode_filename(&cfg, &ctx, EpisodeFormatKind::Standard, "mkv"),
            "Breaking Bad - S01E01.S01E02.S01E03 - Pilot.mkv"
        );
    }

    #[test]
    fn sanitizes_illegal_characters_colon_modes_bidi_dotfiles_and_reserved_names() {
        let mut cfg = MediaManagementConfig::preset_trash();
        assert_eq!(
            sanitize_segment("What If...?: Part 1* <HD>", &cfg),
            "What If... - Part 1 HD"
        );

        cfg.colon_replacement = ColonReplacement::Delete;
        assert_eq!(sanitize_segment("Dune: Part Two", &cfg), "Dune Part Two");

        cfg.colon_replacement = ColonReplacement::Dash;
        assert_eq!(sanitize_segment("12:30", &cfg), "12-30");

        cfg.colon_replacement = ColonReplacement::SpaceDash;
        assert_eq!(sanitize_segment("Dune: Part Two", &cfg), "Dune -Part Two");

        cfg.colon_replacement = ColonReplacement::SpaceDashSpace;
        assert_eq!(sanitize_segment("12:30", &cfg), "12 - 30");

        assert_eq!(sanitize_segment("CON", &cfg), "CON_");
        assert_eq!(sanitize_segment("CON.2024", &cfg), "CON_.2024");
        assert_eq!(sanitize_segment("COM\u{00B9}", &cfg), "COM\u{00B9}_");
        assert_eq!(sanitize_segment("..", &cfg), "");
        assert_eq!(sanitize_segment(".hack//SIGN", &cfg), "hack SIGN");
        assert_eq!(sanitize_segment("Movie\u{202E}vkm", &cfg), "Movievkm");
        assert_eq!(make_title_the("the matrix"), "matrix, The");

        // Multibyte UTF-8 truncation at 220 bytes never panics.
        let long_cjk = "進撃の巨人".repeat(30);
        let truncated = sanitize_segment(&long_cjk, &cfg);
        assert!(truncated.len() <= 220);

        // Extension path traversal & colon inside edition must be sanitized/preserved safely.
        let ext_ctx = NamingContext {
            title: "Movie {Raw}".into(),
            edition: Some("Part 1: Cut".into()),
            ..Default::default()
        };
        assert_eq!(
            render_template("{Movie Title} {edition-{Edition}}", &cfg, &ext_ctx),
            "Movie {Raw} {edition-Part 1: Cut}"
        );
        cfg.colon_replacement = ColonReplacement::Smart;
        assert_eq!(
            render_movie_filename(&cfg, &ext_ctx, "mkv/../../evil"),
            "Movie {Raw} {edition-Part 1 - Cut}.mkvevil"
        );
    }

    #[test]
    fn normalize_octal_enforces_owner_bits_and_config_normalization() {
        let mut cfg = MediaManagementConfig::preset_trash();
        cfg.chmod_folder = "400".to_string(); // missing owner wx
        cfg.chmod_file = "400".to_string(); // missing owner w
        cfg.extra_file_extensions = vec![".SRT".into(), "ass".into(), "srt".into(), " ".into()];
        cfg.normalize();
        assert_eq!(cfg.chmod_folder, "755");
        assert_eq!(cfg.chmod_file, "644");
        assert_eq!(cfg.extra_file_extensions, vec!["ass", "srt"]);

        cfg.chmod_folder = "750".to_string();
        cfg.chmod_file = "640".to_string();
        cfg.normalize();
        assert_eq!(cfg.chmod_folder, "750");
        assert_eq!(cfg.chmod_file, "640");
    }

    #[test]
    fn renders_season_and_specials_folders_and_previews() {
        let cfg = MediaManagementConfig::preset_trash();
        assert_eq!(render_season_folder(&cfg, 1), "Season 01");
        assert_eq!(render_season_folder(&cfg, 12), "Season 12");
        assert_eq!(render_season_folder(&cfg, 0), "Specials");

        let p = generate_previews(&cfg);
        assert!(p.movie_folder.contains("Dune - Part Two (2024)"));
        assert!(p.movie_file.ends_with(".mkv"));
        assert!(p.multi_episode.contains("S01E01-E02"));
        assert!(p.daily_episode.contains("2024-05-14"));
        assert!(p.anime_episode.contains("012"));
    }

    #[test]
    fn deeply_nested_braces_in_template_terminate_without_stack_overflow() {
        let cfg = MediaManagementConfig::preset_trash();
        let ctx = NamingContext::default();
        let deep = format!("{}{}", "{".repeat(20_000), "}".repeat(20_000));
        let rendered = render_template(&deep, &cfg, &ctx);
        assert!(rendered.len() <= deep.len());
    }

    #[test]
    fn original_title_and_unrenamed_files_preserve_dotted_release_titles_and_windows_paths() {
        let mut cfg = MediaManagementConfig::preset_trash();
        cfg.rename_movies = false;
        cfg.rename_episodes = false;

        let dotted_ctx = NamingContext {
            title: "Dune: Part Two".into(),
            year: Some(2024),
            original_filename: Some("Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX-FraMeSToR".into()),
            ..Default::default()
        };
        assert_eq!(
            render_movie_filename(&cfg, &dotted_ctx, "mkv"),
            "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX-FraMeSToR.mkv"
        );
        assert_eq!(
            render_template("{Original Title}", &cfg, &dotted_ctx),
            "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX-FraMeSToR"
        );

        let win_ep_ctx = NamingContext {
            title: "Show".into(),
            season: Some(1),
            episode: Some(1),
            original_filename: Some(
                r"C:\Downloads\Show.S01E01.1080p.WEB-DL.DDP5.1.H.264-NTb.mkv".into(),
            ),
            ..Default::default()
        };
        assert_eq!(
            render_episode_filename(&cfg, &win_ep_ctx, EpisodeFormatKind::Standard, "mkv"),
            "Show.S01E01.1080p.WEB-DL.DDP5.1.H.264-NTb.mkv"
        );
        assert_eq!(
            render_template("{Original Title}", &cfg, &win_ep_ctx),
            "Show.S01E01.1080p.WEB-DL.DDP5.1.H.264-NTb"
        );
    }

    #[test]
    fn supports_trash_radarr_and_sonarr_conditional_token_wrappers_and_separators() {
        let cfg = MediaManagementConfig::preset_trash();
        let full_ctx = NamingContext {
            title: "Dune: Part Two".into(),
            year: Some(2024),
            tmdb_id: Some(693134),
            imdb_id: Some("tt15239678".into()),
            edition: Some("IMAX".into()),
            quality_source: Some("REMUX".into()),
            resolution: Some("2160p".into()),
            video_codec: Some("HEVC".into()),
            video_bit_depth: Some(10),
            hdr_format: Some("DV HDR10".into()),
            audio_codec: Some("TrueHD Atmos".into()),
            audio_channels: Some("7.1".into()),
            audio_languages: vec!["en".into(), "fr".into()],
            release_group: Some("FraMeSToR".into()),
            custom_formats: vec!["IMAX Enhanced".into()],
            ..Default::default()
        };

        // Full TRaSH Guides Radarr Plex format
        let trash_radarr = "{Movie CleanTitle} {(Release Year)} {imdb-{ImdbId}} {edition-{Edition Tags}} {[Custom Formats]}{[Quality Full]}{[MediaInfo 3D]}{[MediaInfo VideoDynamicRangeType]}{[Mediainfo AudioCodec}{ Mediainfo AudioChannels]}{[Mediainfo VideoCodec]}{-Release Group}";
        assert_eq!(
            render_template(trash_radarr, &cfg, &full_ctx),
            "Dune Part Two (2024) {imdb-tt15239678} {edition-IMAX} [IMAX Enhanced][Remux-2160p][DV HDR10][TrueHD Atmos 7.1][HEVC]-FraMeSToR"
        );

        // When optional fields are empty, paired wrappers & separators disappear cleanly
        let minimal_ctx = NamingContext {
            title: "Inception".into(),
            year: None,
            quality_source: Some("BluRay".into()),
            resolution: Some("1080p".into()),
            ..Default::default()
        };
        assert_eq!(
            render_template(trash_radarr, &cfg, &minimal_ctx),
            "Inception [BluRay-1080p]"
        );

        // Split-bracket audio pair degrades cleanly if only codec or only channels exist
        let codec_only = NamingContext {
            audio_codec: Some("AAC".into()),
            ..minimal_ctx.clone()
        };
        assert_eq!(
            render_template(
                "{Movie Title} {[Mediainfo AudioCodec}{ Mediainfo AudioChannels]}",
                &cfg,
                &codec_only
            ),
            "Inception [AAC]"
        );
        let channels_only = NamingContext {
            audio_channels: Some("5.1".into()),
            ..minimal_ctx.clone()
        };
        assert_eq!(
            render_template(
                "{Movie Title} {[Mediainfo AudioCodec}{ Mediainfo AudioChannels]}",
                &cfg,
                &channels_only
            ),
            "Inception [5.1]"
        );

        // Leading & trailing conditional separators: `{-Token}`, `{ Token}`, `{.Token}`, `{_Token}`, `{Token-}`
        assert_eq!(
            render_template(
                "{Movie Title}{ Release Year}{.Quality Title}{_MediaInfo VideoCodec}{-Release Group}",
                &cfg,
                &full_ctx
            ),
            "Dune: Part Two 2024.Remux-2160p_HEVC-FraMeSToR"
        );
        assert_eq!(
            render_template(
                "{Movie Title}{ Release Year}{.Quality Title}{_MediaInfo VideoCodec}{-Release Group}",
                &cfg,
                &minimal_ctx
            ),
            "Inception.BluRay-1080p"
        );
        assert_eq!(
            render_template("{Movie Title} {Release Year-}{Quality Title}", &cfg, &full_ctx),
            "Dune: Part Two 2024-Remux-2160p"
        );
        assert_eq!(
            render_template("{Movie Title} {Release Year-}{Quality Title}", &cfg, &minimal_ctx),
            "Inception BluRay-1080p"
        );

        // Literal `{prefix-value}` (e.g. `{tmdb-12345}`) and nested `{prefix-{Token}}` preserved
        assert_eq!(
            render_template("{Movie Title} {tmdb-12345} [tmdbid-{TmdbId}]", &cfg, &full_ctx),
            "Dune: Part Two {tmdb-12345} [tmdbid-693134]"
        );

        // New tokens: TitleYear, Edition Tags, AudioLanguagesAll, 3D
        assert_eq!(
            render_template("{Movie TitleYear}", &cfg, &full_ctx),
            "Dune: Part Two (2024)"
        );
        assert_eq!(
            render_template("{Movie TitleYear}", &cfg, &minimal_ctx),
            "Inception"
        );
        assert_eq!(
            render_template(
                "{Series TitleYear} - S{Season:00}E{Episode:00} {[MediaInfo AudioLanguagesAll]}",
                &cfg,
                &NamingContext {
                    title: "Breaking Bad".into(),
                    year: Some(2008),
                    season: Some(1),
                    episode: Some(1),
                    audio_languages: vec!["en".into(), "ja".into()],
                    ..Default::default()
                }
            ),
            "Breaking Bad (2008) - S01E01 [EN+JA]"
        );

        // MediaInfo 3D returns empty on 2D movies, emits `[3D]` when 3D metadata is present
        assert_eq!(render_template("{[MediaInfo 3D]}", &cfg, &full_ctx), "");
        let ctx_3d = NamingContext {
            title: "Avatar".into(),
            year: Some(2009),
            original_filename: Some("Avatar.2009.3D.HSBS.1080p.BluRay.x264-GRP.mkv".into()),
            ..Default::default()
        };
        assert_eq!(render_template("{[MediaInfo 3D]}", &cfg, &ctx_3d), "[3D]");
        let step_up_2d = NamingContext {
            title: "Step Up 3D".into(),
            year: Some(2010),
            original_filename: Some("Step.Up.3D.2010.1080p.BluRay.x264-GRP.mkv".into()),
            ..Default::default()
        };
        assert_eq!(render_template("{[MediaInfo 3D]}", &cfg, &step_up_2d), "");
    }

    #[test]
    fn original_filename_strips_paths_and_prevents_double_extension_and_quality_full_includes_revision() {
        let mut cfg = MediaManagementConfig::preset_trash();
        cfg.movie_file_format = "{Original Filename}".into();
        cfg.standard_episode_format = "{Original Filename}".into();

        let win_movie = NamingContext {
            title: "Movie".into(),
            original_filename: Some(r"C:\Downloads\Movie.mkv".into()),
            ..Default::default()
        };
        assert_eq!(render_template("{Original Filename}", &cfg, &win_movie), "Movie");
        assert_eq!(render_movie_filename(&cfg, &win_movie, "mkv"), "Movie.mkv");

        let unix_ep = NamingContext {
            title: "Show".into(),
            season: Some(1),
            episode: Some(1),
            original_filename: Some("/downloads/tv/Show.S01E01.1080p.WEB-DL-NTb.MKV".into()),
            ..Default::default()
        };
        assert_eq!(
            render_episode_filename(&cfg, &unix_ep, EpisodeFormatKind::Standard, "mkv"),
            "Show.S01E01.1080p.WEB-DL-NTb.mkv"
        );

        // Even if a template explicitly embeds `.mkv`, render_*_filename must not double-append `.mkv.mkv`.
        cfg.movie_file_format = "{Movie Title}.mkv".into();
        assert_eq!(
            render_movie_filename(&cfg, &win_movie, "mkv"),
            "Movie.mkv"
        );

        // `{Quality Full}` includes Proper / Repack revision; `{Quality Title}` always omits it.
        let proper_ctx = NamingContext {
            title: "Show".into(),
            quality_source: Some("WEB-DL".into()),
            resolution: Some("1080p".into()),
            original_filename: Some("Show.S01E01.PROPER.1080p.WEB-DL-NTb.mkv".into()),
            ..Default::default()
        };
        assert_eq!(
            render_template("{Quality Full}", &cfg, &proper_ctx),
            "WEB-DL-1080p Proper"
        );
        assert_eq!(
            render_template("{Quality Title}", &cfg, &proper_ctx),
            "WEB-DL-1080p"
        );

        let repack_ctx = NamingContext {
            original_filename: Some("Show.S01E01.REPACK.1080p.WEB-DL-NTb.mkv".into()),
            ..proper_ctx.clone()
        };
        assert_eq!(
            render_template("{Quality Full}", &cfg, &repack_ctx),
            "WEB-DL-1080p Repack"
        );
        assert_eq!(
            render_template("{Quality Title}", &cfg, &repack_ctx),
            "WEB-DL-1080p"
        );
    }

    #[test]
    fn renders_multilevel_folders_custom_colon_and_track_a_tokens() {
        let mut cfg = MediaManagementConfig::preset_trash();
        cfg.movie_folder_format = "{Movie TitleFirstCharacter}/{Movie Collection}/{Movie Title} ({Release Year})".into();
        cfg.colon_replacement = ColonReplacement::Custom;
        cfg.custom_colon_replacement = " _ ".into();
        cfg.movie_file_format = "{Movie OriginalTitle} [{Movie Certification}][{MediaInfo SubtitleLanguages}]".into();

        let ctx = NamingContext {
            title: "Dune: Part Two".into(),
            original_title: Some("Dune: Part Two Orig".into()),
            year: Some(2024),
            collection: Some("Dune Collection".into()),
            certification: Some("PG-13".into()),
            subtitle_languages: vec!["en".into(), "es".into()],
            ..Default::default()
        };
        assert_eq!(
            render_movie_folder(&cfg, &ctx),
            "D/Dune Collection/Dune _ Part Two (2024)"
        );
        assert_eq!(
            render_movie_filename(&cfg, &ctx, "mkv"),
            "Dune _ Part Two Orig [PG-13][EN+ES].mkv"
        );

        // Traversal segments are stripped from multi-level folder templates.
        cfg.movie_folder_format = "../../{Movie TitleFirstCharacter}/../{Movie Title}".into();
        assert_eq!(render_movie_folder(&cfg, &ctx), "D/Dune _ Part Two");
    }

    #[test]
    fn hardens_folder_slashes_non_contiguous_multi_ep_split_brackets_and_first_char() {
        let mut cfg = MediaManagementConfig::preset_trash();

        // Titles with `/` stay inside a single folder segment instead of splitting subdirectories.
        let slash_ctx = NamingContext {
            title: "Face/Off".into(),
            year: Some(1997),
            tmdb_id: Some(754),
            ..Default::default()
        };
        assert_eq!(
            render_movie_folder(&cfg, &slash_ctx),
            "Face Off (1997) {tmdb-754}"
        );

        // Non-contiguous multi-episode `[1, 5]` must never render a bogus `S01E01-E05` range.
        let gap_ctx = NamingContext {
            title: "Show".into(),
            season: Some(1),
            episode: Some(1),
            episodes: vec![1, 5],
            episode_title: Some("Special Pair".into()),
            ..Default::default()
        };
        cfg.multi_episode_style = MultiEpisodeStyle::PrefixedRange;
        assert_eq!(
            render_episode_filename(&MediaManagementConfig::preset_plex(), &gap_ctx, EpisodeFormatKind::Standard, "mkv"),
            "Show - S01E01E05 - Special Pair.mkv"
        );
        let mut range_cfg = MediaManagementConfig::preset_plex();
        range_cfg.multi_episode_style = MultiEpisodeStyle::Range;
        assert_eq!(
            render_episode_filename(&range_cfg, &gap_ctx, EpisodeFormatKind::Standard, "mkv"),
            "Show - S01E01E05 - Special Pair.mkv"
        );

        // 3-part TRaSH split brackets stay balanced even when outer or middle tokens are empty.
        let tpl = "{[MediaInfo AudioCodec}{ MediaInfo AudioChannels}{ MediaInfo AudioLanguages]}";
        let only_lang = NamingContext {
            audio_languages: vec!["en".into()],
            ..Default::default()
        };
        assert_eq!(render_template(tpl, &cfg, &only_lang), "[EN]");
        let codec_lang = NamingContext {
            audio_codec: Some("TrueHD".into()),
            audio_languages: vec!["en".into()],
            ..Default::default()
        };
        assert_eq!(render_template(tpl, &cfg, &codec_lang), "[TrueHD EN]");
        assert_eq!(render_template(tpl, &cfg, &NamingContext::default()), "");

        // Split-bracket leading separators are stripped when the first part resolves empty.
        assert_eq!(
            render_template(
                "{[MediaInfo VideoDynamicRangeType}{ - MediaInfo VideoCodec]}",
                &cfg,
                &NamingContext {
                    video_codec: Some("HEVC".into()),
                    ..Default::default()
                }
            ),
            "[HEVC]"
        );

        // preset_trash omits `-` when empty tokens precede `{-Release Group}`.
        let bare_ep = NamingContext {
            title: "Breaking Bad".into(),
            season: Some(1),
            episode: Some(1),
            release_group: Some("NTb".into()),
            ..Default::default()
        };
        assert_eq!(
            render_episode_filename(&cfg, &bare_ep, EpisodeFormatKind::Standard, "mkv"),
            "Breaking Bad - S01E01 - NTb.mkv"
        );

        // Accented Latin & leading punctuation fold properly in TitleFirstCharacter.
        for (title, expected) in [
            ("Élite", "E"),
            ("Älska mig", "A"),
            ("¡Three Amigos!", "T"),
            ("(500) Days of Summer", "#"),
        ] {
            let tctx = NamingContext {
                title: title.into(),
                ..Default::default()
            };
            assert_eq!(
                render_template("{Movie TitleFirstCharacter}", &cfg, &tctx),
                expected,
                "title={title}"
            );
        }
    }
}

//! Sample-fixture live preview generator for naming templates in Settings UI and API responses.
//!
//! Owns `generate_previews`, rendering movie, series, season, specials, standard, multi-episode,
//! daily, and anime sample outputs via `naming` renderers. Does *not* own template syntax parsing
//! (`template.rs`) or configuration storage (`marquee-core`).
//! Invariant: pure deterministic fixture evaluation with zero filesystem or DB access.

use super::config::{MediaManagementConfig, NamingContext, NamingPreviewSet};
use super::{
    EpisodeFormatKind, render_episode_filename, render_movie_filename, render_movie_folder,
    render_season_folder, render_series_folder,
};

/// Generate live previews for all templates using realistic sample fixtures.
pub fn generate_previews(config: &MediaManagementConfig) -> NamingPreviewSet {
    let movie_ctx = NamingContext {
        title: "Dune: Part Two".to_string(),
        year: Some(2024),
        collection: Some("Dune Collection".to_string()),
        original_title: Some("Dune: Part Two".to_string()),
        certification: Some("PG-13".to_string()),
        tmdb_id: Some(693134),
        imdb_id: Some("tt15239678".to_string()),
        edition: Some("IMAX".to_string()),
        quality_source: Some("REMUX".to_string()),
        resolution: Some("2160p".to_string()),
        video_codec: Some("HEVC".to_string()),
        video_bit_depth: Some(10),
        hdr_format: Some("DV HDR10".to_string()),
        audio_codec: Some("TrueHD Atmos".to_string()),
        audio_channels: Some("7.1".to_string()),
        audio_languages: vec!["en".to_string()],
        subtitle_languages: vec!["en".to_string(), "es".to_string()],
        release_group: Some("FraMeSToR".to_string()),
        custom_formats: vec!["IMAX Enhanced".to_string()],
        original_filename: Some("Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.mkv".to_string()),
        ..Default::default()
    };

    let tv_ctx = NamingContext {
        title: "Breaking Bad".to_string(),
        year: Some(2008),
        original_title: Some("Breaking Bad".to_string()),
        certification: Some("TV-MA".to_string()),
        tmdb_id: Some(1396),
        tvdb_id: Some(81189),
        imdb_id: Some("tt0903747".to_string()),
        season: Some(5),
        episode: Some(14),
        episodes: vec![14],
        episode_title: Some("Ozymandias".to_string()),
        air_date: Some("2013-09-15".to_string()),
        quality_source: Some("BluRay".to_string()),
        resolution: Some("1080p".to_string()),
        video_codec: Some("HEVC".to_string()),
        video_bit_depth: Some(10),
        hdr_format: None,
        audio_codec: Some("DTS-HD MA".to_string()),
        audio_channels: Some("5.1".to_string()),
        audio_languages: vec!["en".to_string()],
        subtitle_languages: vec!["en".to_string()],
        release_group: Some("NTb".to_string()),
        original_filename: Some("Breaking.Bad.S05E14.1080p.BluRay.mkv".to_string()),
        ..Default::default()
    };

    let multi_ctx = NamingContext {
        episode: Some(1),
        episodes: vec![1, 2],
        episode_title: Some("Pilot (Part 1 & 2)".to_string()),
        season: Some(1),
        ..tv_ctx.clone()
    };

    let daily_ctx = NamingContext {
        title: "The Daily Show".to_string(),
        year: Some(1996),
        tmdb_id: Some(2224),
        season: Some(29),
        episode: Some(42),
        episode_title: Some("Guest Interview".to_string()),
        air_date: Some("2024-05-14".to_string()),
        quality_source: Some("WEB-DL".to_string()),
        resolution: Some("1080p".to_string()),
        release_group: Some("NTb".to_string()),
        ..Default::default()
    };

    let anime_ctx = NamingContext {
        title: "Frieren: Beyond Journey's End".to_string(),
        year: Some(2023),
        tmdb_id: Some(209867),
        season: Some(1),
        episode: Some(12),
        episodes: vec![12],
        absolute_episode: Some(12),
        episode_title: Some("A Real Hero".to_string()),
        quality_source: Some("WEB-DL".to_string()),
        resolution: Some("1080p".to_string()),
        video_codec: Some("HEVC".to_string()),
        release_group: Some("SubsPlease".to_string()),
        ..Default::default()
    };

    NamingPreviewSet {
        movie_folder: render_movie_folder(config, &movie_ctx),
        movie_file: render_movie_filename(config, &movie_ctx, "mkv"),
        series_folder: render_series_folder(config, &tv_ctx),
        season_folder: render_season_folder(config, 1),
        specials_folder: render_season_folder(config, 0),
        standard_episode: render_episode_filename(
            config,
            &tv_ctx,
            EpisodeFormatKind::Standard,
            "mkv",
        ),
        multi_episode: render_episode_filename(
            config,
            &multi_ctx,
            EpisodeFormatKind::Standard,
            "mkv",
        ),
        daily_episode: render_episode_filename(
            config,
            &daily_ctx,
            EpisodeFormatKind::Daily,
            "mkv",
        ),
        anime_episode: render_episode_filename(
            config,
            &anime_ctx,
            EpisodeFormatKind::Anime,
            "mkv",
        ),
    }
}

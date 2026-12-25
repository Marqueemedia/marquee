//! Naming context assembly, relative path rendering, and `MediaFileView` mapping for imports.
//!
//! Owns `build_naming_context`, `render_relative_path`, and `model_to_media_file_view` used by
//! `importer::import_flow` and `importer::organize`. Does *not* own template token parsing
//! (`marquee-domain::naming`) or disk transfers (`importer::transfer`).
//! Invariant: disambiguates multi-target editions using target labels when `sibling_target_count > 1`.

use chrono::Utc;
use marquee_db::entities::{episodes, media_files};
use marquee_domain::naming::{
    EpisodeFormatKind, MediaManagementConfig, NamingContext, render_episode_filename,
    render_movie_filename, render_season_folder,
};
use marquee_domain::{EpisodeId, MediaFileId, VersionTargetId};

use crate::media_fs::ExtractedFileMetadata;
use crate::targets::MediaFileView;

use super::TargetImportContext;

pub(super) fn build_naming_context(
    ctx: &TargetImportContext,
    matched_episodes: &[episodes::Model],
    meta: &ExtractedFileMetadata,
    original_filename: Option<&str>,
) -> NamingContext {
    let mut tmdb_id = None;
    let mut tvdb_id = None;
    let mut imdb_id = None;

    for ext in &ctx.external_ids {
        match ext.provider.as_str() {
            "tmdb_movie" | "tmdb_tv" => {
                if let Ok(id) = ext.external_id.parse::<i32>() {
                    tmdb_id = Some(id);
                }
            }
            "tvdb" => {
                if let Ok(id) = ext.external_id.parse::<i32>() {
                    tvdb_id = Some(id);
                }
            }
            "imdb" => {
                imdb_id = Some(ext.external_id.clone());
            }
            _ => {}
        }
    }

    let disambiguated_edition = ctx
        .target
        .edition
        .clone()
        .or_else(|| meta.edition.clone())
        .or_else(|| {
            if ctx.sibling_target_count > 1 && !ctx.target.label.eq_ignore_ascii_case("Default") {
                Some(ctx.target.label.clone())
            } else {
                None
            }
        });

    let primary_ep = matched_episodes.first();
    let primary_season = primary_ep.map(|e| e.season_number);
    // Filter multi-episode numbers to the primary season so cross-season files cannot mash
    // episodes from different seasons into one bogus range like `S01E01-E10`.
    let ep_nums: Vec<i32> = matched_episodes
        .iter()
        .filter(|e| Some(e.season_number) == primary_season)
        .map(|e| e.episode_number)
        .collect();

    NamingContext {
        title: ctx.media_item.title.clone(),
        year: ctx.media_item.year,
        collection: ctx.collection_name.clone(),
        original_title: ctx
            .original_title
            .clone()
            .or_else(|| Some(ctx.media_item.title.clone())),
        certification: ctx.media_item.content_rating.clone(),
        tmdb_id,
        tvdb_id,
        imdb_id,
        edition: disambiguated_edition,
        season: primary_ep.map(|e| e.season_number),
        episode: primary_ep.map(|e| e.episode_number),
        episodes: ep_nums,
        absolute_episode: primary_ep.and_then(|e| e.absolute_number),
        episode_title: primary_ep.and_then(|e| e.title.clone()),
        air_date: primary_ep.and_then(|e| e.air_date.clone()),
        quality_source: meta.quality_source.clone(),
        resolution: meta.resolution.clone(),
        video_codec: meta.video_codec.clone(),
        video_bit_depth: meta.video_bit_depth,
        hdr_format: meta.hdr_format.clone(),
        audio_codec: meta.audio_codec.clone(),
        audio_channels: meta.audio_channels.clone(),
        audio_languages: meta.audio_languages.clone(),
        subtitle_languages: meta.subtitle_languages.clone(),
        release_group: meta.release_group.clone(),
        custom_formats: meta.rename_custom_formats.clone(),
        original_filename: original_filename.map(str::to_string),
    }
}

pub(super) fn render_relative_path(
    cfg: &MediaManagementConfig,
    ctx: &TargetImportContext,
    matched_episodes: &[episodes::Model],
    naming_ctx: &NamingContext,
    extension: &str,
) -> String {
    render_relative_path_with_part(cfg, ctx, matched_episodes, naming_ctx, extension, None)
}

pub(super) fn render_relative_path_with_part(
    cfg: &MediaManagementConfig,
    ctx: &TargetImportContext,
    matched_episodes: &[episodes::Model],
    naming_ctx: &NamingContext,
    extension: &str,
    part_number: Option<i32>,
) -> String {
    if ctx.media_item.media_type == "movie" {
        let rendered = render_movie_filename(cfg, naming_ctx, extension);
        if let Some(pt) = part_number.filter(|&p| p >= 1) {
            let suffix_lower = format!(" - pt{pt}");
            if let Some((stem, ext)) = rendered.rsplit_once('.')
                && !stem.to_ascii_lowercase().contains(&format!("pt{pt}"))
                && !stem.to_ascii_lowercase().contains(&format!("part {pt}"))
                && !stem.to_ascii_lowercase().contains(&format!("cd{pt}"))
            {
                return format!("{stem}{suffix_lower}.{ext}");
            }
        }
        return rendered;
    }

    let primary_season = matched_episodes.first().map(|e| e.season_number).unwrap_or(1);
    let base_kind = if ctx.media_item.media_type == "anime" {
        EpisodeFormatKind::Anime
    } else {
        match ctx
            .series_detail
            .as_ref()
            .map(|sd| sd.series_type.as_str())
        {
            Some("anime") => EpisodeFormatKind::Anime,
            Some("daily") => EpisodeFormatKind::Daily,
            _ => EpisodeFormatKind::Standard,
        }
    };
    // Fall back to Standard episode naming when a Season 0 special, a daily episode without
    // an air_date, or an anime episode without an absolute number under a pure-absolute template
    // would otherwise drop all episode identifiers.
    let kind = if primary_season == 0
        || (base_kind == EpisodeFormatKind::Daily
            && naming_ctx
                .air_date
                .as_deref()
                .is_none_or(|d| d.trim().is_empty()))
        || (base_kind == EpisodeFormatKind::Anime
            && naming_ctx.absolute_episode.is_none()
            && !cfg.anime_episode_format.to_ascii_lowercase().contains("{episode"))
    {
        EpisodeFormatKind::Standard
    } else {
        base_kind
    };

    let ep_filename = render_episode_filename(cfg, naming_ctx, kind, extension);
    if ctx.target.use_season_folders {
        let season_folder = render_season_folder(cfg, primary_season);
        format!("{season_folder}/{ep_filename}")
    } else {
        ep_filename
    }
}

pub(super) fn clean_opt_len(raw: Option<String>, max_len: usize) -> Option<String> {
    raw.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(max_len).collect())
}

pub(super) fn model_to_media_file_view(
    f: media_files::Model,
    episode_ids: Vec<EpisodeId>,
) -> MediaFileView {
    MediaFileView {
        id: MediaFileId::new(f.id),
        version_target_id: VersionTargetId::new(f.version_target_id),
        relative_path: f.relative_path,
        size_bytes: f.size_bytes,
        part_number: f.part_number,
        resolution: f.resolution,
        video_codec: f.video_codec,
        hdr_format: f.hdr_format,
        audio_codec: f.audio_codec,
        audio_channels: f.audio_channels,
        audio_languages: f.audio_languages,
        subtitle_languages: f.subtitle_languages,
        release_group: f.release_group,
        quality_source: f.quality_source,
        quality_tier: f.quality_tier,
        custom_format_score: f.custom_format_score,
        edition: f.edition,
        original_filename: f.original_filename,
        indexer_flags: f
            .indexer_flags_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default(),
        revision: f.revision,
        media_info_json: f.media_info_json,
        episode_ids,
        discovered_at: f.discovered_at.with_timezone(&Utc),
    }
}

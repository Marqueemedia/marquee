//! Media file metadata extraction combining release parsing, ffprobe output, and CF scoring.
//!
//! Owns `extract_file_metadata` and `ExtractedFileMetadata` used by `importer/` and `scanner/`.
//! Does *not* spawn `ffprobe` (`marquee-integrations::mediainfo`) or persist `media_files` rows.
//! Invariant: probed stream metadata overrides filename-parsed attributes when present.

use std::collections::HashSet;

use marquee_domain::parser::{ParsedRelease, parse_release_name};
use marquee_domain::quality::{
    CompiledRuleset, QualityProfile, ScoreContext, resolve_quality_name, score_release_with_context,
};
use marquee_integrations::mediainfo::ProbedMediaInfo;

#[derive(Debug, Clone)]
pub struct ExtractedFileMetadata {
    pub parsed: ParsedRelease,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub video_bit_depth: Option<u8>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    pub audio_languages: Vec<String>,
    pub audio_languages_csv: Option<String>,
    pub subtitle_languages: Vec<String>,
    pub subtitle_languages_csv: Option<String>,
    pub release_group: Option<String>,
    pub quality_source: Option<String>,
    pub quality_tier: Option<String>,
    pub custom_format_score: Option<i32>,
    pub rename_custom_formats: Vec<String>,
    pub edition: Option<String>,
    pub revision: Option<String>,
    pub media_info_json: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn extract_file_metadata(
    relative_or_name: &str,
    original_filename: Option<&str>,
    size_bytes: i64,
    runtime_mins: Option<i32>,
    original_language: Option<&str>,
    probed: Option<&ProbedMediaInfo>,
    profile: Option<&QualityProfile>,
    ruleset: Option<&CompiledRuleset>,
) -> ExtractedFileMetadata {
    let parse_input = original_filename
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(relative_or_name);
    let mut parsed = parse_release_name(parse_input);

    let mut video_bit_depth = parsed.bit_depth;
    let mut audio_languages = parsed.languages.clone();
    let mut subtitle_languages: Vec<String> = Vec::new();
    let mut media_info_json = None;

    if let Some(info) = probed {
        if info.resolution.is_some() {
            parsed.resolution = info.resolution.clone();
        }
        if info.video_codec.is_some() {
            parsed.video_codec = info.video_codec.clone();
        }
        if info.video_bit_depth.is_some() {
            video_bit_depth = info.video_bit_depth;
        }
        if info.hdr_format.is_some() {
            parsed.hdr_format = info.hdr_format.clone();
        }
        if info.audio_codec.is_some() {
            parsed.audio_codec = info.audio_codec.clone();
        }
        if info.audio_channels.is_some() {
            parsed.audio_channels = info.audio_channels.clone();
        }
        if !info.audio_languages.is_empty() {
            audio_languages = info.audio_languages.clone();
        }
        if !info.subtitle_languages.is_empty() {
            subtitle_languages = info.subtitle_languages.clone();
        }
        media_info_json = serde_json::to_string(info).ok();
    }

    let quality_tier = Some(resolve_quality_name(&parsed));

    let (custom_format_score, rename_custom_formats) = match (profile, ruleset) {
        (Some(prof), Some(rs)) => {
            let ctx = ScoreContext {
                size_bytes: u64::try_from(size_bytes).ok().filter(|&s| s > 0),
                runtime_mins,
                original_language,
                ..Default::default()
            };
            let eval = score_release_with_context(parse_input, prof, rs, &ctx);
            let rename_ids: HashSet<String> = rs
                .custom_formats
                .iter()
                .filter(|cf| cf.format.include_when_renaming)
                .map(|cf| cf.format.id.to_string())
                .collect();
            let rename_names = eval
                .matched_formats
                .iter()
                .filter(|m| rename_ids.contains(&m.id))
                .map(|m| m.name.clone())
                .collect();
            (Some(eval.custom_format_score), rename_names)
        }
        _ => (None, Vec::new()),
    };

    let audio_languages_csv = join_csv(&audio_languages);
    let subtitle_languages_csv = join_csv(&subtitle_languages);
    let revision = parsed.revision.label().map(str::to_string);

    ExtractedFileMetadata {
        resolution: parsed.resolution.clone(),
        video_codec: parsed.video_codec.clone(),
        video_bit_depth,
        hdr_format: parsed.hdr_format.clone(),
        audio_codec: parsed.audio_codec.clone(),
        audio_channels: parsed.audio_channels.clone(),
        audio_languages,
        audio_languages_csv,
        subtitle_languages,
        subtitle_languages_csv,
        release_group: parsed.release_group.clone(),
        quality_source: parsed.quality_source.clone(),
        quality_tier,
        custom_format_score,
        rename_custom_formats,
        edition: parsed.edition.clone(),
        revision,
        parsed,
        media_info_json,
    }
}

fn join_csv(items: &[String]) -> Option<String> {
    let mut cleaned: Vec<String> = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !cleaned.iter().any(|existing| existing == trimmed) {
            cleaned.push(trimmed.to_string());
        }
    }
    (!cleaned.is_empty()).then(|| cleaned.join(","))
}

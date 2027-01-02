//! Media file metadata extraction combining release parsing, ffprobe output, and CF scoring.
//!
//! Owns `extract_file_metadata` and `ExtractedFileMetadata` used by `importer/` and `scanner/`.
//! Does *not* spawn `ffprobe` (`marquee-integrations::mediainfo`) or persist `media_files` rows.
//! Invariant: probed stream metadata overrides filename-parsed attributes when present.

use std::collections::HashSet;

use marquee_domain::parser::{ParsedRelease, is_suspect_release_group, parse_release_name};
use marquee_domain::quality::{
    CompiledRuleset, QualityProfile, ScoreContext, resolve_quality_name,
    score_parsed_release_with_context,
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

/// Previously persisted file provenance used as fallback during same-size rescans so
/// migrated `*arr` metadata (`release_group`, `quality_source`, `quality_tier`, `edition`,
/// `revision`) is not wiped when a renamed filename lacks original scene tokens.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExistingFileProvenance<'a> {
    pub release_group: Option<&'a str>,
    pub quality_source: Option<&'a str>,
    pub quality_tier: Option<&'a str>,
    pub edition: Option<&'a str>,
    pub revision: Option<&'a str>,
}

/// Optional Simple Profile / Custom Format scoring inputs for file metadata extraction so
/// `importer/` and `scanner/` persist `custom_format_score` and `{Custom Formats}` rename tags
/// identically to `marquee-db::rollups` and live `acquisition::search`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FileScoreExtra<'a> {
    pub community_bad_groups: &'a [String],
    pub is_anime_content: bool,
    pub is_daily_series: bool,
    pub fallback_provenance: Option<ExistingFileProvenance<'a>>,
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
    extract_file_metadata_with_context(
        relative_or_name,
        original_filename,
        size_bytes,
        runtime_mins,
        original_language,
        &[],
        None,
        probed,
        profile,
        ruleset,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn extract_file_metadata_with_context(
    relative_or_name: &str,
    original_filename: Option<&str>,
    size_bytes: i64,
    runtime_mins: Option<i32>,
    original_language: Option<&str>,
    indexer_flags: &[String],
    release_year: Option<i32>,
    probed: Option<&ProbedMediaInfo>,
    profile: Option<&QualityProfile>,
    ruleset: Option<&CompiledRuleset>,
) -> ExtractedFileMetadata {
    extract_file_metadata_with_extra(
        relative_or_name,
        original_filename,
        size_bytes,
        runtime_mins,
        original_language,
        indexer_flags,
        release_year,
        probed,
        profile,
        ruleset,
        FileScoreExtra::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn extract_file_metadata_with_extra(
    relative_or_name: &str,
    original_filename: Option<&str>,
    size_bytes: i64,
    runtime_mins: Option<i32>,
    original_language: Option<&str>,
    indexer_flags: &[String],
    release_year: Option<i32>,
    probed: Option<&ProbedMediaInfo>,
    profile: Option<&QualityProfile>,
    ruleset: Option<&CompiledRuleset>,
    extra: FileScoreExtra<'_>,
) -> ExtractedFileMetadata {
    let parse_input = original_filename
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(relative_or_name);
    let mut parsed = parse_release_name(parse_input);

    let mut video_bit_depth = parsed.bit_depth;
    // Keep only explicitly probed audio languages here so unprobed filenames never persist
    // parser-fallback `"English"` into `audio_languages_csv` or flip `languages_explicit = true`.
    let mut audio_languages: Vec<String> = Vec::new();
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
            parsed.bit_depth = info.video_bit_depth;
        }
        if let Some(ref probed_hdr) = info.hdr_format {
            // Never downgrade filename-detected dynamic HDR (`HDR10+` / `DV HDR10+`) when
            // ffprobe only saw the static base layer.
            let keep_filename_hdr = matches!(
                (parsed.hdr_format.as_deref(), probed_hdr.as_str()),
                (Some("HDR10+"), "HDR10") | (Some("DV HDR10+"), "DV HDR10" | "HDR10" | "DV")
            );
            if !keep_filename_hdr {
                parsed.hdr_format = Some(probed_hdr.clone());
            }
        }
        if let Some(ref probed_audio) = info.audio_codec {
            // Never downgrade filename-detected Atmos/DTS-X when ffprobe only reported the base codec.
            let keep_filename_audio = matches!(
                (parsed.audio_codec.as_deref(), probed_audio.as_str()),
                (Some("TrueHD Atmos"), "TrueHD")
                    | (Some("DDP Atmos"), "DDP")
                    | (Some("DTS-X" | "DTS:X"), "DTS-HD MA" | "DTS")
            );
            if !keep_filename_audio {
                parsed.audio_codec = Some(probed_audio.clone());
            }
        }
        if info.audio_channels.is_some() {
            parsed.audio_channels = info.audio_channels.clone();
        }
        if !info.audio_languages.is_empty() {
            audio_languages = info.audio_languages.clone();
            // Normalize raw ISO 639-2/BCP-47 container tags (e.g. `eng`, `jpn`) into canonical
            // names (`English`, `Japanese`) expected by Simple Profile and CF language rules,
            // while preserving filename-parsed `Multi` / `Dual Audio` markers.
            parsed.languages = marquee_domain::quality::merge_probed_audio_languages(
                &parsed.languages,
                &info.audio_languages,
            );
        }
        if !info.subtitle_languages.is_empty() {
            subtitle_languages = info.subtitle_languages.clone();
        }
        media_info_json = serde_json::to_string(info).ok();
    }

    if let Some(prov) = extra.fallback_provenance {
        if parsed.release_group.is_none() {
            parsed.release_group = prov
                .release_group
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if parsed.quality_source.is_none() {
            parsed.quality_source = prov
                .quality_source
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if parsed.edition.is_none() {
            parsed.edition = prov
                .edition
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if parsed.revision == marquee_domain::parser::ReleaseRevision::default()
            && let Some(rev) = prov.revision.map(str::trim).filter(|s| !s.is_empty())
        {
            match rev.to_ascii_lowercase().as_str() {
                "repack" => {
                    parsed.revision.version = 2;
                    parsed.revision.is_repack = true;
                }
                "proper" => {
                    parsed.revision.version = 2;
                }
                "real" => {
                    parsed.revision.version = 2;
                    parsed.revision.real = 1;
                }
                _ => {}
            }
        }
    }

    if parsed.release_group.as_deref().is_some_and(|rg| {
        is_suspect_release_group(
            rg,
            parsed.video_codec.as_deref(),
            parsed.audio_codec.as_deref(),
            parsed.resolution.as_deref(),
        )
    }) {
        parsed.release_group = None;
    }

    let resolved_tier = resolve_quality_name(&parsed);
    let quality_tier = if (resolved_tier.eq_ignore_ascii_case("Unknown")
        || parsed.quality_source.is_none())
        && let Some(prov_tier) = extra
            .fallback_provenance
            .and_then(|p| p.quality_tier)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("Unknown"))
    {
        Some(prov_tier.to_string())
    } else {
        Some(resolved_tier)
    };

    let (custom_format_score, rename_custom_formats) = match (profile, ruleset) {
        (Some(prof), Some(rs)) => {
            let is_anime_content = extra.is_anime_content
                || prof.media_type.eq_ignore_ascii_case("anime")
                || prof.simple_config.as_ref().is_some_and(|c| {
                    matches!(
                        c.archetype.trim().to_ascii_lowercase().as_str(),
                        "anime_series" | "anime_movie"
                    )
                });
            let is_daily_series = extra.is_daily_series
                || prof
                    .simple_config
                    .as_ref()
                    .is_some_and(|c| c.enabled && c.archetype.eq_ignore_ascii_case("tv_daily"));
            let ctx = ScoreContext {
                size_bytes: u64::try_from(size_bytes).ok().filter(|&s| s > 0),
                runtime_mins,
                original_language,
                indexer_flags,
                release_year,
                community_bad_groups: extra.community_bad_groups,
                is_anime_content,
                is_daily_series,
                languages_explicit: !audio_languages.is_empty(),
                ..Default::default()
            };
            let eval = score_parsed_release_with_context(parse_input, &parsed, prof, rs, &ctx);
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
    let revision = parsed
        .revision
        .label()
        .map(str::to_string)
        .or_else(|| {
            extra
                .fallback_provenance
                .and_then(|p| p.revision)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_merge_preserves_filename_hdr10_plus_and_atmos_without_downgrading() {
        let probed = ProbedMediaInfo {
            resolution: Some("2160p".to_string()),
            video_codec: Some("HEVC".to_string()),
            video_bit_depth: Some(10),
            hdr_format: Some("HDR10".to_string()),
            audio_codec: Some("TrueHD".to_string()),
            audio_channels: Some("7.1".to_string()),
            ..Default::default()
        };
        let meta = extract_file_metadata(
            "Movie.2024.2160p.UHD.BluRay.REMUX.HDR10+.TrueHD.Atmos.7.1-GRP.mkv",
            None,
            10_000,
            Some(120),
            Some("en"),
            Some(&probed),
            None,
            None,
        );
        assert_eq!(meta.hdr_format.as_deref(), Some("HDR10+"));
        assert_eq!(meta.audio_codec.as_deref(), Some("TrueHD Atmos"));
        assert_eq!(meta.video_bit_depth, Some(10));
    }

    #[test]
    fn probed_metadata_feeds_custom_format_scoring_on_minimal_filename() {
        use std::collections::BTreeMap;
        use marquee_domain::{CustomFormatId, QualityProfileId};
        use marquee_domain::quality::{CustomFormat, FormatCondition, default_all_tiers};

        let cf_id = CustomFormatId::new(1);
        let cf = CustomFormat {
            id: cf_id,
            name: "HDR10".to_string(),
            description: None,
            category: "hdr".to_string(),
            include_when_renaming: true,
            source: "manual".to_string(),
            external_id: None,
            conditions: vec![FormatCondition {
                condition_type: "hdr".to_string(),
                name: "HDR10".to_string(),
                pattern: "HDR10".to_string(),
                negate: false,
                required: true,
            }],
        };
        let rs = CompiledRuleset::compile(&[cf], &[]);
        let mut format_scores = BTreeMap::new();
        format_scores.insert(cf_id, 500);
        let profile = QualityProfile {
            id: QualityProfileId::new(1),
            name: "Test".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores,
            source: "manual".to_string(),
            external_id: None,
            simple_config: None,
        };
        let probed = ProbedMediaInfo {
            resolution: Some("2160p".to_string()),
            video_codec: Some("HEVC".to_string()),
            hdr_format: Some("HDR10".to_string()),
            ..Default::default()
        };
        let meta = extract_file_metadata(
            "abc123.mkv",
            None,
            10_000,
            Some(120),
            Some("en"),
            Some(&probed),
            Some(&profile),
            Some(&rs),
        );
        assert_eq!(meta.custom_format_score, Some(500));
        assert_eq!(meta.rename_custom_formats, vec!["HDR10"]);
    }

    #[test]
    fn probed_iso_languages_normalize_for_simple_profile_and_preserve_dts_x() {
        use std::collections::BTreeMap;
        use marquee_domain::QualityProfileId;
        use marquee_domain::quality::{SimpleProfileConfig, default_all_tiers};

        let make_simple_profile = |lang: &str| QualityProfile {
            id: QualityProfileId::new(2),
            name: "Simple".to_string(),
            media_type: "movie".to_string(),
            language: lang.to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                foreign_audio_policy: if lang.eq_ignore_ascii_case("english_only") {
                    "require_primary".to_string()
                } else {
                    "prefer_dub".to_string()
                },
                ..Default::default()
            }),
        };

        let probed_eng = ProbedMediaInfo {
            resolution: Some("1080p".to_string()),
            video_codec: Some("HEVC".to_string()),
            audio_codec: Some("DTS-HD MA".to_string()),
            audio_languages: vec!["eng".to_string()],
            ..Default::default()
        };
        let eng_profile = make_simple_profile("english_only");
        let rs = CompiledRuleset::default();
        let meta_eng = extract_file_metadata(
            "Movie.2024.1080p.BluRay.DTS-X-GRP.mkv",
            None,
            5_000_000_000,
            Some(120),
            Some("en"),
            Some(&probed_eng),
            Some(&eng_profile),
            Some(&rs),
        );
        // Must normalize `eng` -> `English` (no rejection under english_only) and keep DTS:X.
        assert_eq!(meta_eng.audio_codec.as_deref(), Some("DTS:X"));
        assert!(meta_eng.parsed.languages.iter().any(|l| l == "English"));
        assert!(meta_eng.custom_format_score.unwrap_or(-1) >= 0);

        let probed_jpn = ProbedMediaInfo {
            resolution: Some("1080p".to_string()),
            video_codec: Some("HEVC".to_string()),
            audio_languages: vec!["jpn".to_string()],
            ..Default::default()
        };
        let orig_profile = make_simple_profile("original");
        let meta_jpn = extract_file_metadata(
            "Anime.Movie.2024.1080p.BluRay-GRP.mkv",
            None,
            5_000_000_000,
            Some(120),
            Some("ja"),
            Some(&probed_jpn),
            Some(&orig_profile),
            Some(&rs),
        );
        assert!(meta_jpn.parsed.languages.iter().any(|l| l == "Japanese"));
        assert!(meta_jpn.custom_format_score.unwrap_or(-1) >= 0);

        // Two distinct probed audio languages also add `Multi` for downstream language checks.
        let probed_multi = ProbedMediaInfo {
            resolution: Some("1080p".to_string()),
            video_codec: Some("HEVC".to_string()),
            audio_languages: vec!["eng".to_string(), "jpn".to_string()],
            ..Default::default()
        };
        let meta_multi = extract_file_metadata(
            "Dual.2024.1080p.BluRay-GRP.mkv",
            None,
            5_000_000_000,
            Some(120),
            Some("ja"),
            Some(&probed_multi),
            Some(&eng_profile),
            Some(&rs),
        );
        assert!(meta_multi.parsed.languages.iter().any(|l| l == "Multi"));
    }

    #[test]
    fn clears_release_group_matching_unknown_probed_codecs() {
        let probed = ProbedMediaInfo {
            resolution: Some("480p".to_string()),
            video_codec: Some("SVQ3".to_string()),
            audio_codec: Some("COOK".to_string()),
            audio_channels: Some("2.0".to_string()),
            ..Default::default()
        };
        let meta = extract_file_metadata(
            "Old Movie (1995) [480p][COOK 2.0][SVQ3].avi",
            None,
            10_000,
            Some(95),
            Some("en"),
            Some(&probed),
            None,
            None,
        );
        assert_eq!(meta.video_codec.as_deref(), Some("SVQ3"));
        assert_eq!(meta.audio_codec.as_deref(), Some("COOK"));
        assert_eq!(meta.release_group, None);
    }

    #[test]
    fn unprobed_untagged_foreign_file_does_not_persist_english_fallback_as_explicit() {
        use std::collections::BTreeMap;
        use marquee_domain::QualityProfileId;
        use marquee_domain::quality::{SimpleProfileConfig, default_all_tiers};

        let profile = QualityProfile {
            id: QualityProfileId::new(3),
            name: "Foreign Simple".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                foreign_audio_policy: "original_with_subs".to_string(),
                ..Default::default()
            }),
        };
        let rs = CompiledRuleset::default();
        let meta = extract_file_metadata(
            "Parasite.2019.1080p.BluRay.x264-GRP.mkv",
            None,
            8_000_000_000,
            Some(132),
            Some("ko"),
            None,
            Some(&profile),
            Some(&rs),
        );
        assert!(meta.audio_languages.is_empty());
        assert_eq!(meta.audio_languages_csv, None);
    }
}

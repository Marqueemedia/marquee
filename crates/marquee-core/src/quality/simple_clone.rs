//! Non-destructive Simple-to-Advanced quality profile cloning and rule-to-CF translation.
//!
//! Owns `QualityService::clone_simple_to_advanced`, chunked regex builders for group lists, and
//! content-hashed `marquee-simple:*` custom-format specs. Does *not* own standard profile CRUD
//! (`quality::profiles`). Invariant: chunks group alternations to stay strictly under
//! `MAX_REGEX_PATTERN_BYTES` (4 KiB) and content-hashes mutable lists so re-clones are never stale.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::Utc;
use marquee_db::entities::{custom_formats, quality_profiles};
use marquee_domain::quality::compiled::MAX_REGEX_PATTERN_BYTES;
use marquee_domain::quality::{
    FormatCondition, SimpleProfileConfig, is_compact_safe_group_exempt,
};
use marquee_domain::{CustomFormatId, ProfileMode, QualityProfileId};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};

use super::QualityService;
use super::profiles::{profile_view_to_domain, replace_profile_children};
use super::types::QualityProfileView;
use crate::error::CoreError;

impl QualityService {
    /// Non-destructively clone a Simple Lifecycle Mode profile into a new Advanced profile,
    /// translating active Simple preferences into real Custom Formats and `format_scores`
    /// while preserving the original Simple profile untouched.
    pub async fn clone_simple_to_advanced(
        &self,
        id: QualityProfileId,
        requested_name: Option<String>,
    ) -> Result<QualityProfileView, CoreError> {
        let existing = self.get_profile(id).await?;
        if existing.mode != ProfileMode::Simple {
            return Err(CoreError::validation(
                "Only Simple Lifecycle Mode profiles can be cloned to Advanced Mode",
                Some("mode"),
            ));
        }
        let simple_cfg = existing.simple_config.clone().unwrap_or_default();
        let bad_groups: Vec<String> = if simple_cfg.block_known_bad_groups {
            self.active_bad_groups()
                .await
                .into_iter()
                .filter(|g| !is_compact_safe_group_exempt(&simple_cfg, g))
                .collect()
        } else {
            Vec::new()
        };

        let mut domain_prof = profile_view_to_domain(&existing);
        if !simple_cfg.size_strategy.trim().eq_ignore_ascii_case("inherit") {
            let global = self
                .global_size_limits_for_media_type(&domain_prof.media_type)
                .await?;
            domain_prof = domain_prof.with_resolved_size_limits(&global);
        }
        let cloned_qualities = domain_prof.qualities.clone();
        let cutoff_format_score = domain_prof.effective_cutoff_format_score_with_seadex(false);
        let min_upgrade_increment = domain_prof.effective_min_upgrade_increment().max(1);

        let translated_cfs = build_simple_translation_specs(&existing, &simple_cfg, &bad_groups);

        let base_name = requested_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(128).collect::<String>())
            .unwrap_or_else(|| {
                let suffix = " (Advanced)";
                let cap = 128usize.saturating_sub(suffix.chars().count());
                format!(
                    "{}{suffix}",
                    existing.name.chars().take(cap).collect::<String>()
                )
            });

        let now = Utc::now().fixed_offset();
        let new_id = self
            .db
            .write_tx(|tx| {
                let existing = existing.clone();
                let translated_cfs = translated_cfs.clone();
                let base_name = base_name.clone();
                Box::pin(async move {
                    let all_profiles = quality_profiles::Entity::find().all(tx).await?;
                    let used_names: HashSet<String> = all_profiles
                        .into_iter()
                        .map(|p| p.name.to_ascii_lowercase())
                        .collect();
                    let final_name = pick_unique_clone_name(&base_name, &used_names);

                    let all_cfs = custom_formats::Entity::find().all(tx).await?;
                    let mut cf_by_ext: HashMap<String, custom_formats::Model> = HashMap::new();
                    let mut cf_names: HashSet<String> = HashSet::new();
                    for cf in all_cfs {
                        cf_names.insert(cf.name.to_ascii_lowercase());
                        if let Some(ext) = cf.external_id.clone() {
                            cf_by_ext.insert(ext, cf);
                        }
                    }

                    let mut format_scores: BTreeMap<CustomFormatId, i32> = BTreeMap::new();
                    for spec in translated_cfs {
                        let cf_id = if let Some(existing_cf) = cf_by_ext.get(&spec.external_id) {
                            let id = existing_cf.id;
                            let cond_json = serde_json::to_string(&spec.conditions)
                                .map_err(|e| CoreError::Internal(e.into()))?;
                            if existing_cf.source == "custom"
                                && spec.external_id.starts_with("marquee-simple:")
                                && (existing_cf.conditions_json != cond_json
                                    || existing_cf.description.as_deref()
                                        != Some(spec.description.as_str()))
                            {
                                let mut am: custom_formats::ActiveModel = existing_cf.clone().into();
                                am.conditions_json = Set(cond_json.clone());
                                am.description = Set(Some(spec.description.clone()));
                                am.updated_at = Set(now);
                                let updated = am.update(tx).await?;
                                cf_by_ext.insert(spec.external_id, updated);
                            }
                            id
                        } else {
                            let cf_name = pick_unique_clone_name(&spec.name, &cf_names);
                            cf_names.insert(cf_name.to_ascii_lowercase());
                            let cond_json = serde_json::to_string(&spec.conditions)
                                .map_err(|e| CoreError::Internal(e.into()))?;
                            let inserted_cf = custom_formats::ActiveModel {
                                name: Set(cf_name),
                                description: Set(Some(spec.description)),
                                include_when_renaming: Set(false),
                                conditions_json: Set(cond_json),
                                source: Set("custom".to_string()),
                                external_id: Set(Some(spec.external_id.clone())),
                                created_at: Set(now),
                                updated_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                            let id = inserted_cf.id;
                            cf_by_ext.insert(spec.external_id, inserted_cf);
                            id
                        };
                        format_scores.insert(CustomFormatId::new(cf_id), spec.score);
                    }

                    let inserted = quality_profiles::ActiveModel {
                        name: Set(final_name),
                        default_label: Set(existing.default_label.clone()),
                        media_type: Set(existing.media_type.as_str().to_string()),
                        language: Set(existing.language.clone()),
                        mode: Set(ProfileMode::Advanced.as_str().to_string()),
                        upgrade_allowed: Set(existing.upgrade_allowed),
                        cutoff_quality: Set(existing.cutoff_quality.clone()),
                        min_format_score: Set(0),
                        cutoff_format_score: Set(cutoff_format_score),
                        min_upgrade_increment: Set(min_upgrade_increment),
                        simple_config_json: Set(None),
                        source: Set("custom".to_string()),
                        external_id: Set(None),
                        external_slug: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    replace_profile_children(
                        tx,
                        inserted.id,
                        &cloned_qualities,
                        &format_scores,
                    )
                    .await?;
                    Ok::<_, CoreError>(QualityProfileId::new(inserted.id))
                })
            })
            .await?;

        self.invalidate_ruleset();
        self.get_profile(new_id).await
    }
}

#[derive(Clone)]
struct TranslatedCfSpec {
    external_id: String,
    name: String,
    description: String,
    conditions: Vec<FormatCondition>,
    score: i32,
}

fn escape_regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Split a release-group list into one or more `^(?:...)$` regex patterns each strictly
/// `<= MAX_REGEX_PATTERN_BYTES` (4 KiB) so compiled CFs never silently fail closed.
fn group_list_regex_chunks(groups: &[String], max_bytes: usize) -> Vec<String> {
    let escaped: Vec<String> = groups
        .iter()
        .map(|g| g.trim())
        .filter(|g| !g.is_empty())
        .map(escape_regex_literal)
        .collect();
    if escaped.is_empty() {
        return Vec::new();
    }
    let wrapper_overhead = "^(?:)$".len();
    let max_inner = max_bytes.saturating_sub(wrapper_overhead).max(1);
    let mut chunks = Vec::new();
    let mut current = String::new();
    for item in escaped {
        if item.len() > max_inner {
            continue;
        }
        let needed = if current.is_empty() {
            item.len()
        } else {
            1 + item.len()
        };
        if !current.is_empty() && current.len() + needed > max_inner {
            chunks.push(format!("^(?:{current})$"));
            current.clear();
        }
        if !current.is_empty() {
            current.push('|');
        }
        current.push_str(&item);
    }
    if !current.is_empty() {
        chunks.push(format!("^(?:{current})$"));
    }
    chunks
}

fn short_content_hash(chunks: &[String]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for chunk in chunks {
        for b in chunk.bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= u64::from(b'\0');
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:08x}")[..8].to_string()
}

fn build_group_conditions(label: &str, chunks: &[String]) -> Vec<FormatCondition> {
    let is_single = chunks.len() == 1;
    chunks
        .iter()
        .enumerate()
        .map(|(idx, pat)| FormatCondition {
            name: if is_single {
                label.to_string()
            } else {
                format!("{label} ({})", idx + 1)
            },
            condition_type: "release_group".to_string(),
            pattern: pat.clone(),
            negate: false,
            // Optional conditions of the same type (`release_group`) OR together under Arr semantics.
            required: is_single,
        })
        .collect()
}

fn pick_unique_clone_name(base: &str, used_lower: &HashSet<String>) -> String {
    if !used_lower.contains(&base.to_ascii_lowercase()) {
        return base.to_string();
    }
    for n in 2..=999 {
        let suffix = format!(" ({n})");
        let cap = 128usize.saturating_sub(suffix.chars().count());
        let candidate = format!("{}{suffix}", base.chars().take(cap).collect::<String>());
        if !used_lower.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    format!("{}-copy", base.chars().take(120).collect::<String>())
}

fn build_simple_translation_specs(
    profile: &QualityProfileView,
    cfg: &SimpleProfileConfig,
    bad_groups: &[String],
) -> Vec<TranslatedCfSpec> {
    let mut specs = Vec::new();
    let cond = |name: &str, ctype: &str, pattern: &str, negate: bool| FormatCondition {
        name: name.to_string(),
        condition_type: ctype.to_string(),
        pattern: pattern.to_string(),
        negate,
        required: true,
    };

    // 1. Source & streaming masters (matching Simple Profiles 2.0 tie-break hierarchy).
    specs.push(TranslatedCfSpec {
        external_id: "marquee-simple:webdl".to_string(),
        name: "Simple: WEB-DL".to_string(),
        description: "Prefers untouched WEB-DL releases over re-encoded WEBRip".to_string(),
        conditions: vec![cond("WEB-DL Source", "source", r"WEB-?DL", false)],
        score: 100,
    });
    specs.push(TranslatedCfSpec {
        external_id: "marquee-simple:streaming-tier-1".to_string(),
        name: "Simple: Streaming Masters Tier 1 (ATVP / MA / BCORE)".to_string(),
        description: "High-bitrate streaming service tie-breaker".to_string(),
        conditions: vec![cond(
            "Tier 1 Streaming Service",
            "release_title",
            r"\b(ATVP|MA|BCORE)\b",
            false,
        )],
        score: 35,
    });
    specs.push(TranslatedCfSpec {
        external_id: "marquee-simple:streaming-tier-2".to_string(),
        name: "Simple: Streaming Masters Tier 2 (AMZN / NF / CR)".to_string(),
        description: "Solid streaming service tie-breaker".to_string(),
        conditions: vec![cond(
            "Tier 2 Streaming Service",
            "release_title",
            r"\b(AMZN|NF|CR)\b",
            false,
        )],
        score: 25,
    });

    // 2. 4-way HDR / SDR (non-overlapping so DV+HDR10 is never double-counted with HDR10+).
    match cfg.hdr_mode.trim().to_ascii_lowercase().as_str() {
        "prefer_dv_hdr10_fallback" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:hdr-dv-fallback".to_string(),
                name: "Simple: Hybrid DV + HDR10".to_string(),
                description: "Translated from Simple Mode DV/HDR10 fallback preference".to_string(),
                conditions: vec![
                    cond("Dolby Vision", "hdr", r"Dolby|DV", false),
                    cond("HDR10", "hdr", r"HDR10", false),
                ],
                score: 250,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:hdr10-plus-only".to_string(),
                name: "Simple: HDR10+".to_string(),
                description: "Translated from Simple Mode HDR10+ preference (excluding DV hybrids)"
                    .to_string(),
                conditions: vec![
                    cond("HDR10+", "hdr", r"HDR10\+", false),
                    cond("Not DV", "hdr", r"Dolby|DV", true),
                ],
                score: 220,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:hdr10-hlg-only".to_string(),
                name: "Simple: HDR10 / HLG".to_string(),
                description: "Translated from Simple Mode HDR10/HLG fallback preference".to_string(),
                conditions: vec![
                    cond("HDR10 or HLG", "hdr", r"HDR10|HLG", false),
                    cond("Not DV", "hdr", r"Dolby|DV", true),
                    cond("Not HDR10+", "hdr", r"HDR10\+", true),
                ],
                score: 180,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:block-dv-only".to_string(),
                name: "Simple: Block DV Without HDR10".to_string(),
                description: "Translated from Simple Mode compatibility protection".to_string(),
                conditions: vec![
                    cond("Dolby Vision", "hdr", r"Dolby|DV", false),
                    cond("No HDR10 Fallback", "hdr", r"HDR10", true),
                ],
                score: -10_000,
            });
        }
        "prefer_any_hdr" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:hdr-any-dv".to_string(),
                name: "Simple: Dolby Vision".to_string(),
                description: "Translated from Simple Mode Prefer Any HDR".to_string(),
                conditions: vec![cond("Dolby Vision", "hdr", r"Dolby|DV", false)],
                score: 250,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:hdr10-plus-only".to_string(),
                name: "Simple: HDR10+".to_string(),
                description: "Translated from Simple Mode HDR10+ preference".to_string(),
                conditions: vec![
                    cond("HDR10+", "hdr", r"HDR10\+", false),
                    cond("Not DV", "hdr", r"Dolby|DV", true),
                ],
                score: 220,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:hdr10-hlg-only".to_string(),
                name: "Simple: HDR10 / HLG".to_string(),
                description: "Translated from Simple Mode HDR10/HLG fallback preference".to_string(),
                conditions: vec![
                    cond("HDR10 or HLG", "hdr", r"HDR10|HLG", false),
                    cond("Not DV", "hdr", r"Dolby|DV", true),
                    cond("Not HDR10+", "hdr", r"HDR10\+", true),
                ],
                score: 180,
            });
        }
        "sdr_only" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:sdr-only".to_string(),
                name: "Simple: SDR Only (Block HDR/DV)".to_string(),
                description: "Translated from Simple Mode SDR Only rule".to_string(),
                conditions: vec![cond("HDR Format", "hdr", r"HDR|DV|Dolby|HLG", false)],
                score: -10_000,
            });
        }
        _ => {}
    }

    // 3. 4-way Audio with stereo guard (`audio_channels` required on non-object codecs).
    match cfg.audio_mode.trim().to_ascii_lowercase().as_str() {
        "home_theater_lossless" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:audio-ht-object".to_string(),
                name: "Simple: Lossless Object Audio (TrueHD Atmos / DTS:X)".to_string(),
                description: "Home theater lossless object audio".to_string(),
                conditions: vec![cond(
                    "TrueHD Atmos or DTS:X",
                    "audio_codec",
                    r"TrueHD\s*Atmos|DTS[:\-]?X",
                    false,
                )],
                score: 250,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:audio-ht-lossless".to_string(),
                name: "Simple: Lossless Audio (TrueHD / DTS-HD MA / PCM)".to_string(),
                description: "Home theater lossless audio without object layer".to_string(),
                conditions: vec![
                    cond(
                        "Lossless Codec",
                        "audio_codec",
                        r"TrueHD|DTS-HD|PCM|LPCM",
                        false,
                    ),
                    cond(
                        "Not Atmos/DTS:X",
                        "audio_codec",
                        r"TrueHD\s*Atmos|DTS[:\-]?X",
                        true,
                    ),
                ],
                score: 200,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:audio-ht-ddp-atmos".to_string(),
                name: "Simple: DDP Atmos".to_string(),
                description: "Lossy Atmos object audio".to_string(),
                conditions: vec![
                    cond("DDP Atmos", "audio_codec", r"DDP\s*Atmos|E-?AC-?3\s*Atmos|Atmos", false),
                    cond("Not TrueHD Atmos", "audio_codec", r"TrueHD\s*Atmos", true),
                ],
                score: 150,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:audio-ht-surround".to_string(),
                name: "Simple: Surround 5.1 / 7.1 (HT)".to_string(),
                description: "Channel-guarded surround sound (excludes stereo DDP 2.0)".to_string(),
                conditions: vec![
                    cond(
                        "Surround Channels",
                        "audio_channels",
                        r"5\.[01](?:\.[24])?|6\.[01]|7\.[01](?:\.[24])?|8\.0",
                        false,
                    ),
                    cond(
                        "Not Object/Lossless",
                        "audio_codec",
                        r"Atmos|TrueHD|DTS-HD|DTS[:\-]?X|PCM|LPCM",
                        true,
                    ),
                ],
                score: 100,
            });
        }
        "streaming_surround" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:audio-atmos".to_string(),
                name: "Simple: Atmos Object Audio".to_string(),
                description: "Streaming or lossless Atmos audio".to_string(),
                conditions: vec![cond("Atmos", "audio_codec", r"Atmos", false)],
                score: 180,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:audio-stream-surround".to_string(),
                name: "Simple: Surround 5.1 / 7.1 (Streaming)".to_string(),
                description: "Channel-guarded surround sound (excludes stereo DDP 2.0)".to_string(),
                conditions: vec![
                    cond(
                        "Surround Channels",
                        "audio_channels",
                        r"5\.[01](?:\.[24])?|6\.[01]|7\.[01](?:\.[24])?|8\.0",
                        false,
                    ),
                    cond("Not Atmos", "audio_codec", r"Atmos", true),
                ],
                score: 140,
            });
        }
        "stereo_safe" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:audio-avoid-passthrough".to_string(),
                name: "Simple: Avoid AVR-Only Lossless Audio".to_string(),
                description: "Penalizes TrueHD / DTS-HD / DTS:X on stereo/TV speakers".to_string(),
                conditions: vec![cond(
                    "Lossless Passthrough",
                    "audio_codec",
                    r"TrueHD|DTS-HD|DTS[:\-]?X",
                    false,
                )],
                score: -300,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:audio-stereo-safe-codecs".to_string(),
                name: "Simple: Direct-Play Friendly Audio (AAC / AC3 / DDP)".to_string(),
                description: "Prefers broadly compatible audio codecs".to_string(),
                conditions: vec![cond("AAC / AC3 / DDP", "audio_codec", r"AAC|AC3|DDP|EAC3", false)],
                score: 100,
            });
        }
        _ => {}
    }

    // 4. Video codec rules (including Smart Codec resolution split).
    let is_anime_archetype = matches!(
        cfg.archetype.trim().to_ascii_lowercase().as_str(),
        "anime_series" | "anime_movie"
    ) || cfg
        .anime_preset
        .as_deref()
        .is_some_and(|p| !p.trim().is_empty());
    match cfg.codec.to_ascii_lowercase().as_str() {
        "smart" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:smart-codec-hd-h264".to_string(),
                name: "Simple: Smart Codec — 1080p/720p H.264".to_string(),
                description: "Prefers H.264 for 1080p/720p direct play".to_string(),
                conditions: vec![
                    cond("HD Resolution", "resolution", r"720p|1080p", false),
                    cond("H.264", "video_codec", r"264|AVC", false),
                ],
                score: 150,
            });
            if !is_anime_archetype {
                specs.push(TranslatedCfSpec {
                    external_id: "marquee-simple:smart-codec-hd-hevc".to_string(),
                    name: "Simple: Smart Codec — Penalize 1080p/720p HEVC".to_string(),
                    description: "Avoids compressed live-action 1080p HEVC re-encodes".to_string(),
                    conditions: vec![
                        cond("HD Resolution", "resolution", r"720p|1080p", false),
                        cond("HEVC", "video_codec", r"265|HEVC", false),
                    ],
                    score: -100,
                });
            } else {
                specs.push(TranslatedCfSpec {
                    external_id: "marquee-simple:smart-codec-anime-10bit-hevc".to_string(),
                    name: "Simple: Smart Codec — Anime 10-bit HEVC".to_string(),
                    description: "Prefers 10-bit HEVC anime encodes".to_string(),
                    conditions: vec![
                        cond("HEVC", "video_codec", r"265|HEVC", false),
                        cond("10-bit", "release_title", r"\b(10-?bit|HI10P?)\b", false),
                    ],
                    score: 100,
                });
            }
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:smart-codec-4k-hevc".to_string(),
                name: "Simple: Smart Codec — 4K HEVC".to_string(),
                description: "Prefers HEVC/x265 for 2160p releases".to_string(),
                conditions: vec![
                    cond("4K Resolution", "resolution", r"2160p", false),
                    cond("HEVC", "video_codec", r"265|HEVC", false),
                ],
                score: 150,
            });
        }
        "h264" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:h264".to_string(),
            name: "Simple: Prefer H.264".to_string(),
            description: "Translated from Simple Mode H.264 preference".to_string(),
            conditions: vec![cond("H.264", "video_codec", r"264|AVC", false)],
            score: 150,
        }),
        "h265" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:h265".to_string(),
            name: "Simple: Prefer H.265 / HEVC".to_string(),
            description: "Translated from Simple Mode H.265 preference".to_string(),
            conditions: vec![cond("H.265 / HEVC", "video_codec", r"265|HEVC", false)],
            score: 150,
        }),
        "h264_only" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:h264".to_string(),
                name: "Simple: Prefer H.264".to_string(),
                description: "Translated from Simple Mode H.264 only".to_string(),
                conditions: vec![cond("H.264", "video_codec", r"264|AVC", false)],
                score: 150,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:block-non-h264".to_string(),
                name: "Simple: Block Non-H.264".to_string(),
                description: "Translated from Simple Mode H.264 only codec block".to_string(),
                conditions: vec![cond("Non-H.264", "video_codec", r"265|HEVC|AV1", false)],
                score: -10_000,
            });
        }
        _ => {}
    }
    if cfg.block_av1 {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:block-av1".to_string(),
            name: "Simple: Block AV1".to_string(),
            description: "Translated from Simple Mode compatibility protection".to_string(),
            conditions: vec![cond("AV1", "video_codec", r"AV1", false)],
            score: -10_000,
        });
    }

    // 5. Household Primary Language + Foreign Audio Policy (slugged per language).
    let lang_slug: String = cfg
        .primary_language
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    match cfg.foreign_audio_policy.trim().to_ascii_lowercase().as_str() {
        "prefer_dub" => {
            specs.push(TranslatedCfSpec {
                external_id: format!("marquee-simple:lang-prefer-{lang_slug}"),
                name: format!("Simple: Prefer {}", cfg.primary_language),
                description: "Translated from Simple Mode household language preference".to_string(),
                conditions: vec![cond(
                    &cfg.primary_language,
                    "language",
                    &cfg.primary_language,
                    false,
                )],
                score: 175,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:original-lang".to_string(),
                name: "Simple: Original Language".to_string(),
                description: "Translated from Simple Mode Original Language fallback".to_string(),
                conditions: vec![cond("Original Language", "language", "Original", false)],
                score: 75,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:lang-multi-dual".to_string(),
                name: "Simple: Multi / Dual Audio".to_string(),
                description: "Prefers Multi and Dual-Audio releases carrying household language".to_string(),
                conditions: vec![cond(
                    "Multi or Dual Audio",
                    "release_title",
                    r"\b(?:Dual[\s._-]?Audio|MULTi|DUAL)\b",
                    false,
                )],
                score: 250,
            });
            specs.push(TranslatedCfSpec {
                external_id: format!("marquee-simple:lang-block-3rd-{lang_slug}"),
                name: format!("Simple: Block 3rd-Language Dubs (Not {} or Original)", cfg.primary_language),
                description: "Blocks unrelated third-language dubs matching neither household nor original language".to_string(),
                conditions: vec![
                    cond(
                        "Has Non-Primary Language",
                        "language_except",
                        &cfg.primary_language,
                        false,
                    ),
                    cond("Not Original Language", "language", "Original", true),
                    cond(
                        "Not Primary Language",
                        "language",
                        &cfg.primary_language,
                        true,
                    ),
                    cond(
                        "Not Multi or Dual Audio",
                        "release_title",
                        r"\b(?:Dual[\s._-]?Audio|MULTi|DUAL)\b",
                        true,
                    ),
                ],
                score: -10_000,
            });
        }
        "require_primary" => specs.push(TranslatedCfSpec {
            external_id: format!("marquee-simple:lang-require-{lang_slug}"),
            name: format!("Simple: Require {}", cfg.primary_language),
            description: "Translated from Simple Mode required household language rule".to_string(),
            conditions: vec![
                cond(
                    "Missing Primary Language",
                    "language",
                    &cfg.primary_language,
                    true,
                ),
                cond(
                    "Not Multi or Dual Audio",
                    "release_title",
                    r"\b(?:Dual[\s._-]?Audio|MULTi|DUAL)\b",
                    true,
                ),
            ],
            score: -10_000,
        }),
        "original_with_subs" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:original-lang".to_string(),
                name: "Simple: Original Language".to_string(),
                description: "Translated from Simple Mode Original Language preference".to_string(),
                conditions: vec![cond("Original Language", "language", "Original", false)],
                score: 150,
            });
            specs.push(TranslatedCfSpec {
                external_id: format!("marquee-simple:lang-prefer-{lang_slug}"),
                name: format!("Simple: {} Audio", cfg.primary_language),
                description: "Secondary preference for household language audio".to_string(),
                conditions: vec![cond(
                    &cfg.primary_language,
                    "language",
                    &cfg.primary_language,
                    false,
                )],
                score: 50,
            });
            specs.push(TranslatedCfSpec {
                external_id: format!("marquee-simple:lang-block-3rd-{lang_slug}"),
                name: format!("Simple: Block 3rd-Language Dubs (Not {} or Original)", cfg.primary_language),
                description: "Blocks unrelated third-language dubs matching neither household nor original language".to_string(),
                conditions: vec![
                    cond(
                        "Has Non-Primary Language",
                        "language_except",
                        &cfg.primary_language,
                        false,
                    ),
                    cond("Not Original Language", "language", "Original", true),
                    cond(
                        "Not Primary Language",
                        "language",
                        &cfg.primary_language,
                        true,
                    ),
                    cond(
                        "Not Multi or Dual Audio",
                        "release_title",
                        r"\b(?:Dual[\s._-]?Audio|MULTi|DUAL)\b",
                        true,
                    ),
                ],
                score: -10_000,
            });
        }
        _ => {}
    }

    // 6. Movie Edition preference.
    match cfg.edition_preference.trim().to_ascii_lowercase().as_str() {
        "prefer_special" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:edition-special".to_string(),
            name: "Simple: Prefer Special / Director's Editions".to_string(),
            description: "Prefers IMAX, Director's Cut, Extended, Criterion, and Open Matte cuts"
                .to_string(),
            conditions: vec![cond(
                "Special Edition",
                "edition",
                r"IMAX|Director'?s?\s*Cut|Extended|Criterion|Open\s*Matte|Unrated",
                false,
            )],
            score: 150,
        }),
        "prefer_theatrical" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:edition-theatrical".to_string(),
                name: "Simple: Prefer Theatrical Cut".to_string(),
                description: "Prefers theatrical releases".to_string(),
                conditions: vec![cond("Theatrical", "edition", r"Theatrical", false)],
                score: 150,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:edition-avoid-special".to_string(),
                name: "Simple: Penalize Non-Theatrical Editions".to_string(),
                description: "Deprioritizes Extended / Director's Cut releases".to_string(),
                conditions: vec![cond(
                    "Non-Theatrical",
                    "edition",
                    r"Extended|Director'?s?\s*Cut|Unrated|Special\s*Edition|Ultimate|Remastered",
                    false,
                )],
                score: -100,
            });
        }
        _ => {}
    }

    // 7. Daily TV tie-break (prefers 1080p over 720p inside contiguous Fast HD group).
    if cfg.archetype.trim().eq_ignore_ascii_case("tv_daily") {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:daily-1080p-tiebreak".to_string(),
            name: "Simple: Daily TV Prefer 1080p".to_string(),
            description: "Prefers 1080p over 720p within the contiguous Fast HD group".to_string(),
            conditions: vec![cond("1080p", "resolution", r"1080p", false)],
            score: 20,
        });
    }

    // 8. Anime presets (all 4 presets + `[RAW]` block whitelisting Erai-raws / Tsundere-raws).
    if is_anime_archetype && cfg.block_junk {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:anime-block-raw".to_string(),
            name: "Simple: Anime Block RAW / NOSUB".to_string(),
            description: "Rejects unsubbed anime RAW releases while allowing Erai-raws and Tsundere-raws".to_string(),
            conditions: vec![
                cond(
                    "RAW / NOSUB",
                    "release_title",
                    r"(\[RAW\]|\bRAWS?\b|\bNOSUB\b)",
                    false,
                ),
                cond(
                    "Not Whitelisted RAW Group",
                    "release_group",
                    r"^(?:Erai-raws|Tsundere-raws)$",
                    true,
                ),
            ],
            score: -10_000,
        });
    }
    match cfg
        .anime_preset
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("subbed_fast") => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-block-dub-only".to_string(),
                name: "Simple: Anime Subbed Only (Block Dub-Only)".to_string(),
                description: "Rejects single-language dub-only anime releases".to_string(),
                conditions: vec![
                    cond(
                        "Dub Token",
                        "release_title",
                        r"(\[DUB\]|\bDUBBED\b|\bENGLISH[\s._-]DUB\b|\bENG[\s._-]DUB\b)",
                        false,
                    ),
                    cond("Not Dual Audio", "release_title", r"\bDual[\s._-]?Audio\b|\bMULTI\b", true),
                    cond("Not Japanese Audio", "language", "Japanese", true),
                ],
                score: -10_000,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-10bit-std".to_string(),
                name: "Simple: Anime 10-bit".to_string(),
                description: "Prefers 10-bit anime encodes".to_string(),
                conditions: vec![cond("10-bit", "release_title", r"\b(10-?bit|HI10P?)\b", false)],
                score: 100,
            });
        }
        Some("dub_only") => {
            let require_ext = format!("marquee-simple:lang-require-{lang_slug}");
            if !specs.iter().any(|s| s.external_id == require_ext) {
                specs.push(TranslatedCfSpec {
                    external_id: require_ext,
                    name: format!("Simple: Require {}", cfg.primary_language),
                    description: "Requires household primary language or Dual Audio".to_string(),
                    conditions: vec![
                        cond(
                            "Missing Primary Language",
                            "language",
                            &cfg.primary_language,
                            true,
                        ),
                        cond(
                            "Not Multi or Dual Audio",
                            "release_title",
                            r"\b(?:Dual[\s._-]?Audio|MULTi|DUAL)\b",
                            true,
                        ),
                    ],
                    score: -10_000,
                });
            }
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-dual-audio".to_string(),
                name: "Simple: Anime Dual Audio".to_string(),
                description: "Strongly prefers Dual Audio anime releases".to_string(),
                conditions: vec![cond(
                    "Dual Audio",
                    "release_title",
                    r"\bDual[\s._-]?Audio\b",
                    false,
                )],
                score: 2000,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-10bit-std".to_string(),
                name: "Simple: Anime 10-bit".to_string(),
                description: "Prefers 10-bit anime encodes".to_string(),
                conditions: vec![cond("10-bit", "release_title", r"\b(10-?bit|HI10P?)\b", false)],
                score: 100,
            });
        }
        Some("dual_audio") => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-dual-audio".to_string(),
                name: "Simple: Anime Dual Audio".to_string(),
                description: "Translated from Simple Mode Anime Dual Audio preset".to_string(),
                conditions: vec![cond(
                    "Dual Audio",
                    "release_title",
                    r"\bDual[\s._-]?Audio\b",
                    false,
                )],
                score: 2000,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-uncensored-std".to_string(),
                name: "Simple: Anime Uncensored".to_string(),
                description: "Prefers uncensored anime editions".to_string(),
                conditions: vec![cond("Uncensored", "release_title", r"\bUNCENSORED\b", false)],
                score: 150,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-10bit-std".to_string(),
                name: "Simple: Anime 10-bit".to_string(),
                description: "Prefers 10-bit anime encodes".to_string(),
                conditions: vec![cond("10-bit", "release_title", r"\b(10-?bit|HI10P?)\b", false)],
                score: 100,
            });
        }
        Some("archival_bd") => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-10bit-bd".to_string(),
                name: "Simple: Anime 10-bit (Archival)".to_string(),
                description: "Prefers 10-bit archival Blu-ray encodes".to_string(),
                conditions: vec![cond("10-bit", "release_title", r"\b(10-?bit|HI10P?)\b", false)],
                score: 250,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-uncensored-bd".to_string(),
                name: "Simple: Anime Uncensored (Archival)".to_string(),
                description: "Prefers uncensored Blu-ray editions".to_string(),
                conditions: vec![cond("Uncensored", "release_title", r"\bUNCENSORED\b", false)],
                score: 200,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-dual-audio-bd".to_string(),
                name: "Simple: Anime Dual Audio (Archival)".to_string(),
                description: "Bonus for Dual Audio archival Blu-ray releases".to_string(),
                conditions: vec![cond(
                    "Dual Audio",
                    "release_title",
                    r"\bDual[\s._-]?Audio\b",
                    false,
                )],
                score: 200,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:anime-flac".to_string(),
                name: "Simple: Anime FLAC Audio".to_string(),
                description: "Prefers lossless FLAC audio on archival Blu-ray releases".to_string(),
                conditions: vec![cond("FLAC", "audio_codec", r"FLAC", false)],
                score: 150,
            });
        }
        _ => {}
    }

    if cfg.block_junk {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:block-junk".to_string(),
            name: "Simple: Block Junk (Hardsub / BR-DISK)".to_string(),
            description: "Translated from Simple Mode Block Junk toggle".to_string(),
            conditions: vec![cond(
                "Junk Tokens",
                "release_title",
                r"\b(?:KORSUB|HARDSUB|HARDSUBS|HSBS|H-SBS|HALF-SBS|HALF-OU|3D-SBS|3D-OU|BR-?DISK|BRDISK|BDMV|BD-?25|BD-?50|BD66|BD100|DVD-?R|DVD5|DVD9|BD-ISO|DVD-?ISO)\b|\.iso$",
                false,
            )],
            score: -10_000,
        });
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:block-junk-post-title".to_string(),
            name: "Simple: Block Post-Title Junk (3D / HC / ISO / Sample)".to_string(),
            description: "Blocks post-title 3D, hardcoded-sub (HC), raw ISO, and Sample tags without rejecting titles like Dredd 3D".to_string(),
            conditions: vec![cond(
                "Post-Title Junk Tokens",
                "release_title",
                r"(?:^|[\s._\[(-])(?:19\d\d|20\d\d|2160p|1080p|1080i|720p|576p|480p|4K|UHD|BluRay|BDRip|BRRip|WEB-?DL|WEBRip|HDTV|DVDRip|DVD|REMUX|S\d{1,2}E\d{1,3}|\d{1,2}x\d{2,3})\b.*\b(?:3D|HOU|HC|ISO|SAMPLE)\b",
                false,
            )],
            score: -10_000,
        });
    }
    if cfg.block_known_bad_groups {
        let chunks = group_list_regex_chunks(bad_groups, MAX_REGEX_PATTERN_BYTES);
        if !chunks.is_empty() {
            let hash = short_content_hash(&chunks);
            specs.push(TranslatedCfSpec {
                external_id: format!("marquee-simple:community-bad-groups:{hash}"),
                name: "Simple: Community Bad Groups".to_string(),
                description: "Translated from Simple Mode Community Bad Groups blocklist"
                    .to_string(),
                conditions: build_group_conditions("Bad Groups", &chunks),
                score: -10_000,
            });
        }
    }
    {
        let chunks = group_list_regex_chunks(&cfg.avoid_groups, MAX_REGEX_PATTERN_BYTES);
        if !chunks.is_empty() {
            let hash = short_content_hash(&chunks);
            specs.push(TranslatedCfSpec {
                external_id: format!(
                    "marquee-simple:avoid-groups:{}:{hash}",
                    profile.id.as_i64()
                ),
                name: format!("Simple: Avoid Groups ({})", profile.name),
                description: "Translated from Simple Mode avoided release groups".to_string(),
                conditions: build_group_conditions("Avoided Groups", &chunks),
                score: -10_000,
            });
        }
    }
    {
        let chunks = group_list_regex_chunks(&cfg.prefer_groups, MAX_REGEX_PATTERN_BYTES);
        if !chunks.is_empty() {
            let hash = short_content_hash(&chunks);
            specs.push(TranslatedCfSpec {
                external_id: format!(
                    "marquee-simple:prefer-groups:{}:{hash}",
                    profile.id.as_i64()
                ),
                name: format!("Simple: Preferred Groups ({})", profile.name),
                description: "Translated from Simple Mode favorite release groups".to_string(),
                conditions: build_group_conditions("Preferred Groups", &chunks),
                score: 300,
            });
        }
    }
    // Group lists (avoid / preferred / community bad groups) handled below.

    specs
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_domain::quality::default_all_tiers;

    #[test]
    fn group_list_regex_chunks_stay_under_4kib_and_content_hash_tracks_changes() {
        use marquee_domain::VirtualMediaType;
        use marquee_domain::quality::compiled::CompiledPattern;

        let groups_a: Vec<String> = (0..600).map(|i| format!("BADGROUP_{i:04}")).collect();
        let chunks_a = group_list_regex_chunks(&groups_a, MAX_REGEX_PATTERN_BYTES);
        assert!(chunks_a.len() >= 2, "expected chunking across 4 KiB boundary");
        for chunk in &chunks_a {
            assert!(
                chunk.len() <= MAX_REGEX_PATTERN_BYTES,
                "chunk exceeded limit: {}",
                chunk.len()
            );
            assert!(
                !matches!(
                    CompiledPattern::compile_case_insensitive(chunk),
                    CompiledPattern::Invalid(_)
                ),
                "expected valid compiled regex chunk"
            );
        }
        let conds = build_group_conditions("Bad Groups", &chunks_a);
        assert_eq!(conds.len(), chunks_a.len());
        assert!(conds.iter().all(|c| !c.required));

        let mut groups_b = groups_a.clone();
        groups_b.push("EXTRA_GROUP".to_string());
        let chunks_b = group_list_regex_chunks(&groups_b, MAX_REGEX_PATTERN_BYTES);
        assert_ne!(short_content_hash(&chunks_a), short_content_hash(&chunks_b));

        let profile = QualityProfileView {
            id: QualityProfileId::new(42),
            name: "Simple Test".to_string(),
            default_label: None,
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                block_known_bad_groups: true,
                ..Default::default()
            }),
            source: "simple".to_string(),
            external_id: None,
            external_slug: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let specs_a = build_simple_translation_specs(&profile, profile.simple_config.as_ref().unwrap(), &groups_a);
        let specs_b = build_simple_translation_specs(&profile, profile.simple_config.as_ref().unwrap(), &groups_b);
        let id_a = &specs_a.iter().find(|s| s.external_id.starts_with("marquee-simple:community-bad-groups:")).unwrap().external_id;
        let id_b = &specs_b.iter().find(|s| s.external_id.starts_with("marquee-simple:community-bad-groups:")).unwrap().external_id;
        assert_ne!(id_a, id_b);

        // Dub Only clone includes require-language, Dual Audio (+2000), and 10-bit (+100).
        let dub_cfg = SimpleProfileConfig::for_anime_preset("dub_only").unwrap();
        let dub_specs = build_simple_translation_specs(&profile, &dub_cfg, &[]);
        assert!(dub_specs.iter().any(|s| s.external_id.starts_with("marquee-simple:lang-require-") && s.score == -10_000));
        assert!(dub_specs.iter().any(|s| s.external_id == "marquee-simple:anime-dual-audio" && s.score == 2000));
        assert!(dub_specs.iter().any(|s| s.external_id == "marquee-simple:anime-10bit-std" && s.score == 100));

        // Subbed Fast RAW block whitelists Erai-raws / Tsundere-raws and dub-only block exempts Japanese.
        let sub_cfg = SimpleProfileConfig::for_anime_preset("subbed_fast").unwrap();
        let sub_specs = build_simple_translation_specs(&profile, &sub_cfg, &[]);
        let raw_cf = sub_specs.iter().find(|s| s.external_id == "marquee-simple:anime-block-raw").unwrap();
        assert!(raw_cf.conditions.iter().any(|c| c.condition_type == "release_group" && c.negate && c.pattern.contains("Erai-raws")));
        let dub_block_cf = sub_specs.iter().find(|s| s.external_id == "marquee-simple:anime-block-dub-only").unwrap();
        assert!(dub_block_cf.conditions.iter().any(|c| c.condition_type == "language" && c.negate && c.pattern == "Japanese"));
    }

    #[tokio::test]
    async fn clone_simple_to_advanced_preserves_acceptance_parity_and_allows_dredd_3d() {
        use crate::bootstrap::{connect_migrate_and_bootstrap, seed_recommended_anime_profiles};
        use crate::quality::types::SaveQualityProfileInput;
        use marquee_domain::VirtualMediaType;
        use marquee_domain::quality::{ScoreContext, score_release_with_context};

        let pools = connect_migrate_and_bootstrap("sqlite::memory:")
            .await
            .unwrap();
        seed_recommended_anime_profiles(&pools).await.unwrap();
        let svc = QualityService::new(pools.clone());

        // Also create a Kids & Family (`require_primary`) Simple profile to test language parity.
        let kids_cfg = SimpleProfileConfig::for_starter_preset("kids_movie").unwrap();
        let mut kids_tiers = default_all_tiers(false);
        for t in &mut kids_tiers {
            if matches!(
                t.name.as_str(),
                "Bluray-1080p" | "WEBDL-1080p" | "WEBRip-1080p" | "WEBDL-720p"
            ) {
                t.allowed = true;
            }
        }
        let kids_view = svc
            .create_profile(SaveQualityProfileInput {
                default_label: None,
                name: "Kids & Family".to_string(),
                media_type: VirtualMediaType::Movie,
                language: "any".to_string(),
                mode: ProfileMode::Simple,
                upgrade_allowed: true,
                cutoff_quality: "Bluray-1080p".to_string(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_increment: 1,
                qualities: kids_tiers,
                format_scores: BTreeMap::new(),
                simple_config: Some(kids_cfg),
            })
            .await
            .unwrap();

        let all_profiles = svc.list_profiles().await.unwrap();
        let check_names = [
            "Movies — 1080p",
            "Kids & Family",
            "Anime — Weekly Subbed",
            "Anime — Dub / Dual-Audio Only",
        ];

        for name in check_names {
            let simple_view = all_profiles
                .iter()
                .find(|p| p.name == name)
                .unwrap_or_else(|| panic!("missing profile {name}"));
            let cloned_view = svc
                .clone_simple_to_advanced(simple_view.id, Some(format!("{name} (Advanced)")))
                .await
                .unwrap();
            assert_eq!(
                cloned_view.default_label, simple_view.default_label,
                "clone_simple_to_advanced must preserve default_label on '{name}'"
            );

            let simple_dom = svc
                .get_effective_domain_profile(simple_view.id)
                .await
                .unwrap();
            let cloned_dom = svc
                .get_effective_domain_profile(cloned_view.id)
                .await
                .unwrap();
            let ruleset = svc.compiled_ruleset().await.unwrap();
            let bad_groups = svc.active_bad_groups().await;

            let cases: &[(&str, Option<&str>, bool)] = if name == "Movies — 1080p" {
                &[
                    ("Dredd.3D.2012.1080p.BluRay.x264-SPARKS", Some("en"), false),
                    ("Dredd.2012.1080p.3D.BluRay.x264-GRP", Some("en"), false),
                    ("Dune.Part.Two.2024.1080p.HC.WEBRip.x264-GRP", Some("en"), false),
                    ("Dune.Part.Two.2024.FRENCH.DUBBED.1080p.WEB-DL.H.264-GRP", Some("en"), false),
                    ("Parasite.2019.KOREAN.1080p.BluRay.x264-FLUX", Some("ko"), false),
                    ("Parasite.2019.MULTi.1080p.BluRay.x264-FLUX", Some("ko"), false),
                    ("Parasite.2019.RUSSIAN.DUBBED.1080p.WEB-DL.H.264-GRP", Some("ko"), false),
                ]
            } else if name == "Kids & Family" {
                &[
                    ("Toy.Story.1995.1080p.BluRay.x264-SPARKS", Some("en"), false),
                    ("Spirited.Away.2001.1080p.BluRay.x264-GRP", Some("ja"), false),
                    ("Spirited.Away.2001.MULTi.1080p.BluRay.x264-GRP", Some("ja"), false),
                    ("Spirited.Away.2001.Dual.Audio.1080p.BluRay.x264-GRP", Some("ja"), false),
                    ("Spirited.Away.2001.ENGLISH.DUBBED.1080p.WEB-DL.H.264-GRP", Some("ja"), false),
                ]
            } else {
                &[
                    ("[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv", Some("ja"), true),
                    ("[Judas] Frieren - 01 (1080p) [Dual-Audio].mkv", Some("ja"), true),
                    ("[Group] Frieren - 01 [1080p ENGLISH DUB].mkv", Some("ja"), true),
                    ("[Leopard-Raws] Frieren - 01 RAW (AT-X 1280x720 x264 AAC).mp4", Some("ja"), true),
                ]
            };

            for &(title, orig_lang, is_anime) in cases {
                let ctx = ScoreContext {
                    size_bytes: Some(2 * 1024 * 1024 * 1024),
                    runtime_mins: Some(if is_anime { 24 } else { 110 }),
                    original_language: orig_lang,
                    community_bad_groups: &bad_groups,
                    is_anime_content: is_anime,
                    ..Default::default()
                };
                let s_eval = score_release_with_context(title, &simple_dom, &ruleset, &ctx);
                let a_eval = score_release_with_context(title, &cloned_dom, &ruleset, &ctx);
                assert_eq!(
                    s_eval.accepted, a_eval.accepted,
                    "Clone to Advanced acceptance mismatch on profile '{name}' for '{title}': simple={} ({:?}) vs advanced={} ({:?})",
                    s_eval.accepted, s_eval.rejection_reasons, a_eval.accepted, a_eval.rejection_reasons
                );
            }
        }
        assert!(kids_view.id.as_i64() > 0);
    }
}

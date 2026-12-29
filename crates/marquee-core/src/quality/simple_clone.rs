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
use marquee_domain::quality::{FormatCondition, SimpleProfileConfig};
use marquee_domain::{CustomFormatId, ProfileMode, QualityProfileId};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};

use super::QualityService;
use super::profiles::replace_profile_children;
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
        let bad_groups = if simple_cfg.block_known_bad_groups {
            self.active_bad_groups().await
        } else {
            Vec::new()
        };

        let translated_cfs = build_simple_translation_specs(&existing, &simple_cfg, &bad_groups);
        let cutoff_format_score = if simple_cfg
            .anime_preset
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case("dual_audio"))
        {
            2000
        } else {
            0
        };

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
                    let mut cf_by_ext: HashMap<String, i64> = HashMap::new();
                    let mut cf_names: HashSet<String> = HashSet::new();
                    for cf in all_cfs {
                        cf_names.insert(cf.name.to_ascii_lowercase());
                        if let Some(ext) = cf.external_id {
                            cf_by_ext.insert(ext, cf.id);
                        }
                    }

                    let mut format_scores: BTreeMap<CustomFormatId, i32> = BTreeMap::new();
                    for spec in translated_cfs {
                        let cf_id = if let Some(&existing_id) = cf_by_ext.get(&spec.external_id) {
                            existing_id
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
                            cf_by_ext.insert(spec.external_id, inserted_cf.id);
                            inserted_cf.id
                        };
                        format_scores.insert(CustomFormatId::new(cf_id), spec.score);
                    }

                    let inserted = quality_profiles::ActiveModel {
                        name: Set(final_name),
                        media_type: Set(existing.media_type.as_str().to_string()),
                        language: Set(existing.language.clone()),
                        mode: Set(ProfileMode::Advanced.as_str().to_string()),
                        upgrade_allowed: Set(existing.upgrade_allowed),
                        cutoff_quality: Set(existing.cutoff_quality.clone()),
                        min_format_score: Set(0),
                        cutoff_format_score: Set(cutoff_format_score),
                        min_upgrade_increment: Set(existing.min_upgrade_increment.max(1)),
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

                    replace_profile_children(tx, inserted.id, &existing.qualities, &format_scores)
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
                external_id: "marquee-simple:hdr".to_string(),
                name: "Simple: Prefer HDR".to_string(),
                description: "Translated from Simple Mode Prefer Any HDR".to_string(),
                conditions: vec![cond("HDR Format", "hdr", r"HDR|DV|Dolby|HLG", false)],
                score: 200,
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
    if cfg.audio_mode != "any" {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:surround-v2".to_string(),
            name: "Simple: Prefer Surround / Atmos".to_string(),
            description: "Translated from Simple Mode audio setup".to_string(),
            conditions: vec![cond(
                "Surround Audio",
                "audio_codec",
                r"Atmos|TrueHD|DTS-HD|DTS:X|DTS-X|DDP|EAC3|DTS|AC3",
                false,
            )],
            score: if cfg.audio_mode == "stereo_safe" { -300 } else { 150 },
        });
    }
    match cfg.codec.to_ascii_lowercase().as_str() {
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
    match cfg.foreign_audio_policy.trim().to_ascii_lowercase().as_str() {
        "prefer_dub" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:english".to_string(),
            name: format!("Simple: Prefer {}", cfg.primary_language),
            description: "Translated from Simple Mode household language preference".to_string(),
            conditions: vec![cond(&cfg.primary_language, "language", &cfg.primary_language, false)],
            score: 100,
        }),
        "require_primary" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:not-english".to_string(),
            name: format!("Simple: Require {}", cfg.primary_language),
            description: "Translated from Simple Mode required household language rule".to_string(),
            conditions: vec![cond(
                "Missing Primary Language",
                "language",
                &cfg.primary_language,
                true,
            )],
            score: -10_000,
        }),
        "original_with_subs" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:original-lang".to_string(),
            name: "Simple: Original Language".to_string(),
            description: "Translated from Simple Mode Original Language preference".to_string(),
            conditions: vec![cond("Original Language", "language", "Original", false)],
            score: 150,
        }),
        _ => {}
    }
    if cfg.block_junk {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:block-junk".to_string(),
            name: "Simple: Block Junk (3D / Hardsub / BR-DISK)".to_string(),
            description: "Translated from Simple Mode Block Junk toggle".to_string(),
            conditions: vec![cond(
                "Junk Tokens",
                "release_title",
                r"\b(?:KORSUB|HARDSUB|HARDSUBS|HSBS|H-SBS|HALF-SBS|HALF-OU|3D-SBS|3D-OU|BR-?DISK|BDMV|BD-?25|BD-?50|BD66|BD100|DVD-?R|DVD5|DVD9|BD-ISO)\b",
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
    if cfg
        .anime_preset
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("dual_audio"))
    {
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
    }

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
    }
}

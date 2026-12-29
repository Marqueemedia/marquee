//! Public quality-sync output DTOs and internal TRaSH/Profilarr/GitHub wire models.
//!
//! Owns `CatalogKind`, `CatalogProfileEntry`, `SyncedCustomFormat`, `SyncedQualityProfile`,
//! `QualitySyncResult`, `ParsedRawPayload`, and serde wire structs. Does *not* perform HTTP
//! calls (`sync::fetch`) or conversion logic (`sync::mapper`).

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use marquee_domain::quality::{FormatCondition, QualityTierConfig};
use serde::{Deserialize, Serialize};

use crate::http::deserialize_null_default;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogKind {
    Trash,
    Profilarr,
}

impl CatalogKind {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "trash" => Ok(Self::Trash),
            "profilarr" => Ok(Self::Profilarr),
            other => bail!("Unsupported catalog kind '{other}'; expected 'trash' or 'profilarr'"),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trash => "trash",
            Self::Profilarr => "profilarr",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogProfileEntry {
    pub name: String,
    pub slug: String,
    pub download_url: String,
    pub kind: String,
    pub media_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncedCustomFormat {
    pub external_id: String,
    pub name: String,
    pub description: Option<String>,
    pub include_when_renaming: bool,
    pub conditions: Vec<FormatCondition>,
    pub source: String,
    /// Optional TRaSH Guides score-set map (`"default"` / `"sqp-1"` -> score) persisted for
    /// direct-paste profile `formatItems` resolution.
    #[serde(default)]
    pub trash_scores: BTreeMap<String, i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyncedQualityProfile {
    pub external_id: String,
    #[serde(default)]
    pub external_slug: Option<String>,
    pub name: String,
    pub media_type: String,
    /// Optional profile-level language requirement (`"any"`, `"original"`, `"English"`, etc.).
    #[serde(default)]
    pub language: Option<String>,
    pub upgrade_allowed: bool,
    pub cutoff_quality: String,
    pub min_format_score: i32,
    pub cutoff_format_score: i32,
    pub min_upgrade_increment: i32,
    pub qualities: Vec<QualityTierConfig>,
    /// Maps `SyncedCustomFormat.external_id -> score` (decoupled from DB primary keys).
    pub format_scores: BTreeMap<String, i32>,
    pub source: String,
    /// Optional TRaSH score set (e.g. `"default"`, `"sqp-1"`) for direct-paste resolution.
    #[serde(default)]
    pub trash_score_set: Option<String>,
    /// Optional TRaSH `formatItems` map (`CF Display Name -> trash_id`) preserved for direct-paste
    /// score resolution against locally synced Custom Formats.
    #[serde(default)]
    pub format_items: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QualitySyncResult {
    pub kind: String,
    pub skipped_not_modified: bool,
    pub etag: Option<String>,
    pub custom_formats: Vec<SyncedCustomFormat>,
    pub profiles: Vec<SyncedQualityProfile>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedRawPayload {
    CustomFormat(SyncedCustomFormat),
    QualityProfile(SyncedQualityProfile),
}

#[derive(Deserialize)]
pub(super) struct ManifestIndex {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) custom_formats: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) profiles: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) regex_patterns: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct GitHubContentEntry {
    pub(super) name: String,
    pub(super) download_url: Option<String>,
    #[serde(rename = "type")]
    pub(super) entry_type: String,
}

#[derive(Deserialize)]
pub(super) struct GitHubCommitHead {
    pub(super) sha: Option<String>,
}

// ============================================================================
// Profilarr / Dictionarry YAML Models (deserialized via serde-saphyr)
// ============================================================================

#[derive(Debug, Deserialize)]
pub(super) struct ProfilarrRegexPattern {
    pub(super) name: String,
    #[serde(default, alias = "regex")]
    pub(super) pattern: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum ProfilarrLanguage {
    Name(String),
    Obj {
        #[serde(default)]
        name: Option<String>,
    },
}

impl ProfilarrLanguage {
    pub(super) fn normalized(&self) -> Option<String> {
        let raw = match self {
            Self::Name(s) => s.as_str(),
            Self::Obj { name } => name.as_deref()?,
        }
        .trim();
        if raw.is_empty() {
            return None;
        }
        let low = raw.to_ascii_lowercase();
        let norm = match low.as_str() {
            "any" | "prefer_original" => "any",
            "original" | "must_original" => "original",
            _ => marquee_domain::quality::normalize_language_code_or_name(raw).unwrap_or(raw),
        };
        Some(norm.to_string())
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ProfilarrCustomFormat {
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) include_when_renaming: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) conditions: Vec<ProfilarrCondition>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ProfilarrCondition {
    #[serde(default)]
    pub(super) name: String,
    #[serde(rename = "type", default = "default_release_title")]
    pub(super) cond_type: String,
    #[serde(default)]
    pub(super) pattern: Option<String>,
    #[serde(default)]
    pub(super) regex: Option<String>,
    #[serde(default)]
    pub(super) source: Option<String>,
    #[serde(default)]
    pub(super) resolution: Option<String>,
    #[serde(default, alias = "qualityModifier")]
    pub(super) quality_modifier: Option<String>,
    #[serde(default)]
    pub(super) language: Option<String>,
    #[serde(default, alias = "exceptLanguage")]
    pub(super) except_language: bool,
    #[serde(default, alias = "indexer_flag", alias = "indexerFlag")]
    pub(super) flag: Option<String>,
    #[serde(default, alias = "releaseType")]
    pub(super) release_type: Option<String>,
    #[serde(default)]
    pub(super) min: Option<f64>,
    #[serde(default)]
    pub(super) max: Option<f64>,
    #[serde(default)]
    pub(super) negate: bool,
    #[serde(default = "default_true")]
    pub(super) required: bool,
}

fn default_release_title() -> String {
    "release_title".to_string()
}

fn default_true() -> bool {
    true
}

fn default_one() -> i32 {
    1
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum ProfilarrCutoff {
    Name(String),
    Obj {
        #[serde(default)]
        name: Option<String>,
        #[serde(default, rename = "id")]
        _id: Option<serde_json::Value>,
    },
}

impl ProfilarrCutoff {
    pub(super) fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(s) => Some(s.as_str()),
            Self::Obj { name, .. } => name.as_deref(),
        }
        .map(str::trim)
        .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ProfilarrQualityProfile {
    pub(super) name: String,
    #[serde(default)]
    pub(super) language: Option<ProfilarrLanguage>,
    #[serde(
        alias = "upgradesAllowed",
        alias = "upgrades_allowed",
        default = "default_true"
    )]
    pub(super) upgrade_allowed: bool,
    #[serde(
        alias = "cutoff",
        alias = "upgrade_until",
        alias = "upgradeUntil",
        default
    )]
    pub(super) cutoff_quality: Option<ProfilarrCutoff>,
    #[serde(
        alias = "minCustomFormatScore",
        alias = "min_custom_format_score",
        default
    )]
    pub(super) min_format_score: i32,
    #[serde(
        alias = "upgradeUntilScore",
        alias = "upgrade_until_score",
        default
    )]
    pub(super) cutoff_format_score: i32,
    #[serde(
        alias = "minScoreIncrement",
        alias = "min_score_increment",
        default = "default_one"
    )]
    pub(super) min_upgrade_increment: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) qualities: Vec<ProfilarrQualityEntry>,
    #[serde(
        alias = "customFormats",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub(super) custom_formats: Vec<ProfilarrFormatScoreEntry>,
    #[serde(
        alias = "customFormatsRadarr",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub(super) custom_formats_radarr: Vec<ProfilarrFormatScoreEntry>,
    #[serde(
        alias = "customFormatsSonarr",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub(super) custom_formats_sonarr: Vec<ProfilarrFormatScoreEntry>,
}

impl ProfilarrQualityProfile {
    pub(super) fn effective_custom_formats(&self, is_sonarr: bool) -> Vec<&ProfilarrFormatScoreEntry> {
        let mut out: Vec<&ProfilarrFormatScoreEntry> = self.custom_formats.iter().collect();
        let scoped = if is_sonarr {
            &self.custom_formats_sonarr
        } else {
            &self.custom_formats_radarr
        };
        out.extend(scoped.iter());
        out
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ProfilarrQualityEntry {
    pub(super) name: String,
    #[serde(default = "default_true")]
    pub(super) allowed: bool,
    #[serde(default)]
    pub(super) min_mb_per_min: Option<f64>,
    #[serde(default)]
    pub(super) max_mb_per_min: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) qualities: Vec<ProfilarrQualityEntry>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ProfilarrFormatScoreEntry {
    pub(super) name: String,
    pub(super) score: i32,
}

// ============================================================================
// TRaSH Guides JSON Models
// ============================================================================

#[derive(Debug, Deserialize)]
pub(super) struct TrashCustomFormat {
    pub(super) trash_id: String,
    pub(super) name: String,
    #[serde(rename = "includeCustomFormatWhenRenaming", default)]
    pub(super) include_when_renaming: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) specifications: Vec<TrashSpecification>,
    #[serde(default)]
    pub(super) trash_scores: BTreeMap<String, i32>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TrashSpecification {
    pub(super) name: String,
    pub(super) implementation: String,
    #[serde(default)]
    pub(super) negate: bool,
    #[serde(default)]
    pub(super) required: bool,
    #[serde(default)]
    pub(super) fields: serde_json::Value,
}

#[derive(Debug, Deserialize)]
pub(super) struct TrashQualityProfile {
    pub(super) trash_id: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) language: Option<String>,
    #[serde(rename = "upgradeAllowed", default = "default_true")]
    pub(super) upgrade_allowed: bool,
    #[serde(default)]
    pub(super) cutoff: Option<String>,
    #[serde(rename = "minFormatScore", default)]
    pub(super) min_format_score: i32,
    #[serde(rename = "cutoffFormatScore", default)]
    pub(super) cutoff_format_score: i32,
    #[serde(rename = "minUpgradeFormatScore", default = "default_one")]
    pub(super) min_upgrade_increment: i32,
    #[serde(default)]
    pub(super) trash_score_set: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) items: Vec<TrashQualityItem>,
    #[serde(rename = "formatItems", default)]
    pub(super) format_items: BTreeMap<String, String>,
    #[serde(rename = "formatScores", default)]
    pub(super) format_scores: BTreeMap<String, i32>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TrashQualityItem {
    pub(super) name: String,
    #[serde(default)]
    pub(super) allowed: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) items: Vec<String>,
}

pub(super) enum SourceListing {
    NotModified,
    Files {
        allow_github_auth: bool,
        etag: Option<String>,
        cf_urls: Vec<String>,
        profile_urls: Vec<String>,
        regex_pattern_urls: Vec<String>,
        warnings: Vec<String>,
    },
}

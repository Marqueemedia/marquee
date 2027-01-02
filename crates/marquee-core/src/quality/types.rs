//! Service-layer DTOs and save inputs for quality profiles, custom formats, definitions, and sync.
//!
//! Owns view/input structs for `quality_profiles`, `custom_formats`, `quality_definitions`,
//! `release_profiles`, `delay_profiles`, and `profile_sync_sources`. Does *not* own pure domain
//! scoring models (`marquee_domain::quality`) or persistence (`quality::{profiles,custom_formats,...}`).
//! Invariants: view structs surface compile warnings and typed IDs without exposing raw DB rows.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use marquee_domain::quality::{
    FormatCondition, QualityTierConfig, SimpleProfileConfig, compiled::CompileWarning,
};
use marquee_domain::{
    CustomFormatId, DelayProfileId, IndexerId, JobId, ProfileMode, ProfileSyncSourceId,
    QualityDefinitionId, QualityProfileId, ReleaseProfileId, RuleMediaScope, TagId,
    VirtualMediaType,
};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct QualityDefinitionView {
    pub id: QualityDefinitionId,
    pub media_type: String,
    pub quality_name: String,
    pub title: String,
    pub min_mb_per_min: f64,
    pub max_mb_per_min: Option<f64>,
    pub preferred_mb_per_min: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct UpdateQualityDefinitionInput {
    pub title: Option<String>,
    pub min_mb_per_min: f64,
    pub max_mb_per_min: Option<f64>,
    pub preferred_mb_per_min: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QualityProfileView {
    pub id: QualityProfileId,
    pub name: String,
    pub default_label: Option<String>,
    pub media_type: VirtualMediaType,
    pub language: String,
    pub mode: ProfileMode,
    pub upgrade_allowed: bool,
    pub cutoff_quality: String,
    pub min_format_score: i32,
    pub cutoff_format_score: i32,
    pub min_upgrade_increment: i32,
    pub qualities: Vec<QualityTierConfig>,
    pub format_scores: BTreeMap<CustomFormatId, i32>,
    pub simple_config: Option<SimpleProfileConfig>,
    pub source: String,
    pub external_id: Option<String>,
    pub external_slug: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct SaveQualityProfileInput {
    pub name: String,
    pub default_label: Option<String>,
    pub media_type: VirtualMediaType,
    pub language: String,
    pub mode: ProfileMode,
    pub upgrade_allowed: bool,
    pub cutoff_quality: String,
    pub min_format_score: i32,
    pub cutoff_format_score: i32,
    pub min_upgrade_increment: i32,
    pub qualities: Vec<QualityTierConfig>,
    pub format_scores: BTreeMap<CustomFormatId, i32>,
    pub simple_config: Option<SimpleProfileConfig>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CustomFormatView {
    pub id: CustomFormatId,
    pub name: String,
    pub description: Option<String>,
    pub category: String,
    pub include_when_renaming: bool,
    pub conditions: Vec<FormatCondition>,
    pub source: String,
    pub external_id: Option<String>,
    pub compile_warnings: Vec<CompileWarning>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct SaveCustomFormatInput {
    pub name: String,
    pub description: Option<String>,
    pub include_when_renaming: bool,
    pub conditions: Vec<FormatCondition>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReleaseProfileView {
    pub id: ReleaseProfileId,
    pub name: String,
    pub enabled: bool,
    pub required: Vec<String>,
    pub ignored: Vec<String>,
    pub indexer_id: Option<IndexerId>,
    pub media_type: RuleMediaScope,
    pub tag_ids: Vec<TagId>,
    pub compile_warnings: Vec<CompileWarning>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct SaveReleaseProfileInput {
    pub name: String,
    pub enabled: bool,
    pub required: Vec<String>,
    pub ignored: Vec<String>,
    pub indexer_id: Option<IndexerId>,
    pub media_type: RuleMediaScope,
    pub tag_ids: Vec<TagId>,
}

pub use marquee_domain::PreferredProtocol;

#[derive(Debug, Clone, Serialize)]
pub struct DelayProfileView {
    pub id: DelayProfileId,
    pub name: String,
    pub priority: i32,
    pub enabled: bool,
    pub is_default: bool,
    pub enable_usenet: bool,
    pub enable_torrent: bool,
    pub media_type: RuleMediaScope,
    pub preferred_protocol: PreferredProtocol,
    pub usenet_delay_mins: i32,
    pub torrent_delay_mins: i32,
    pub fallback_protocol_delay_mins: i32,
    pub min_usenet_age_mins: i32,
    pub bypass_if_highest_quality: bool,
    pub bypass_if_above_cf_score: Option<i32>,
    pub tag_ids: Vec<TagId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct SaveDelayProfileInput {
    pub name: String,
    pub priority: i32,
    pub enabled: bool,
    pub is_default: bool,
    pub enable_usenet: bool,
    pub enable_torrent: bool,
    pub media_type: RuleMediaScope,
    pub preferred_protocol: PreferredProtocol,
    pub usenet_delay_mins: i32,
    pub torrent_delay_mins: i32,
    pub fallback_protocol_delay_mins: i32,
    pub min_usenet_age_mins: i32,
    pub bypass_if_highest_quality: bool,
    pub bypass_if_above_cf_score: Option<i32>,
    pub tag_ids: Vec<TagId>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileSyncSourceView {
    pub id: ProfileSyncSourceId,
    pub name: String,
    pub kind: String,
    pub repo_url: String,
    pub branch: String,
    pub media_type: String,
    pub enabled: bool,
    pub selected_profiles: Vec<String>,
    pub last_etag: Option<String>,
    pub sync_policy: String,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct SaveProfileSyncSourceInput {
    pub name: String,
    pub kind: String,
    pub repo_url: String,
    pub branch: String,
    pub media_type: String,
    pub enabled: bool,
    pub selected_profiles: Vec<String>,
    pub sync_policy: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncApplySummary {
    pub custom_formats_upserted: usize,
    pub profiles_upserted: usize,
    pub recompute_job_ids: Vec<JobId>,
    pub warnings: Vec<String>,
}

/// Catalog entry returned by TRaSH Guides / Profilarr with local already-imported status.
#[derive(Debug, Clone, Serialize)]
pub struct CatalogProfileEntryView {
    pub name: String,
    pub slug: String,
    pub download_url: String,
    pub kind: String,
    pub media_type: String,
    pub already_imported: bool,
}

/// Summary returned by selective TRaSH Guides / Profilarr catalog import.
#[derive(Debug, Clone, Serialize)]
pub struct CatalogImportSummary {
    pub kind: String,
    pub formats_synced: usize,
    pub profiles_synced: usize,
    pub warnings: Vec<String>,
}


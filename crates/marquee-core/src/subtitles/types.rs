//! Public DTOs, secret-wrapped inputs, and summary types for the native Subtitles sidecar.
//!
//! Owns provider/profile/assignment/inventory/wanted/history/blocklist views and inputs shared
//! between `marquee-core::subtitles` and `marquee-server::routes::subtitles`.
//! Does *not* own SeaORM entities (`marquee-db`) or provider HTTP wire models
//! (`marquee-integrations::subtitles`).
//! Invariants: secret fields (`api_key`, `password`) are wrapped in `SecretString` with redacted
//! `Debug` implementations so credentials never leak into logs or error payloads.

use std::fmt;

use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use marquee_domain::enums::{
    HearingImpairedPolicy, HiTagStyle, SubtitleAssignmentScope, SubtitleFormat,
    SubtitleHistoryAction, SubtitleProviderType, SubtitleSource,
};
use marquee_domain::{JobId, LibraryId, MediaFileId, MediaItemId, VersionTargetId};

/// Internal plaintext credential envelope encrypted into `subtitle_providers.secret_enc`.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct StoredProviderSecrets {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

/// Public declarative capabilities attached to each [`SubtitleProviderView`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleProviderCapabilitiesView {
    pub default_base_url: String,
    pub requires_api_key: bool,
    pub supports_user_login: bool,
    pub supports_movies: bool,
    pub supports_tv: bool,
    pub supports_anime: bool,
    pub supports_moviehash: bool,
    pub supports_forced: bool,
    pub default_rps: u32,
    pub restricted_languages: Vec<String>,
}

/// Redacted view of a configured `subtitle_providers` record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleProviderView {
    pub id: i64,
    pub name: String,
    pub provider_type: SubtitleProviderType,
    pub enabled: bool,
    pub priority: i32,
    pub base_url: String,
    pub username: Option<String>,
    pub has_api_key: bool,
    pub has_password: bool,
    pub allow_insecure_tls: bool,
    pub consecutive_failures: i32,
    pub backoff_until: Option<DateTime<Utc>>,
    pub quota_remaining: Option<i32>,
    pub quota_reset_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub capabilities: SubtitleProviderCapabilitiesView,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Input payload for creating or updating a community subtitle provider.
#[derive(Clone)]
pub struct SaveSubtitleProviderInput {
    pub name: String,
    pub provider_type: SubtitleProviderType,
    pub enabled: bool,
    pub priority: i32,
    pub base_url: Option<String>,
    pub username: Option<String>,
    pub api_key: Option<SecretString>,
    pub password: Option<SecretString>,
    pub clear_api_key: bool,
    pub clear_password: bool,
    pub allow_insecure_tls: bool,
}

impl fmt::Debug for SaveSubtitleProviderInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveSubtitleProviderInput")
            .field("name", &self.name)
            .field("provider_type", &self.provider_type)
            .field("enabled", &self.enabled)
            .field("priority", &self.priority)
            .field("base_url", &self.base_url)
            .field("has_api_key", &self.api_key.is_some())
            .field("has_password", &self.password.is_some())
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .finish()
    }
}

/// Input payload for testing a draft or saved subtitle provider connection.
#[derive(Clone)]
pub struct TestSubtitleProviderInput {
    pub provider_id: Option<i64>,
    pub provider_type: SubtitleProviderType,
    pub base_url: Option<String>,
    pub username: Option<String>,
    pub api_key: Option<SecretString>,
    pub password: Option<SecretString>,
    pub clear_api_key: bool,
    pub clear_password: bool,
    pub allow_insecure_tls: bool,
}

impl fmt::Debug for TestSubtitleProviderInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestSubtitleProviderInput")
            .field("provider_id", &self.provider_id)
            .field("provider_type", &self.provider_type)
            .field("base_url", &self.base_url)
            .field("has_api_key", &self.api_key.is_some())
            .field("has_password", &self.password.is_some())
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleProviderTestResult {
    pub ok: bool,
    pub message: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleProfileItemView {
    pub id: i64,
    pub language: String,
    pub forced: bool,
    pub hearing_impaired: HearingImpairedPolicy,
    pub only_when_audio_mismatch: bool,
    pub min_score: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleProfileView {
    pub id: i64,
    pub name: String,
    pub ignore_embedded_pgs: bool,
    pub skip_hardcoded_subs: bool,
    pub auto_sync_timing: bool,
    pub strip_sdh_when_standard: bool,
    pub upgrade_until_score: i32,
    pub upgrade_window_days: i32,
    pub hi_tag_style: HiTagStyle,
    pub mark_default_flag: bool,
    pub utf8_bom: bool,
    pub items: Vec<SubtitleProfileItemView>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveSubtitleProfileItemInput {
    pub language: String,
    pub forced: bool,
    pub hearing_impaired: HearingImpairedPolicy,
    pub only_when_audio_mismatch: bool,
    pub min_score: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveSubtitleProfileInput {
    pub name: String,
    pub ignore_embedded_pgs: bool,
    pub skip_hardcoded_subs: bool,
    pub auto_sync_timing: bool,
    pub strip_sdh_when_standard: bool,
    pub upgrade_until_score: i32,
    pub upgrade_window_days: i32,
    pub hi_tag_style: HiTagStyle,
    pub mark_default_flag: bool,
    pub utf8_bom: bool,
    pub items: Vec<SaveSubtitleProfileItemInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleAssignmentView {
    pub id: i64,
    pub scope: SubtitleAssignmentScope,
    pub library_id: Option<LibraryId>,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub subtitle_profile_id: Option<i64>,
    pub disabled: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectiveSubtitleProfileView {
    pub source_scope: Option<SubtitleAssignmentScope>,
    pub disabled: bool,
    pub profile: Option<SubtitleProfileView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetSubtitleAssignmentInput {
    pub subtitle_profile_id: Option<i64>,
    pub disabled: bool,
    pub clear: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkSetSubtitleAssignmentInput {
    pub target_ids: Vec<VersionTargetId>,
    pub subtitle_profile_id: Option<i64>,
    pub disabled: bool,
    pub clear: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkSetSubtitleAssignmentResult {
    pub updated_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaSubtitleView {
    pub id: i64,
    pub media_file_id: MediaFileId,
    pub source: SubtitleSource,
    pub stream_index: Option<i32>,
    pub relative_path: Option<String>,
    pub language: String,
    pub format: SubtitleFormat,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub provider_type: Option<SubtitleProviderType>,
    pub provider_sub_id: Option<String>,
    pub match_score: Option<i32>,
    pub is_upgradeable: bool,
    pub timing_synced: bool,
    pub discovered_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaFileSubtitlesView {
    pub media_file_id: MediaFileId,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub relative_path: String,
    pub audio_languages: Option<String>,
    pub effective_profile: EffectiveSubtitleProfileView,
    pub subtitles: Vec<MediaSubtitleView>,
}

#[derive(Debug, Clone, Default)]
pub struct SubtitleWantedQuery {
    pub library_id: Option<LibraryId>,
    pub media_type: Option<String>,
    pub language: Option<String>,
    pub page: u64,
    pub page_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissingSubtitleSlotView {
    pub language: String,
    pub forced: bool,
    pub hearing_impaired: HearingImpairedPolicy,
    pub min_score: i32,
    pub is_upgrade: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleWantedItemView {
    pub media_file_id: MediaFileId,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub library_id: LibraryId,
    pub title: String,
    pub media_type: String,
    pub relative_path: String,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub missing_slots: Vec<MissingSubtitleSlotView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleWantedPage {
    pub items: Vec<SubtitleWantedItemView>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleSearchCandidateView {
    pub provider_type: SubtitleProviderType,
    pub provider_sub_id: String,
    pub language: String,
    pub format: SubtitleFormat,
    pub release_name: String,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub moviehash_match: bool,
    pub download_token: String,
    pub uploader: Option<String>,
    pub download_count: Option<u64>,
    pub score: i32,
    pub meets_threshold: bool,
    pub score_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadSubtitleInput {
    pub provider_type: SubtitleProviderType,
    pub provider_sub_id: String,
    pub language: String,
    pub format: SubtitleFormat,
    pub release_name: String,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub moviehash_match: bool,
    pub download_token: String,
    pub match_score: Option<i32>,
    pub auto_sync: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct ManualUploadSubtitleInput {
    pub language: String,
    pub format: SubtitleFormat,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub filename: Option<String>,
    pub raw_bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlocklistReplaceSubtitleInput {
    pub reason: Option<String>,
    pub enqueue_search: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncSubtitleResult {
    pub media_subtitle_id: i64,
    pub method: String,
    pub offset_ms: i64,
    pub scale_factor: f64,
    pub segments_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleHistoryView {
    pub id: i64,
    pub media_file_id: Option<MediaFileId>,
    pub media_item_id: Option<MediaItemId>,
    pub action: SubtitleHistoryAction,
    pub language: String,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub provider_type: Option<SubtitleProviderType>,
    pub provider_sub_id: Option<String>,
    pub release_name: Option<String>,
    pub match_score: Option<i32>,
    pub details_json: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleBlocklistView {
    pub id: i64,
    pub media_file_id: MediaFileId,
    pub provider_type: SubtitleProviderType,
    pub provider_sub_id: String,
    pub language: String,
    pub reason: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixSubtitleIssueInput {
    pub action: String,
    pub language: Option<String>,
    pub blocklist_current: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixSubtitleIssueResult {
    pub issue_id: i64,
    pub media_file_id: MediaFileId,
    pub job_id: Option<JobId>,
    pub action: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubtitlePostImportSummary {
    pub media_file_id: i64,
    pub sidecars_discovered: usize,
    pub forced_extracted: usize,
    pub downloaded: usize,
    pub skipped_reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubtitleSweepSummary {
    pub files_checked: usize,
    pub downloaded: usize,
    pub skipped_backoff: usize,
    pub stopped_on_quota: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubtitleBackfillSummary {
    pub files_scanned: usize,
    pub sidecars_discovered: usize,
    pub forced_extracted: usize,
    pub errors: usize,
}

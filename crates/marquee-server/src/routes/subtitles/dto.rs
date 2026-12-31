//! `utoipa` OpenAPI request/response DTOs for `/api/v1/subtitles/*`.
//!
//! Owns HTTP wire schemas and `From` conversions to `marquee-core::subtitles` DTOs.
//! Does *not* own route handlers (`mod.rs`) or business validation (`marquee-core::subtitles`).
//! Invariants: secret fields (`api_key`, `password`) convert straight into `SecretString` and
//! never appear in response DTOs or `Debug` logs.

use std::fmt;

use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use marquee_core::{
    BlocklistReplaceSubtitleInput, BulkSetSubtitleAssignmentInput,
    BulkSetSubtitleAssignmentResult, DownloadSubtitleInput, EffectiveSubtitleProfileView,
    FixSubtitleIssueInput, FixSubtitleIssueResult, MediaFileSubtitlesView, MediaSubtitleView,
    MissingSubtitleSlotView, SaveSubtitleProfileInput, SaveSubtitleProfileItemInput,
    SaveSubtitleProviderInput, SetSubtitleAssignmentInput, SubtitleAssignmentView,
    SubtitleBlocklistView, SubtitleHistoryView, SubtitleProfileItemView, SubtitleProfileView,
    SubtitleProviderCapabilitiesView, SubtitleProviderTestResult, SubtitleProviderView,
    SubtitleSearchCandidateView, SubtitleWantedItemView, SubtitleWantedPage,
    TestSubtitleProviderInput,
};
use marquee_domain::enums::{
    HearingImpairedPolicy, HiTagStyle, SubtitleAssignmentScope, SubtitleFormat,
    SubtitleHistoryAction, SubtitleProviderType, SubtitleSource,
};
use marquee_domain::{JobId, LibraryId, MediaFileId, MediaItemId, VersionTargetId};

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleProviderCapabilitiesResponse {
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

impl From<SubtitleProviderCapabilitiesView> for SubtitleProviderCapabilitiesResponse {
    fn from(v: SubtitleProviderCapabilitiesView) -> Self {
        Self {
            default_base_url: v.default_base_url,
            requires_api_key: v.requires_api_key,
            supports_user_login: v.supports_user_login,
            supports_movies: v.supports_movies,
            supports_tv: v.supports_tv,
            supports_anime: v.supports_anime,
            supports_moviehash: v.supports_moviehash,
            supports_forced: v.supports_forced,
            default_rps: v.default_rps,
            restricted_languages: v.restricted_languages,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleProviderResponse {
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
    pub capabilities: SubtitleProviderCapabilitiesResponse,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<SubtitleProviderView> for SubtitleProviderResponse {
    fn from(v: SubtitleProviderView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            provider_type: v.provider_type,
            enabled: v.enabled,
            priority: v.priority,
            base_url: v.base_url,
            username: v.username,
            has_api_key: v.has_api_key,
            has_password: v.has_password,
            allow_insecure_tls: v.allow_insecure_tls,
            consecutive_failures: v.consecutive_failures,
            backoff_until: v.backoff_until,
            quota_remaining: v.quota_remaining,
            quota_reset_at: v.quota_reset_at,
            last_error: v.last_error,
            capabilities: v.capabilities.into(),
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Clone, Deserialize, ToSchema)]
pub struct SaveSubtitleProviderBody {
    pub name: String,
    pub provider_type: SubtitleProviderType,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    #[serde(default)]
    pub clear_password: bool,
    #[serde(default)]
    pub allow_insecure_tls: bool,
}

impl fmt::Debug for SaveSubtitleProviderBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveSubtitleProviderBody")
            .field("name", &self.name)
            .field("provider_type", &self.provider_type)
            .field("enabled", &self.enabled)
            .field("has_api_key", &self.api_key.is_some())
            .field("has_password", &self.password.is_some())
            .finish()
    }
}

impl From<SaveSubtitleProviderBody> for SaveSubtitleProviderInput {
    fn from(b: SaveSubtitleProviderBody) -> Self {
        Self {
            name: b.name,
            provider_type: b.provider_type,
            enabled: b.enabled,
            priority: b.priority,
            base_url: b.base_url,
            username: b.username,
            api_key: b.api_key.map(SecretString::from),
            password: b.password.map(SecretString::from),
            clear_api_key: b.clear_api_key,
            clear_password: b.clear_password,
            allow_insecure_tls: b.allow_insecure_tls,
        }
    }
}

#[derive(Clone, Deserialize, ToSchema)]
pub struct TestSubtitleProviderBody {
    #[serde(default)]
    pub provider_id: Option<i64>,
    pub provider_type: SubtitleProviderType,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    #[serde(default)]
    pub clear_password: bool,
    #[serde(default)]
    pub allow_insecure_tls: bool,
}

impl fmt::Debug for TestSubtitleProviderBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestSubtitleProviderBody")
            .field("provider_id", &self.provider_id)
            .field("provider_type", &self.provider_type)
            .field("has_api_key", &self.api_key.is_some())
            .field("has_password", &self.password.is_some())
            .finish()
    }
}

impl From<TestSubtitleProviderBody> for TestSubtitleProviderInput {
    fn from(b: TestSubtitleProviderBody) -> Self {
        Self {
            provider_id: b.provider_id,
            provider_type: b.provider_type,
            base_url: b.base_url,
            username: b.username,
            api_key: b.api_key.map(SecretString::from),
            password: b.password.map(SecretString::from),
            clear_api_key: b.clear_api_key,
            clear_password: b.clear_password,
            allow_insecure_tls: b.allow_insecure_tls,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleProviderTestResponse {
    pub ok: bool,
    pub message: String,
    pub latency_ms: u64,
}

impl From<SubtitleProviderTestResult> for SubtitleProviderTestResponse {
    fn from(r: SubtitleProviderTestResult) -> Self {
        Self {
            ok: r.ok,
            message: r.message,
            latency_ms: r.latency_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleProfileItemResponse {
    pub id: i64,
    pub language: String,
    pub forced: bool,
    pub hearing_impaired: HearingImpairedPolicy,
    pub only_when_audio_mismatch: bool,
    pub min_score: i32,
}

impl From<SubtitleProfileItemView> for SubtitleProfileItemResponse {
    fn from(v: SubtitleProfileItemView) -> Self {
        Self {
            id: v.id,
            language: v.language,
            forced: v.forced,
            hearing_impaired: v.hearing_impaired,
            only_when_audio_mismatch: v.only_when_audio_mismatch,
            min_score: v.min_score,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleProfileResponse {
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
    pub items: Vec<SubtitleProfileItemResponse>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<SubtitleProfileView> for SubtitleProfileResponse {
    fn from(v: SubtitleProfileView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            ignore_embedded_pgs: v.ignore_embedded_pgs,
            skip_hardcoded_subs: v.skip_hardcoded_subs,
            auto_sync_timing: v.auto_sync_timing,
            strip_sdh_when_standard: v.strip_sdh_when_standard,
            upgrade_until_score: v.upgrade_until_score,
            upgrade_window_days: v.upgrade_window_days,
            hi_tag_style: v.hi_tag_style,
            mark_default_flag: v.mark_default_flag,
            utf8_bom: v.utf8_bom,
            items: v.items.into_iter().map(Into::into).collect(),
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SaveSubtitleProfileItemBody {
    pub language: String,
    #[serde(default)]
    pub forced: bool,
    #[serde(default = "default_hi_policy")]
    pub hearing_impaired: HearingImpairedPolicy,
    #[serde(default)]
    pub only_when_audio_mismatch: bool,
    #[serde(default = "default_min_score")]
    pub min_score: i32,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SaveSubtitleProfileBody {
    pub name: String,
    #[serde(default = "default_true")]
    pub ignore_embedded_pgs: bool,
    #[serde(default = "default_true")]
    pub skip_hardcoded_subs: bool,
    #[serde(default = "default_true")]
    pub auto_sync_timing: bool,
    #[serde(default)]
    pub strip_sdh_when_standard: bool,
    #[serde(default = "default_upgrade_score")]
    pub upgrade_until_score: i32,
    #[serde(default = "default_upgrade_window")]
    pub upgrade_window_days: i32,
    #[serde(default = "default_hi_tag_style")]
    pub hi_tag_style: HiTagStyle,
    #[serde(default)]
    pub mark_default_flag: bool,
    #[serde(default)]
    pub utf8_bom: bool,
    pub items: Vec<SaveSubtitleProfileItemBody>,
}

impl From<SaveSubtitleProfileBody> for SaveSubtitleProfileInput {
    fn from(b: SaveSubtitleProfileBody) -> Self {
        Self {
            name: b.name,
            ignore_embedded_pgs: b.ignore_embedded_pgs,
            skip_hardcoded_subs: b.skip_hardcoded_subs,
            auto_sync_timing: b.auto_sync_timing,
            strip_sdh_when_standard: b.strip_sdh_when_standard,
            upgrade_until_score: b.upgrade_until_score,
            upgrade_window_days: b.upgrade_window_days,
            hi_tag_style: b.hi_tag_style,
            mark_default_flag: b.mark_default_flag,
            utf8_bom: b.utf8_bom,
            items: b
                .items
                .into_iter()
                .map(|i| SaveSubtitleProfileItemInput {
                    language: i.language,
                    forced: i.forced,
                    hearing_impaired: i.hearing_impaired,
                    only_when_audio_mismatch: i.only_when_audio_mismatch,
                    min_score: i.min_score,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleAssignmentResponse {
    pub id: i64,
    pub scope: SubtitleAssignmentScope,
    pub library_id: Option<LibraryId>,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub subtitle_profile_id: Option<i64>,
    pub disabled: bool,
    pub updated_at: DateTime<Utc>,
}

impl From<SubtitleAssignmentView> for SubtitleAssignmentResponse {
    fn from(v: SubtitleAssignmentView) -> Self {
        Self {
            id: v.id,
            scope: v.scope,
            library_id: v.library_id,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            subtitle_profile_id: v.subtitle_profile_id,
            disabled: v.disabled,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EffectiveSubtitleProfileResponse {
    pub source_scope: Option<SubtitleAssignmentScope>,
    pub disabled: bool,
    pub profile: Option<SubtitleProfileResponse>,
}

impl From<EffectiveSubtitleProfileView> for EffectiveSubtitleProfileResponse {
    fn from(v: EffectiveSubtitleProfileView) -> Self {
        Self {
            source_scope: v.source_scope,
            disabled: v.disabled,
            profile: v.profile.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SetSubtitleAssignmentBody {
    #[serde(default)]
    pub subtitle_profile_id: Option<i64>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub clear: bool,
}

impl From<SetSubtitleAssignmentBody> for SetSubtitleAssignmentInput {
    fn from(b: SetSubtitleAssignmentBody) -> Self {
        Self {
            subtitle_profile_id: b.subtitle_profile_id,
            disabled: b.disabled,
            clear: b.clear,
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct BulkSetSubtitleAssignmentBody {
    pub target_ids: Vec<VersionTargetId>,
    #[serde(default)]
    pub subtitle_profile_id: Option<i64>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub clear: bool,
}

impl From<BulkSetSubtitleAssignmentBody> for BulkSetSubtitleAssignmentInput {
    fn from(b: BulkSetSubtitleAssignmentBody) -> Self {
        Self {
            target_ids: b.target_ids,
            subtitle_profile_id: b.subtitle_profile_id,
            disabled: b.disabled,
            clear: b.clear,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BulkSetSubtitleAssignmentResponse {
    pub updated_count: usize,
}

impl From<BulkSetSubtitleAssignmentResult> for BulkSetSubtitleAssignmentResponse {
    fn from(r: BulkSetSubtitleAssignmentResult) -> Self {
        Self {
            updated_count: r.updated_count,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MediaSubtitleResponse {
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

impl From<MediaSubtitleView> for MediaSubtitleResponse {
    fn from(v: MediaSubtitleView) -> Self {
        Self {
            id: v.id,
            media_file_id: v.media_file_id,
            source: v.source,
            stream_index: v.stream_index,
            relative_path: v.relative_path,
            language: v.language,
            format: v.format,
            forced: v.forced,
            hearing_impaired: v.hearing_impaired,
            provider_type: v.provider_type,
            provider_sub_id: v.provider_sub_id,
            match_score: v.match_score,
            is_upgradeable: v.is_upgradeable,
            timing_synced: v.timing_synced,
            discovered_at: v.discovered_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MediaFileSubtitlesResponse {
    pub media_file_id: MediaFileId,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub relative_path: String,
    pub audio_languages: Option<String>,
    pub effective_profile: EffectiveSubtitleProfileResponse,
    pub subtitles: Vec<MediaSubtitleResponse>,
}

impl From<MediaFileSubtitlesView> for MediaFileSubtitlesResponse {
    fn from(v: MediaFileSubtitlesView) -> Self {
        Self {
            media_file_id: v.media_file_id,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            relative_path: v.relative_path,
            audio_languages: v.audio_languages,
            effective_profile: v.effective_profile.into(),
            subtitles: v.subtitles.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MissingSubtitleSlotResponse {
    pub language: String,
    pub forced: bool,
    pub hearing_impaired: HearingImpairedPolicy,
    pub min_score: i32,
    pub is_upgrade: bool,
}

impl From<MissingSubtitleSlotView> for MissingSubtitleSlotResponse {
    fn from(v: MissingSubtitleSlotView) -> Self {
        Self {
            language: v.language,
            forced: v.forced,
            hearing_impaired: v.hearing_impaired,
            min_score: v.min_score,
            is_upgrade: v.is_upgrade,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleWantedItemResponse {
    pub media_file_id: MediaFileId,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub library_id: LibraryId,
    pub title: String,
    pub media_type: String,
    pub relative_path: String,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub missing_slots: Vec<MissingSubtitleSlotResponse>,
}

impl From<SubtitleWantedItemView> for SubtitleWantedItemResponse {
    fn from(v: SubtitleWantedItemView) -> Self {
        Self {
            media_file_id: v.media_file_id,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            library_id: v.library_id,
            title: v.title,
            media_type: v.media_type,
            relative_path: v.relative_path,
            season_number: v.season_number,
            episode_number: v.episode_number,
            missing_slots: v.missing_slots.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleWantedPageResponse {
    pub items: Vec<SubtitleWantedItemResponse>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
}

impl From<SubtitleWantedPage> for SubtitleWantedPageResponse {
    fn from(p: SubtitleWantedPage) -> Self {
        Self {
            items: p.items.into_iter().map(Into::into).collect(),
            total: p.total,
            page: p.page,
            page_size: p.page_size,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleSearchCandidateResponse {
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

impl From<SubtitleSearchCandidateView> for SubtitleSearchCandidateResponse {
    fn from(v: SubtitleSearchCandidateView) -> Self {
        Self {
            provider_type: v.provider_type,
            provider_sub_id: v.provider_sub_id,
            language: v.language,
            format: v.format,
            release_name: v.release_name,
            forced: v.forced,
            hearing_impaired: v.hearing_impaired,
            moviehash_match: v.moviehash_match,
            download_token: v.download_token,
            uploader: v.uploader,
            download_count: v.download_count,
            score: v.score,
            meets_threshold: v.meets_threshold,
            score_reasons: v.score_reasons,
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SubtitleSearchBody {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub forced: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct DownloadSubtitleBody {
    pub provider_type: SubtitleProviderType,
    pub provider_sub_id: String,
    pub language: String,
    pub format: SubtitleFormat,
    pub release_name: String,
    #[serde(default)]
    pub forced: bool,
    #[serde(default)]
    pub hearing_impaired: bool,
    #[serde(default)]
    pub moviehash_match: bool,
    pub download_token: String,
    #[serde(default)]
    pub match_score: Option<i32>,
    #[serde(default)]
    pub auto_sync: Option<bool>,
}

impl From<DownloadSubtitleBody> for DownloadSubtitleInput {
    fn from(b: DownloadSubtitleBody) -> Self {
        Self {
            provider_type: b.provider_type,
            provider_sub_id: b.provider_sub_id,
            language: b.language,
            format: b.format,
            release_name: b.release_name,
            forced: b.forced,
            hearing_impaired: b.hearing_impaired,
            moviehash_match: b.moviehash_match,
            download_token: b.download_token,
            match_score: b.match_score,
            auto_sync: b.auto_sync,
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UploadSubtitleBody {
    pub language: String,
    pub format: SubtitleFormat,
    #[serde(default)]
    pub forced: bool,
    #[serde(default)]
    pub hearing_impaired: bool,
    #[serde(default)]
    pub filename: Option<String>,
    pub content_base64: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct BlocklistReplaceSubtitleBody {
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default = "default_true")]
    pub enqueue_search: bool,
}

impl From<BlocklistReplaceSubtitleBody> for BlocklistReplaceSubtitleInput {
    fn from(b: BlocklistReplaceSubtitleBody) -> Self {
        Self {
            reason: b.reason,
            enqueue_search: b.enqueue_search,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleJobQueuedResponse {
    pub job_id: Option<JobId>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleJobsBatchQueuedResponse {
    pub job_ids: Vec<JobId>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SubtitleBackfillBody {
    #[serde(default)]
    pub library_id: Option<LibraryId>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SearchWantedSubtitlesBody {
    pub media_file_ids: Vec<MediaFileId>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct FixSubtitleIssueBody {
    #[serde(default = "default_replace")]
    pub action: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default = "default_true")]
    pub blocklist_current: bool,
}

impl From<FixSubtitleIssueBody> for FixSubtitleIssueInput {
    fn from(b: FixSubtitleIssueBody) -> Self {
        Self {
            action: b.action,
            language: b.language,
            blocklist_current: b.blocklist_current,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FixSubtitleIssueResponse {
    pub issue_id: i64,
    pub media_file_id: MediaFileId,
    pub job_id: Option<JobId>,
    pub action: String,
}

impl From<FixSubtitleIssueResult> for FixSubtitleIssueResponse {
    fn from(r: FixSubtitleIssueResult) -> Self {
        Self {
            issue_id: r.issue_id,
            media_file_id: r.media_file_id,
            job_id: r.job_id,
            action: r.action,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleHistoryResponse {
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

impl From<SubtitleHistoryView> for SubtitleHistoryResponse {
    fn from(v: SubtitleHistoryView) -> Self {
        Self {
            id: v.id,
            media_file_id: v.media_file_id,
            media_item_id: v.media_item_id,
            action: v.action,
            language: v.language,
            forced: v.forced,
            hearing_impaired: v.hearing_impaired,
            provider_type: v.provider_type,
            provider_sub_id: v.provider_sub_id,
            release_name: v.release_name,
            match_score: v.match_score,
            details_json: v.details_json,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubtitleBlocklistResponse {
    pub id: i64,
    pub media_file_id: MediaFileId,
    pub provider_type: SubtitleProviderType,
    pub provider_sub_id: String,
    pub language: String,
    pub reason: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl From<SubtitleBlocklistView> for SubtitleBlocklistResponse {
    fn from(v: SubtitleBlocklistView) -> Self {
        Self {
            id: v.id,
            media_file_id: v.media_file_id,
            provider_type: v.provider_type,
            provider_sub_id: v.provider_sub_id,
            language: v.language,
            reason: v.reason,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Clone, Deserialize, IntoParams)]
pub struct SubtitleAssignmentsQuery {
    #[serde(default)]
    pub library_id: Option<LibraryId>,
    #[serde(default)]
    pub media_item_id: Option<MediaItemId>,
    #[serde(default)]
    pub version_target_id: Option<VersionTargetId>,
}

#[derive(Debug, Clone, Deserialize, IntoParams)]
pub struct SubtitleWantedParams {
    #[serde(default)]
    pub library_id: Option<LibraryId>,
    #[serde(default)]
    pub media_type: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default = "default_page")]
    pub page: u64,
    #[serde(default = "default_page_size")]
    pub page_size: u64,
}

#[derive(Debug, Clone, Deserialize, IntoParams)]
pub struct SubtitleHistoryParams {
    #[serde(default)]
    pub media_item_id: Option<MediaItemId>,
    #[serde(default)]
    pub media_file_id: Option<MediaFileId>,
    #[serde(default = "default_limit")]
    pub limit: u64,
}

#[derive(Debug, Clone, Deserialize, IntoParams)]
pub struct SubtitleBlocklistParams {
    #[serde(default)]
    pub media_file_id: Option<MediaFileId>,
    #[serde(default = "default_limit")]
    pub limit: u64,
}

const fn default_true() -> bool {
    true
}
const fn default_priority() -> i32 {
    100
}
const fn default_min_score() -> i32 {
    70
}
const fn default_upgrade_score() -> i32 {
    100
}
const fn default_upgrade_window() -> i32 {
    30
}
const fn default_hi_policy() -> HearingImpairedPolicy {
    HearingImpairedPolicy::Exclude
}
const fn default_hi_tag_style() -> HiTagStyle {
    HiTagStyle::Sdh
}
const fn default_page() -> u64 {
    1
}
const fn default_page_size() -> u64 {
    25
}
const fn default_limit() -> u64 {
    100
}
fn default_replace() -> String {
    "replace".to_string()
}

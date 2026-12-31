//! Pure domain types, typed IDs, parsers, quality engine, naming templates, and RBAC models.
//!
//! Owns `download_state`, `enums`, `error`, `hygiene`, `ids`, `naming`, `parser`, `permissions`,
//! `quality`, `requests`, and `routing`. Does *not* own database schemas (`marquee-db`),
//! external HTTP adapters (`marquee-integrations`), or application services (`marquee-core`).
//! Invariant: zero `sqlx`/`sea-orm`, zero `axum`, zero `tokio`, and zero HTTP clients.

#![forbid(unsafe_code)]

pub mod artwork;
pub mod download_options;
pub mod download_state;
pub mod enums;
pub mod error;
pub mod hygiene;
pub mod ids;
pub mod naming;
pub mod parser;
pub mod permissions;
pub mod quality;
pub mod requests;
pub mod retention;
pub mod routing;
pub mod subtitles;

pub use artwork::{
    ArtworkFormat, ArtworkKind, ArtworkVariant, ParsedMediaCoverFilename,
    dotnet_ticks_from_unix_millis, is_valid_proxy_filename, parse_collection_cover_filename,
    parse_mediacover_filename, short_revision_from_hash, sidecar_artwork_filename,
    sidecar_season_poster_filename,
};
pub use download_options::DownloadClientOptions;
pub use download_state::{DownloadEvent, DownloadState};
pub use enums::*;
pub use error::{DomainError, InvalidTransitionError, ParseEnumError};
pub use hygiene::{
    DEFAULT_PACKED_ARCHIVE_WAIT_MINS, HygienePolicy, HygieneVerdict, default_blocked_extensions,
    default_blocked_filename_patterns, glob_match_ci, inspect_file_paths, is_archive_extension,
};
pub use ids::*;
pub use permissions::{
    AuthPolicy, LOGIN_IDENTITY_PROVIDERS, Permission, is_login_identity_provider,
};
pub use requests::{
    DEFAULT_QUOTA_WINDOW_DAYS, EffectiveProfileGrant, EffectiveQuotaBucket, EffectiveQuotaLimits,
    MAX_QUOTA_LIMIT, MAX_QUOTA_WINDOW_DAYS, MIN_QUOTA_WINDOW_DAYS, MediaIssueCategory,
    MediaIssueStatus, QuotaGlobalDefaults, QuotaOverrideSpec, RoleProfileGrantSpec,
    UserProfileGrantOverrideSpec, resolve_effective_profile_grants, resolve_effective_quotas,
};
pub use retention::{
    DEFAULT_IN_PROGRESS_GUARD_DAYS, DEFAULT_MAX_CANDIDATES_PER_RUN,
    DEFAULT_MAX_LIBRARY_PERCENT_PER_RUN, DEFAULT_MAX_WATCH_SYNC_STALENESS_HOURS,
    DEFAULT_RETENTION_GRACE_DAYS, MAX_RETENTION_GRACE_DAYS, MIN_RETENTION_GRACE_DAYS,
    RetentionActionConfig, RetentionActionKind, RetentionCandidateState, RetentionConditions,
    RetentionEvalResult, RetentionMatchedCandidate, RetentionPresetId, RetentionPresetSpec,
    RetentionRuleSpec, RetentionSafetyLimits, RetentionScope, RetentionTargetSnapshot,
    RetentionTriggerMode, WatchedByRequesterMode, evaluate_rule_candidates, retention_presets,
};
pub use routing::{
    CollisionAssessment, CompiledRoutingRuleset, EDITION_REGEX_MAX_LEN, EDITION_REGEX_SIZE_LIMIT,
    RoutingConditions, RoutingEvalContext, RoutingEvaluationResult, RoutingRuleSpec,
    RuleEvaluationTrace, SiblingTargetInfo, assess_target_collision, compile_edition_regex,
    evaluate_routing_rules, normalize_resolution_token, profile_strict_resolutions,
    resolve_proposed_label, sanitize_folder_segment,
};
pub use subtitles::{
    AlignOptions, AlignmentResult, AlignmentSegment, OSDB_HASH_CHUNK_BYTES, OSDB_MIN_FILE_BYTES,
    SubtitleCandidateMeta, SubtitleCue, SubtitleProfileItemRule, SubtitleScoreResult,
    SubtitleTargetContext, TimeSpan, align_spans, apply_alignment_to_ass, apply_alignment_to_cues,
    canonicalize_subtitle_language, compute_osdb_moviehash_from_chunks,
    compute_osdb_moviehash_reader, decode_subtitle_to_utf8, format_subtitle_sidecar_filename,
    has_hardcoded_subtitle_tag, is_subtitle_upgradeable, parse_ass_dialogue_spans, parse_srt,
    parse_vtt,
    sanitize_subtitle_text, score_subtitle_candidate, serialize_srt, serialize_vtt,
    shift_ass_timestamps, should_skip_slot_for_audio, subtitle_languages_match,
    to_opensubtitles_lang_code, to_subdl_lang_code, to_subsource_lang_name,
    to_subvault_iso639_2b, validate_subtitle_text,
};

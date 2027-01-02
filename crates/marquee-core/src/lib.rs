//! Core application services, business rules, and transaction boundaries for Marquee v2.
//!
//! Owns the crate module tree, public service/DTO re-exports, and shared input sanitizers
//! (`non_empty_trimmed`, `sanitize_poster_url`). Does *not* own HTTP routing (`marquee-server`),
//! *arr v3 DTO translation (`marquee-arr-v3`), or raw SQL migrations/entities (`marquee-db`).
//! Invariants: Core Kernel modules never import sidecars (`requests`, `invites`, `watchlist`,
//! `import_lists`); sidecars plug into Core via `hooks` and scoped service contracts.

#![forbid(unsafe_code)]

pub mod activity_monitors;
pub mod acquisition;
pub mod arr_migration;
pub mod artwork;
pub mod auth;
pub mod bootstrap;
pub mod catalog;
pub mod config_store;
pub mod crypto;
pub mod error;
pub mod events;
pub mod external_auth;
pub mod hooks;
pub mod http_cache;
pub mod iam;
pub mod import_lists;
pub mod importer;
pub mod invites;
pub mod jobs;
pub mod libraries;
pub mod matchmaker;
pub mod media_fs;
pub mod media_servers;
pub mod mobile_push;
pub mod notifications;
pub mod outbox;
pub mod quality;
pub mod read_models;
pub mod requests;
pub mod retention;
pub mod routing;
pub mod runtime;
pub mod scanner;
pub mod settings;
pub mod subtitles;
pub mod system;
pub mod tags;
pub mod targets;
pub mod watchlist;

pub use marquee_db::{PageRequest, Paginated};
pub use marquee_integrations::http::{
    redact_http_path_secrets, redact_secrets_in_text, redact_url_secrets, redact_urls_in_text,
};
pub use marquee_integrations::{ChannelPublicConfig, ChannelSecretConfig};
pub use acquisition::{
    AcquisitionService, ActivityHistoryFilter, ActivityHistorySortKey, ActivityHistoryView,
    AddBlocklistInput, AutoSearchOutcome, BlocklistEntryView, BlocklistFilter, BlocklistSortKey,
    CachedSearchRelease, CdhCycleSummary, CdhFallbackSearchSpec, DelayedProcessSummary,
    DownloadClientView, DownloadedPathScanRequest, EvaluatedReleaseView, GrabOutcome,
    GrabReleaseRequest, IndexerSearchTelemetry, IndexerView, JOB_COMPLETED_DOWNLOAD_HANDLING,
    JOB_MISSING_UPGRADE_SWEEP, JOB_ORPHAN_DOWNLOADS_AUDIT, JOB_PROCESS_DELAYED_GRABS,
    JOB_PROWLARR_SYNC, JOB_RSS_SYNC, JOB_TARGET_SEARCH, MarkFailedResult, OrphanDeleteFailure,
    OrphanDeleteOutcome, OrphanDownloadsAuditJobHandler, OrphanEntryKind, OrphanEntryView,
    OrphanReportCache, OrphanReportSnapshot, OrphanScanReport, OrphanScanRootCandidate,
    PendingDelayedGrabView, ProwlarrConfigView,
    ProwlarrSyncSummary, ProwlarrTestResult, PushReleaseOutcome, PushReleaseRequest,
    QueueEntryView, QueueStatusView, RemotePathMappingView, RssSyncSummary,
    SaveDownloadClientInput, SaveIndexerInput, SaveProwlarrConfigInput,
    SaveRemotePathMappingInput, SweepSummary, TargetSearchJobHandler,
    TargetSearchResult, TrackedDownloadView,
};
pub use arr_migration::{
    ArrConflictPolicy, ArrCredentialNeededItem, ArrCutoverMode, ArrHistoryWindow,
    ArrInspectRequest, ArrInspectResponse, ArrMigrationEntityDiff, ArrMigrationJobHandler,
    ArrMigrationPlanRequest, ArrMigrationPreview, ArrMigrationReport, ArrMigrationScope,
    ArrMigrationService, ArrMigrationStartResponse, ArrPhase2InfraCounts,
    ArrRootFolderMappingInput, JOB_ARR_MIGRATION,
};
pub use artwork::{
    ArtworkCacheStats, ArtworkService, ArtworkSyncJobHandler, JOB_ARTWORK_SYNC, MediaArtworkRevs,
    SeasonPosterRev, ServedArtwork, SidecarExportSummary,
};
pub use auth::{
    ALL_PERMISSIONS, ActorContext, ApiKeySummary, AuditContext, AuthInvalidation, AuthMethod,
    AuthPolicy, AuthPrincipal, AuthService, CONFIG_KEY_CALENDAR_FEED_TOKEN,
    DEVICE_ACCESS_TOKEN_PREFIX, DEVICE_REFRESH_TOKEN_PREFIX, DeviceCodePollOutcome,
    DeviceCodeResult, DeviceSessionMeta, DeviceSessionTokens, LOGIN_IDENTITY_PROVIDERS,
    PairingQrResult, Permission, ROLE_ADMIN, ROLE_MODERATOR, ROLE_REQUESTER, ROLE_USER,
    ROLE_VIEWER, SetupRequest, is_login_identity_provider,
};
pub use bootstrap::{
    bootstrap_defaults, connect_migrate_and_bootstrap, seed_anime_profiles_if_needed,
    seed_recommended_anime_profiles,
};
pub use catalog::{
    AnimeMappingQuery, AnimeMappingSyncJobHandler, AnimeMappingView, CatalogService,
    CollectionDetail, CollectionPartView, CollectionSummary, EpisodeDetailView, EpisodeListFilter,
    EpisodeSyncSummary, EpisodeView, ExternalIdView, GenreView, ImdbRatingsSyncJobHandler,
    JOB_ANIME_MAPPING_SYNC, JOB_COLLECTION_SYNC, JOB_IMDB_RATINGS_SYNC, JOB_METADATA_REFRESH,
    MediaAliasView,
    MediaCatalogFilter, MediaCreditView, MediaItemDetail, MediaItemSummary, MediaRatingView,
    MovieDetailsView,
    SeasonWithEpisodesView, SeriesDetailsView, UnmatchedCountView, UnmatchedFileView,
    UnmatchedItemView, UnmatchedSummaryView, UpdateCollectionInput, UpdateMediaItemInput,
    UpsertAliasInput,
    UpsertCollectionInput, UpsertCollectionPartInput, UpsertEpisodeInput, UpsertMovieInput,
    UpsertSeasonInput, UpsertSeriesInput,
};
pub use config_store::{ConfigStore, SYSTEM_INSTANCE_ID_SETTING_KEY};
pub use crypto::{SecretKey, SecretKeySource};
pub use error::CoreError;
pub use events::{DomainEvent, EventBus, EventReplayOutcome, SequencedEvent};
pub use external_auth::{
    AuthProvidersSummary, DeviceOidcStartResponse, DevicePlexPollResponse,
    DevicePlexStartResponse, ExternalAuthService, ExternalAuthUsersView, ExternalLinkedUserView,
    ExternalServerUserView, GrantExternalUserInput, JellyfinConnectionTestResult,
    MarqueeUserOptionView, OidcDiscoveryTestResult, OidcStartResponse, PlexAccountLinkPollResponse,
    PlexAccountLinkStatus, PlexLoginPinResponse, PlexLoginPollResponse, plex_identity_token_aad,
};
pub use hooks::{
    FileLifecycleHook, IamLifecycleHook, IdentityLifecycleHook, ImportListMigrationHook,
    MigratedConflictMode, MigratedImportListInput, MigratedImportListOutcome,
    MigratedImportListStatus, RoleDeleteGuard, SubtitleHealthLookup, SubtitleIssueHook,
    SubtitleIssueTarget, SubtitleProviderHealthIssue, TargetLifecycleHook, UserPrivilegeGuard,
};
pub use iam::{
    AuditLogFilter, AuditLogPageResponse, AuditLogView, CreateUserInput, IamService,
    JOB_AUDIT_LOG_PRUNING, JOB_SESSION_CLEANUP, MAX_PREFERENCES_JSON_BYTES,
    PermissionOverrideInput, RoleView, SaveRoleInput, SessionView, UpdateUserInput,
    UserIdentityView, UserRoleAssignmentView, UserView,
};
pub use import_lists::{
    AccountListsOverview, CONFIG_KEY_IMPORT_LISTS_SETTINGS, CreateImportListInput,
    CreatePersonalImportListInput, DEFAULT_MAX_PERSONAL_LISTS_PER_USER, ImportListOAuthPoll,
    ImportListOAuthProviders, ImportListOAuthStart, ImportListService, ImportListSyncOutcome,
    ImportListTestOutcome, ImportListView,
    ImportListsSettings, JOB_IMPORT_LIST_SYNC, JOB_IMPORT_LIST_SYNC_ALL,
    MAX_MAX_PERSONAL_LISTS_PER_USER, MIN_MAX_PERSONAL_LISTS_PER_USER, MultiUserImportListStatus,
    MultiUserSharingMode, SharedImportListPreferenceView, UpdateImportListInput,
    UpdatePersonalImportListInput,
};
pub use importer::{
    BulkOrganizeApplyReport, BulkOrganizeApplyRequest, BulkOrganizePreviewQuery,
    BulkOrganizePreviewResponse, BulkOrganizeTargetFailure, BulkOrganizeTargetPreview,
    CrossSeedOutboxHandler, ImportFileRequest, ImportFileResult, ImportMode, ImportService,
    JOB_ORGANIZE_APPLY,
    JOB_ORGANIZE_APPLY_BULK, JOB_RECYCLE_BIN_CLEANUP, ManualImportCandidateView,
    OrganizeApplyBulkJobHandler,
    OrganizeApplyJobHandler, OrganizeApplyReport, OrganizePreviewItem,
};
pub use invites::{
    AcceptLocalInviteInput, CreateInviteInput, InviteEmailOutboxHandler, InviteService,
    InviteStatus, PublicInvitePreview, UserInviteView, user_invite_code_aad,
};
pub use jobs::{
    EnqueueJobRequest, EnqueueJobResult, JOB_MOBILE_CLEANUP, JobContext, JobEngine, JobHandler,
    JobScheduleView, JobView,
};
pub use libraries::{
    CreateLibraryInput, LibraryService, LibraryTagRef, LibraryView, RootFolderView,
    UpdateLibraryInput,
};
pub use media_fs::{
    CONFIG_KEY_HYGIENE_POLICY, CONFIG_KEY_MEDIA_MANAGEMENT, RecycleBinCleanupSummary, TransferMode,
    TransferOutcome, is_read_only_env_locked,
};
pub use activity_monitors::{
    ActivityMonitorService, ActivityMonitorStatusItem, ActivityMonitorView, ActivityStatusView,
    ActivitySummaryView, AggregatedStreamsView, EnrichedHistoryItem, EnrichedHistoryPage,
    MonitorLiveError, MonitorServerEntry, MonitorStreamEntry, SaveActivityMonitorInput,
    TerminateMonitorStreamInput, aad_activity_monitor_token,
};
pub use matchmaker::{
    CreateMatchmakerRoomInput, MAX_ACTIVE_ROOMS_PER_HOST, MAX_CONCURRENT_ROOMS,
    MAX_ROOM_PARTICIPANTS, MatchmakerMatchView,
    MatchmakerParticipantView, MatchmakerRoomView, MatchmakerService, MatchmakerVoteChoice,
};
pub use media_servers::{
    MediaServerOutboxHandler, MediaServerRefreshOutcome, MediaServerService, MediaServerView,
    SaveMediaServerInput,
};
pub use mobile_push::{
    ALL_MOBILE_CATEGORIES, LiveActivityView, MAX_LIVE_ACTIVITIES_PER_USER,
    MAX_PUSH_DEVICES_PER_USER, MarkInboxReadInput, MobileCleanupJobHandler, MobileCleanupSummary,
    MobileInboxPage, MobileInboxQuery, MobileNotificationInput, MobileNotificationMetadata,
    MobileNotificationView, MobilePushOutboxHandler, MobilePushService, PushDeviceView,
    PushPreferencesView, RegisterLiveActivityInput, RegisterPushDeviceInput,
    TEST_PUSH_COOLDOWN_SECS, TestPushResult, UpdatePushDeviceInput, UpdatePushPreferencesInput,
    aad_mobile_live_activity, aad_mobile_push_device, category_required_permission,
    enqueue_mobile_notification_for_permission_tx, enqueue_mobile_notification_for_users_tx,
    is_in_quiet_hours,
};
pub use notifications::{
    EmailOutboxHandler, NotificationChannelView, NotificationDispatchOutcome,
    NotificationOutboxHandler, NotificationService, SaveNotificationChannelInput,
};
pub use outbox::{
    LoggingOutboxHandler, OUTBOX_TOPIC_CROSS_SEED_WEBHOOK, OUTBOX_TOPIC_EMAIL_SEND,
    OUTBOX_TOPIC_INVITE_EMAIL, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_MOBILE_PUSH,
    OUTBOX_TOPIC_NOTIFICATION_DISPATCH, OutboxBatchSummary, OutboxDispatcher, OutboxEventInput,
    OutboxHandler, RoutingOutboxHandler,
};
pub use quality::{
    CatalogImportSummary, CatalogProfileEntryView, CustomFormatView, DelayProfileView,
    JOB_PROFILE_SYNC, JOB_RECOMPUTE_PROFILE_CUTOFFS, PreferredProtocol, ProfileSyncSourceView,
    QualityDefinitionView, QualityProfileView, QualityService, ReleaseProfileView,
    SaveCustomFormatInput, SaveDelayProfileInput, SaveProfileSyncSourceInput,
    SaveQualityProfileInput, SaveReleaseProfileInput, SyncApplySummary,
    UpdateQualityDefinitionInput,
};
pub use read_models::{
    AnalyticsBucket, AnalyticsOutlierRow, BrowseFacets, BrowseSortField, BrowseTargetCard,
    CalendarEntryView, DashboardRecentActivity, DashboardSummary, DiscoverCreditView,
    DiscoverDetailView, DiscoverEntryView, DiscoverSeasonSummaryView, DiscoverShelfCatalogEntry,
    FacetBucket, LibraryAnalyticsView, LibraryBrowseQuery, LibraryBrowseResponse,
    LibraryStorageSummary, LocalPersonSummaryView, LookupResultView, MatchmakerHouseholdUser,
    MatchmakerOverlapItem, MatchmakerOverlapQuery, MatchmakerOverlapResponseView,
    MobileAdminSummaryView, MobileHomeView, MobileInFlightRequestView, MobileLeavingSoonView,
    MobileResolvedUrlView, PersonCreditItemView, PersonDetailView, PersonSearchResultView,
    PersonalRewindView, PersonalTasteResponseView, PersonalTasteShelfView, ReadModelService,
    RewindBingeHighlight, RewindCrowdPleaser, RewindFormatBucket, RewindGenreBucket,
    RewindPersonHighlight, RewindTastemakerView, RewindTitleHighlight, SaveVirtualLibraryInput,
    ScrubberBucket, SortDirection, TasteShelfKind, TvLookupEnrichment, VirtualLibraryRules,
    VirtualLibraryView, WantedFilter, WantedItemView, WantedPageResponse,
    user_shares_watch_profile,
};
pub use requests::{
    ApproveRequestInput, BulkRequestAction, BulkRequestActionInput, BulkRequestActionItemResult,
    BulkRequestActionResult, CONFIG_KEY_REQUESTS_SETTINGS, CreateMediaIssueInput,
    CreateRequestInput, DeclineRequestInput, GrantedProfileOption, MediaIssueCategory,
    MediaIssueCommentView, MediaIssueCreateResult, MediaIssueListFilter, MediaIssueReplaceResult,
    MediaIssueStatus, MediaIssueSummaryView, MediaIssueView, MediaRequestView, MissingPrequelView,
    QuotaBucketUsage, ReplaceIssueReleaseInput, RequestFileLifecycleHook, RequestFilter,
    RequestOptionsView, RequestSeasonView, RequestService, RequestSettings, RequestSummaryView,
    RequesterOptionView, ResolveMediaIssueInput, RoleRequestPolicyView, SeasonProfileStatus,
    SeasonRequestOption, SeasonRequestOptionStatus, UpdateRequestInput, UpdateRequestSettingsInput,
    UpdateRoleRequestPolicyInput, UpdateUserRequestPolicyInput, UpdateUserRequestPreferencesInput,
    UserQuotaStatus, UserRequestPolicyView, UserRequestPreferencesView,
};
pub use routing::{
    CONFIG_KEY_VERSIONS_SETTINGS, CreateRoutingRuleInput, EvaluateRoutingInput,
    EvaluateRoutingOutput, JOB_ROUTING_RECONCILE_APPLY, ReconcileApplyItem, ReconcileApplyReport,
    ReconcileItemError, ReconcileItemPreview, ReconcilePreviewFilter,
    RoutingReconcileApplyJobHandler, RoutingRuleView, RoutingService, RoutingSuggestion,
    UpdateRoutingRuleInput, VersionsSettings,
};
pub use runtime::AppRuntime;
pub use scanner::{
    JOB_LIBRARY_RESCAN, JOB_LIBRARY_SCAN, JOB_LIBRARY_SCAN_ALL, LibraryScanReport,
    ResolvedPathRescanTargets, ScanOptions, ScannerService, TargetScanReport, UnmatchedFile,
};
pub use settings::{
    AuthSecrets, AuthSettings, AuthSettingsView, AutomationSecrets, AutomationSettings,
    AutomationSettingsView, CONFIG_KEY_AUTH, CONFIG_KEY_AUTH_SECRETS, CONFIG_KEY_AUTOMATION,
    CONFIG_KEY_AUTOMATION_SECRETS, CONFIG_KEY_EMAIL, CONFIG_KEY_EMAIL_SECRETS, CONFIG_KEY_GENERAL,
    CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS, CONFIG_KEY_MOBILE, EmailSecrets,
    EmailSettings, EmailSettingsView, EmailTestOutcome, ForwardAuthConfig, GeneralSettings,
    JellyfinAuthConfig, MAX_UNIFIED_PUSH_ALLOWED_ORIGINS, MetadataSecrets, MetadataSettings,
    MetadataSettingsView, MobileSettings, MobileSettingsView, OidcPublicConfig, PlexAuthConfig,
    SettingsService, TvMazeTestOutcome, UpdateAuthSettingsInput, UpdateAutomationSettingsInput,
    UpdateEmailSettingsInput, UpdateMetadataSettingsInput, resolve_push_relay_token_from_env,
    resolve_push_relay_url_from_env, validate_and_normalize_mobile_settings,
};
pub use system::{
    AppliedDbRestoreSummary, BackupEntryView, BackupKind, BackupPolicy, BackupRestoreSummary,
    ChangelogEntry, DEFAULT_BACKUP_RETENTION_PER_KIND, DiskSpaceView, FsBrowseResult, FsEntryKind,
    FsEntryView,
    HealthCheckItem, HealthSeverity, JOB_CONFIG_BACKUP, KeyRotationSummary, LogFileView,
    LogTailView, PENDING_DB_RESTORE_FILENAME, PENDING_DB_RESTORE_META_FILENAME, SettingDescriptor,
    StagedDbRestoreView, SystemDiagnosticsView, SystemService, SystemStatusView, UpdateCheckView,
    apply_staged_database_restore_if_pending, embedded_changelog, find_setting_descriptor,
    restore_sqlite_database_offline, rotate_database_secret_key, setting_descriptors,
    validate_sqlite_snapshot_file,
};
pub use tags::{TagService, TagSummary};
pub use targets::{
    AddImportExclusionInput, BulkUpdateTargetsInput, CreateVersionTargetInput, ImportExclusionView,
    JOB_TARGET_MOVE, MediaFileListFilter, MediaFileView, MoveCollisionAction, MoveTargetRequest,
    MoveTargetResult, QuickAddMediaInput, QuickAddMediaResult, TargetEpisodeView, TargetListFilter,
    TargetMoveJobHandler, TargetService, UpdateMediaFileInput, UpdateVersionTargetInput,
    UpsertMediaFileInput, VersionTargetDetail, VersionTargetSummary, sanitize_default_folder_name,
};
pub use retention::{
    JOB_RETENTION_EVALUATE, JOB_RETENTION_EXECUTE, JOB_WATCH_ACTIVITY_SYNC, KEEP_TAG_NAME,
    LeavingSoonItemView, RetentionEvalRunSummary, RetentionEvaluateJobHandler,
    RetentionExecRunSummary, RetentionExecuteJobHandler, RetentionHistoryView,
    RetentionPreviewReport, RetentionRuleView, RetentionService, RetentionTargetLifecycleHook,
    SafetyGateStatus, SaveRetentionRuleInput, WatchSyncCursorView, WatchSyncSummary,
};
pub use subtitles::{
    BlocklistReplaceSubtitleInput, BulkSetSubtitleAssignmentInput,
    BulkSetSubtitleAssignmentResult, DEDUP_SUBTITLE_BACKLOG_SWEEP,
    DEDUP_SUBTITLE_INVENTORY_BACKFILL, DiscoveredSidecarSubtitle, DownloadSubtitleInput,
    EffectiveSubtitleProfileView, FixSubtitleIssueInput, FixSubtitleIssueResult,
    JOB_SUBTITLE_BACKLOG_SWEEP, JOB_SUBTITLE_INVENTORY_BACKFILL, JOB_SUBTITLE_POST_IMPORT,
    JOB_SUBTITLE_SYNC_TIMING, MAX_MANUAL_SUBTITLE_UPLOAD_BYTES, ManualUploadSubtitleInput,
    MediaFileSubtitlesView, MediaSubtitleView, MissingSubtitleSlotView, ParsedSidecarTags,
    SaveSubtitleProfileInput, SaveSubtitleProfileItemInput, SaveSubtitleProviderInput,
    SetSubtitleAssignmentInput, SubtitleAssignmentView, SubtitleBackfillSummary,
    SubtitleBacklogSweepJobHandler, SubtitleBlocklistView, SubtitleFileLifecycleHook,
    SubtitleHistoryView, SubtitleInventoryBackfillJobHandler, SubtitlePostImportJobHandler,
    SubtitlePostImportSummary, SubtitleProfileItemView, SubtitleProfileView,
    SubtitleProviderCapabilitiesView, SubtitleProviderTestResult, SubtitleProviderView,
    SubtitleSearchCandidateView, SubtitleService, SubtitleSweepSummary,
    SubtitleSyncTimingJobHandler, SubtitleWantedItemView, SubtitleWantedPage, SubtitleWantedQuery,
    SyncSubtitleResult, TestSubtitleProviderInput, aad_subtitle_provider,
    discover_sidecar_subtitles_for_video, extract_unflagged_forced_subtitles_for_file,
    parse_sidecar_subtitle_tags, rewrite_sidecar_rel_path_for_move, sync_media_file_subtitles_tx,
    write_subtitle_atomic,
};
pub use watchlist::{
    AddWatchlistItemInput, CONFIG_KEY_WATCHLIST_SETTINGS, JOB_MDBLIST_WATCHLIST_SYNC,
    JOB_PLEX_WATCHLIST_SYNC, JOB_TRAKT_WATCHLIST_SYNC, MdbListAccountLinkStatus,
    MdbListWatchlistSyncBatchResult, MdbListWatchlistSyncJobHandler,
    MdbListWatchlistSyncUserResult, PlexWatchlistSyncBatchResult, PlexWatchlistSyncJobHandler,
    PlexWatchlistSyncUserResult, TraktAccountLinkStatus, TraktDeviceLinkPollOutcome,
    TraktDeviceLinkStart, TraktWatchlistSyncBatchResult, TraktWatchlistSyncJobHandler,
    TraktWatchlistSyncUserResult, UpdateWatchlistSettingsInput, WatchlistItemView,
    WatchlistService, WatchlistSettings,
};

const MAX_POSTER_URL_CHARS: usize = 1024;

/// Trims an optional string and returns `None` if it is blank.
pub(crate) fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

/// Validates and sanitizes an optional poster URL (`http(s)://` only, no control chars,
/// no embedded credentials, up to 1024 chars).
pub(crate) fn sanitize_poster_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_POSTER_URL_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    Some(trimmed.to_string())
}

//! External service adapters, provider traits, and outbound HTTP resilience for Marquee v2.
//!
//! Owns pluggable integration modules (`auth_providers`, `downloads`, `indexers`, `lists`,
//! `media_servers`, `metadata`, `notifications`, `quality_sync`, `cross_seed`), `mediainfo`,
//! `http`, and `resilience`. Does *not* own DB tables or orchestration (`marquee-core`).
//! Invariants: 100% `rustls` (zero OpenSSL), zero mutable globals, and SSRF/secret-redaction guards.

#![forbid(unsafe_code)]

pub mod activity_monitors;
pub mod arr_import;
pub mod artwork;
pub mod auth_providers;
pub mod cross_seed;
pub mod downloads;
pub mod email;
pub mod http;
pub mod indexers;
pub mod lists;
pub mod media_servers;
pub mod mediainfo;
pub mod metadata;
pub mod mobile_push;
pub mod notifications;
pub mod quality_sync;
pub mod resilience;
pub mod subtitles;
pub mod update_check;

pub use activity_monitors::{
    ActiveStreamItem, ActivityMonitorArtworkError, ActivityMonitorCapabilities,
    ActivityMonitorClient, ActivityStatsSnapshot, ActivityTrendPoint, HistoryItem, HistoryPage,
    HistoryQuery, MonitorArtworkPayload, MonitorConnectionInfo, MonitorConnectionTestResult,
    MonitorServerSummary, MonitorUserItem, MonitorUserPage, MonitorUserQuery, MonitorViolationItem,
    MonitorViolationPage, MonitorViolationQuery, StreamsSnapshot, StreamsSummary,
    TautulliMonitorClient, TerminateStreamRequest, TerminateStreamResult, TopMediaItem,
    TopUserItem, TracearrMonitorClient, activity_monitor_capabilities,
    build_activity_monitor_client, validate_relative_artwork_path, validate_stream_id,
};
pub use arr_import::{
    ArrBlocklistPage, ArrBlocklistRecord, ArrCollection, ArrConnectionSummary, ArrCoreSnapshot,
    ArrCustomFormat, ArrDelayProfile, ArrDownloadClient, ArrEpisode, ArrEpisodeFile,
    ArrFetchOptions, ArrHistoryPage, ArrHistoryRecord, ArrHistoryWindow, ArrImportClient,
    ArrImportExclusion, ArrImportList, ArrIndexer, ArrInspectSnapshot, ArrMediaManagementConfig,
    ArrMovie, ArrMovieFile, ArrNamingConfig, ArrNotification, ArrPhase2Snapshot,
    ArrQualityDefinition, ArrQualityProfile, ArrReleaseProfile, ArrRemotePathMapping,
    ArrRootFolder, ArrSeries, ArrSourceKind, ArrSystemStatus, ArrTag, MappedArrConnectionOutcome,
    MappedArrCustomFormat, MappedArrDelayProfile, MappedArrDownloadClient, MappedArrHistoryEvent,
    MappedArrImportList, MappedArrIndexer, MappedArrIndexerOutcome, MappedArrMediaFile,
    MappedArrMediaServer, MappedArrNamingOverlay, MappedArrNotification, MappedArrQualityProfile,
    MappedArrReleaseProfile, SourceKindMismatchError, count_prowlarr_managed_indexers,
    decode_indexer_flags_bitmask, is_arr_masked_secret, is_media_server_implementation,
    is_prowlarr_managed_fields, map_arr_connection, map_arr_custom_format, map_arr_delay_profile,
    map_arr_download_client, map_arr_history_record, map_arr_import_list, map_arr_indexer,
    map_arr_media_file_fields, map_arr_naming_and_management, map_arr_quality_profile,
    map_arr_release_profile, normalize_arr_minimum_availability, remap_arr_folder_path,
    validate_arr_naming_template, validate_arr_relative_path,
};
pub use artwork::{
    ARTWORK_FETCH_TIMEOUT, ArtworkFetchError, ArtworkFetchPolicy, BANNER_MAX_H, BANNER_MAX_W,
    CLEARLOGO_MAX_H, CLEARLOGO_MAX_W, FANART_MAX_H, FANART_MAX_W, FetchedArtwork, JPEG_QUALITY,
    MAX_ARTWORK_DOWNLOAD_BYTES, MAX_DECODE_ALLOC_BYTES, MAX_IMAGE_DIMENSION, MAX_IMAGE_PIXELS,
    POSTER_MAX_H, POSTER_MAX_W, ProcessedArtworkVariant, ProxyImageResult,
    fetch_and_process_artwork, fetch_and_process_artwork_with_policy,
    fetch_and_process_proxy_image, process_artwork_bytes,
};
pub use auth_providers::{
    OidcDiscoveryDoc, OidcHttpClient, OidcHttpError, OidcTokenAuthMethod, OidcTokenExchangeRequest,
    OidcTokenResponse,
};
pub use cross_seed::send_cross_seed_webhook;
pub use downloads::{
    AddDownloadRequest, AddDownloadResult, ClientCapabilities, ClientConnection, ClientTestResult,
    DownloadClient, HttpDownloadClient, QueueItem, RemotePathMappingRule, ResolvedNzbPayload,
    ResolvedTorrentPayload, TorrentFileEntry, apply_remote_path_mappings, build_download_client,
    client_capabilities, client_external_ids_match, client_protocol, extract_magnet_infohash,
    is_blackhole, looks_like_nzb_xml, normalize_client_tags, resolve_nzb_payload_with_proxy,
    resolve_torrent_payload, resolve_torrent_payload_with_proxy,
};
pub use email::{
    EmailMessage, InviteEmailParams, RenderedEmail, SmtpClient, SmtpConfig, SmtpEncryption,
    SmtpError, SmtpSecrets, escape_html, render_invite_email, render_notification_email,
    render_test_email, sanitize_header_value, validate_email_address, validate_smtp_host,
};
pub use http::{
    HttpClientFactory, configured_env_proxy_url, is_blocked_metadata_ip, redact_additional_params,
    redact_url_secrets, redact_urls_in_text, reject_cloud_metadata_url, resolve_and_check_ssrf,
    same_url_origin, same_url_origin_and_path, validate_base_url,
};
pub use indexers::{
    HttpIndexerClient, IndexerCapabilities, IndexerCategory, IndexerClient, IndexerConfig,
    IndexerError, ProwlarrClient, ProwlarrSnapshot, ProwlarrSystemStatus, ProwlarrTag, RawRelease,
    SearchQueryParams, SyncedProwlarrIndexer, build_api_url_with_path, fetch_rss_feed,
    indexer_matches_tags, is_prowlarr_proxy_url, normalize_torznab_flag, parse_caps_xml,
    parse_rss_xml, probe_capabilities, resolve_search_categories, sanitize_indexer_search_query,
    search_indexer,
};
pub use lists::{
    AniListImportConfig, AniListImportListProvider, AniListWatchStatus, CustomJsonImportConfig,
    CustomJsonImportListProvider, CustomRssImportConfig, CustomRssImportListProvider,
    DEFAULT_ANILIST_GRAPHQL_URL, DEFAULT_MAL_BASE_URL, DEFAULT_SIMKL_BASE_URL, ExternalListItem,
    ExternalListSummary, ImportListCapabilities, ImportListProvider, ImportListProviderClient,
    LetterboxdImportConfig, LetterboxdImportListProvider, MalApiUnauthorizedError, MalWatchStatus,
    MdbListImportConfig,
    MdbListImportListProvider, MyAnimeListImportConfig, MyAnimeListImportListProvider,
    PlexImportConfig, PlexImportListProvider, PlexImportMode, RelayCallbackStart,
    RelayMdbListDeviceStart, RelayOAuthClient, RelayOAuthPollResult, RelayOAuthProviders,
    RelayOAuthToken, RelaySimklPinStart, RelaySimklPollResult, RelayTmdbPollResult, RelayTmdbStart,
    RssParseOptions, SimklImportConfig, SimklImportListProvider, SimklListKind, SimklMediaScope,
    TmdbImportConfig, TmdbImportListKind, TmdbImportListProvider, TmdbMediaScope, TmdbPersonRole,
    TraktImportConfig, TraktImportListKind, TraktImportListProvider, TraktMediaScope,
    build_import_list_provider, import_list_capabilities, parse_feed_xml,
    parse_letterboxd_username, parse_tmdb_numeric_target, validate_custom_auth_header_name,
    validate_custom_auth_header_value, validate_feed_url, validate_plex_rss_url,
    validate_provider_config,
};
pub use media_servers::{
    DEFAULT_PLEX_DISCOVER_BASE_URL, HttpMediaServerClient, JellyfinAuthClient, JellyfinAuthError,
    JellyfinAuthenticatedUser, JellyfinDirectoryUser, JellyfinMediaServerClient,
    JellyfinPublicInfo, MediaServerCapabilities, MediaServerClient, MediaServerConfig,
    MediaServerContext, MediaServerEvent, MediaServerSectionCache, MediaServerTestResult,
    PathMapping, PlexDiscoveryStore, PlexMediaServerClient, PlexPinCreated, PlexSectionCache,
    PlexTvClient, PlexTvError, PlexUserProfile, PlexWatchlistClient, PlexWatchlistEntry,
    PlexWatchlistError, PlexWatchlistFetchResult, PlexWatchlistGuids, RemoteLibraryInfo,
    SiloMediaServerClient, apply_path_mappings, build_media_server_client,
    media_server_capabilities, mediabrowser_auth_header, parse_plex_guid_strings,
};
pub use mediainfo::{
    MediaInfoProber, ProbeError, ProbedMediaInfo, ffprobe_available, parse_ffprobe_json,
};
pub use metadata::{
    AniListMediaInfo, AniListNextAiring, AniListRelation, AnimeClient, AnimeCourAiring,
    ConditionalFetch, CorrelatedEpisodeUpdate, DEFAULT_MDBLIST_BASE_URL, FribbEntry, FribbIndex,
    FribbSyncResult,
    MdbListApiError, MdbListApiErrorKind, MdbListClient, MdbListItem, MdbListItemsPage,
    MdbListSummary, MdbListTarget, MdbListTestOutcome, MdbListUserInfo,
    ShowEpisodeKey, TMDB_PROFILE_BASE, DEFAULT_TMDB_V4_BASE_URL, TmdbClient,
    TmdbCollectionDetails,
    TmdbCollectionPart, TmdbCreditPerson, TmdbDiscoverEntry, TmdbDiscoverPage,
    TmdbEpisodeGroupDetails, TmdbEpisodeGroupSeason, TmdbEpisodeGroupSummary, TmdbEpisodeSummary, TmdbMovieDetails,
    TmdbMultiSearchResult, TmdbPersonCreditEntry, TmdbPersonDetails, TmdbPersonSearchResult,
    TmdbPreferences, TmdbSearchResult, TmdbSeasonSummary, TmdbTestOutcome, TmdbTvDetails,
    TmdbV4ListSummary, TmdbV4UserClient,
    DEFAULT_TRAKT_BASE_URL, ParsedTraktListTarget, TraktApiError, TraktApiErrorKind,
    TraktChartType, TraktClient, TraktDeviceCode, TraktDevicePollResult, TraktItem, TraktItemsPage,
    TraktLastActivities, TraktListSummary, TraktMediaKind, TraktOAuthToken, TraktPeriod,
    TraktQueryFilters, TraktTestOutcome, TraktUserFeed, TraktUserProfile, parse_trakt_list_url,
    TvMazeClient, TvMazeEpisodeAir, TvMazeShowMeta, TvdbClient, TvdbEpisode, TvdbPreferences,
    TvdbSearchResult, TvdbSeasonSummary, TvdbSeriesExtended, TvdbTestOutcome, TvdbUpdateRecord,
    bcp47_to_tvdb_lang, iso2_to_tvdb_country,
    XemEpisodeMapping, collect_unique_aliases, correlate_anime_episodes, episode_group_type_label,
    normalize_episode_ordering,
};
pub use mobile_push::{
    ApnsAlertRelayRequest, ApnsEnvironment, ApnsLiveActivityEvent, ApnsLiveActivityRelayRequest,
    FcmDataRelayRequest, LiveActivityContentState, LiveActivityStage, MAX_PUSH_CIPHERTEXT_BYTES,
    MAX_PUSH_PLAINTEXT_BYTES, MAX_RELAY_BODY_BYTES, MobilePushError, PushDeliveryOutcome,
    PushEnvelope, PushPriority, PushRelayClient, PushRelayProvidersStatus, PushRelayStatusResponse,
    RelaySendPayload, UnifiedPushClient, encrypt_web_push, normalize_allowed_origin,
    validate_auth_secret, validate_mobile_deep_link, validate_p256dh_public_key,
    validate_unified_push_endpoint, validate_unified_push_endpoint_live,
};
pub use notifications::{
    AppriseChannel, ChannelPublicConfig, ChannelSecretConfig, CustomScriptChannel, DiscordChannel,
    EmailChannel, GotifyChannel, HttpNotificationChannel, MAX_EMAIL_RECIPIENTS, NotificationChannel,
    NotificationChannelCapabilities, NotificationEvent, NotificationPayload, NtfyChannel,
    PushoverChannel, TelegramChannel, WebhookChannel, build_notification_channel,
    build_notification_channel_with_data_dir, hmac_sha256_hex, notification_channel_capabilities,
    validate_email_recipients,
};
pub use quality_sync::{
    BadGroupsFeedOverrides, BadGroupsFetchResult, CatalogKind, CatalogProfileEntry,
    ParsedRawPayload, QualitySyncClient, QualitySyncResult, SeaDexClient, SeaDexEntry,
    SeaDexRelease, SyncedCustomFormat, SyncedQualityProfile, extract_groups_from_custom_body,
    extract_groups_from_dictionarry_yaml, extract_groups_from_trash_json, fetch_bad_groups_feed,
    fetch_bad_groups_feed_with_resilience, map_arr_numeric_field, map_trash_implementation,
    match_release_to_seadex, slug_from_url, slugify,
};
pub use resilience::{HttpResilience, is_transient_status};
pub use subtitles::{
    AnimeToshoProvider, DownloadedSubtitle, JimakuProvider, MAX_ARCHIVE_ENTRIES,
    MAX_COMPRESSED_BYTES, MAX_SUBTITLE_DOWNLOAD_BYTES, MAX_SUBTITLE_JSON_BYTES,
    MAX_UNCOMPRESSED_BYTES, MAX_XZ_DICT_MEMORY_KIB, OpenSubtitlesProvider, ProviderSubtitleHit,
    SubDlProvider, SubSourceProvider, SubtitleProvider, SubtitleProviderCapabilities,
    SubtitleProviderConfig, SubtitleProviderError, SubtitleSearchQuery, SubvaultProvider,
    build_subtitle_provider, extract_audio_speech_spans, extract_subtitle_payload,
    extract_subtitle_payload_async, parse_silencedetect_to_speech_spans,
    subtitle_provider_capabilities,
};
pub use update_check::{
    BranchUpdateFetchResult, BranchUpdateInfo, DEFAULT_GITHUB_API_BASE, DEFAULT_GITHUB_RAW_BASE,
    DEFAULT_UPDATE_REPO_NAME, DEFAULT_UPDATE_REPO_OWNER, RemoteChangelogEntry,
    check_github_branch_update, parse_workspace_cargo_version, validate_update_branch,
};

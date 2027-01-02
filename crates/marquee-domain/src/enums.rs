//! Canonical closed domain enums serialized across DB columns, `/api/v1/*`, and OpenAPI schemas.
//!
//! Owns `MediaType`, `VirtualMediaType`, `SeriesType`, `EpisodeOrdering`, `MinimumAvailability`,
//! `MonitorPreset`, `ScanProfileMode`, `ScanLabelMode`, `SourceKind`, `ExternalIdProvider`,
//! `ProfileMode`, and related string-backed enums. Does *not* own RBAC enums (`permissions.rs`)
//! or download states (`download_state.rs`). Invariant: case-insensitive `FromStr` + snake_case `serde`/`utoipa` parity.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::ParseEnumError;

macro_rules! define_str_enum {
    (
        $name:ident, $kind:literal {
            $( $variant:ident => $str_val:literal ),+ $(,)?
        }
    ) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $(
                #[serde(rename = $str_val)]
                #[schema(rename = $str_val)]
                $variant,
            )+
        }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $str_val, )+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = ParseEnumError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let trimmed = s.trim();
                $(
                    if trimmed.eq_ignore_ascii_case($str_val) {
                        return Ok(Self::$variant);
                    }
                )+
                Err(ParseEnumError::new($kind, s))
            }
        }
    };
}

define_str_enum!(MediaType, "media_type" {
    Movie => "movie",
    Series => "series",
    Anime => "anime",
});

define_str_enum!(VirtualMediaType, "virtual_media_type" {
    Any => "any",
    Movie => "movie",
    Series => "series",
    Anime => "anime",
});

define_str_enum!(SeriesType, "series_type" {
    Standard => "standard",
    Daily => "daily",
    Anime => "anime",
});

define_str_enum!(EpisodeOrdering, "episode_ordering" {
    TmdbAired => "tmdb_aired",
    TmdbEpisodeGroup => "tmdb_episode_group",
    Absolute => "absolute",
    TvdbAired => "tvdb_aired",
});

define_str_enum!(MinimumAvailability, "minimum_availability" {
    Announced => "announced",
    InCinemas => "in_cinemas",
    Released => "released",
});

define_str_enum!(MonitorPreset, "monitor_preset" {
    All => "all",
    Future => "future",
    Missing => "missing",
    Existing => "existing",
    FirstSeason => "first_season",
    LatestSeason => "latest_season",
    Pilot => "pilot",
    None => "none",
});

define_str_enum!(ScanProfileMode, "scan_quality_profile_mode" {
    None => "none",
    LibraryDefault => "library_default",
    Explicit => "explicit",
    BestMatch => "best_match",
});

define_str_enum!(ScanLabelMode, "scan_label_mode" {
    Auto => "auto",
    LibraryName => "library_name",
    Default => "default",
    Custom => "custom",
});

#[allow(clippy::derivable_impls)]
impl Default for ScanLabelMode {
    fn default() -> Self {
        Self::Auto
    }
}

define_str_enum!(SourceKind, "source_kind" {
    Manual => "manual",
    Scan => "scan",
    Collection => "collection",
    ArrApi => "arr_api",
});

define_str_enum!(ExternalIdProvider, "external_id_provider" {
    TmdbMovie => "tmdb_movie",
    TmdbTv => "tmdb_tv",
    Tvdb => "tvdb",
    Imdb => "imdb",
    Tvmaze => "tvmaze",
    Anilist => "anilist",
    Anidb => "anidb",
    Mal => "mal",
});

impl ExternalIdProvider {
    /// Returns the canonical TMDB external ID provider (`TmdbMovie` vs `TmdbTv`) for a media type.
    #[must_use]
    pub const fn tmdb_for(media_type: MediaType) -> Self {
        match media_type {
            MediaType::Movie => Self::TmdbMovie,
            MediaType::Series | MediaType::Anime => Self::TmdbTv,
        }
    }
}

define_str_enum!(ProfileMode, "profile_mode" {
    Simple => "simple",
    Advanced => "advanced",
});

define_str_enum!(DownloadProtocol, "download_protocol" {
    Torrent => "torrent",
    Usenet => "usenet",
});

define_str_enum!(PreferredProtocol, "preferred_protocol" {
    Usenet => "usenet",
    Torrent => "torrent",
    None => "none",
});

define_str_enum!(IndexerProtocol, "indexer_protocol" {
    Newznab => "newznab",
    Torznab => "torznab",
    TorrentRss => "torrent_rss",
});

define_str_enum!(DownloadClientType, "download_client_type" {
    Qbittorrent => "qbittorrent",
    Transmission => "transmission",
    Deluge => "deluge",
    Rtorrent => "rtorrent",
    Sabnzbd => "sabnzbd",
    Nzbget => "nzbget",
    TorrentBlackhole => "torrent_blackhole",
    UsenetBlackhole => "usenet_blackhole",
});

define_str_enum!(FreeleechMode, "freeleech_mode" {
    None => "none",
    Prefer => "prefer",
    Only => "only",
});

define_str_enum!(DelayedGrabState, "delayed_grab_state" {
    Pending => "pending",
    Grabbed => "grabbed",
    Superseded => "superseded",
    Cancelled => "cancelled",
});

define_str_enum!(ActivityEventType, "activity_event_type" {
    Grabbed => "grabbed",
    Imported => "imported",
    Upgraded => "upgraded",
    Failed => "failed",
    Blocklisted => "blocklisted",
    ImportFailed => "import_failed",
    Relocated => "relocated",
    Deleted => "deleted",
});

define_str_enum!(MediaServerType, "media_server_type" {
    Plex => "plex",
    Jellyfin => "jellyfin",
    Emby => "emby",
    Silo => "silo",
});

define_str_enum!(NotificationChannelType, "notification_channel_type" {
    Discord => "discord",
    Ntfy => "ntfy",
    Gotify => "gotify",
    Pushover => "pushover",
    Telegram => "telegram",
    Webhook => "webhook",
    Apprise => "apprise",
    CustomScript => "custom_script",
    Email => "email",
});

define_str_enum!(PermissionEffect, "permission_effect" {
    Grant => "grant",
    Deny => "deny",
});

define_str_enum!(QueueClass, "queue_class" {
    DiskIo => "disk_io",
    ExternalApi => "external_api",
    Fast => "fast",
});

define_str_enum!(JobState, "job_state" {
    Queued => "queued",
    Running => "running",
    Succeeded => "succeeded",
    Failed => "failed",
    Cancelled => "cancelled",
});

define_str_enum!(OutboxState, "outbox_state" {
    Pending => "pending",
    Processing => "processing",
    Sent => "sent",
    Dead => "dead",
});

define_str_enum!(RoutingMode, "routing_mode" {
    Auto => "auto",
    Pinned => "pinned",
});

define_str_enum!(ImportConflictPolicy, "import_conflict_policy" {
    WarnKeepCurrent => "warn_keep_current",
    KeepBothDisambiguate => "keep_both_disambiguate",
    ReplaceExisting => "replace_existing",
});

define_str_enum!(RoutingStage, "routing_stage" {
    Add => "add",
    Import => "import",
    Retag => "retag",
    Reconcile => "reconcile",
});

define_str_enum!(HdrMatchMode, "hdr_match_mode" {
    Any => "any",
    HdrOnly => "hdr_only",
    SdrOnly => "sdr_only",
});

#[allow(clippy::derivable_impls)]
impl Default for HdrMatchMode {
    fn default() -> Self {
        Self::Any
    }
}

define_str_enum!(RuleMediaScope, "rule_media_scope" {
    Any => "any",
    Movie => "movie",
    Series => "series",
    Anime => "anime",
});

#[allow(clippy::derivable_impls)]
impl Default for RuleMediaScope {
    fn default() -> Self {
        Self::Any
    }
}

impl RuleMediaScope {
    pub fn matches_media_type(self, media_type: MediaType) -> bool {
        match self {
            Self::Any => true,
            Self::Movie => media_type == MediaType::Movie,
            Self::Series => media_type == MediaType::Series,
            Self::Anime => media_type == MediaType::Anime,
        }
    }

    pub fn from_media_type(media_type: MediaType) -> Self {
        match media_type {
            MediaType::Movie => Self::Movie,
            MediaType::Series => Self::Series,
            MediaType::Anime => Self::Anime,
        }
    }
}

define_str_enum!(MonitorNewItems, "monitor_new_items" {
    All => "all",
    None => "none",
});

#[allow(clippy::derivable_impls)]
impl Default for MonitorNewItems {
    fn default() -> Self {
        Self::All
    }
}

define_str_enum!(PropersRepacksPolicy, "propers_repacks_policy" {
    PreferAndUpgrade => "prefer_and_upgrade",
    DoNotUpgrade => "do_not_upgrade",
    DoNotPrefer => "do_not_prefer",
});

#[allow(clippy::derivable_impls)]
impl Default for PropersRepacksPolicy {
    fn default() -> Self {
        Self::PreferAndUpgrade
    }
}

define_str_enum!(VersionFolderLayout, "version_folder_layout" {
    SharedFolder => "shared_folder",
    SeparateFolders => "separate_folders",
});

define_str_enum!(CollisionLevel, "collision_level" {
    None => "none",
    LibrarySibling => "library_sibling",
    PathOrLabelCollision => "path_or_label_collision",
});

define_str_enum!(RequestStatus, "request_status" {
    Pending => "pending",
    Approved => "approved",
    Processing => "processing",
    PartiallyAvailable => "partially_available",
    Available => "available",
    Declined => "declined",
    Cancelled => "cancelled",
    Failed => "failed",
    Archived => "archived",
});

impl RequestStatus {
    /// Returns `true` when this request counts as active (blocks duplicates and consumes quota).
    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Pending
                | Self::Approved
                | Self::Processing
                | Self::PartiallyAvailable
                | Self::Available
        )
    }

    /// Returns `true` when this request consumes a rolling-window quota slot.
    pub const fn counts_toward_quota(self) -> bool {
        self.is_active()
    }

    /// Returns `true` when incoming file imports should reconcile this request's availability.
    pub const fn is_open_for_reconcile(self) -> bool {
        matches!(
            self,
            Self::Approved | Self::Processing | Self::PartiallyAvailable
        )
    }
}

define_str_enum!(RequestSource, "request_source" {
    Manual => "manual",
    PlexWatchlist => "plex_watchlist",
    MdbListWatchlist => "mdblist_watchlist",
    TraktWatchlist => "trakt_watchlist",
    ImportList => "import_list",
});

#[allow(clippy::derivable_impls)]
impl Default for RequestSource {
    fn default() -> Self {
        Self::Manual
    }
}

define_str_enum!(WatchlistSource, "watchlist_source" {
    Local => "local",
    Plex => "plex",
    MdbList => "mdblist",
    Trakt => "trakt",
});

define_str_enum!(ImportListProviderType, "import_list_provider" {
    MdbList => "mdblist",
    Trakt => "trakt",
    Tmdb => "tmdb",
    Plex => "plex",
    Letterboxd => "letterboxd",
    CustomJson => "custom_json",
    CustomRss => "custom_rss",
    Simkl => "simkl",
    AniList => "anilist",
    MyAnimeList => "myanimelist",
});

define_str_enum!(ImportListAction, "import_list_action" {
    BrowseOnly => "browse_only",
    AddToLibrary => "add_to_library",
    CreateRequest => "create_request",
});

#[allow(clippy::derivable_impls)]
impl Default for ImportListAction {
    fn default() -> Self {
        Self::BrowseOnly
    }
}

define_str_enum!(ImportListMediaFilter, "import_list_media_filter" {
    All => "all",
    Movie => "movie",
    Series => "series",
    Anime => "anime",
});

#[allow(clippy::derivable_impls)]
impl Default for ImportListMediaFilter {
    fn default() -> Self {
        Self::All
    }
}

define_str_enum!(RatingSource, "rating_source" {
    RtCritics => "rt_critics",
    RtAudience => "rt_audience",
    Metacritic => "metacritic",
    Letterboxd => "letterboxd",
    Trakt => "trakt",
    Mal => "mal",
    RogerEbert => "rogerebert",
    MdbList => "mdblist",
});

define_str_enum!(TvQuotaMode, "tv_quota_mode" {
    Series => "series",
    Season => "season",
});

#[allow(clippy::derivable_impls)]
impl Default for TvQuotaMode {
    fn default() -> Self {
        Self::Series
    }
}

define_str_enum!(EpisodeTitleRequired, "episode_title_required" {
    Always => "always",
    BulkSeasonReleases => "bulk_season_releases",
    Never => "never",
});

#[allow(clippy::derivable_impls)]
impl Default for EpisodeTitleRequired {
    fn default() -> Self {
        Self::Never
    }
}

define_str_enum!(ImportListSyncLevel, "import_list_sync_level" {
    Disabled => "disabled",
    LogOnly => "log_only",
    Unmonitor => "unmonitor",
    RemoveAndKeepFiles => "remove_and_keep_files",
});

#[allow(clippy::derivable_impls)]
impl Default for ImportListSyncLevel {
    fn default() -> Self {
        Self::Disabled
    }
}

define_str_enum!(UsenetPriority, "usenet_priority" {
    Default => "default",
    Paused => "paused",
    Low => "low",
    Normal => "normal",
    High => "high",
    Force => "force",
});

#[allow(clippy::derivable_impls)]
impl Default for UsenetPriority {
    fn default() -> Self {
        Self::Default
    }
}

define_str_enum!(QbitContentLayout, "qbit_content_layout" {
    Original => "original",
    Subfolder => "subfolder",
    NoSubfolder => "no_subfolder",
});

define_str_enum!(SubtitleProviderType, "subtitle_provider_type" {
    OpenSubtitles => "opensubtitles",
    SubDl => "subdl",
    SubSource => "subsource",
    Subvault => "subvault",
    AnimeTosho => "animetosho",
    Jimaku => "jimaku",
});

define_str_enum!(SubtitleFormat, "subtitle_format" {
    Srt => "srt",
    Ass => "ass",
    Vtt => "vtt",
    Pgs => "pgs",
    Vobsub => "vobsub",
    Cc => "cc",
    Other => "other",
});

define_str_enum!(SubtitleSource, "subtitle_source" {
    Embedded => "embedded",
    Sidecar => "sidecar",
    Provider => "provider",
    Manual => "manual",
    Extracted => "extracted",
});

define_str_enum!(HearingImpairedPolicy, "hearing_impaired_policy" {
    Exclude => "exclude",
    Prefer => "prefer",
    Only => "only",
    Any => "any",
});

define_str_enum!(HiTagStyle, "hi_tag_style" {
    Sdh => "sdh",
    Hi => "hi",
    Cc => "cc",
});

define_str_enum!(SubtitleHistoryAction, "subtitle_history_action" {
    Downloaded => "downloaded",
    Upgraded => "upgraded",
    Synced => "synced",
    Extracted => "extracted",
    Uploaded => "uploaded",
    Deleted => "deleted",
    Blocklisted => "blocklisted",
});

define_str_enum!(SubtitleAssignmentScope, "subtitle_assignment_scope" {
    Library => "library",
    MediaItem => "media_item",
    VersionTarget => "version_target",
});

define_str_enum!(ActivityMonitorType, "activity_monitor_type" {
    Tracearr => "tracearr",
    Tautulli => "tautulli",
});

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_roundtrip<T>(variants: &[T])
    where
        T: Copy + fmt::Debug + fmt::Display + PartialEq + FromStr + Serialize + for<'de> Deserialize<'de>,
        <T as FromStr>::Err: fmt::Debug,
    {
        for &v in variants {
            let s = v.to_string();
            assert_eq!(T::from_str(&s).unwrap(), v);
            assert_eq!(T::from_str(&s.to_ascii_uppercase()).unwrap(), v);
            assert_eq!(T::from_str(&format!("  {s}  ")).unwrap(), v);
            let json = serde_json::to_string(&v).unwrap();
            assert_eq!(json, format!("\"{s}\""));
            let back: T = serde_json::from_str(&json).unwrap();
            assert_eq!(back, v);
        }
        assert!(T::from_str("__invalid_enum_variant__").is_err());
    }

    #[test]
    fn all_domain_enums_roundtrip_str_and_serde() {
        assert_roundtrip(&[MediaType::Movie, MediaType::Series, MediaType::Anime]);
        assert_roundtrip(&[
            VirtualMediaType::Any,
            VirtualMediaType::Movie,
            VirtualMediaType::Series,
            VirtualMediaType::Anime,
        ]);
        assert_roundtrip(&[SeriesType::Standard, SeriesType::Daily, SeriesType::Anime]);
        assert_roundtrip(&[
            EpisodeOrdering::TmdbAired,
            EpisodeOrdering::TmdbEpisodeGroup,
            EpisodeOrdering::Absolute,
            EpisodeOrdering::TvdbAired,
        ]);
        assert_roundtrip(&[
            MinimumAvailability::Announced,
            MinimumAvailability::InCinemas,
            MinimumAvailability::Released,
        ]);
        assert_roundtrip(&[
            MonitorPreset::All,
            MonitorPreset::Future,
            MonitorPreset::Missing,
            MonitorPreset::Existing,
            MonitorPreset::FirstSeason,
            MonitorPreset::LatestSeason,
            MonitorPreset::Pilot,
            MonitorPreset::None,
        ]);
        assert_roundtrip(&[
            ScanProfileMode::None,
            ScanProfileMode::LibraryDefault,
            ScanProfileMode::Explicit,
            ScanProfileMode::BestMatch,
        ]);
        assert_roundtrip(&[
            ScanLabelMode::Auto,
            ScanLabelMode::LibraryName,
            ScanLabelMode::Default,
            ScanLabelMode::Custom,
        ]);
        assert_roundtrip(&[
            SourceKind::Manual,
            SourceKind::Scan,
            SourceKind::Collection,
            SourceKind::ArrApi,
        ]);
        assert_roundtrip(&[
            ExternalIdProvider::TmdbMovie,
            ExternalIdProvider::TmdbTv,
            ExternalIdProvider::Tvdb,
            ExternalIdProvider::Imdb,
            ExternalIdProvider::Tvmaze,
            ExternalIdProvider::Anilist,
            ExternalIdProvider::Anidb,
            ExternalIdProvider::Mal,
        ]);
        assert_roundtrip(&[ProfileMode::Simple, ProfileMode::Advanced]);
        assert_roundtrip(&[DownloadProtocol::Torrent, DownloadProtocol::Usenet]);
        assert_roundtrip(&[
            PreferredProtocol::Usenet,
            PreferredProtocol::Torrent,
            PreferredProtocol::None,
        ]);
        assert_roundtrip(&[
            IndexerProtocol::Newznab,
            IndexerProtocol::Torznab,
            IndexerProtocol::TorrentRss,
        ]);
        assert_roundtrip(&[
            DownloadClientType::Qbittorrent,
            DownloadClientType::Transmission,
            DownloadClientType::Deluge,
            DownloadClientType::Rtorrent,
            DownloadClientType::Sabnzbd,
            DownloadClientType::Nzbget,
            DownloadClientType::TorrentBlackhole,
            DownloadClientType::UsenetBlackhole,
        ]);
        assert_roundtrip(&[FreeleechMode::None, FreeleechMode::Prefer, FreeleechMode::Only]);
        assert_roundtrip(&[
            DelayedGrabState::Pending,
            DelayedGrabState::Grabbed,
            DelayedGrabState::Superseded,
            DelayedGrabState::Cancelled,
        ]);
        assert_roundtrip(&[
            ActivityEventType::Grabbed,
            ActivityEventType::Imported,
            ActivityEventType::Upgraded,
            ActivityEventType::Failed,
            ActivityEventType::Blocklisted,
            ActivityEventType::ImportFailed,
            ActivityEventType::Relocated,
            ActivityEventType::Deleted,
        ]);
        assert_roundtrip(&[
            MediaServerType::Plex,
            MediaServerType::Jellyfin,
            MediaServerType::Emby,
            MediaServerType::Silo,
        ]);
        assert_roundtrip(&[
            NotificationChannelType::Discord,
            NotificationChannelType::Ntfy,
            NotificationChannelType::Gotify,
            NotificationChannelType::Pushover,
            NotificationChannelType::Telegram,
            NotificationChannelType::Webhook,
            NotificationChannelType::Apprise,
            NotificationChannelType::CustomScript,
            NotificationChannelType::Email,
        ]);
        assert_roundtrip(&[PermissionEffect::Grant, PermissionEffect::Deny]);
        assert_roundtrip(&[QueueClass::DiskIo, QueueClass::ExternalApi, QueueClass::Fast]);
        assert_roundtrip(&[
            JobState::Queued,
            JobState::Running,
            JobState::Succeeded,
            JobState::Failed,
            JobState::Cancelled,
        ]);
        assert_roundtrip(&[
            OutboxState::Pending,
            OutboxState::Processing,
            OutboxState::Sent,
            OutboxState::Dead,
        ]);
        assert_roundtrip(&[RoutingMode::Auto, RoutingMode::Pinned]);
        assert_roundtrip(&[
            ImportConflictPolicy::WarnKeepCurrent,
            ImportConflictPolicy::KeepBothDisambiguate,
            ImportConflictPolicy::ReplaceExisting,
        ]);
        assert_roundtrip(&[
            RoutingStage::Add,
            RoutingStage::Import,
            RoutingStage::Retag,
            RoutingStage::Reconcile,
        ]);
        assert_roundtrip(&[HdrMatchMode::Any, HdrMatchMode::HdrOnly, HdrMatchMode::SdrOnly]);
        assert_roundtrip(&[
            RuleMediaScope::Any,
            RuleMediaScope::Movie,
            RuleMediaScope::Series,
            RuleMediaScope::Anime,
        ]);
        assert_roundtrip(&[MonitorNewItems::All, MonitorNewItems::None]);
        assert_roundtrip(&[
            PropersRepacksPolicy::PreferAndUpgrade,
            PropersRepacksPolicy::DoNotUpgrade,
            PropersRepacksPolicy::DoNotPrefer,
        ]);
        assert_roundtrip(&[
            VersionFolderLayout::SharedFolder,
            VersionFolderLayout::SeparateFolders,
        ]);
        assert_roundtrip(&[
            CollisionLevel::None,
            CollisionLevel::LibrarySibling,
            CollisionLevel::PathOrLabelCollision,
        ]);
        assert_roundtrip(&[
            RequestStatus::Pending,
            RequestStatus::Approved,
            RequestStatus::Processing,
            RequestStatus::PartiallyAvailable,
            RequestStatus::Available,
            RequestStatus::Declined,
            RequestStatus::Cancelled,
            RequestStatus::Failed,
            RequestStatus::Archived,
        ]);
        assert_roundtrip(&[
            RequestSource::Manual,
            RequestSource::PlexWatchlist,
            RequestSource::MdbListWatchlist,
            RequestSource::TraktWatchlist,
            RequestSource::ImportList,
        ]);
        assert_roundtrip(&[
            WatchlistSource::Local,
            WatchlistSource::Plex,
            WatchlistSource::MdbList,
            WatchlistSource::Trakt,
        ]);
        assert_roundtrip(&[
            ImportListProviderType::MdbList,
            ImportListProviderType::Trakt,
            ImportListProviderType::Tmdb,
            ImportListProviderType::Plex,
            ImportListProviderType::Letterboxd,
            ImportListProviderType::CustomJson,
            ImportListProviderType::CustomRss,
            ImportListProviderType::Simkl,
            ImportListProviderType::AniList,
            ImportListProviderType::MyAnimeList,
        ]);
        assert_roundtrip(&[
            ImportListAction::BrowseOnly,
            ImportListAction::AddToLibrary,
            ImportListAction::CreateRequest,
        ]);
        assert_roundtrip(&[
            ImportListMediaFilter::All,
            ImportListMediaFilter::Movie,
            ImportListMediaFilter::Series,
            ImportListMediaFilter::Anime,
        ]);
        assert_roundtrip(&[
            RatingSource::RtCritics,
            RatingSource::RtAudience,
            RatingSource::Metacritic,
            RatingSource::Letterboxd,
            RatingSource::Trakt,
            RatingSource::Mal,
            RatingSource::RogerEbert,
            RatingSource::MdbList,
        ]);
        assert_roundtrip(&[TvQuotaMode::Series, TvQuotaMode::Season]);
        assert_roundtrip(&[
            EpisodeTitleRequired::Always,
            EpisodeTitleRequired::BulkSeasonReleases,
            EpisodeTitleRequired::Never,
        ]);
        assert_roundtrip(&[
            ImportListSyncLevel::Disabled,
            ImportListSyncLevel::LogOnly,
            ImportListSyncLevel::Unmonitor,
            ImportListSyncLevel::RemoveAndKeepFiles,
        ]);
        assert_roundtrip(&[
            UsenetPriority::Default,
            UsenetPriority::Paused,
            UsenetPriority::Low,
            UsenetPriority::Normal,
            UsenetPriority::High,
            UsenetPriority::Force,
        ]);
        assert_roundtrip(&[
            QbitContentLayout::Original,
            QbitContentLayout::Subfolder,
            QbitContentLayout::NoSubfolder,
        ]);
        assert_roundtrip(&[
            SubtitleProviderType::OpenSubtitles,
            SubtitleProviderType::SubDl,
            SubtitleProviderType::SubSource,
            SubtitleProviderType::Subvault,
            SubtitleProviderType::AnimeTosho,
            SubtitleProviderType::Jimaku,
        ]);
        assert_roundtrip(&[
            SubtitleFormat::Srt,
            SubtitleFormat::Ass,
            SubtitleFormat::Vtt,
            SubtitleFormat::Pgs,
            SubtitleFormat::Vobsub,
            SubtitleFormat::Cc,
            SubtitleFormat::Other,
        ]);
        assert_roundtrip(&[
            SubtitleSource::Embedded,
            SubtitleSource::Sidecar,
            SubtitleSource::Provider,
            SubtitleSource::Manual,
            SubtitleSource::Extracted,
        ]);
        assert_roundtrip(&[
            HearingImpairedPolicy::Exclude,
            HearingImpairedPolicy::Prefer,
            HearingImpairedPolicy::Only,
            HearingImpairedPolicy::Any,
        ]);
        assert_roundtrip(&[HiTagStyle::Sdh, HiTagStyle::Hi, HiTagStyle::Cc]);
        assert_roundtrip(&[
            SubtitleHistoryAction::Downloaded,
            SubtitleHistoryAction::Upgraded,
            SubtitleHistoryAction::Synced,
            SubtitleHistoryAction::Extracted,
            SubtitleHistoryAction::Uploaded,
            SubtitleHistoryAction::Deleted,
            SubtitleHistoryAction::Blocklisted,
        ]);
        assert_roundtrip(&[
            SubtitleAssignmentScope::Library,
            SubtitleAssignmentScope::MediaItem,
            SubtitleAssignmentScope::VersionTarget,
        ]);
        assert_roundtrip(&[
            ActivityMonitorType::Tracearr,
            ActivityMonitorType::Tautulli,
        ]);
    }
}

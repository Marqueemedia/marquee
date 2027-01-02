//! Declarative settings registry: allowed keys, encryption flags, and backup inclusion policy.
//!
//! Owns [`SETTING_DESCRIPTORS`], [`SettingDescriptor`], [`BackupPolicy`], and key lookup helpers.
//! Does *not* own backup I/O (`backups/mod.rs`), semantic validation (`backups/validation.rs`),
//! or key rotation (`backups/key_rotation.rs`).

use crate::config_store::SYSTEM_INSTANCE_ID_SETTING_KEY;
use crate::auth::CONFIG_KEY_CALENDAR_FEED_TOKEN;
use crate::bootstrap::KEY_PERSONAL_LISTS_PERM_BACKFILLED;
use crate::import_lists::CONFIG_KEY_IMPORT_LISTS_SETTINGS;
use crate::media_fs::{CONFIG_KEY_HYGIENE_POLICY, CONFIG_KEY_MEDIA_MANAGEMENT};
use crate::quality::CONFIG_KEY_QUALITY_GITHUB_TOKEN;
use crate::requests::CONFIG_KEY_REQUESTS_SETTINGS;
use crate::routing::CONFIG_KEY_VERSIONS_SETTINGS;
use crate::settings::{
    CONFIG_KEY_AUTH, CONFIG_KEY_AUTH_SECRETS, CONFIG_KEY_AUTOMATION, CONFIG_KEY_AUTOMATION_SECRETS,
    CONFIG_KEY_EMAIL, CONFIG_KEY_EMAIL_SECRETS, CONFIG_KEY_GENERAL, CONFIG_KEY_METADATA,
    CONFIG_KEY_METADATA_SECRETS, CONFIG_KEY_MOBILE,
};
use crate::watchlist::CONFIG_KEY_WATCHLIST_SETTINGS;

pub(super) const KEY_PROWLARR_CONFIG: &str = "prowlarr.config";
pub(super) const KEY_PROWLARR_API_KEY: &str = "prowlarr.api_key";
pub(super) const KEY_BAD_GROUPS_FEED: &str = "quality.bad_groups_feed";
pub(super) const KEY_PLEX_CLIENT_ID: &str = "auth.plex_client_id";
pub(super) const KEY_PLEX_DISCOVERY_TOKEN_ENC: &str = "auth.plex.discovery_token_enc";
pub(super) const KEY_PLEX_DISCOVERY_MACHINE_ID: &str = "auth.plex.discovery_machine_id";
pub(super) const KEY_PLEX_DISCOVERY_CLIENT_ID: &str = "auth.plex.discovery_client_id";
pub(super) const KEY_BUILTIN_QUALITY_SEEDED: &str = "quality.builtin_defaults_seeded";
pub(super) const KEY_ANIME_QUALITY_SEEDED: &str = "quality.anime_defaults_seeded";
pub(super) const KEY_SIMPLE_STAGE_GROUPS_BACKFILLED: &str = "quality.simple_stage_groups_v2_backfilled";
pub(super) const KEY_SIMPLE_DEFAULT_LABELS_BACKFILLED: &str = "quality.simple_default_labels_v1_backfilled";
pub(super) const KEY_SERIES_ROLLUPS_V2_BACKFILLED: &str = "catalog.series_rollups_v2_backfilled";

/// Declares whether a registered setting key is exported during configuration backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupPolicy {
    /// Included in backup snapshots and validated on restore.
    Include,
    /// Ephemeral/operational key allowed in `settings` but omitted from newly created backups.
    ExcludeEphemeral,
}

/// Declarative descriptor for a persistent `settings` table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingDescriptor {
    pub key: &'static str,
    pub encrypted: bool,
    pub backup_policy: BackupPolicy,
    pub triggers_schedule_resync: bool,
}

/// Single source of truth for every allowed `settings` table key, its encryption requirement,
/// and its backup/restore policy.
pub const SETTING_DESCRIPTORS: &[SettingDescriptor] = &[
    SettingDescriptor {
        key: CONFIG_KEY_GENERAL,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_AUTH,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_AUTH_SECRETS,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_CALENDAR_FEED_TOKEN,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_AUTOMATION,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: true,
    },
    SettingDescriptor {
        key: CONFIG_KEY_AUTOMATION_SECRETS,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_METADATA,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_METADATA_SECRETS,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_EMAIL,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_EMAIL_SECRETS,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_MOBILE,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_MEDIA_MANAGEMENT,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_HYGIENE_POLICY,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_VERSIONS_SETTINGS,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_REQUESTS_SETTINGS,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_WATCHLIST_SETTINGS,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: true,
    },
    SettingDescriptor {
        key: CONFIG_KEY_IMPORT_LISTS_SETTINGS,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_QUALITY_GITHUB_TOKEN,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_PROWLARR_CONFIG,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_PROWLARR_API_KEY,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_BAD_GROUPS_FEED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_PLEX_CLIENT_ID,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: SYSTEM_INSTANCE_ID_SETTING_KEY,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_PLEX_DISCOVERY_TOKEN_ENC,
        encrypted: true,
        backup_policy: BackupPolicy::ExcludeEphemeral,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_PLEX_DISCOVERY_MACHINE_ID,
        encrypted: false,
        backup_policy: BackupPolicy::ExcludeEphemeral,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_PLEX_DISCOVERY_CLIENT_ID,
        encrypted: false,
        backup_policy: BackupPolicy::ExcludeEphemeral,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_BUILTIN_QUALITY_SEEDED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_ANIME_QUALITY_SEEDED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_SIMPLE_STAGE_GROUPS_BACKFILLED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_SIMPLE_DEFAULT_LABELS_BACKFILLED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_SERIES_ROLLUPS_V2_BACKFILLED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_PERSONAL_LISTS_PERM_BACKFILLED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
];

/// Returns all registered persistent [`SettingDescriptor`]s.
pub fn setting_descriptors() -> &'static [SettingDescriptor] {
    SETTING_DESCRIPTORS
}

/// Looks up the declarative [`SettingDescriptor`] for a `settings.key`.
pub fn find_setting_descriptor(key: &str) -> Option<&'static SettingDescriptor> {
    SETTING_DESCRIPTORS.iter().find(|d| d.key == key)
}


pub(super) fn is_secret_setting_key(key: &str) -> bool {
    find_setting_descriptor(key).is_some_and(|d| d.encrypted)
}

pub(super) fn is_allowed_setting_key(key: &str) -> bool {
    find_setting_descriptor(key).is_some_and(|d| d.backup_policy == BackupPolicy::Include)
}

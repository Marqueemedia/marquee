//! Pure Phase-2 mappers for `*arr` infrastructure entities and windowed `/api/v3/history`.
//!
//! Owns masked-secret detection (`********`), Prowlarr-managed indexer detection, and conversion
//! helpers for Download Clients, Indexers, Media Servers, Notification Channels, Import Lists,
//! and Activity History events. Does *not* perform HTTP requests (`arr_import::mod`) or DB writes
//! (`marquee-core::arr_migration`).
//! Invariants: wraps every extracted secret in `SecretString` with redacting `Debug`; marks items
//! with masked or missing required credentials as `enabled = false` + `missing_secret_fields`.

use std::collections::BTreeSet;

use marquee_domain::{
    ActivityEventType, DownloadClientType, ImportListProviderType, MediaServerType, MediaType,
    NotificationChannelType,
};
use secrecy::SecretString;
use serde_json::{Map, Value, json};

use crate::indexers::prowlarr::is_prowlarr_proxy_url;
use crate::lists::{
    CustomJsonImportConfig, CustomRssImportConfig, LetterboxdImportConfig, MdbListImportConfig,
    PlexImportConfig, PlexImportMode, TmdbImportConfig, TmdbImportListKind, TmdbMediaScope,
    TraktImportConfig, TraktImportListKind, TraktMediaScope, validate_provider_config,
};
use crate::{TraktChartType, TraktUserFeed};
use crate::notifications::{ChannelPublicConfig, ChannelSecretConfig};

use super::dto::{
    ArrDownloadClient, ArrHistoryRecord, ArrImportList, ArrIndexer, ArrNotification, ArrSourceKind,
    ArrSpecFields,
};

/// Returns `true` when `*arr` returned a redacted placeholder such as `"********"` or `"••••"`.
pub fn is_arr_masked_secret(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() >= 4 && trimmed.chars().all(|c| c == '*' || c == '•')
}

fn classify_secret(raw: Option<&str>, field_name: &str, required: bool, missing: &mut Vec<String>) -> Option<SecretString> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) if is_arr_masked_secret(v) => {
            missing.push(field_name.to_string());
            None
        }
        Some(v) => Some(SecretString::from(v.to_string())),
        None => {
            if required {
                missing.push(field_name.to_string());
            }
            None
        }
    }
}

/// Returns `true` for `*arr` `/api/v3/notification` entries that map to Marquee `media_servers`.
pub fn is_media_server_implementation(implementation: &str) -> bool {
    matches!(
        implementation.trim().to_ascii_lowercase().as_str(),
        "plexserver" | "emby" | "jellyfin"
    )
}

/// Detects Prowlarr-managed indexer fields via the `/{digits}/api` proxy URL pattern.
pub fn is_prowlarr_managed_fields(fields: &ArrSpecFields) -> bool {
    fields.get_str("baseUrl").is_some_and(|raw| {
        if let Some(pos) = raw.find("://") {
            let after_scheme = &raw[pos + 3..];
            if let Some(slash) = after_scheme.find('/') {
                let base = &raw[..pos + 3 + slash];
                return is_prowlarr_proxy_url(raw, base);
            }
        }
        false
    })
}

fn build_arr_service_url(
    host: &str,
    port: Option<i64>,
    use_ssl: bool,
    url_base: Option<&str>,
) -> Result<String, String> {
    let raw = host.trim();
    if raw.is_empty() {
        return Err("host is empty".to_string());
    }
    let scheme = if use_ssl { "https" } else { "http" };
    let base_prefix = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.trim_end_matches('/').to_string()
    } else {
        let host_fmt = if raw.contains(':') && !raw.starts_with('[') {
            format!("[{raw}]")
        } else {
            raw.to_string()
        };
        match port.filter(|&p| (1..=65535).contains(&p)) {
            Some(p) => format!("{scheme}://{host_fmt}:{p}"),
            None => format!("{scheme}://{host_fmt}"),
        }
    };
    let suffix = url_base
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "/")
        .map(|s| {
            let cleaned = s.trim_matches('/');
            format!("/{cleaned}")
        })
        .unwrap_or_default();
    Ok(format!("{base_prefix}{suffix}"))
}

fn dedup_tags(tags: &[i32]) -> Vec<i32> {
    let mut seen = BTreeSet::new();
    tags.iter().copied().filter(|t| seen.insert(*t)).collect()
}

pub struct MappedArrDownloadClient {
    pub source_id: i64,
    pub name: String,
    pub client_type: DownloadClientType,
    pub protocol: String,
    pub base_url: String,
    pub username: Option<String>,
    pub secret: Option<SecretString>,
    pub category_movies: String,
    pub category_tv: String,
    pub category_anime: String,
    pub priority: i32,
    pub enabled: bool,
    pub remove_completed: bool,
    pub remove_failed: bool,
    pub add_paused: bool,
    pub options_json: Value,
    pub source_tags: Vec<i32>,
    pub missing_secret_fields: Vec<String>,
    pub warnings: Vec<String>,
}

impl std::fmt::Debug for MappedArrDownloadClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MappedArrDownloadClient")
            .field("source_id", &self.source_id)
            .field("name", &self.name)
            .field("client_type", &self.client_type)
            .field("base_url", &self.base_url)
            .field("has_secret", &self.secret.is_some())
            .field("missing_secret_fields", &self.missing_secret_fields)
            .finish()
    }
}

/// Converts a live `*arr` Download Client into a Marquee download client draft.
pub fn map_arr_download_client(
    c: &ArrDownloadClient,
    kind: ArrSourceKind,
) -> Result<MappedArrDownloadClient, String> {
    let impl_low = c.implementation.trim().to_ascii_lowercase();
    let (client_type, protocol, needs_api_key, is_blackhole) = match impl_low.as_str() {
        "qbittorrent" => (DownloadClientType::Qbittorrent, "torrent", false, false),
        "transmission" => (DownloadClientType::Transmission, "torrent", false, false),
        "deluge" => (DownloadClientType::Deluge, "torrent", false, false),
        "rtorrent" => (DownloadClientType::Rtorrent, "torrent", false, false),
        "sabnzbd" => (DownloadClientType::Sabnzbd, "usenet", true, false),
        "nzbget" => (DownloadClientType::Nzbget, "usenet", false, false),
        "torrentblackhole" => (DownloadClientType::TorrentBlackhole, "torrent", false, true),
        "usenetblackhole" => (DownloadClientType::UsenetBlackhole, "usenet", false, true),
        _ => {
            return Err(format!(
                "Download client '{}' ({}) is not supported in Marquee",
                c.name, c.implementation
            ));
        }
    };

    let mut missing = Vec::new();
    let mut warnings = Vec::new();
    let (base_url, username, secret, mut options) = if is_blackhole {
        let folder = c
            .fields
            .get_str_any(&["torrentFolder", "nzbFolder"])
            .unwrap_or("")
            .to_string();
        if folder.is_empty() {
            warnings.push(format!(
                "Blackhole client '{}' is missing its destination folder path",
                c.name
            ));
        }
        let mut opts = Map::new();
        if let Some(wf) = c.fields.get_str_any(&["watchFolder"]) {
            opts.insert("watch_folder".to_string(), json!(wf));
        }
        (folder, None, None, Value::Object(opts))
    } else {
        let host = c.fields.get_str_any(&["host"]).unwrap_or("");
        let port = c.fields.get_i64_any(&["port"]);
        let use_ssl = c.fields.get_bool_any(&["useSsl"]).unwrap_or(false);
        let url_base = c.fields.get_str_any(&["urlBase"]);
        let url = build_arr_service_url(host, port, use_ssl, url_base)
            .map_err(|e| format!("Download client '{}': {e}", c.name))?;
        let user = c
            .fields
            .get_str_any(&["username"])
            .map(str::to_string);
        let (sec, sec_field) = if needs_api_key {
            (
                classify_secret(c.fields.get_str_any(&["apiKey"]), "api_key", true, &mut missing),
                "api_key",
            )
        } else {
            let require_pw = user.is_some() || matches!(client_type, DownloadClientType::Deluge);
            (
                classify_secret(
                    c.fields.get_str_any(&["password"]),
                    "password",
                    require_pw,
                    &mut missing,
                ),
                "password",
            )
        };
        let _ = sec_field;
        let opts = json!({});
        (url, user, sec, opts)
    };

    if client_type == DownloadClientType::Qbittorrent
        && let Some(obj) = options.as_object_mut()
    {
        if c.fields.get_bool_any(&["sequentialOrder"]) == Some(true) {
            obj.insert("sequential".to_string(), json!(true));
        }
        if c.fields.get_bool_any(&["firstAndLast"]) == Some(true) {
            obj.insert("first_and_last".to_string(), json!(true));
        }
    }

    let raw_cat = c
        .fields
        .get_str_any(&["movieCategory", "tvCategory", "category"])
        .unwrap_or("");
    let (category_movies, category_tv, category_anime) = if kind.is_sonarr() {
        (
            String::new(),
            raw_cat.to_string(),
            c.fields
                .get_str_any(&["animeCategory"])
                .unwrap_or("")
                .to_string(),
        )
    } else {
        (raw_cat.to_string(), String::new(), String::new())
    };
    let add_paused = c
        .fields
        .get_i64_any(&["initialState"])
        .is_some_and(|st| st == 2)
        || c.fields.get_bool_any(&["addPaused"]).unwrap_or(false);
    let enabled = c.enable && missing.is_empty();
    if !missing.is_empty() {
        warnings.push(format!(
            "Download client '{}' created disabled (re-enter masked/missing: {})",
            c.name,
            missing.join(", ")
        ));
    }

    Ok(MappedArrDownloadClient {
        source_id: c.id,
        name: c.name.trim().to_string(),
        client_type,
        protocol: protocol.to_string(),
        base_url,
        username,
        secret,
        category_movies,
        category_tv,
        category_anime,
        priority: c.priority.clamp(1, 50),
        enabled,
        remove_completed: c.remove_completed_downloads,
        remove_failed: c.remove_failed_downloads,
        add_paused,
        options_json: options,
        source_tags: dedup_tags(&c.tags),
        missing_secret_fields: missing,
        warnings,
    })
}

pub struct MappedArrIndexer {
    pub source_id: i64,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub api_key: Option<SecretString>,
    pub api_path: String,
    pub additional_params: Option<String>,
    pub categories: Vec<i32>,
    pub enabled: bool,
    pub enable_rss: bool,
    pub enable_automatic_search: bool,
    pub enable_interactive_search: bool,
    pub priority: i32,
    pub minimum_seeders: i32,
    pub seed_ratio_limit: Option<f64>,
    pub seed_time_limit_mins: Option<i32>,
    pub season_pack_seed_time_mins: Option<i32>,
    pub source_download_client_id: Option<i64>,
    pub source_tags: Vec<i32>,
    pub missing_secret_fields: Vec<String>,
    pub warnings: Vec<String>,
}

impl std::fmt::Debug for MappedArrIndexer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MappedArrIndexer")
            .field("source_id", &self.source_id)
            .field("name", &self.name)
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("has_api_key", &self.api_key.is_some())
            .field("missing_secret_fields", &self.missing_secret_fields)
            .finish()
    }
}

pub enum MappedArrIndexerOutcome {
    Mapped(Box<MappedArrIndexer>),
    SkippedProwlarr { name: String },
    Unsupported { name: String, implementation: String, reason: String },
}

/// Converts a live `*arr` Indexer, skipping Prowlarr-managed proxies and flagging native trackers.
pub fn map_arr_indexer(idx: &ArrIndexer) -> MappedArrIndexerOutcome {
    if idx.name.to_ascii_lowercase().contains("(prowlarr)") || is_prowlarr_managed_fields(&idx.fields) {
        return MappedArrIndexerOutcome::SkippedProwlarr {
            name: idx.name.trim().to_string(),
        };
    }
    let impl_low = idx.implementation.trim().to_ascii_lowercase();
    let protocol = match impl_low.as_str() {
        "newznab" => "newznab",
        "torznab" => "torznab",
        _ => {
            return MappedArrIndexerOutcome::Unsupported {
                name: idx.name.trim().to_string(),
                implementation: idx.implementation.clone(),
                reason: format!(
                    "Native indexer '{}' ({}) is not supported directly; connect it via Prowlarr instead",
                    idx.name, idx.implementation
                ),
            };
        }
    };
    let Some(base_url) = idx.fields.get_str_any(&["baseUrl"]).map(str::to_string) else {
        return MappedArrIndexerOutcome::Unsupported {
            name: idx.name.trim().to_string(),
            implementation: idx.implementation.clone(),
            reason: format!("Indexer '{}' is missing baseUrl", idx.name),
        };
    };

    let mut missing = Vec::new();
    let mut warnings = Vec::new();
    let api_key = classify_secret(idx.fields.get_str_any(&["apiKey"]), "api_key", false, &mut missing);
    let api_path = idx
        .fields
        .get_str_any(&["apiPath"])
        .unwrap_or("/api")
        .to_string();
    let additional_params = idx
        .fields
        .get_str_any(&["additionalParameters"])
        .map(str::to_string);

    let mut cats = BTreeSet::new();
    for c in idx.fields.get_i32_vec_any(&["categories"]) {
        cats.insert(c);
    }
    for c in idx.fields.get_i32_vec_any(&["animeCategories"]) {
        cats.insert(c);
    }
    let minimum_seeders = idx
        .fields
        .get_i64_any(&["minimumSeeders"])
        .map(|v| v.clamp(0, i32::MAX as i64) as i32)
        .unwrap_or(1);

    let seed_obj = idx
        .fields
        .get_value("seedCriteria")
        .and_then(Value::as_object);
    let seed_ratio_limit = seed_obj
        .and_then(|o| o.get("seedRatio").and_then(Value::as_f64))
        .or_else(|| idx.fields.get_f64_any(&["seedRatio"]))
        .filter(|&v| v.is_finite() && v >= 0.0);
    let seed_time_limit_mins = seed_obj
        .and_then(|o| o.get("seedTime").and_then(Value::as_i64))
        .or_else(|| idx.fields.get_i64_any(&["seedTime"]))
        .and_then(|v| (v >= 0).then(|| v.min(i32::MAX as i64) as i32));
    let season_pack_seed_time_mins = seed_obj
        .and_then(|o| o.get("seasonPackSeedTime").and_then(Value::as_i64))
        .or_else(|| idx.fields.get_i64_any(&["seasonPackSeedTime"]))
        .and_then(|v| (v >= 0).then(|| v.min(i32::MAX as i64) as i32));

    let enabled = (idx.enable_rss || idx.enable_automatic_search || idx.enable_interactive_search)
        && missing.is_empty();
    if !missing.is_empty() {
        warnings.push(format!(
            "Indexer '{}' created disabled (re-enter masked api_key)",
            idx.name
        ));
    }

    MappedArrIndexerOutcome::Mapped(Box::new(MappedArrIndexer {
        source_id: idx.id,
        name: idx.name.trim().to_string(),
        protocol: protocol.to_string(),
        base_url: base_url.trim_end_matches('/').to_string(),
        api_key,
        api_path,
        additional_params,
        categories: cats.into_iter().collect(),
        enabled,
        enable_rss: idx.enable_rss,
        enable_automatic_search: idx.enable_automatic_search,
        enable_interactive_search: idx.enable_interactive_search,
        priority: idx.priority.clamp(1, 50),
        minimum_seeders,
        seed_ratio_limit,
        seed_time_limit_mins,
        season_pack_seed_time_mins,
        source_download_client_id: (idx.download_client_id > 0).then_some(idx.download_client_id),
        source_tags: dedup_tags(&idx.tags),
        missing_secret_fields: missing,
        warnings,
    }))
}

pub struct MappedArrMediaServer {
    pub source_id: i64,
    pub name: String,
    pub server_type: MediaServerType,
    pub base_url: String,
    pub api_token: Option<SecretString>,
    pub enabled: bool,
    pub notify_on_import: bool,
    pub notify_on_upgrade: bool,
    pub notify_on_rename: bool,
    pub notify_on_delete: bool,
    pub source_tags: Vec<i32>,
    pub missing_secret_fields: Vec<String>,
    pub warnings: Vec<String>,
}

impl std::fmt::Debug for MappedArrMediaServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MappedArrMediaServer")
            .field("source_id", &self.source_id)
            .field("name", &self.name)
            .field("server_type", &self.server_type)
            .field("base_url", &self.base_url)
            .field("has_token", &self.api_token.is_some())
            .field("missing_secret_fields", &self.missing_secret_fields)
            .finish()
    }
}

pub struct MappedArrNotification {
    pub source_id: i64,
    pub name: String,
    pub channel_type: NotificationChannelType,
    pub enabled: bool,
    pub on_grab: bool,
    pub on_import: bool,
    pub on_upgrade: bool,
    pub on_rename: bool,
    pub on_delete: bool,
    pub on_download_failed: bool,
    pub on_health_issue: bool,
    pub public_config: ChannelPublicConfig,
    pub secret_config: ChannelSecretConfig,
    pub source_tags: Vec<i32>,
    pub missing_secret_fields: Vec<String>,
    pub warnings: Vec<String>,
}

impl std::fmt::Debug for MappedArrNotification {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MappedArrNotification")
            .field("source_id", &self.source_id)
            .field("name", &self.name)
            .field("channel_type", &self.channel_type)
            .field("missing_secret_fields", &self.missing_secret_fields)
            .finish()
    }
}

pub enum MappedArrConnectionOutcome {
    MediaServer(Box<MappedArrMediaServer>),
    Notification(Box<MappedArrNotification>),
    Unsupported { name: String, implementation: String, reason: String },
}

/// Converts a live `*arr` `/api/v3/notification` connection into either a Marquee Media Server
/// (`PlexServer`/`Emby`/`Jellyfin`) or Notification Channel.
pub fn map_arr_connection(n: &ArrNotification) -> MappedArrConnectionOutcome {
    let impl_low = n.implementation.trim().to_ascii_lowercase();
    let on_delete = n.on_movie_delete
        || n.on_movie_file_delete
        || n.on_series_delete
        || n.on_episode_file_delete;

    if is_media_server_implementation(&impl_low) {
        let (server_type, token_key) = match impl_low.as_str() {
            "plexserver" => (MediaServerType::Plex, "authToken"),
            "emby" => (MediaServerType::Emby, "apiKey"),
            _ => (MediaServerType::Jellyfin, "apiKey"),
        };
        let host = n.fields.get_str_any(&["host"]).unwrap_or("");
        let port = n.fields.get_i64_any(&["port"]);
        let use_ssl = n.fields.get_bool_any(&["useSsl"]).unwrap_or(false);
        let url_base = n.fields.get_str_any(&["urlBase"]);
        let base_url = match build_arr_service_url(host, port, use_ssl, url_base) {
            Ok(u) => u,
            Err(e) => {
                return MappedArrConnectionOutcome::Unsupported {
                    name: n.name.trim().to_string(),
                    implementation: n.implementation.clone(),
                    reason: format!("Media server '{}': {e}", n.name),
                };
            }
        };
        let mut missing = Vec::new();
        let mut warnings = Vec::new();
        let api_token = classify_secret(n.fields.get_str_any(&[token_key]), "api_token", true, &mut missing);
        if !missing.is_empty() {
            warnings.push(format!(
                "Media server '{}' created disabled (re-enter masked/missing api_token)",
                n.name
            ));
        }
        return MappedArrConnectionOutcome::MediaServer(Box::new(MappedArrMediaServer {
            source_id: n.id,
            name: n.name.trim().to_string(),
            server_type,
            base_url,
            api_token,
            enabled: missing.is_empty(),
            notify_on_import: n.on_download,
            notify_on_upgrade: n.on_upgrade,
            notify_on_rename: n.on_rename,
            notify_on_delete: on_delete,
            source_tags: dedup_tags(&n.tags),
            missing_secret_fields: missing,
            warnings,
        }));
    }

    let mut missing = Vec::new();
    let mut warnings = Vec::new();
    let mut pub_cfg = ChannelPublicConfig::default();
    let mut sec_cfg = ChannelSecretConfig::default();

    let channel_type = match impl_low.as_str() {
        "discord" => {
            if let Some(s) = classify_secret(n.fields.get_str_any(&["webHookUrl"]), "webhook_url", true, &mut missing) {
                sec_cfg.webhook_url = Some(secrecy::ExposeSecret::expose_secret(&s).to_string());
            }
            pub_cfg.username = n.fields.get_str_any(&["username"]).map(str::to_string);
            NotificationChannelType::Discord
        }
        "ntfy" => {
            let base = n.fields.get_str_any(&["serverUrl"]).unwrap_or("https://ntfy.sh");
            let topic = n.fields.get_str_vec_any(&["topics"]).into_iter().next().unwrap_or_default();
            pub_cfg.url = if topic.is_empty() {
                Some(base.trim_end_matches('/').to_string())
            } else {
                Some(format!("{}/{topic}", base.trim_end_matches('/')))
            };
            pub_cfg.username = n.fields.get_str_any(&["userName", "username"]).map(str::to_string);
            pub_cfg.priority = n.fields.get_i64_any(&["priority"]).map(|v| v.clamp(1, 5) as i32);
            if let Some(s) = classify_secret(
                n.fields.get_str_any(&["accessToken", "password"]),
                "token",
                false,
                &mut missing,
            ) {
                sec_cfg.token = Some(secrecy::ExposeSecret::expose_secret(&s).to_string());
            }
            NotificationChannelType::Ntfy
        }
        "gotify" => {
            pub_cfg.url = n.fields.get_str_any(&["server"]).map(|s| s.trim_end_matches('/').to_string());
            pub_cfg.priority = n.fields.get_i64_any(&["priority"]).map(|v| v.clamp(0, 10) as i32);
            if let Some(s) = classify_secret(n.fields.get_str_any(&["appToken"]), "token", true, &mut missing) {
                sec_cfg.token = Some(secrecy::ExposeSecret::expose_secret(&s).to_string());
            }
            NotificationChannelType::Gotify
        }
        "pushover" => {
            if let Some(s) = classify_secret(n.fields.get_str_any(&["apiKey"]), "token", true, &mut missing) {
                sec_cfg.token = Some(secrecy::ExposeSecret::expose_secret(&s).to_string());
            }
            if let Some(s) = classify_secret(n.fields.get_str_any(&["userKey"]), "user_key", true, &mut missing) {
                sec_cfg.user_key = Some(secrecy::ExposeSecret::expose_secret(&s).to_string());
            }
            pub_cfg.priority = n.fields.get_i64_any(&["priority"]).map(|v| v.clamp(-2, 2) as i32);
            NotificationChannelType::Pushover
        }
        "telegram" => {
            if let Some(s) = classify_secret(n.fields.get_str_any(&["botToken"]), "token", true, &mut missing) {
                sec_cfg.token = Some(secrecy::ExposeSecret::expose_secret(&s).to_string());
            }
            pub_cfg.chat_id = n.fields.get_str_any(&["chatId"]).map(str::to_string);
            NotificationChannelType::Telegram
        }
        "webhook" => {
            pub_cfg.url = n.fields.get_str_any(&["url"]).map(str::to_string);
            if let Some(s) = classify_secret(n.fields.get_str_any(&["password"]), "token", false, &mut missing) {
                sec_cfg.token = Some(secrecy::ExposeSecret::expose_secret(&s).to_string());
            }
            pub_cfg.username = n.fields.get_str_any(&["username"]).map(str::to_string);
            NotificationChannelType::Webhook
        }
        "apprise" => {
            pub_cfg.url = n.fields.get_str_any(&["serverUrl"]).map(|s| s.trim_end_matches('/').to_string());
            let tags = n.fields.get_str_vec_any(&["tags"]);
            if !tags.is_empty() {
                pub_cfg.apprise_tags = Some(tags.join(","));
            }
            let urls = n.fields.get_str_any(&["statelessUrls"]);
            if let Some(s) = classify_secret(urls, "apprise_urls", false, &mut missing) {
                sec_cfg.apprise_urls = Some(secrecy::ExposeSecret::expose_secret(&s).to_string());
            }
            if let Some(s) = classify_secret(n.fields.get_str_any(&["configurationKey"]), "apprise_config_key", false, &mut missing) {
                sec_cfg.apprise_config_key = Some(secrecy::ExposeSecret::expose_secret(&s).to_string());
            }
            if let Some(s) = classify_secret(n.fields.get_str_any(&["authPassword"]), "token", false, &mut missing) {
                sec_cfg.token = Some(secrecy::ExposeSecret::expose_secret(&s).to_string());
            }
            NotificationChannelType::Apprise
        }
        "customscript" => {
            pub_cfg.script_path = n.fields.get_str_any(&["path"]).map(str::to_string);
            if let Some(args) = n.fields.get_str_any(&["arguments"]) {
                pub_cfg.script_args = Some(args.split_whitespace().map(str::to_string).collect());
            }
            warnings.push(format!(
                "CustomScript '{}': Marquee passes its own event payload rather than sonarr_*/radarr_* env vars",
                n.name
            ));
            NotificationChannelType::CustomScript
        }
        "email" => {
            let mut recips = n.fields.get_str_vec_any(&["to"]);
            recips.extend(n.fields.get_str_vec_any(&["cc"]));
            if !recips.is_empty() {
                pub_cfg.recipients = Some(recips);
            }
            warnings.push(format!(
                "Email '{}': uses Marquee's global SMTP settings instead of per-channel SMTP credentials",
                n.name
            ));
            NotificationChannelType::Email
        }
        _ => {
            return MappedArrConnectionOutcome::Unsupported {
                name: n.name.trim().to_string(),
                implementation: n.implementation.clone(),
                reason: format!(
                    "Notification '{}' ({}) is not supported in Marquee",
                    n.name, n.implementation
                ),
            };
        }
    };

    if !missing.is_empty() {
        warnings.push(format!(
            "Notification '{}' created disabled (re-enter masked/missing: {})",
            n.name,
            missing.join(", ")
        ));
    }

    MappedArrConnectionOutcome::Notification(Box::new(MappedArrNotification {
        source_id: n.id,
        name: n.name.trim().to_string(),
        channel_type,
        enabled: missing.is_empty(),
        on_grab: n.on_grab,
        on_import: n.on_download,
        on_upgrade: n.on_upgrade,
        on_rename: n.on_rename,
        on_delete,
        on_download_failed: false,
        on_health_issue: n.on_health_issue || n.on_health_restored,
        public_config: pub_cfg,
        secret_config: sec_cfg,
        source_tags: dedup_tags(&n.tags),
        missing_secret_fields: missing,
        warnings,
    }))
}

pub struct MappedArrImportList {
    pub source_id: i64,
    pub name: String,
    pub provider: ImportListProviderType,
    pub enabled: bool,
    pub media_filter: String,
    pub config_json: Value,
    pub secret: Option<SecretString>,
    pub source_root_folder_path: Option<String>,
    pub source_quality_profile_id: Option<i32>,
    pub monitored: bool,
    pub search_on_add: bool,
    pub source_tags: Vec<i32>,
    pub missing_secret_fields: Vec<String>,
    pub warnings: Vec<String>,
}

impl std::fmt::Debug for MappedArrImportList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MappedArrImportList")
            .field("source_id", &self.source_id)
            .field("name", &self.name)
            .field("provider", &self.provider)
            .field("has_secret", &self.secret.is_some())
            .field("missing_secret_fields", &self.missing_secret_fields)
            .finish()
    }
}

/// Converts a live `*arr` Import List into a validated Marquee import list draft.
pub fn map_arr_import_list(
    list: &ArrImportList,
    kind: ArrSourceKind,
) -> Result<MappedArrImportList, String> {
    let impl_low = list.implementation.trim().to_ascii_lowercase();
    let media_type = if kind.is_sonarr() {
        MediaType::Series
    } else {
        MediaType::Movie
    };
    let media_filter = if kind.is_sonarr() { "series" } else { "movie" }.to_string();
    let mut missing = Vec::new();
    let mut warnings = Vec::new();
    let mut secret = None;

    let (provider, config_json) = match impl_low.as_str() {
        "mdblistimport" => {
            let cfg = MdbListImportConfig {
                url: list.fields.get_str_any(&["url"]).map(str::to_string),
                username: list.fields.get_str_any(&["username"]).map(str::to_string),
                slug: list.fields.get_str_any(&["slug"]).map(str::to_string),
                list_id: list.fields.get_i64_any(&["listId"]),
                ..Default::default()
            };
            (ImportListProviderType::MdbList, serde_json::to_value(cfg).map_err(|e| e.to_string())?)
        }
        "traktpopularimport" | "traktlistimport" | "traktuserimport" => {
            let scope = if kind.is_sonarr() {
                TraktMediaScope::Show
            } else {
                TraktMediaScope::Movie
            };
            let cfg = match impl_low.as_str() {
                "traktpopularimport" => TraktImportConfig {
                    list_kind: TraktImportListKind::Chart,
                    chart: Some(match list.fields.get_i64_any(&["traktListType"]).unwrap_or(0) {
                        0 => TraktChartType::Trending,
                        2 => TraktChartType::Anticipated,
                        3 => TraktChartType::Boxoffice,
                        4 => TraktChartType::Watched,
                        5 => TraktChartType::Collected,
                        _ => TraktChartType::Popular,
                    }),
                    media_scope: scope,
                    genres: list.fields.get_str_any(&["genres"]).map(str::to_string),
                    years: list.fields.get_str_any(&["years"]).map(str::to_string),
                    ..Default::default()
                },
                "traktlistimport" => TraktImportConfig {
                    list_kind: TraktImportListKind::CustomList,
                    media_scope: scope,
                    username: list.fields.get_str_any(&["username"]).map(str::to_string),
                    list_slug: list.fields.get_str_any(&["listname", "listSlug"]).map(str::to_string),
                    ..Default::default()
                },
                _ => {
                    secret = classify_secret(
                        list.fields.get_str_any(&["accessToken"]),
                        "oauth_token",
                        true,
                        &mut missing,
                    );
                    TraktImportConfig {
                        list_kind: TraktImportListKind::User,
                        user_feed: Some(TraktUserFeed::Watchlist),
                        media_scope: scope,
                        ..Default::default()
                    }
                }
            };
            (ImportListProviderType::Trakt, serde_json::to_value(cfg).map_err(|e| e.to_string())?)
        }
        "tmdblistimport" | "tmdbpopularimport" | "tmdbcompanyimport" | "tmdbpersonimport"
        | "tmdbkeywordimport" | "tmdbuserimport" | "tmdbcollectionimport" => {
            let scope = if kind.is_sonarr() {
                TmdbMediaScope::Tv
            } else {
                TmdbMediaScope::Movie
            };
            let cfg = match impl_low.as_str() {
                "tmdblistimport" => TmdbImportConfig {
                    list_kind: TmdbImportListKind::List,
                    media_scope: scope,
                    list_id: list.fields.get_i64_any(&["listId"]),
                    ..Default::default()
                },
                "tmdbcompanyimport" => TmdbImportConfig {
                    list_kind: TmdbImportListKind::Company,
                    media_scope: scope,
                    company_id: list.fields.get_i64_any(&["companyId"]),
                    ..Default::default()
                },
                "tmdbpersonimport" => TmdbImportConfig {
                    list_kind: TmdbImportListKind::Person,
                    media_scope: scope,
                    person_id: list.fields.get_i64_any(&["personId"]).and_then(|v| i32::try_from(v).ok()),
                    ..Default::default()
                },
                "tmdbkeywordimport" => TmdbImportConfig {
                    list_kind: TmdbImportListKind::Keyword,
                    media_scope: scope,
                    keyword_id: list.fields.get_i64_any(&["keywordId"]),
                    ..Default::default()
                },
                "tmdbuserimport" => {
                    secret = classify_secret(
                        list.fields.get_str_any(&["accessToken"]),
                        "oauth_token",
                        true,
                        &mut missing,
                    );
                    TmdbImportConfig {
                        list_kind: TmdbImportListKind::UserWatchlist,
                        media_scope: scope,
                        account_id: list.fields.get_str_any(&["accountId"]).map(str::to_string),
                        ..Default::default()
                    }
                }
                _ => TmdbImportConfig {
                    list_kind: TmdbImportListKind::Popular,
                    media_scope: scope,
                    ..Default::default()
                },
            };
            (ImportListProviderType::Tmdb, serde_json::to_value(cfg).map_err(|e| e.to_string())?)
        }
        "pleximport" => {
            secret = classify_secret(
                list.fields.get_str_any(&["accessToken", "authToken"]),
                "access_token",
                true,
                &mut missing,
            );
            let cfg = PlexImportConfig {
                mode: PlexImportMode::Token,
                ..Default::default()
            };
            (ImportListProviderType::Plex, serde_json::to_value(cfg).map_err(|e| e.to_string())?)
        }
        "customimport" => {
            let cfg = CustomJsonImportConfig {
                url: list.fields.get_str_any(&["url"]).unwrap_or("").to_string(),
                default_media_type: media_type,
                ..Default::default()
            };
            (ImportListProviderType::CustomJson, serde_json::to_value(cfg).map_err(|e| e.to_string())?)
        }
        "rssimport" => {
            let url = list.fields.get_str_any(&["url", "link"]).unwrap_or("");
            if url.to_ascii_lowercase().contains("letterboxd.com/")
                && url.to_ascii_lowercase().contains("/rss")
            {
                let cfg = LetterboxdImportConfig {
                    url: Some(url.to_string()),
                    ..Default::default()
                };
                (
                    ImportListProviderType::Letterboxd,
                    serde_json::to_value(cfg).map_err(|e| e.to_string())?,
                )
            } else {
                let cfg = CustomRssImportConfig {
                    url: url.to_string(),
                    default_media_type: media_type,
                    ..Default::default()
                };
                (
                    ImportListProviderType::CustomRss,
                    serde_json::to_value(cfg).map_err(|e| e.to_string())?,
                )
            }
        }
        _ => {
            return Err(format!(
                "Import list '{}' ({}) is not supported in Marquee",
                list.name, list.implementation
            ));
        }
    };

    validate_provider_config(provider, &config_json)
        .map_err(|e| format!("Import list '{}' config rejected: {e}", list.name))?;

    let monitored = list
        .should_monitor
        .as_deref()
        .or(list.monitor.as_deref())
        .map(|s| !s.trim().eq_ignore_ascii_case("none"))
        .unwrap_or(true);
    let enabled = list.enable_auto.unwrap_or(list.enabled) && missing.is_empty();
    if !missing.is_empty() {
        warnings.push(format!(
            "Import list '{}' created disabled (re-authenticate / enter: {})",
            list.name,
            missing.join(", ")
        ));
    }

    Ok(MappedArrImportList {
        source_id: list.id,
        name: list.name.trim().to_string(),
        provider,
        enabled,
        media_filter,
        config_json,
        secret,
        source_root_folder_path: list.root_folder_path.clone(),
        source_quality_profile_id: (list.quality_profile_id > 0)
            .then_some(list.quality_profile_id),
        monitored,
        search_on_add: list.search_on_add,
        source_tags: dedup_tags(&list.tags),
        missing_secret_fields: missing,
        warnings,
    })
}

#[derive(Debug, Clone)]
pub struct MappedArrHistoryEvent {
    pub source_id: i64,
    pub event_type: ActivityEventType,
    pub source_movie_id: Option<i64>,
    pub source_series_id: Option<i64>,
    pub source_episode_id: Option<i64>,
    pub source_title: String,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub protocol: Option<String>,
    pub indexer_name: Option<String>,
    pub download_client_name: Option<String>,
    pub date: Option<String>,
    pub details_json: Value,
}

fn is_secret_detail_key(key: &str) -> bool {
    let low = key.to_ascii_lowercase();
    low.contains("key") || low.contains("token") || low.contains("password") || low.contains("secret")
}

/// Converts a live `*arr` `/api/v3/history` record into a Marquee `activity_history` event,
/// skipping unknown event types and scrubbing secret-like keys from `details_json`.
pub fn map_arr_history_record(rec: &ArrHistoryRecord) -> Option<MappedArrHistoryEvent> {
    let raw_event = rec.event_type.as_deref()?.trim();
    let event_type = match raw_event.to_ascii_lowercase().as_str() {
        "grabbed" | "1" => ActivityEventType::Grabbed,
        "downloadfolderimported" | "moviefolderimported" | "3" => ActivityEventType::Imported,
        "downloadfailed" | "4" => ActivityEventType::Failed,
        "episodefiledeleted" | "moviefiledeleted" | "5" => ActivityEventType::Deleted,
        "episodefilerenamed" | "moviefilerenamed" | "6" => ActivityEventType::Relocated,
        "downloadignored" | "7" => ActivityEventType::Blocklisted,
        _ => return None,
    };

    let data_str = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| {
            rec.data
                .iter()
                .find(|(dk, _)| dk.eq_ignore_ascii_case(k))
                .and_then(|(_, v)| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
    };

    let mut details = Map::new();
    details.insert("arr_event_type".to_string(), json!(raw_event));
    details.insert("arr_history_id".to_string(), json!(rec.id));
    for (k, v) in &rec.data {
        if !is_secret_detail_key(k) {
            details.insert(k.clone(), v.clone());
        }
    }

    let protocol = data_str(&["protocol"]).map(|p| match p.to_ascii_lowercase().as_str() {
        "usenet" | "nzb" | "1" => "usenet".to_string(),
        _ => "torrent".to_string(),
    });
    let quality = (!rec.quality.quality.name.trim().is_empty())
        .then(|| rec.quality.quality.name.trim().to_string());

    Some(MappedArrHistoryEvent {
        source_id: rec.id,
        event_type,
        source_movie_id: rec.movie_id.filter(|&id| id > 0),
        source_series_id: rec.series_id.filter(|&id| id > 0),
        source_episode_id: rec.episode_id.filter(|&id| id > 0),
        source_title: rec.source_title.trim().to_string(),
        quality,
        custom_format_score: rec.custom_format_score,
        protocol,
        indexer_name: data_str(&["indexer"]),
        download_client_name: data_str(&["downloadClientName", "downloadClient"]),
        date: rec.date.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        details_json: Value::Object(details),
    })
}

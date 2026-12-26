//! Validation, URL/SSRF guards, path-mapping checks, secret redaction, and view mappers for acquisition.
//!
//! Owns indexer/client URL and parameter validation, error classification (`classify_indexer_error`),
//! display URL redaction, and entity-to-view conversions. Does *not* own DB writes (`acquisition::clients`,
//! `acquisition::indexers`) or release scoring (`acquisition::search`).
//! Invariants: rejects embedded URL credentials, cloud metadata SSRF targets, control bytes, and `..` path traversal.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use marquee_db::entities::{
    activity_history, download_blocklist, download_clients, indexers, remote_path_mappings, tags,
};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, BlocklistId, DownloadClientId, DownloadClientType,
    DownloadProtocol, EpisodeId, FreeleechMode, IndexerId, IndexerProtocol, MediaItemId,
    RemotePathMappingId, TagId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{client_capabilities, client_protocol};
use marquee_integrations::http::{
    redact_additional_params, redact_url_secrets, reject_cloud_metadata_url, validate_base_url,
};
use marquee_integrations::indexers::IndexerError;
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serde_json::Value;

use crate::error::CoreError;

use super::types::{
    ActivityHistoryView, BlocklistEntryView, DownloadClientView, IndexerView,
    RemotePathMappingView,
};

pub(crate) const SQL_IN_CHUNK_SIZE: usize = 500;

pub(crate) fn classify_indexer_error(err: &anyhow::Error) -> (Option<u64>, bool) {
    if let Some(ie) = err.downcast_ref::<IndexerError>() {
        match ie {
            IndexerError::LocalRateLimited(_) => return (None, true),
            IndexerError::RateLimited { retry_after_secs } => {
                return (Some(retry_after_secs.unwrap_or(60)), false);
            }
            _ => {}
        }
    }
    (None, false)
}

pub(crate) fn validate_required_name(
    raw: &str,
    max_len: usize,
    field: &str,
) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    let char_count = trimmed.chars().count();
    if char_count == 0 || char_count > max_len {
        return Err(CoreError::validation(
            format!("{field} must be between 1 and {max_len} characters"),
            Some(field),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must not contain control characters"),
            Some(field),
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_indexer_url(
    protocol: IndexerProtocol,
    raw: &str,
) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "base_url must not contain control characters",
            Some("base_url"),
        ));
    }
    if protocol == IndexerProtocol::TorrentRss {
        reject_cloud_metadata_url(trimmed).map_err(|e| {
            CoreError::validation(format!("Invalid base_url: {e}"), Some("base_url"))
        })?;
        let parsed = url::Url::parse(trimmed)
            .map_err(|_| CoreError::validation("Invalid RSS base_url", Some("base_url")))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(CoreError::validation(
                "base_url must not contain embedded username or password credentials",
                Some("base_url"),
            ));
        }
        if parsed.fragment().is_some() {
            return Err(CoreError::validation(
                "base_url must not contain a URL fragment",
                Some("base_url"),
            ));
        }
        return Ok(trimmed.to_string());
    }
    validate_http_url_no_creds(trimmed, "base_url")
}

pub(crate) fn validate_api_path(raw: Option<&str>) -> Result<String, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok("/api".to_string());
    };
    if trimmed.chars().count() > 128 || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "api_path must be 1..128 non-control characters",
            Some("api_path"),
        ));
    }
    if !trimmed.starts_with('/')
        || trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('\\')
    {
        return Err(CoreError::validation(
            "api_path must start with '/' and cannot contain '..', '?', '#', or '\\'",
            Some("api_path"),
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_additional_params(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > 512 || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "additional_params must not exceed 512 characters or contain control bytes",
            Some("additional_params"),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

pub(crate) fn validate_http_url_no_creds(raw: &str, field: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must not contain control characters"),
            Some(field),
        ));
    }
    let clean = validate_base_url(trimmed, trimmed)
        .map_err(|e| CoreError::validation(format!("Invalid {field}: {e}"), Some(field)))?;
    if clean.chars().count() > 512 {
        return Err(CoreError::validation(
            format!("{field} must not exceed 512 characters"),
            Some(field),
        ));
    }
    let parsed = url::Url::parse(&clean)
        .map_err(|_| CoreError::validation(format!("Invalid {field}"), Some(field)))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::validation(
            format!("{field} must not contain embedded username or password credentials"),
            Some(field),
        ));
    }
    Ok(clean)
}

pub(crate) fn has_traversal_or_control(raw: &str) -> bool {
    raw.chars().any(char::is_control) || raw.split(['/', '\\']).any(|seg| seg == "..")
}

pub(crate) fn is_cross_platform_abs(raw: &str) -> bool {
    raw.starts_with('/')
        || raw.starts_with("\\\\")
        || (raw.len() >= 3
            && raw.as_bytes()[0].is_ascii_alphabetic()
            && raw.as_bytes()[1] == b':'
            && matches!(raw.as_bytes()[2], b'/' | b'\\'))
}

pub(crate) fn redact_display_url(raw: &str) -> String {
    let redacted = redact_url_secrets(raw);
    if !raw.trim().ends_with('/') && !redacted.contains('?') && !redacted.contains('#') {
        redacted.trim_end_matches('/').to_string()
    } else {
        redacted
    }
}

fn lexical_normalize_abs(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonicalize_or_nearest_ancestor(path: &Path) -> Option<PathBuf> {
    if let Ok(c) = std::fs::canonicalize(path) {
        return Some(c);
    }
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        let name = cur.file_name()?;
        tail.push(name.to_os_string());
        cur = cur.parent()?;
        if let Ok(mut base) = std::fs::canonicalize(cur) {
            for seg in tail.into_iter().rev() {
                base.push(seg);
            }
            return Some(base);
        }
    }
}

fn is_windows_drive_root_str(raw: &str) -> bool {
    let b = raw.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let rest = &raw[2..];
        return rest.bytes().all(|c| c == b'/' || c == b'\\');
    }
    false
}

fn is_forbidden_system_dir(norm: &Path) -> bool {
    const FORBIDDEN_SYSTEM_DIRS: &[&str] = &[
        "/etc", "/proc", "/sys", "/dev", "/bin", "/sbin", "/usr", "/boot", "/root",
    ];
    FORBIDDEN_SYSTEM_DIRS
        .iter()
        .any(|prefix| norm == Path::new(prefix) || norm.starts_with(Path::new(prefix)))
}

fn has_symlink_in_path_or_ancestors(path: &Path) -> bool {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return true;
    }
    for anc in path.ancestors().skip(1) {
        if anc.parent().is_none() {
            break;
        }
        if let Ok(meta) = std::fs::symlink_metadata(anc)
            && meta.file_type().is_symlink()
        {
            return true;
        }
    }
    false
}

fn validate_safe_local_dir(
    raw: &str,
    field: &str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 512
        || has_traversal_or_control(trimmed)
        || is_windows_drive_root_str(trimmed)
        || !Path::new(trimmed).is_absolute()
    {
        return Err(CoreError::validation(
            format!(
                "{field} must be a valid absolute non-root local path up to 512 characters without '..'"
            ),
            Some(field),
        ));
    }

    let path = Path::new(trimmed);
    let norm = lexical_normalize_abs(path);
    if norm.parent().is_none() {
        return Err(CoreError::validation(
            format!("{field} cannot be a filesystem root"),
            Some(field),
        ));
    }
    if is_forbidden_system_dir(&norm) {
        return Err(CoreError::validation(
            format!("{field} cannot target a protected system directory"),
            Some(field),
        ));
    }
    if has_symlink_in_path_or_ancestors(path) {
        return Err(CoreError::validation(
            format!("{field} must not be or traverse a symbolic link"),
            Some(field),
        ));
    }

    let resolved = canonicalize_or_nearest_ancestor(path);
    if let Some(ref canon) = resolved {
        if canon.parent().is_none() {
            return Err(CoreError::validation(
                format!("{field} cannot resolve to a filesystem root"),
                Some(field),
            ));
        }
        if is_forbidden_system_dir(canon) {
            return Err(CoreError::validation(
                format!("{field} cannot resolve into a protected system directory"),
                Some(field),
            ));
        }
    }

    if let Some(dd) = data_dir {
        let dd_norm = lexical_normalize_abs(dd);
        let lexical_overlap =
            norm == dd_norm || norm.starts_with(&dd_norm) || dd_norm.starts_with(&norm);
        let dd_canon = canonicalize_or_nearest_ancestor(dd);
        let canon_overlap = matches!(
            (resolved.as_deref(), dd_canon.as_deref()),
            (Some(p), Some(d)) if p == d || p.starts_with(d) || d.starts_with(p)
        );
        if lexical_overlap || canon_overlap {
            return Err(CoreError::validation(
                format!(
                    "{field} cannot equal, be inside, or be an ancestor of Marquee's data directory"
                ),
                Some(field),
            ));
        }
    }

    Ok(trimmed.to_string())
}

#[cfg(test)]
pub(crate) fn validate_client_url(
    client_type: DownloadClientType,
    raw: &str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if client_capabilities(client_type).uses_local_filesystem {
        return validate_safe_local_dir(trimmed, "base_url", data_dir);
    }
    validate_http_url_no_creds(trimmed, "base_url")
}

pub(crate) async fn validate_client_url_async(
    client_type: DownloadClientType,
    raw: &str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    if client_capabilities(client_type).uses_local_filesystem {
        let raw_owned = raw.trim().to_string();
        let data_dir_owned = data_dir.map(Path::to_path_buf);
        return tokio::task::spawn_blocking(move || {
            validate_safe_local_dir(&raw_owned, "base_url", data_dir_owned.as_deref())
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("path validation task failed: {e}")))?;
    }
    validate_http_url_no_creds(raw.trim(), "base_url")
}

fn validate_remote_relocate_path(
    raw: &str,
    field: &str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    let trimmed = validate_required_remote_path(raw, field)?;
    if is_windows_drive_root_str(&trimmed) {
        return Err(CoreError::validation(
            format!("{field} cannot be a filesystem root"),
            Some(field),
        ));
    }
    // Check POSIX root & protected Unix system directories without probing the local host
    // filesystem (the relocate target lives on the download client's host/container).
    if trimmed.starts_with('/') {
        let norm = lexical_normalize_abs(Path::new(&trimmed));
        if norm.parent().is_none() {
            return Err(CoreError::validation(
                format!("{field} cannot be a filesystem root"),
                Some(field),
            ));
        }
        if is_forbidden_system_dir(&norm) {
            return Err(CoreError::validation(
                format!("{field} cannot target a protected system directory"),
                Some(field),
            ));
        }
        if let Some(dd) = data_dir {
            let dd_norm = lexical_normalize_abs(dd);
            if norm == dd_norm || norm.starts_with(&dd_norm) || dd_norm.starts_with(&norm) {
                return Err(CoreError::validation(
                    format!(
                        "{field} cannot equal, be inside, or be an ancestor of Marquee's data directory"
                    ),
                    Some(field),
                ));
            }
        }
    }
    Ok(trimmed)
}

pub(crate) fn validate_seed_relocate_path(
    client_type: DownloadClientType,
    raw: Option<&str>,
    data_dir: Option<&Path>,
) -> Result<Option<String>, CoreError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let caps = client_capabilities(client_type);
    if caps.uses_local_filesystem {
        // Filesystem-backed clients store their local completed-downloads folder in `seed_relocate_path`.
        return validate_safe_local_dir(s, "seed_relocate_path", data_dir).map(Some);
    }
    if !caps.supports_relocate {
        let detail = match client_type {
            DownloadClientType::Rtorrent => {
                "seed_relocate_path is not supported for rTorrent clients (XML-RPC relocation is unavailable); configure your client's completed downloads folder instead"
            }
            DownloadClientType::Sabnzbd | DownloadClientType::Nzbget => {
                "seed_relocate_path is not supported for Usenet clients; configure your client's native Temporary and Completed Download Folders instead"
            }
            _ => "seed_relocate_path is not supported for this download client type",
        };
        return Err(CoreError::validation(detail, Some("seed_relocate_path")));
    }
    validate_remote_relocate_path(s, "seed_relocate_path", data_dir).map(Some)
}

pub(crate) async fn validate_seed_relocate_path_async(
    client_type: DownloadClientType,
    raw: Option<&str>,
    data_dir: Option<&Path>,
) -> Result<Option<String>, CoreError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if client_capabilities(client_type).uses_local_filesystem {
        let s_owned = s.to_string();
        let data_dir_owned = data_dir.map(Path::to_path_buf);
        return tokio::task::spawn_blocking(move || {
            validate_safe_local_dir(
                &s_owned,
                "seed_relocate_path",
                data_dir_owned.as_deref(),
            )
            .map(Some)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("path validation task failed: {e}")))?;
    }
    validate_seed_relocate_path(client_type, Some(s), data_dir)
}

pub(crate) fn validate_required_remote_path(raw: &str, field: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 512
        || has_traversal_or_control(trimmed)
        || !is_cross_platform_abs(trimmed)
    {
        return Err(CoreError::validation(
            format!("{field} must be a valid absolute path up to 512 characters without '..'"),
            Some(field),
        ));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
pub(crate) fn validate_required_local_path(
    raw: &str,
    field: &str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    validate_safe_local_dir(raw, field, data_dir)
}

pub(crate) async fn validate_required_local_path_async(
    raw: &str,
    field: &'static str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    let raw_owned = raw.to_string();
    let data_dir_owned = data_dir.map(Path::to_path_buf);
    tokio::task::spawn_blocking(move || {
        validate_safe_local_dir(&raw_owned, field, data_dir_owned.as_deref())
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("path validation task failed: {e}")))?
}

pub(crate) fn normalize_seed_ratio_limit(raw: Option<f64>) -> Option<f64> {
    raw.filter(|&r| r.is_finite() && (0.0..=10_000.0).contains(&r))
}

pub(crate) fn normalize_category(raw: Option<&str>, fallback: &str) -> String {
    let cleaned: String = raw
        .map(str::trim)
        .map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>())
        .unwrap_or_default();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

pub(crate) fn clean_opt(raw: Option<String>, max_len: usize) -> Option<String> {
    let s = raw?;
    let cleaned: String = s
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_len)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(crate) fn dedup_tag_ids(raw: &[TagId]) -> Vec<TagId> {
    let uniq: BTreeSet<i64> = raw.iter().map(|t| t.as_i64()).collect();
    uniq.into_iter().map(TagId::new).collect()
}

pub(crate) async fn ensure_tags_exist(
    tx: &sea_orm::DatabaseTransaction,
    tag_ids: &[TagId],
) -> Result<(), CoreError> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    let raw_ids: Vec<i64> = tag_ids.iter().map(|t| t.as_i64()).collect();
    let mut found = 0usize;
    for chunk in raw_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let count = tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.iter().copied()))
            .count(tx)
            .await?;
        found = found.saturating_add(count as usize);
    }
    if found != tag_ids.len() {
        return Err(CoreError::validation(
            "One or more tag_ids do not exist",
            Some("tag_ids"),
        ));
    }
    Ok(())
}

pub(crate) fn model_to_client_view(
    r: download_clients::Model,
    tag_ids: Vec<TagId>,
) -> DownloadClientView {
    let client_type = r
        .client_type
        .parse::<DownloadClientType>()
        .unwrap_or(DownloadClientType::Qbittorrent);
    let protocol = r
        .protocol
        .parse::<DownloadProtocol>()
        .unwrap_or_else(|_| client_protocol(client_type));
    DownloadClientView {
        id: DownloadClientId::new(r.id),
        name: r.name,
        client_type,
        protocol,
        base_url: r.base_url,
        username: r.username,
        has_secret: r.secret_enc.is_some(),
        category_movies: r.category_movies,
        category_tv: r.category_tv,
        category_anime: r.category_anime,
        priority: r.priority,
        enabled: r.enabled,
        remove_completed: r.remove_completed,
        remove_failed: r.remove_failed,
        add_paused: r.add_paused,
        ignore_tls_errors: r.ignore_tls_errors,
        seed_relocate_path: r.seed_relocate_path,
        options: serde_json::from_str(&r.options_json).unwrap_or_default(),
        tag_ids,
        source: "manual".to_string(),
        last_error: r.last_error,
        last_checked_at: r.last_checked_at.map(|dt| dt.with_timezone(&Utc)),
        created_at: r.created_at.with_timezone(&Utc),
        updated_at: r.updated_at.with_timezone(&Utc),
    }
}

pub(crate) fn model_to_mapping_view(r: remote_path_mappings::Model) -> RemotePathMappingView {
    RemotePathMappingView {
        id: RemotePathMappingId::new(r.id),
        host: r.host,
        remote_path: r.remote_path,
        local_path: r.local_path,
        created_at: r.created_at.with_timezone(&Utc),
        updated_at: r.updated_at.with_timezone(&Utc),
    }
}

pub(crate) fn model_to_indexer_view(
    r: indexers::Model,
    decrypted_base_url: String,
    decrypted_additional_params: Option<String>,
    tag_ids: Vec<TagId>,
) -> IndexerView {
    let protocol = r
        .protocol
        .parse::<IndexerProtocol>()
        .unwrap_or(IndexerProtocol::Torznab);
    let freeleech_mode = r
        .freeleech_mode
        .parse::<FreeleechMode>()
        .unwrap_or(FreeleechMode::None);
    let categories: Vec<i32> = serde_json::from_str(&r.categories_json).unwrap_or_default();
    IndexerView {
        id: IndexerId::new(r.id),
        name: r.name,
        protocol,
        base_url: redact_display_url(&decrypted_base_url),
        has_api_key: r.api_key_enc.is_some(),
        categories,
        enabled: r.enabled,
        enable_rss: r.enable_rss,
        enable_interactive_search: r.enable_interactive_search,
        enable_automatic_search: r.enable_automatic_search,
        priority: r.priority,
        rate_limit_per_min: r.rate_limit_per_min,
        minimum_seeders: r.minimum_seeders,
        use_proxy: r.use_proxy,
        download_client_id: r.download_client_id.map(DownloadClientId::new),
        api_path: r.api_path,
        additional_params: decrypted_additional_params
            .as_deref()
            .map(redact_additional_params),
        retention_days: r.retention_days,
        allow_insecure_tls: r.allow_insecure_tls,
        total_queries: r.total_queries,
        total_failures: r.total_failures,
        consecutive_failures: r.consecutive_failures,
        avg_response_ms: r.avg_response_ms,
        last_error: r.last_error,
        backoff_until: r.backoff_until.map(|dt| dt.with_timezone(&Utc)),
        last_checked_at: r.last_checked_at.map(|dt| dt.with_timezone(&Utc)),
        seed_ratio_limit: r.seed_ratio_limit,
        seed_time_limit_mins: r.seed_time_limit_mins,
        season_pack_seed_time_mins: r.season_pack_seed_time_mins,
        freeleech_mode,
        skip_stalled_strikes: r.skip_stalled_strikes,
        tag_ids,
        last_rss_guid: r.last_rss_guid,
        last_rss_pub_date: r.last_rss_pub_date.map(|dt| dt.with_timezone(&Utc)),
        source: "manual".to_string(),
        created_at: r.created_at.with_timezone(&Utc),
        updated_at: r.updated_at.with_timezone(&Utc),
    }
}

pub(crate) fn normalized_prowlarr_prefix(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{}/", trimmed.to_ascii_lowercase())
    }
}

pub(crate) fn is_prowlarr_indexer(
    v: &IndexerView,
    synced_ids: &[i64],
    prowlarr_prefix: &str,
) -> bool {
    if synced_ids.contains(&v.id.as_i64()) {
        return true;
    }
    !prowlarr_prefix.is_empty() && v.base_url.to_ascii_lowercase().starts_with(prowlarr_prefix)
}

pub(crate) fn parse_prowlarr_tag_filter(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

pub(crate) fn matches_prowlarr_tag_filter(filter_tags: &[String], remote_labels: &[String]) -> bool {
    if filter_tags.is_empty() {
        return true;
    }
    remote_labels.iter().any(|label| {
        let lower = label.trim().to_ascii_lowercase();
        filter_tags.iter().any(|f| f == &lower)
    })
}

pub(crate) fn model_to_blocklist_view(r: download_blocklist::Model) -> BlocklistEntryView {
    let protocol = r
        .protocol
        .parse::<DownloadProtocol>()
        .unwrap_or(DownloadProtocol::Torrent);
    BlocklistEntryView {
        id: BlocklistId::new(r.id),
        media_item_id: r.media_item_id.map(MediaItemId::new),
        indexer_name: r.indexer_name,
        protocol,
        release_title: r.release_title,
        download_id: r.download_id,
        reason: r.reason,
        created_at: r.created_at.with_timezone(&Utc),
    }
}

pub(crate) fn model_to_history_view(r: activity_history::Model) -> ActivityHistoryView {
    let event_type = r
        .event_type
        .parse::<ActivityEventType>()
        .unwrap_or(ActivityEventType::Grabbed);
    let protocol = r
        .protocol
        .as_deref()
        .and_then(|s| s.parse::<DownloadProtocol>().ok());
    let details = serde_json::from_str(&r.details_json).unwrap_or(Value::Null);
    ActivityHistoryView {
        id: ActivityHistoryId::new(r.id),
        event_type,
        media_item_id: r.media_item_id.map(MediaItemId::new),
        version_target_id: r.version_target_id.map(VersionTargetId::new),
        episode_id: r.episode_id.map(EpisodeId::new),
        tracked_download_id: r.tracked_download_id.map(TrackedDownloadId::new),
        source_title: r.source_title,
        quality: r.quality,
        custom_format_score: r.custom_format_score,
        protocol,
        indexer_name: r.indexer_name,
        download_client_name: r.download_client_name,
        details,
        created_at: r.created_at.with_timezone(&Utc),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_seed_ratio_limit_rejects_nan_infinity_and_negative() {
        assert_eq!(normalize_seed_ratio_limit(Some(1.5)), Some(1.5));
        assert_eq!(normalize_seed_ratio_limit(Some(0.0)), Some(0.0));
        assert_eq!(normalize_seed_ratio_limit(Some(-0.1)), None);
        assert_eq!(normalize_seed_ratio_limit(Some(f64::NAN)), None);
        assert_eq!(normalize_seed_ratio_limit(Some(f64::INFINITY)), None);
        assert_eq!(normalize_seed_ratio_limit(Some(f64::NEG_INFINITY)), None);
    }

    #[test]
    fn validate_required_name_counts_chars_and_rejects_control_chars() {
        let cjk = "映画".repeat(64); // 128 chars, 384 UTF-8 bytes
        assert!(validate_required_name(&cjk, 128, "name").is_ok());
        assert!(validate_required_name(&format!("{cjk}一"), 128, "name").is_err());
        assert!(validate_required_name("bad\nname", 128, "name").is_err());
        assert!(validate_required_name("bad\0name", 128, "name").is_err());
        assert!(validate_required_name("   ", 128, "name").is_err());
    }

    #[test]
    fn prowlarr_tag_filter_parsing_and_matching() {
        let empty = parse_prowlarr_tag_filter(" ,  ");
        assert!(empty.is_empty());
        assert!(matches_prowlarr_tag_filter(&empty, &[]));

        let filters = parse_prowlarr_tag_filter("Marquee, anime ");
        assert_eq!(filters, vec!["marquee", "anime"]);
        assert!(matches_prowlarr_tag_filter(&filters, &["MARQUEE".to_string()]));
        assert!(matches_prowlarr_tag_filter(
            &filters,
            &["other".to_string(), "Anime".to_string()]
        ));
        assert!(!matches_prowlarr_tag_filter(&filters, &["sonarr".to_string()]));
        assert!(!matches_prowlarr_tag_filter(&filters, &[]));
    }

    #[test]
    fn local_path_validation_blocks_roots_system_dirs_symlinks_and_data_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let valid_dir = tmp.path().join("downloads");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&valid_dir).unwrap();

        // Valid directory outside data_dir passes across all 3 validators.
        assert!(
            validate_client_url(
                DownloadClientType::TorrentBlackhole,
                valid_dir.to_str().unwrap(),
                Some(&data_dir),
            )
            .is_ok()
        );
        assert!(
            validate_seed_relocate_path(
                DownloadClientType::TorrentBlackhole,
                Some(valid_dir.to_str().unwrap()),
                Some(&data_dir),
            )
            .is_ok()
        );
        assert!(
            validate_seed_relocate_path(
                DownloadClientType::Qbittorrent,
                Some(valid_dir.to_str().unwrap()),
                Some(&data_dir),
            )
            .is_ok()
        );
        assert!(
            validate_required_local_path(
                valid_dir.to_str().unwrap(),
                "local_path",
                Some(&data_dir),
            )
            .is_ok()
        );

        // Filesystem roots & protected system dirs are rejected.
        for bad in [
            "/",
            "C:\\",
            "C:/",
            "/etc",
            "/etc/cron.d",
            "/proc",
            "/proc/self",
            "/sys",
            "/dev",
            "/bin",
            "/sbin",
            "/usr",
            "/usr/local",
            "/boot",
            "/root",
            "/root/.ssh",
        ] {
            assert!(
                validate_client_url(DownloadClientType::TorrentBlackhole, bad, Some(&data_dir))
                    .is_err(),
                "blackhole must reject {bad}"
            );
            assert!(
                validate_seed_relocate_path(
                    DownloadClientType::TorrentBlackhole,
                    Some(bad),
                    Some(&data_dir),
                )
                .is_err(),
                "blackhole seed_relocate_path must reject {bad}"
            );
            assert!(
                validate_seed_relocate_path(
                    DownloadClientType::Qbittorrent,
                    Some(bad),
                    Some(&data_dir),
                )
                .is_err(),
                "remote seed_relocate_path must reject {bad}"
            );
            assert!(
                validate_required_local_path(bad, "local_path", Some(&data_dir)).is_err(),
                "RPM local_path must reject {bad}"
            );
        }

        // Exact data_dir, inside data_dir, and ancestor of data_dir are all rejected.
        let inside_data = data_dir.join("backups");
        assert!(
            validate_client_url(
                DownloadClientType::TorrentBlackhole,
                data_dir.to_str().unwrap(),
                Some(&data_dir),
            )
            .is_err()
        );
        assert!(
            validate_seed_relocate_path(
                DownloadClientType::TorrentBlackhole,
                Some(inside_data.to_str().unwrap()),
                Some(&data_dir),
            )
            .is_err()
        );
        assert!(
            validate_seed_relocate_path(
                DownloadClientType::Qbittorrent,
                Some(inside_data.to_str().unwrap()),
                Some(&data_dir),
            )
            .is_err()
        );
        assert!(
            validate_required_local_path(
                tmp.path().to_str().unwrap(),
                "local_path",
                Some(&data_dir),
            )
            .is_err()
        );

        // Unsupported clients reject non-empty seed_relocate_path with clear errors.
        for unsupported in [
            DownloadClientType::Rtorrent,
            DownloadClientType::Sabnzbd,
            DownloadClientType::Nzbget,
        ] {
            assert!(
                validate_seed_relocate_path(
                    unsupported,
                    Some("/data/seeding"),
                    Some(&data_dir),
                )
                .is_err(),
                "{unsupported:?} must reject non-empty seed_relocate_path"
            );
            assert!(
                validate_seed_relocate_path(unsupported, None, Some(&data_dir)).is_ok(),
                "{unsupported:?} must allow empty seed_relocate_path"
            );
        }

        // Supported remote clients accept remote paths (including Windows paths & {category})
        // without probing local host symlinks or existence.
        for supported in [
            DownloadClientType::Qbittorrent,
            DownloadClientType::Transmission,
            DownloadClientType::Deluge,
        ] {
            assert_eq!(
                validate_seed_relocate_path(
                    supported,
                    Some("/data/torrents/seeding/{category}"),
                    Some(&data_dir),
                )
                .unwrap(),
                Some("/data/torrents/seeding/{category}".to_string())
            );
            assert_eq!(
                validate_seed_relocate_path(
                    supported,
                    Some(r"D:\Seeding\{category}"),
                    Some(&data_dir),
                )
                .unwrap(),
                Some(r"D:\Seeding\{category}".to_string())
            );
        }

        // Direct symlink and ancestor symlink are rejected for local paths (blackhole/RPM),
        // but remote torrent seed_relocate_path does not probe local host symlinks.
        #[cfg(unix)]
        {
            let link_path = tmp.path().join("link_to_downloads");
            std::os::unix::fs::symlink(&valid_dir, &link_path).unwrap();
            assert!(
                validate_client_url(
                    DownloadClientType::TorrentBlackhole,
                    link_path.to_str().unwrap(),
                    Some(&data_dir),
                )
                .is_err()
            );
            assert!(
                validate_seed_relocate_path(
                    DownloadClientType::TorrentBlackhole,
                    Some(link_path.to_str().unwrap()),
                    Some(&data_dir),
                )
                .is_err()
            );
            assert!(
                validate_seed_relocate_path(
                    DownloadClientType::Qbittorrent,
                    Some(link_path.to_str().unwrap()),
                    Some(&data_dir),
                )
                .is_ok()
            );
            let child_under_link = link_path.join("subdir");
            assert!(
                validate_required_local_path(
                    child_under_link.to_str().unwrap(),
                    "local_path",
                    Some(&data_dir),
                )
                .is_err()
            );
        }
    }
}

//! Arr v3 `/downloadclient` and `/remotepathmapping` compatibility handlers.
//!
//! Owns translating Radarr/Sonarr download-client and remote-path-mapping JSON payloads
//! (including Blackhole folders, SABnzbd `apiKey`, and host/port/urlBase normalization) to
//! `AcquisitionService`. Does *not* own adapter wire protocols (`marquee-integrations`) or
//! direct SeaORM persistence (`marquee-core`).
//! Invariants: requires `system.settings` pre-body via `ArrRequireSystemSettings`; preserves
//! client `options` on Arr updates; routes `/downloadclient/test` through config validation.

use super::*;
use crate::{ArrAuditContext, ArrRequireSystemSettings};

const MAX_TAG_IDS: usize = 128;

// ---------------------------------------------------------------------------
// Download Clients (/downloadclient)
// ---------------------------------------------------------------------------

fn client_type_to_arr(ct: DownloadClientType) -> (&'static str, &'static str, &'static str) {
    match ct {
        DownloadClientType::Qbittorrent => ("QBittorrent", "qBittorrent", "QBittorrentSettings"),
        DownloadClientType::Transmission => ("Transmission", "Transmission", "TransmissionSettings"),
        DownloadClientType::Deluge => ("Deluge", "Deluge", "DelugeSettings"),
        DownloadClientType::Rtorrent => ("RTorrent", "rTorrent", "RTorrentSettings"),
        DownloadClientType::Sabnzbd => ("Sabnzbd", "SABnzbd", "SabnzbdSettings"),
        DownloadClientType::Nzbget => ("Nzbget", "NZBGet", "NzbgetSettings"),
        DownloadClientType::TorrentBlackhole => (
            "TorrentBlackhole",
            "Torrent Blackhole",
            "TorrentBlackholeSettings",
        ),
        DownloadClientType::UsenetBlackhole => (
            "UsenetBlackhole",
            "Usenet Blackhole",
            "UsenetBlackholeSettings",
        ),
    }
}

fn download_client_to_arr_json(c: &DownloadClientView, is_sonarr: bool) -> Value {
    let (implementation, impl_name, contract) = client_type_to_arr(c.client_type);
    let cat_field = if is_sonarr {
        arr_field("tvCategory", json!(c.category_tv))
    } else {
        arr_field("movieCategory", json!(c.category_movies))
    };

    let fields = match c.client_type {
        DownloadClientType::TorrentBlackhole => vec![
            arr_field("torrentFolder", json!(c.base_url)),
            arr_field(
                "watchFolder",
                json!(c.seed_relocate_path.as_deref().unwrap_or("")),
            ),
            cat_field,
        ],
        DownloadClientType::UsenetBlackhole => vec![
            arr_field("nzbFolder", json!(c.base_url)),
            arr_field(
                "watchFolder",
                json!(c.seed_relocate_path.as_deref().unwrap_or("")),
            ),
            cat_field,
        ],
        _ => {
            let parsed = url::Url::parse(&c.base_url).ok();
            let host = parsed
                .as_ref()
                .and_then(|u| u.host_str())
                .unwrap_or(&c.base_url)
                .to_string();
            let port = parsed
                .as_ref()
                .and_then(|u| u.port_or_known_default())
                .unwrap_or(8080);
            let use_ssl = parsed.as_ref().is_some_and(|u| u.scheme() == "https");
            let url_base = parsed
                .as_ref()
                .map(|u| u.path().trim_matches('/').to_string())
                .unwrap_or_default();
            let secret_field = if c.client_type == DownloadClientType::Sabnzbd {
                arr_field("apiKey", json!(if c.has_secret { "********" } else { "" }))
            } else {
                arr_field("password", json!(if c.has_secret { "********" } else { "" }))
            };
            vec![
                arr_field("host", json!(host)),
                arr_field("port", json!(port)),
                arr_field("useSsl", json!(use_ssl)),
                arr_field("urlBase", json!(url_base)),
                arr_field("username", json!(c.username.as_deref().unwrap_or(""))),
                secret_field,
                cat_field,
            ]
        }
    };

    json!({
        "id": c.id.as_i64(),
        "name": c.name,
        "enable": c.enabled,
        "protocol": match c.protocol {
            DownloadProtocol::Torrent => "torrent",
            DownloadProtocol::Usenet => "usenet",
        },
        "priority": c.priority,
        "removeCompletedDownloads": c.remove_completed,
        "removeFailedDownloads": c.remove_failed,
        "implementation": implementation,
        "implementationName": impl_name,
        "configContract": contract,
        "fields": fields,
        "tags": c.tag_ids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
    })
}

fn parse_arr_download_client_input(body: &Value) -> Result<SaveDownloadClientInput, ArrError> {
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Expected JSON object"))?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Download client name is required"))?
        .to_string();

    let impl_lower = obj
        .get("implementation")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let client_type = if impl_lower.contains("qbittorrent") {
        DownloadClientType::Qbittorrent
    } else if impl_lower.contains("transmission") {
        DownloadClientType::Transmission
    } else if impl_lower.contains("deluge") {
        DownloadClientType::Deluge
    } else if impl_lower.contains("rtorrent") {
        DownloadClientType::Rtorrent
    } else if impl_lower.contains("sabnzbd") {
        DownloadClientType::Sabnzbd
    } else if impl_lower.contains("nzbget") {
        DownloadClientType::Nzbget
    } else if impl_lower.contains("usenetblackhole") {
        DownloadClientType::UsenetBlackhole
    } else if impl_lower.contains("blackhole") {
        DownloadClientType::TorrentBlackhole
    } else {
        return Err(ArrError::bad_request(format!(
            "Unsupported download client implementation '{}'",
            obj.get("implementation")
                .and_then(Value::as_str)
                .unwrap_or("")
        )));
    };

    let is_blackhole = matches!(
        client_type,
        DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole
    );
    let base_url = if is_blackhole {
        field_str(obj, "torrentFolder")
            .or_else(|| field_str(obj, "nzbFolder"))
            .or_else(|| field_str(obj, "baseUrl"))
            .ok_or_else(|| ArrError::bad_request("Blackhole folder path is required"))?
    } else if let Some(direct) = field_str(obj, "baseUrl") {
        direct
    } else {
        let raw_host = field_str(obj, "host")
            .ok_or_else(|| ArrError::bad_request("Download client host field is required"))?;
        if raw_host.contains('/') || raw_host.contains('\\') {
            return Err(ArrError::bad_request(
                "Download client host must not contain path separators",
            ));
        }
        let host = if raw_host.starts_with('[') && raw_host.ends_with(']') {
            raw_host
        } else if raw_host.contains(':') {
            if raw_host.parse::<std::net::Ipv6Addr>().is_ok() {
                format!("[{raw_host}]")
            } else {
                return Err(ArrError::bad_request(
                    "Download client host must not contain ':' unless it is a valid IPv6 address",
                ));
            }
        } else {
            raw_host
        };
        let port = field_i32(obj, "port").unwrap_or(8080);
        if !(1..=65535).contains(&port) {
            return Err(ArrError::bad_request(
                "Download client port must be between 1 and 65535",
            ));
        }
        let use_ssl = field_bool(obj, "useSsl").unwrap_or(false);
        let scheme = if use_ssl { "https" } else { "http" };
        let url_base = field_str(obj, "urlBase").unwrap_or_default();
        let trimmed_base = url_base.trim_matches('/');
        if trimmed_base.is_empty() {
            format!("{scheme}://{host}:{port}")
        } else {
            format!("{scheme}://{host}:{port}/{trimmed_base}")
        }
    };

    let seed_relocate_path = if is_blackhole {
        field_str(obj, "watchFolder")
    } else {
        None
    };

    let tag_ids = body_tags(obj);
    if tag_ids.len() > MAX_TAG_IDS {
        return Err(ArrError::bad_request(format!(
            "Too many tags (max {MAX_TAG_IDS})"
        )));
    }

    let secret = field_str(obj, "password")
        .or_else(|| field_str(obj, "apiKey"))
        .filter(|s| !s.chars().all(|c| c == '*'));

    Ok(SaveDownloadClientInput {
        name,
        client_type,
        base_url,
        username: field_str(obj, "username"),
        secret,
        category_movies: field_str(obj, "movieCategory"),
        category_tv: field_str(obj, "tvCategory"),
        category_anime: field_str(obj, "animeCategory"),
        priority: obj
            .get("priority")
            .and_then(Value::as_i64)
            .and_then(|n| i32::try_from(n).ok())
            .unwrap_or(1),
        enabled: obj.get("enable").and_then(Value::as_bool).unwrap_or(true),
        remove_completed: obj
            .get("removeCompletedDownloads")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        remove_failed: obj
            .get("removeFailedDownloads")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        add_paused: field_bool(obj, "addPaused").unwrap_or(false),
        ignore_tls_errors: false,
        seed_relocate_path,
        options: marquee_domain::DownloadClientOptions::default(),
        tag_ids,
    })
}

pub async fn list_download_clients(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    ArrScopeExt(scope): ArrScopeExt,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let rows = runtime.acquisition.list_download_clients().await?;
    Ok(Json(Value::Array(
        rows.iter()
            .map(|c| download_client_to_arr_json(c, is_sonarr))
            .collect(),
    )))
}

pub async fn get_download_client(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    ArrScopeExt(scope): ArrScopeExt,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let row = runtime
        .acquisition
        .get_download_client(DownloadClientId::new(id))
        .await?;
    Ok(Json(download_client_to_arr_json(&row, is_sonarr)))
}

pub async fn create_download_client(
    State(runtime): State<Arc<AppRuntime>>,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrScopeExt(scope): ArrScopeExt,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let input = parse_arr_download_client_input(&body)?;
    let saved = runtime.acquisition.create_download_client(input).await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "integration.download_client_created",
            None,
            audit_ctx,
            Some(json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "client_type": saved.client_type,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok((
        StatusCode::CREATED,
        Json(download_client_to_arr_json(&saved, is_sonarr)),
    ))
}

pub async fn update_download_client(
    State(runtime): State<Arc<AppRuntime>>,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrScopeExt(scope): ArrScopeExt,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let client_id = DownloadClientId::new(id);
    let existing = runtime.acquisition.get_download_client(client_id).await?;
    let mut input = parse_arr_download_client_input(&body)?;
    if let Some(obj) = body.as_object() {
        if find_field(obj, "movieCategory").is_none() {
            input.category_movies =
                (!existing.category_movies.is_empty()).then_some(existing.category_movies);
        }
        if find_field(obj, "tvCategory").is_none() {
            input.category_tv = (!existing.category_tv.is_empty()).then_some(existing.category_tv);
        }
        if find_field(obj, "animeCategory").is_none() {
            input.category_anime =
                (!existing.category_anime.is_empty()).then_some(existing.category_anime);
        }
        if find_field(obj, "addPaused").is_none() {
            input.add_paused = existing.add_paused;
        }
        if find_field(obj, "watchFolder").is_none() {
            input.seed_relocate_path = existing.seed_relocate_path;
        }
    } else {
        input.seed_relocate_path = existing.seed_relocate_path;
    }
    input.ignore_tls_errors = existing.ignore_tls_errors;
    input.options = existing.options;
    let saved = runtime
        .acquisition
        .update_download_client(client_id, input)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "integration.download_client_updated",
            None,
            audit_ctx,
            Some(json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "client_type": saved.client_type,
                "enabled": saved.enabled,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok(Json(download_client_to_arr_json(&saved, is_sonarr)))
}

pub async fn delete_download_client(
    State(runtime): State<Arc<AppRuntime>>,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    runtime
        .acquisition
        .delete_download_client(DownloadClientId::new(id))
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "integration.download_client_deleted",
            None,
            audit_ctx,
            Some(json!({ "id": id, "via": "arr_v3" })),
        )
        .await;
    Ok(StatusCode::OK)
}

pub async fn test_download_client(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let existing_id = body
        .get("id")
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
        .map(DownloadClientId::new);
    let mut input = parse_arr_download_client_input(&body)?;
    if let Some(id) = existing_id
        && let Ok(existing) = runtime.acquisition.get_download_client(id).await
    {
        input.ignore_tls_errors = existing.ignore_tls_errors;
        if input.seed_relocate_path.is_none() {
            input.seed_relocate_path = existing.seed_relocate_path;
        }
    }
    let res = runtime
        .acquisition
        .test_download_client_config(
            existing_id,
            input.client_type,
            &input.base_url,
            input.username.take(),
            input.secret.take(),
            input.ignore_tls_errors,
            input.seed_relocate_path.take(),
        )
        .await?;
    if !res.ok {
        return Err(ArrError::bad_request(res.message));
    }
    Ok(Json(json!({})))
}

pub async fn download_client_schema(
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let all = [
        (DownloadClientType::Qbittorrent, "torrent"),
        (DownloadClientType::Transmission, "torrent"),
        (DownloadClientType::Deluge, "torrent"),
        (DownloadClientType::Rtorrent, "torrent"),
        (DownloadClientType::Sabnzbd, "usenet"),
        (DownloadClientType::Nzbget, "usenet"),
        (DownloadClientType::TorrentBlackhole, "torrent"),
        (DownloadClientType::UsenetBlackhole, "usenet"),
    ];
    let items: Vec<Value> = all
        .into_iter()
        .map(|(ct, proto)| {
            let (imp, name, contract) = client_type_to_arr(ct);
            let fields = match ct {
                DownloadClientType::TorrentBlackhole => vec![
                    arr_field("torrentFolder", json!("")),
                    arr_field("watchFolder", json!("")),
                    arr_field("movieCategory", json!("movies")),
                    arr_field("tvCategory", json!("tv")),
                ],
                DownloadClientType::UsenetBlackhole => vec![
                    arr_field("nzbFolder", json!("")),
                    arr_field("watchFolder", json!("")),
                    arr_field("movieCategory", json!("movies")),
                    arr_field("tvCategory", json!("tv")),
                ],
                DownloadClientType::Sabnzbd => vec![
                    arr_field("host", json!("localhost")),
                    arr_field("port", json!(8080)),
                    arr_field("useSsl", json!(false)),
                    arr_field("urlBase", json!("")),
                    arr_field("apiKey", json!("")),
                    arr_field("movieCategory", json!("movies")),
                    arr_field("tvCategory", json!("tv")),
                ],
                _ => vec![
                    arr_field("host", json!("localhost")),
                    arr_field("port", json!(8080)),
                    arr_field("useSsl", json!(false)),
                    arr_field("urlBase", json!("")),
                    arr_field("username", json!("")),
                    arr_field("password", json!("")),
                    arr_field("movieCategory", json!("movies")),
                    arr_field("tvCategory", json!("tv")),
                ],
            };
            json!({
                "implementation": imp,
                "implementationName": name,
                "configContract": contract,
                "protocol": proto,
                "fields": fields,
            })
        })
        .collect();
    Ok(Json(Value::Array(items)))
}

// ---------------------------------------------------------------------------
// Remote Path Mappings (/remotepathmapping)
// ---------------------------------------------------------------------------

fn rpm_to_arr_json(m: &RemotePathMappingView) -> Value {
    json!({
        "id": m.id.as_i64(),
        "host": m.host,
        "remotePath": m.remote_path,
        "localPath": m.local_path,
    })
}

fn parse_rpm_input(body: &Value) -> Result<SaveRemotePathMappingInput, ArrError> {
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Expected JSON object"))?;
    let host = obj
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("host is required"))?
        .to_string();
    let remote_path = obj
        .get("remotePath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("remotePath is required"))?
        .to_string();
    let local_path = obj
        .get("localPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("localPath is required"))?
        .to_string();
    Ok(SaveRemotePathMappingInput {
        host,
        remote_path,
        local_path,
    })
}

pub async fn list_remote_path_mappings(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let rows = runtime.acquisition.list_remote_path_mappings().await?;
    Ok(Json(Value::Array(rows.iter().map(rpm_to_arr_json).collect())))
}

pub async fn create_remote_path_mapping(
    State(runtime): State<Arc<AppRuntime>>,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let input = parse_rpm_input(&body)?;
    let saved = runtime
        .acquisition
        .create_remote_path_mapping(input)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "integration.remote_path_mapping_created",
            None,
            audit_ctx,
            Some(json!({ "id": saved.id.as_i64(), "host": saved.host, "via": "arr_v3" })),
        )
        .await;
    Ok((StatusCode::CREATED, Json(rpm_to_arr_json(&saved))))
}

pub async fn update_remote_path_mapping(
    State(runtime): State<Arc<AppRuntime>>,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let input = parse_rpm_input(&body)?;
    let saved = runtime
        .acquisition
        .update_remote_path_mapping(RemotePathMappingId::new(id), input)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "integration.remote_path_mapping_updated",
            None,
            audit_ctx,
            Some(json!({ "id": saved.id.as_i64(), "host": saved.host, "via": "arr_v3" })),
        )
        .await;
    Ok(Json(rpm_to_arr_json(&saved)))
}

pub async fn delete_remote_path_mapping(
    State(runtime): State<Arc<AppRuntime>>,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    runtime
        .acquisition
        .delete_remote_path_mapping(RemotePathMappingId::new(id))
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "integration.remote_path_mapping_deleted",
            None,
            audit_ctx,
            Some(json!({ "id": id, "via": "arr_v3" })),
        )
        .await;
    Ok(StatusCode::OK)
}


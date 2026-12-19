use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
};
use serde_json::{Map, Value, json};

use marquee_core::{
    AppRuntime, ChannelPublicConfig, ChannelSecretConfig, CollectionDetail, CollectionSummary,
    DownloadClientView, IndexerView, NotificationChannelView, RemotePathMappingView,
    SaveDownloadClientInput, SaveIndexerInput, SaveNotificationChannelInput,
    SaveRemotePathMappingInput, UpdateCollectionInput,
};
use marquee_domain::{
    CollectionId, DownloadClientId, DownloadClientType, DownloadProtocol, FreeleechMode,
    IndexerId, IndexerProtocol, LibraryId, MinimumAvailability, NotificationChannelId,
    NotificationChannelType, QualityProfileId, RemotePathMappingId, RootFolderId, TagId,
};

use crate::{ArrError, ArrId, ArrPrincipal, ArrQuery, ArrScopeExt, scope_is_sonarr};

fn arr_field(name: &str, value: Value) -> Value {
    json!({ "name": name, "value": value })
}

fn find_field<'a>(body: &'a Map<String, Value>, field_name: &str) -> Option<&'a Value> {
    body.get("fields")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find_map(|entry| {
                let obj = entry.as_object()?;
                let n = obj.get("name").and_then(Value::as_str)?;
                if n.eq_ignore_ascii_case(field_name) {
                    obj.get("value")
                } else {
                    None
                }
            })
        })
        .or_else(|| body.get(field_name))
}

fn field_str(body: &Map<String, Value>, name: &str) -> Option<String> {
    find_field(body, name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn field_i32(body: &Map<String, Value>, name: &str) -> Option<i32> {
    find_field(body, name).and_then(|v| {
        v.as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
    })
}

fn field_f64(body: &Map<String, Value>, name: &str) -> Option<f64> {
    find_field(body, name).and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    })
}

fn field_bool(body: &Map<String, Value>, name: &str) -> Option<bool> {
    find_field(body, name).and_then(|v| {
        v.as_bool().or_else(|| {
            v.as_str().and_then(|s| {
                if s.eq_ignore_ascii_case("true") || s == "1" {
                    Some(true)
                } else if s.eq_ignore_ascii_case("false") || s == "0" {
                    Some(false)
                } else {
                    None
                }
            })
        })
    })
}

fn field_i32_vec(body: &Map<String, Value>, name: &str) -> Vec<i32> {
    let Some(val) = find_field(body, name) else {
        return Vec::new();
    };
    if let Some(arr) = val.as_array() {
        return arr
            .iter()
            .filter_map(|v| {
                v.as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
            })
            .collect();
    }
    if let Some(s) = val.as_str() {
        return s
            .split(',')
            .filter_map(|p| p.trim().parse::<i32>().ok())
            .collect();
    }
    Vec::new()
}

fn body_tags(body: &Map<String, Value>) -> Vec<TagId> {
    body.get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .filter(|&id| id > 0)
                .map(TagId::new)
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Indexers (/indexer) — Prowlarr & Arr v3 compatibility
// ---------------------------------------------------------------------------

fn indexer_to_arr_json(idx: &IndexerView) -> Value {
    let (implementation, impl_name, contract, wire_protocol) = match idx.protocol {
        IndexerProtocol::Torznab => ("Torznab", "Torznab", "TorznabSettings", "torrent"),
        IndexerProtocol::Newznab => ("Newznab", "Newznab", "NewznabSettings", "usenet"),
        IndexerProtocol::TorrentRss => (
            "TorrentRssIndexer",
            "Torrent RSS Feed",
            "TorrentRssIndexerSettings",
            "torrent",
        ),
    };
    let mut fields = vec![
        arr_field("baseUrl", json!(idx.base_url)),
        arr_field("apiPath", json!(idx.api_path)),
        arr_field("apiKey", json!(if idx.has_api_key { "********" } else { "" })),
        arr_field("categories", json!(idx.categories)),
        arr_field("minimumSeeders", json!(idx.minimum_seeders)),
    ];
    if let Some(ref extra) = idx.additional_params {
        fields.push(arr_field("additionalParameters", json!(extra)));
    }
    if let Some(ratio) = idx.seed_ratio_limit {
        fields.push(arr_field("seedCriteria.seedRatio", json!(ratio)));
    }
    if let Some(time) = idx.seed_time_limit_mins {
        fields.push(arr_field("seedCriteria.seedTime", json!(time)));
    }
    if let Some(pack_time) = idx.season_pack_seed_time_mins {
        fields.push(arr_field("seedCriteria.seasonPackSeedTime", json!(pack_time)));
    }
    json!({
        "id": idx.id.as_i64(),
        "name": idx.name,
        "enableRss": idx.enable_rss,
        "enableAutomaticSearch": idx.enable_automatic_search,
        "enableInteractiveSearch": idx.enable_interactive_search,
        "supportsRss": true,
        "supportsSearch": true,
        "protocol": wire_protocol,
        "priority": idx.priority,
        "downloadClientId": idx.download_client_id.map(|id| id.as_i64()).unwrap_or(0),
        "implementation": implementation,
        "implementationName": impl_name,
        "configContract": contract,
        "fields": fields,
        "tags": idx.tag_ids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
    })
}

fn parse_arr_indexer_input(body: &Value) -> Result<SaveIndexerInput, ArrError> {
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Expected JSON object"))?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Indexer name is required"))?
        .to_string();

    let impl_str = obj
        .get("implementation")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let proto_str = obj
        .get("protocol")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let protocol = if impl_str.contains("rss") {
        IndexerProtocol::TorrentRss
    } else if impl_str.contains("newznab") || proto_str == "usenet" {
        IndexerProtocol::Newznab
    } else {
        IndexerProtocol::Torznab
    };

    let base_url = field_str(obj, "baseUrl")
        .or_else(|| field_str(obj, "url"))
        .ok_or_else(|| ArrError::bad_request("Indexer baseUrl field is required"))?;
    let raw_key = field_str(obj, "apiKey").filter(|k| !k.chars().all(|c| c == '*'));
    let api_path = field_str(obj, "apiPath");
    let additional_params = field_str(obj, "additionalParameters");
    let mut categories = field_i32_vec(obj, "categories");
    let anime_cats = field_i32_vec(obj, "animeCategories");
    for c in anime_cats {
        if !categories.contains(&c) {
            categories.push(c);
        }
    }

    let enable_rss = obj
        .get("enableRss")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let enable_automatic_search = obj
        .get("enableAutomaticSearch")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let enable_interactive_search = obj
        .get("enableInteractiveSearch")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let priority = obj
        .get("priority")
        .and_then(Value::as_i64)
        .and_then(|n| i32::try_from(n).ok())
        .unwrap_or(25);
    let download_client_id = obj
        .get("downloadClientId")
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
        .map(DownloadClientId::new);

    Ok(SaveIndexerInput {
        name,
        protocol,
        base_url,
        api_key: raw_key,
        categories,
        enabled: enable_rss || enable_automatic_search || enable_interactive_search,
        enable_rss,
        enable_interactive_search,
        enable_automatic_search,
        priority,
        rate_limit_per_min: 30,
        minimum_seeders: field_i32(obj, "minimumSeeders").unwrap_or(1),
        use_proxy: false,
        download_client_id,
        api_path,
        additional_params,
        retention_days: None,
        allow_insecure_tls: false,
        seed_ratio_limit: field_f64(obj, "seedCriteria.seedRatio"),
        seed_time_limit_mins: field_i32(obj, "seedCriteria.seedTime"),
        season_pack_seed_time_mins: field_i32(obj, "seedCriteria.seasonPackSeedTime"),
        freeleech_mode: FreeleechMode::None,
        skip_stalled_strikes: false,
        tag_ids: body_tags(obj),
    })
}

pub async fn list_indexers(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let rows = runtime.acquisition.list_indexers().await?;
    Ok(Json(Value::Array(
        rows.iter().map(indexer_to_arr_json).collect(),
    )))
}

pub async fn get_indexer(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let row = runtime.acquisition.get_indexer(IndexerId::new(id)).await?;
    Ok(Json(indexer_to_arr_json(&row)))
}

pub async fn create_indexer(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("system.settings")?;
    let input = parse_arr_indexer_input(&body)?;
    let saved = runtime.acquisition.create_indexer(input).await?;
    Ok((StatusCode::CREATED, Json(indexer_to_arr_json(&saved))))
}

pub async fn update_indexer(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let existing = runtime.acquisition.get_indexer(IndexerId::new(id)).await?;
    let mut input = parse_arr_indexer_input(&body)?;
    // Preserve Marquee-specific indexer settings not represented in the Arr v3 payload.
    input.rate_limit_per_min = existing.rate_limit_per_min;
    input.use_proxy = existing.use_proxy;
    input.retention_days = existing.retention_days;
    input.allow_insecure_tls = existing.allow_insecure_tls;
    input.freeleech_mode = existing.freeleech_mode;
    input.skip_stalled_strikes = existing.skip_stalled_strikes;
    if let Some(obj) = body.as_object() {
        if !has_arr_field(obj, "additionalParameters") {
            input.additional_params = existing.additional_params;
        }
        if !has_arr_field(obj, "seedCriteria.seedRatio") {
            input.seed_ratio_limit = existing.seed_ratio_limit;
        }
        if !has_arr_field(obj, "seedCriteria.seedTime") {
            input.seed_time_limit_mins = existing.seed_time_limit_mins;
        }
        if !has_arr_field(obj, "seedCriteria.seasonPackSeedTime") {
            input.season_pack_seed_time_mins = existing.season_pack_seed_time_mins;
        }
    }
    let saved = runtime
        .acquisition
        .update_indexer(IndexerId::new(id), input)
        .await?;
    Ok(Json(indexer_to_arr_json(&saved)))
}

fn has_arr_field(obj: &serde_json::Map<String, Value>, field_name: &str) -> bool {
    obj.get("fields")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|f| {
                f.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(field_name))
            })
        })
}

pub async fn delete_indexer(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("system.settings")?;
    runtime
        .acquisition
        .delete_indexer(IndexerId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

pub async fn test_indexer(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let existing_id = body
        .get("id")
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
        .map(IndexerId::new);
    let input = parse_arr_indexer_input(&body)?;
    if let Some(id) = existing_id
        && input.api_key.is_none()
    {
        let _ = runtime.acquisition.test_indexer(id).await?;
    } else {
        let _ = runtime
            .acquisition
            .test_indexer_config(
                existing_id,
                input.protocol,
                &input.base_url,
                input.api_path,
                input.api_key,
                input.allow_insecure_tls,
                input.additional_params,
                None,
            )
            .await?;
    }
    Ok(Json(json!({})))
}

pub async fn indexer_schema(
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    Ok(Json(json!([
        {
            "implementation": "Torznab",
            "implementationName": "Torznab",
            "configContract": "TorznabSettings",
            "protocol": "torrent",
            "supportsRss": true,
            "supportsSearch": true,
            "fields": [
                arr_field("baseUrl", json!("")),
                arr_field("apiPath", json!("/api")),
                arr_field("apiKey", json!("")),
                arr_field("categories", json!([2000, 5000])),
                arr_field("animeCategories", json!([])),
                arr_field("additionalParameters", json!("")),
                arr_field("minimumSeeders", json!(1)),
                arr_field("seedCriteria.seedRatio", json!(null)),
                arr_field("seedCriteria.seedTime", json!(null)),
                arr_field("seedCriteria.seasonPackSeedTime", json!(null))
            ]
        },
        {
            "implementation": "Newznab",
            "implementationName": "Newznab",
            "configContract": "NewznabSettings",
            "protocol": "usenet",
            "supportsRss": true,
            "supportsSearch": true,
            "fields": [
                arr_field("baseUrl", json!("")),
                arr_field("apiPath", json!("/api")),
                arr_field("apiKey", json!("")),
                arr_field("categories", json!([2000, 5000])),
                arr_field("animeCategories", json!([])),
                arr_field("additionalParameters", json!(""))
            ]
        }
    ])))
}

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
    let cat_field = if is_sonarr {
        arr_field("tvCategory", json!(c.category_tv))
    } else {
        arr_field("movieCategory", json!(c.category_movies))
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
        "fields": [
            arr_field("host", json!(host)),
            arr_field("port", json!(port)),
            arr_field("useSsl", json!(use_ssl)),
            arr_field("urlBase", json!(url_base)),
            arr_field("username", json!(c.username.as_deref().unwrap_or(""))),
            arr_field("password", json!(if c.has_secret { "********" } else { "" })),
            cat_field,
        ],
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

    let base_url = if matches!(
        client_type,
        DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole
    ) {
        field_str(obj, "torrentFolder")
            .or_else(|| field_str(obj, "nzbFolder"))
            .or_else(|| field_str(obj, "baseUrl"))
            .ok_or_else(|| ArrError::bad_request("Blackhole folder path is required"))?
    } else if let Some(direct) = field_str(obj, "baseUrl") {
        direct
    } else {
        let host = field_str(obj, "host")
            .ok_or_else(|| ArrError::bad_request("Download client host field is required"))?;
        let port = field_i32(obj, "port").unwrap_or(8080);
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
        seed_relocate_path: None,
        tag_ids: body_tags(obj),
    })
}

pub async fn list_download_clients(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrScopeExt(scope): ArrScopeExt,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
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
    ArrPrincipal(principal): ArrPrincipal,
    ArrScopeExt(scope): ArrScopeExt,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let row = runtime
        .acquisition
        .get_download_client(DownloadClientId::new(id))
        .await?;
    Ok(Json(download_client_to_arr_json(&row, is_sonarr)))
}

pub async fn create_download_client(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrScopeExt(scope): ArrScopeExt,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("system.settings")?;
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let input = parse_arr_download_client_input(&body)?;
    let saved = runtime.acquisition.create_download_client(input).await?;
    Ok((
        StatusCode::CREATED,
        Json(download_client_to_arr_json(&saved, is_sonarr)),
    ))
}

pub async fn update_download_client(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrScopeExt(scope): ArrScopeExt,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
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
    }
    input.ignore_tls_errors = existing.ignore_tls_errors;
    input.seed_relocate_path = existing.seed_relocate_path;
    let saved = runtime
        .acquisition
        .update_download_client(client_id, input)
        .await?;
    Ok(Json(download_client_to_arr_json(&saved, is_sonarr)))
}

pub async fn delete_download_client(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("system.settings")?;
    runtime
        .acquisition
        .delete_download_client(DownloadClientId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

pub async fn test_download_client(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let existing_id = body
        .get("id")
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
        .map(DownloadClientId::new);
    let input = parse_arr_download_client_input(&body)?;
    if let Some(id) = existing_id
        && input.secret.is_none()
    {
        let _ = runtime.acquisition.test_download_client(id).await?;
    } else {
        let _ = runtime
            .acquisition
            .test_download_client_config(
                existing_id,
                input.client_type,
                &input.base_url,
                input.username,
                input.secret,
                input.ignore_tls_errors,
            )
            .await?;
    }
    Ok(Json(json!({})))
}

pub async fn download_client_schema(
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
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
            json!({
                "implementation": imp,
                "implementationName": name,
                "configContract": contract,
                "protocol": proto,
                "fields": [
                    arr_field("host", json!("localhost")),
                    arr_field("port", json!(8080)),
                    arr_field("useSsl", json!(false)),
                    arr_field("username", json!("")),
                    arr_field("password", json!(""))
                ]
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
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let rows = runtime.acquisition.list_remote_path_mappings().await?;
    Ok(Json(Value::Array(rows.iter().map(rpm_to_arr_json).collect())))
}

pub async fn create_remote_path_mapping(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("system.settings")?;
    let input = parse_rpm_input(&body)?;
    let saved = runtime
        .acquisition
        .create_remote_path_mapping(input)
        .await?;
    Ok((StatusCode::CREATED, Json(rpm_to_arr_json(&saved))))
}

pub async fn update_remote_path_mapping(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let input = parse_rpm_input(&body)?;
    let saved = runtime
        .acquisition
        .update_remote_path_mapping(RemotePathMappingId::new(id), input)
        .await?;
    Ok(Json(rpm_to_arr_json(&saved)))
}

pub async fn delete_remote_path_mapping(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("system.settings")?;
    runtime
        .acquisition
        .delete_remote_path_mapping(RemotePathMappingId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

// ---------------------------------------------------------------------------
// Notifications (/notification)
// ---------------------------------------------------------------------------

fn notification_type_to_arr(ct: NotificationChannelType) -> (&'static str, &'static str, &'static str) {
    match ct {
        NotificationChannelType::Discord => ("Discord", "Discord", "DiscordSettings"),
        NotificationChannelType::Ntfy => ("Ntfy", "ntfy.sh", "NtfySettings"),
        NotificationChannelType::Gotify => ("Gotify", "Gotify", "GotifySettings"),
        NotificationChannelType::Pushover => ("Pushover", "Pushover", "PushoverSettings"),
        NotificationChannelType::Telegram => ("Telegram", "Telegram", "TelegramSettings"),
        NotificationChannelType::Webhook => ("Webhook", "Webhook", "WebhookSettings"),
    }
}

fn notification_to_arr_json(n: &NotificationChannelView) -> Value {
    let (implementation, impl_name, contract) = notification_type_to_arr(n.channel_type);
    let mut fields = Vec::new();
    if let Some(ref url) = n.config.url {
        fields.push(arr_field("url", json!(url)));
    }
    if let Some(ref username) = n.config.username {
        fields.push(arr_field("username", json!(username)));
    }
    if let Some(ref chat_id) = n.config.chat_id {
        fields.push(arr_field("chatId", json!(chat_id)));
    }
    if let Some(priority) = n.config.priority {
        fields.push(arr_field("priority", json!(priority)));
    }
    json!({
        "id": n.id.as_i64(),
        "name": n.name,
        "onGrab": n.on_grab,
        "onDownload": n.on_import,
        "onUpgrade": n.on_upgrade,
        "onRename": n.on_rename,
        "onMovieDelete": n.on_delete,
        "onSeriesDelete": n.on_delete,
        "onHealthIssue": n.on_health_issue,
        "implementation": implementation,
        "implementationName": impl_name,
        "configContract": contract,
        "fields": fields,
        "tags": [],
    })
}

fn parse_arr_notification_input(body: &Value) -> Result<SaveNotificationChannelInput, ArrError> {
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Expected JSON object"))?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Notification name is required"))?
        .to_string();
    let impl_lower = obj
        .get("implementation")
        .and_then(Value::as_str)
        .unwrap_or("webhook")
        .to_ascii_lowercase();
    let channel_type = if impl_lower.contains("discord") {
        NotificationChannelType::Discord
    } else if impl_lower.contains("ntfy") {
        NotificationChannelType::Ntfy
    } else if impl_lower.contains("gotify") {
        NotificationChannelType::Gotify
    } else if impl_lower.contains("pushover") {
        NotificationChannelType::Pushover
    } else if impl_lower.contains("telegram") {
        NotificationChannelType::Telegram
    } else {
        NotificationChannelType::Webhook
    };

    let config = ChannelPublicConfig {
        url: field_str(obj, "url").or_else(|| field_str(obj, "serverUrl")),
        username: field_str(obj, "username"),
        chat_id: field_str(obj, "chatId"),
        priority: field_i32(obj, "priority"),
    };
    let webhook_url = field_str(obj, "webHookUrl")
        .or_else(|| field_str(obj, "webhookUrl"))
        .filter(|s| !s.chars().all(|c| c == '*'));
    let token = field_str(obj, "token")
        .or_else(|| field_str(obj, "appToken"))
        .or_else(|| field_str(obj, "botToken"))
        .or_else(|| field_str(obj, "apiKey"))
        .filter(|s| !s.chars().all(|c| c == '*'));
    let user_key = field_str(obj, "userKey").filter(|s| !s.chars().all(|c| c == '*'));
    let signing_secret = field_str(obj, "signingSecret")
        .or_else(|| field_str(obj, "password"))
        .filter(|s| !s.chars().all(|c| c == '*'));
    let has_secrets =
        webhook_url.is_some() || token.is_some() || user_key.is_some() || signing_secret.is_some();

    let on_delete = obj
        .get("onMovieDelete")
        .or_else(|| obj.get("onSeriesDelete"))
        .or_else(|| obj.get("onDelete"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Ok(SaveNotificationChannelInput {
        name,
        channel_type,
        enabled: true,
        allow_insecure_tls: false,
        on_grab: obj.get("onGrab").and_then(Value::as_bool).unwrap_or(false),
        on_import: obj
            .get("onDownload")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        on_upgrade: obj
            .get("onUpgrade")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        on_rename: obj
            .get("onRename")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        on_delete,
        on_download_failed: true,
        on_health_issue: obj
            .get("onHealthIssue")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        config,
        secrets: has_secrets.then_some(ChannelSecretConfig {
            webhook_url,
            token,
            user_key,
            signing_secret,
        }),
    })
}

pub async fn list_notifications(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let rows = runtime.notifications.list().await?;
    Ok(Json(Value::Array(
        rows.iter().map(notification_to_arr_json).collect(),
    )))
}

pub async fn get_notification(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let row = runtime
        .notifications
        .get(NotificationChannelId::new(id))
        .await?;
    Ok(Json(notification_to_arr_json(&row)))
}

pub async fn create_notification(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("system.settings")?;
    let input = parse_arr_notification_input(&body)?;
    let saved = runtime.notifications.create(input).await?;
    Ok((StatusCode::CREATED, Json(notification_to_arr_json(&saved))))
}

pub async fn update_notification(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let input = parse_arr_notification_input(&body)?;
    let saved = runtime
        .notifications
        .update(NotificationChannelId::new(id), input)
        .await?;
    Ok(Json(notification_to_arr_json(&saved)))
}

pub async fn delete_notification(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("system.settings")?;
    runtime
        .notifications
        .delete(NotificationChannelId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

pub async fn test_notification(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let existing_id = body
        .get("id")
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
        .map(NotificationChannelId::new);
    if let Some(id) = existing_id {
        runtime.notifications.test_channel(id).await?;
    } else {
        let input = parse_arr_notification_input(&body)?;
        runtime.notifications.test_unsaved(input, None).await?;
    }
    Ok(Json(json!({})))
}

pub async fn notification_schema(
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let all = [
        NotificationChannelType::Webhook,
        NotificationChannelType::Discord,
        NotificationChannelType::Ntfy,
        NotificationChannelType::Gotify,
        NotificationChannelType::Pushover,
        NotificationChannelType::Telegram,
    ];
    let items: Vec<Value> = all
        .into_iter()
        .map(|ct| {
            let (imp, name, contract) = notification_type_to_arr(ct);
            json!({
                "implementation": imp,
                "implementationName": name,
                "configContract": contract,
                "fields": [arr_field("url", json!(""))]
            })
        })
        .collect();
    Ok(Json(Value::Array(items)))
}

// ---------------------------------------------------------------------------
// Radarr Collections (/collection)
// ---------------------------------------------------------------------------

fn min_availability_to_arr(v: MinimumAvailability) -> &'static str {
    match v {
        MinimumAvailability::Announced => "announced",
        MinimumAvailability::InCinemas => "inCinemas",
        MinimumAvailability::Released => "released",
    }
}

fn parse_arr_min_availability(raw: &str) -> Option<MinimumAvailability> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "announced" => Some(MinimumAvailability::Announced),
        "incinemas" | "in_cinemas" => Some(MinimumAvailability::InCinemas),
        "released" => Some(MinimumAvailability::Released),
        _ => None,
    }
}

fn collection_summary_to_arr_json(c: &CollectionSummary) -> Value {
    json!({
        "id": c.id.as_i64(),
        "title": c.title,
        "sortTitle": c.title.to_ascii_lowercase(),
        "tmdbId": c.tmdb_id,
        "overview": c.overview.as_deref().unwrap_or(""),
        "monitored": c.monitored,
        "qualityProfileId": c.quality_profile_id.map(|id| id.as_i64()).unwrap_or(0),
        "searchOnAdd": c.search_on_add,
        "minimumAvailability": min_availability_to_arr(c.minimum_availability),
        "images": c.poster_url.as_ref().map(|u| vec![json!({"coverType": "poster", "remoteUrl": u})]).unwrap_or_default(),
        "missingMovies": c.missing_count,
    })
}

fn collection_detail_to_arr_json(c: &CollectionDetail) -> Value {
    let mut base = collection_summary_to_arr_json(&c.summary);
    if let Some(obj) = base.as_object_mut() {
        let movies: Vec<Value> = c
            .parts
            .iter()
            .map(|p| {
                json!({
                    "tmdbId": p.tmdb_movie_id,
                    "title": p.title,
                    "year": p.year.unwrap_or(0),
                    "inLibrary": p.media_item_id.is_some(),
                })
            })
            .collect();
        obj.insert("movies".to_string(), Value::Array(movies));
    }
    base
}

pub async fn list_collections(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    query: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let tmdb_filter = query.get_i32("tmdbId");
    let page = runtime
        .catalog
        .list_collections(marquee_core::PageRequest {
            page: Some(1),
            page_size: Some(250),
        })
        .await?;
    let items: Vec<Value> = page
        .items
        .iter()
        .filter(|c| tmdb_filter.is_none_or(|t| c.tmdb_id == t))
        .map(collection_summary_to_arr_json)
        .collect();
    Ok(Json(Value::Array(items)))
}

pub async fn get_collection(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let detail = runtime.catalog.get_collection(CollectionId::new(id)).await?;
    Ok(Json(collection_detail_to_arr_json(&detail)))
}

pub async fn update_collection(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Expected JSON object"))?;
    let min_avail = obj
        .get("minimumAvailability")
        .and_then(Value::as_str)
        .and_then(parse_arr_min_availability);
    let quality_profile_id = obj
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .map(|pid| (pid > 0).then(|| QualityProfileId::new(pid)));
    let library_id = obj
        .get("libraryId")
        .and_then(Value::as_i64)
        .map(|lid| (lid > 0).then(|| LibraryId::new(lid)));
    let root_folder_id = obj
        .get("rootFolderId")
        .and_then(Value::as_i64)
        .map(|rfid| (rfid > 0).then(|| RootFolderId::new(rfid)));

    let updated = runtime
        .catalog
        .update_collection(
            CollectionId::new(id),
            UpdateCollectionInput {
                monitored: obj.get("monitored").and_then(Value::as_bool),
                library_id,
                root_folder_id,
                quality_profile_id,
                minimum_availability: min_avail,
                search_on_add: obj.get("searchOnAdd").and_then(Value::as_bool),
            },
        )
        .await?;
    Ok(Json(collection_detail_to_arr_json(&updated)))
}

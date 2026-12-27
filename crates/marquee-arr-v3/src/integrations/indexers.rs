//! Arr v3 `/indexer` compatibility handlers for Prowlarr, Radarr, and Sonarr.
//!
//! Owns translating Torznab/Newznab/TorrentRSS indexer payloads and `/indexer/test` requests
//! into `AcquisitionService` calls. Does *not* own indexer HTTP probing (`marquee-integrations`)
//! or DB persistence (`marquee-core::acquisition`).
//! Invariants: requires pre-body `ArrRequireSystemSettings`, caps `categories` (500) and
//! `tag_ids` (128), wraps API keys in `SecretString`, records audit entries, and preserves
//! Marquee-only fields (`allow_insecure_tls`, rate limits) on PUT/test.

use super::*;
use crate::{ArrAuditContext, ArrRequireSystemSettings};
use secrecy::SecretString;

const MAX_INDEXER_CATEGORIES: usize = 500;
const MAX_TAG_IDS: usize = 128;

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
    let raw_key = field_str(obj, "apiKey")
        .filter(|k| !k.chars().all(|c| c == '*'))
        .map(SecretString::from);
    let api_path = field_str(obj, "apiPath");
    let additional_params = field_str(obj, "additionalParameters");
    let mut categories = field_i32_vec(obj, "categories");
    let anime_cats = field_i32_vec(obj, "animeCategories");
    for c in anime_cats {
        if !categories.contains(&c) {
            categories.push(c);
        }
    }
    if categories.len() > MAX_INDEXER_CATEGORIES {
        return Err(ArrError::bad_request(format!(
            "Too many categories (max {MAX_INDEXER_CATEGORIES})"
        )));
    }
    let tag_ids = body_tags(obj);
    if tag_ids.len() > MAX_TAG_IDS {
        return Err(ArrError::bad_request(format!(
            "Too many tags (max {MAX_TAG_IDS})"
        )));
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
        tag_ids,
    })
}

pub async fn list_indexers(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let rows = runtime.acquisition.list_indexers().await?;
    Ok(Json(Value::Array(
        rows.iter().map(indexer_to_arr_json).collect(),
    )))
}

pub async fn get_indexer(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let row = runtime.acquisition.get_indexer(IndexerId::new(id)).await?;
    Ok(Json(indexer_to_arr_json(&row)))
}

pub async fn create_indexer(
    State(runtime): State<Arc<AppRuntime>>,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let input = parse_arr_indexer_input(&body)?;
    let saved = runtime.acquisition.create_indexer(input).await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_created",
            None,
            audit_ctx,
            Some(json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "protocol": saved.protocol,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok((StatusCode::CREATED, Json(indexer_to_arr_json(&saved))))
}

pub async fn update_indexer(
    State(runtime): State<Arc<AppRuntime>>,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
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
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_updated",
            None,
            audit_ctx,
            Some(json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "protocol": saved.protocol,
                "enabled": saved.enabled,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok(Json(indexer_to_arr_json(&saved)))
}


pub async fn delete_indexer(
    State(runtime): State<Arc<AppRuntime>>,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    runtime
        .acquisition
        .delete_indexer(IndexerId::new(id))
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_deleted",
            None,
            audit_ctx,
            Some(json!({ "id": id, "via": "arr_v3" })),
        )
        .await;
    Ok(StatusCode::OK)
}

pub async fn test_indexer(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let existing_id = body
        .get("id")
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
        .map(IndexerId::new);
    let mut input = parse_arr_indexer_input(&body)?;
    if let Some(id) = existing_id
        && let Ok(existing) = runtime.acquisition.get_indexer(id).await
    {
        input.allow_insecure_tls = existing.allow_insecure_tls;
        if let Some(obj) = body.as_object() {
            if !has_arr_field(obj, "additionalParameters") {
                input.additional_params = existing.additional_params;
            }
            if !has_arr_field(obj, "apiPath") {
                input.api_path = Some(existing.api_path);
            }
        }
    }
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
    Ok(Json(json!({})))
}

pub async fn indexer_schema(
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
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

/// `GET /indexer/status` — reports indexers currently failing or in backoff.
pub async fn list_indexer_statuses(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let rows = runtime.acquisition.list_indexers().await?;
    let statuses: Vec<Value> = rows
        .into_iter()
        .filter(|idx| idx.consecutive_failures > 0 || idx.backoff_until.is_some())
        .map(|idx| {
            let most_recent = idx.last_checked_at.unwrap_or(idx.updated_at);
            json!({
                "indexerId": idx.id.as_i64(),
                "initialFailure": most_recent,
                "mostRecentFailure": most_recent,
                "escalationLevel": idx.consecutive_failures.max(0),
                "disabledTill": idx.backoff_until,
            })
        })
        .collect();
    Ok(Json(Value::Array(statuses)))
}

/// `GET /indexerflag` — returns the Arr v3 indexer flag bitmask catalog.
pub async fn list_indexer_flags(
    crate::ArrRequireLibraryView(_principal): crate::ArrRequireLibraryView,
) -> Result<Json<Value>, ArrError> {
    const FLAGS: &[(i64, &str)] = &[
        (1, "G_Freeleech"),
        (2, "G_Halfleech"),
        (4, "G_DoubleUpload"),
        (8, "PTP_Golden"),
        (16, "PTP_Approved"),
        (32, "H_Internal"),
        (64, "G_Scene"),
        (128, "G_Freeleech75"),
        (256, "G_Freeleech25"),
        (512, "Nuked"),
    ];
    let items: Vec<Value> = FLAGS
        .iter()
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect();
    Ok(Json(Value::Array(items)))
}


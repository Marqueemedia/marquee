//! Arr v3 compatibility handlers for indexers, download clients, remote path mappings,
//! notification channels, and Radarr collections.
//!
//! Shared Arr `fields[]` parsing helpers live here; resource handlers are split into
//! `indexers`, `download_clients`, `notifications`, and `collections`. All handlers delegate
//! exclusively to `marquee-core` services (zero direct SeaORM queries).

mod collections;
mod download_clients;
mod indexers;
mod notifications;

pub use collections::{
    bulk_update_collections, get_collection, list_collections, update_collection,
};
pub use download_clients::{
    create_download_client, create_remote_path_mapping, delete_download_client,
    delete_remote_path_mapping, download_client_schema, get_download_client,
    list_download_clients, list_remote_path_mappings, test_download_client,
    update_download_client, update_remote_path_mapping,
};
pub use indexers::{
    create_indexer, delete_indexer, get_indexer, indexer_schema, list_indexer_flags,
    list_indexer_statuses, list_indexers, test_indexer, update_indexer,
};
pub use notifications::{
    create_notification, delete_notification, get_notification, list_notifications,
    notification_schema, test_notification, update_notification,
};

pub(super) use std::sync::Arc;

pub(super) use axum::{Json, extract::State, http::StatusCode};
pub(super) use serde_json::{Map, Value, json};

pub(super) use marquee_core::{
    AppRuntime, ChannelPublicConfig, ChannelSecretConfig, CollectionDetail, CollectionSummary,
    DownloadClientView, IndexerView, NotificationChannelView, RemotePathMappingView,
    SaveDownloadClientInput, SaveIndexerInput, SaveNotificationChannelInput,
    SaveRemotePathMappingInput, UpdateCollectionInput,
};
pub(super) use marquee_domain::{
    CollectionId, DownloadClientId, DownloadClientType, DownloadProtocol, FreeleechMode,
    IndexerId, IndexerProtocol, LibraryId, MinimumAvailability, NotificationChannelId,
    NotificationChannelType, QualityProfileId, RemotePathMappingId, RootFolderId, TagId,
};

pub(super) use crate::{ArrError, ArrId, ArrPrincipal, ArrQuery, ArrScopeExt, scope_is_sonarr};

pub(super) fn arr_field(name: &str, value: Value) -> Value {
    json!({ "name": name, "value": value })
}

pub(super) fn find_field<'a>(body: &'a Map<String, Value>, field_name: &str) -> Option<&'a Value> {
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
        .or_else(|| {
            body.get(field_name).or_else(|| {
                body.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(field_name))
                    .map(|(_, v)| v)
            })
        })
}

pub(super) fn field_str(body: &Map<String, Value>, name: &str) -> Option<String> {
    find_field(body, name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(super) fn field_i32(body: &Map<String, Value>, name: &str) -> Option<i32> {
    find_field(body, name).and_then(|v| {
        v.as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
    })
}

pub(super) fn field_f64(body: &Map<String, Value>, name: &str) -> Option<f64> {
    find_field(body, name).and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    })
}

pub(super) fn field_bool(body: &Map<String, Value>, name: &str) -> Option<bool> {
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

pub(super) fn field_i32_vec(body: &Map<String, Value>, name: &str) -> Vec<i32> {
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

pub(super) fn body_tags(body: &Map<String, Value>, max_len: usize) -> Result<Vec<TagId>, ArrError> {
    match body.get("tags") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(v) => Ok(crate::parse_strict_positive_i64_array(v, "tags", max_len)?
            .into_iter()
            .map(TagId::new)
            .collect()),
    }
}

pub(super) fn has_arr_field(obj: &serde_json::Map<String, Value>, field_name: &str) -> bool {
    let in_fields = obj
        .get("fields")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|f| {
                f.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(field_name))
            })
        });
    in_fields || obj.keys().any(|k| k.eq_ignore_ascii_case(field_name))
}


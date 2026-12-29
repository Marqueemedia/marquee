//! Prowlarr v1 public snapshot DTOs and raw wire deserialization types.
//!
//! Owns `ProwlarrSystemStatus`, `ProwlarrTag`, `SyncedProwlarrIndexer`, `ProwlarrSnapshot`,
//! and internal `Prowlarr*Raw` structs. Does *not* own HTTP requests (`prowlarr::mod`) or
//! URL/tag mapping (`prowlarr::mapping`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use marquee_domain::IndexerProtocol;

use crate::http::deserialize_null_default;

use super::super::IndexerCapabilities;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProwlarrSystemStatus {
    pub app_name: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProwlarrTag {
    pub id: i64,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProwlarrFieldRaw {
    pub name: String,
    pub value: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProwlarrCapsCategoryRaw {
    pub id: i32,
    #[serde(
        rename = "subCategories",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub sub_categories: Vec<ProwlarrCapsCategoryRaw>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProwlarrCapsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub categories: Vec<ProwlarrCapsCategoryRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub search_params: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub movie_search_params: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tv_search_params: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProwlarrIndexerRaw {
    pub id: i64,
    pub name: String,
    #[serde(default = "default_true")]
    pub enable: bool,
    pub protocol: String,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub fields: Vec<ProwlarrFieldRaw>,
    #[serde(default)]
    pub capabilities: Option<ProwlarrCapsRaw>,
}

fn default_true() -> bool {
    true
}

fn default_priority() -> i32 {
    25
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncedProwlarrIndexer {
    pub remote_id: i64,
    pub name: String,
    pub enabled: bool,
    pub protocol: IndexerProtocol,
    pub proxy_url: String,
    pub categories: Vec<i32>,
    pub priority: i32,
    pub minimum_seeders: i32,
    /// Prowlarr-internal tag labels preserved separately so `marquee-core` can keep user tags clean.
    pub prowlarr_remote_labels: Vec<String>,
    #[serde(default)]
    pub capabilities: Option<IndexerCapabilities>,
}

#[derive(Debug, Clone)]
pub struct ProwlarrSnapshot {
    pub status: ProwlarrSystemStatus,
    pub tags: Vec<ProwlarrTag>,
    pub indexers: Vec<SyncedProwlarrIndexer>,
    pub warnings: Vec<String>,
}

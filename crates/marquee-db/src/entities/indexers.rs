use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "indexers")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique)]
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub api_key_enc: Option<String>,
    pub categories_json: String,
    pub enabled: bool,
    pub enable_rss: bool,
    pub enable_interactive_search: bool,
    pub enable_automatic_search: bool,
    pub priority: i32,
    pub rate_limit_per_min: i32,
    pub minimum_seeders: i32,
    pub use_proxy: bool,
    pub download_client_id: Option<i64>,
    pub api_path: String,
    pub additional_params: Option<String>,
    pub retention_days: Option<i32>,
    pub allow_insecure_tls: bool,
    pub total_queries: i64,
    pub total_failures: i64,
    pub consecutive_failures: i32,
    pub avg_response_ms: i32,
    pub last_error: Option<String>,
    pub backoff_until: Option<DateTimeWithTimeZone>,
    pub last_checked_at: Option<DateTimeWithTimeZone>,
    pub seed_ratio_limit: Option<f64>,
    pub seed_time_limit_mins: Option<i32>,
    pub season_pack_seed_time_mins: Option<i32>,
    pub freeleech_mode: String,
    pub skip_stalled_strikes: bool,
    pub last_rss_guid: Option<String>,
    pub last_rss_pub_date: Option<DateTimeWithTimeZone>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

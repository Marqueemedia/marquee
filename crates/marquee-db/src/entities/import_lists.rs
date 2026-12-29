use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "import_lists")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub name: String,
    pub provider: String,
    pub enabled: bool,
    pub action: String,
    pub media_filter: String,
    pub config_json: String,
    pub secret_enc: Option<String>,
    pub show_on_discover: bool,
    pub discover_sort_order: i32,
    pub target_library_id: Option<i64>,
    pub quality_profile_id: Option<i64>,
    pub root_folder_id: Option<i64>,
    pub monitored: bool,
    pub search_on_add: bool,
    pub min_rating: Option<f64>,
    pub min_year: Option<i32>,
    pub max_items_per_sync: i32,
    pub sync_interval_minutes: i32,
    pub request_user_id: Option<String>,
    pub owner_user_id: Option<String>,
    pub shared_with_users: bool,
    pub sync_level: String,
    pub last_synced_at: Option<DateTimeWithTimeZone>,
    pub last_sync_status: Option<String>,
    pub last_sync_error: Option<String>,
    pub last_item_count: i32,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

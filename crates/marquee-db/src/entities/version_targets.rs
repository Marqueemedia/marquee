use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "version_targets")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub media_item_id: i64,
    pub library_id: i64,
    pub root_folder_id: i64,
    pub label: String,
    pub folder_path: String,
    pub quality_profile_id: Option<i64>,
    pub monitored: bool,
    pub monitor_preset: String,
    pub monitor_new_items: String,
    pub edition: Option<String>,
    pub preferred_language: Option<String>,
    pub minimum_availability: String,
    pub use_season_folders: bool,
    pub source_kind: String,
    pub file_count: i32,
    pub total_size_bytes: i64,
    pub monitored_episode_count: i32,
    pub available_episode_count: i32,
    pub missing_monitored_count: i32,
    pub best_resolution: Option<String>,
    pub best_hdr: Option<String>,
    pub cutoff_met: bool,
    pub last_searched_at: Option<DateTimeWithTimeZone>,
    pub routing_mode: String,
    pub routed_by_rule_id: Option<i64>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

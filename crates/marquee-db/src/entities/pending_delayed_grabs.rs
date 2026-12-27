use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "pending_delayed_grabs")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub delay_profile_id: Option<i64>,
    pub media_item_id: i64,
    pub version_target_id: i64,
    pub indexer_id: Option<i64>,
    pub download_client_id: Option<i64>,
    pub indexer_name: Option<String>,
    pub protocol: String,
    pub release_title: String,
    pub download_url_enc: String,
    pub info_hash: Option<String>,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub reason: String,
    pub published_at: DateTimeWithTimeZone,
    pub grab_after_at: DateTimeWithTimeZone,
    pub state: String,
    pub retry_count: i32,
    pub fallback_triggered: bool,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

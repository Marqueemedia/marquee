use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "media_artwork")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub media_item_id: Option<i64>,
    pub season_id: Option<i64>,
    pub collection_id: Option<i64>,
    pub kind: String,
    pub source_url: String,
    pub source_url_hash: String,
    pub content_hash: Option<String>,
    pub format: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub byte_size: i64,
    pub variants_mask: i32,
    pub state: String,
    pub failure_count: i32,
    pub last_error: Option<String>,
    pub next_retry_at: Option<DateTimeWithTimeZone>,
    pub cached_at: Option<DateTimeWithTimeZone>,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

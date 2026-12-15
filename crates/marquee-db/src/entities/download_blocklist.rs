use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "download_blocklist")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub media_item_id: Option<i64>,
    pub indexer_name: Option<String>,
    pub protocol: String,
    pub release_title: String,
    pub download_id: Option<String>,
    pub reason: String,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

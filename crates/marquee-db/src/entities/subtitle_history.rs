use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "subtitle_history")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub media_file_id: Option<i64>,
    pub media_item_id: Option<i64>,
    pub action: String,
    pub language: String,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub provider_type: Option<String>,
    pub provider_sub_id: Option<String>,
    pub release_name: Option<String>,
    pub match_score: Option<i32>,
    pub details_json: String,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

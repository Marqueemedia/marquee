use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "media_ratings")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub media_item_id: i64,
    pub source: String,
    pub score: f64,
    pub normalized_score: i32,
    pub votes: Option<i32>,
    pub url: Option<String>,
    pub fetched_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

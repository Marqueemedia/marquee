use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "media_issues")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub media_item_id: i64,
    pub version_target_id: Option<i64>,
    pub season_number: Option<i32>,
    pub episode_id: Option<i64>,
    pub media_file_id: Option<i64>,
    pub reported_by_user_id: Option<String>,
    pub category: String,
    pub status: String,
    pub remediation_kind: Option<String>,
    pub description: String,
    pub resolution_note: Option<String>,
    pub resolved_by_user_id: Option<String>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    pub resolved_at: Option<DateTimeWithTimeZone>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "retention_candidates")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub rule_id: i64,
    pub media_item_id: i64,
    pub version_target_id: i64,
    pub season_number: Option<i32>,
    pub episode_id: Option<i64>,
    pub state: String,
    pub matched_reason_json: String,
    pub reclaimable_bytes: i64,
    pub hardlinked_seeding: bool,
    pub staged_at: DateTimeWithTimeZone,
    pub scheduled_action_at: DateTimeWithTimeZone,
    pub replacement_target_id: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

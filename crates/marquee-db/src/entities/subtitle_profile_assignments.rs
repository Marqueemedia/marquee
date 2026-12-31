use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "subtitle_profile_assignments")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub scope_type: String,
    pub library_id: Option<i64>,
    pub media_item_id: Option<i64>,
    pub version_target_id: Option<i64>,
    pub subtitle_profile_id: Option<i64>,
    pub disabled: bool,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

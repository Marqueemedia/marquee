use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "quality_profile_format_scores")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub quality_profile_id: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub custom_format_id: i64,
    pub score: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

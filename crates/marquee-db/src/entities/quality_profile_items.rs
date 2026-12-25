use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "quality_profile_items")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub quality_profile_id: i64,
    pub position: i32,
    pub quality_name: String,
    pub group_name: Option<String>,
    pub allowed: bool,
    pub min_mb_per_min: Option<f64>,
    pub max_mb_per_min: Option<f64>,
    pub preferred_mb_per_min: Option<f64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "version_target_episodes")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub version_target_id: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub episode_id: i64,
    pub monitored: bool,
    pub has_file: bool,
    pub cutoff_met: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

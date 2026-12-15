use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "tracked_download_episodes")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub tracked_download_id: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub episode_id: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

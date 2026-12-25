use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "import_list_managed_targets")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub import_list_id: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub version_target_id: i64,
    pub media_type: String,
    pub tmdb_id: i32,
    pub added_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

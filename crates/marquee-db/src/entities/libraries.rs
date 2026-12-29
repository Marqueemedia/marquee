use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "libraries")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique)]
    pub name: String,
    pub media_type: String,
    pub default_quality_profile_id: Option<i64>,
    pub default_daily_quality_profile_id: Option<i64>,
    pub scan_quality_profile_mode: String,
    pub scan_quality_profile_id: Option<i64>,
    pub scan_label_mode: String,
    pub scan_custom_label: Option<String>,
    pub default_monitor_preset: String,
    pub default_minimum_availability: String,
    pub default_use_season_folders: bool,
    pub monitor_on_scan: bool,
    pub enabled: bool,
    pub is_default: bool,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::root_folders::Entity")]
    RootFolders,
}

impl Related<super::root_folders::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::RootFolders.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}

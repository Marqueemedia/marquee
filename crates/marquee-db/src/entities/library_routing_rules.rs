use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "library_routing_rules")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique)]
    pub name: String,
    pub priority: i32,
    pub enabled: bool,
    pub media_type: String,
    pub target_library_id: i64,
    pub target_root_folder_id: i64,
    pub default_label: Option<String>,
    pub conditions_json: String,
    pub relocate_on_import: bool,
    pub auto_move_on_retag: bool,
    pub import_conflict_policy: String,
    pub apply_to_unified_arr: bool,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::libraries::Entity",
        from = "Column::TargetLibraryId",
        to = "super::libraries::Column::Id",
        on_delete = "Cascade"
    )]
    Library,
    #[sea_orm(
        belongs_to = "super::root_folders::Entity",
        from = "Column::TargetRootFolderId",
        to = "super::root_folders::Column::Id",
        on_delete = "Cascade"
    )]
    RootFolder,
}

impl Related<super::libraries::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Library.def()
    }
}

impl Related<super::root_folders::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::RootFolder.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}

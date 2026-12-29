use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "retention_rules")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub dry_run: bool,
    pub priority: i32,
    pub trigger_mode: String,
    pub trigger_free_gb: Option<i64>,
    pub target_free_gb: Option<i64>,
    pub grace_days: i32,
    pub scope_json: String,
    pub conditions_json: String,
    pub action_kind: String,
    pub keep_unmonitored_target: bool,
    pub action_config_json: String,
    pub add_import_exclusion: bool,
    pub respect_active_seeding: bool,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

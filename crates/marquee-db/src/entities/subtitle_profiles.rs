use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "subtitle_profiles")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique)]
    pub name: String,
    pub ignore_embedded_pgs: bool,
    pub skip_hardcoded_subs: bool,
    pub auto_sync_timing: bool,
    pub strip_sdh_when_standard: bool,
    pub upgrade_until_score: i32,
    pub upgrade_window_days: i32,
    pub hi_tag_style: String,
    pub mark_default_flag: bool,
    pub utf8_bom: bool,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

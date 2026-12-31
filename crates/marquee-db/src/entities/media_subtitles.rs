use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "media_subtitles")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub media_file_id: i64,
    pub source: String,
    pub stream_index: Option<i32>,
    pub relative_path: Option<String>,
    pub language: String,
    pub format: String,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub provider_type: Option<String>,
    pub provider_sub_id: Option<String>,
    pub match_score: Option<i32>,
    pub is_upgradeable: bool,
    pub timing_synced: bool,
    pub discovered_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

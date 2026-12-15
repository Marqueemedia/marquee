use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "anime_id_mappings")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub anilist_id: Option<i32>,
    pub anidb_id: Option<i32>,
    pub mal_id: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub media_type: String,
    pub season_tmdb: Option<i32>,
    pub season_tvdb: Option<i32>,
    pub source: String,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

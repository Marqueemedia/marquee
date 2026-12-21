use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "user_invites")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub code_hash: String,
    pub code_enc: Option<String>,
    pub label: Option<String>,
    pub role_id: i64,
    pub allow_local: bool,
    pub allow_plex: bool,
    pub profile_overrides_json: String,
    pub quota_override_json: String,
    pub plex_auto_request_movies: bool,
    pub plex_auto_request_tv: bool,
    pub target_plex_id: Option<String>,
    pub target_plex_username: Option<String>,
    pub target_plex_email: Option<String>,
    pub max_uses: Option<i32>,
    pub uses_count: i32,
    pub expires_at: Option<DateTimeWithTimeZone>,
    pub revoked_at: Option<DateTimeWithTimeZone>,
    pub created_by_user_id: Option<String>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

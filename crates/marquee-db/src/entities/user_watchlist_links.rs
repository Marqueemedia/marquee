//! SeaORM entity for `user_watchlist_links` (sidecar-owned external watchlist account links).
//!
//! Owns non-login watchlist provider credentials (currently MDBList API keys) linked to a
//! Marquee user. Kept strictly separate from Core `user_identities` so non-login API tokens
//! can never interfere with login authentication or last-Admin lockout protection.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "user_watchlist_links")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub user_id: String,
    pub provider: String,
    pub external_subject: String,
    pub external_username: Option<String>,
    pub api_key_enc: String,
    pub auto_request_enabled: bool,
    pub token_stale: bool,
    pub metadata_json: Option<String>,
    pub token_updated_at: Option<DateTimeWithTimeZone>,
    pub last_synced_at: Option<DateTimeWithTimeZone>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

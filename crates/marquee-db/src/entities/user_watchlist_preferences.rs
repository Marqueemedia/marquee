//! SeaORM entity for `user_watchlist_preferences` (sidecar-owned watchlist auto-request toggles).
//!
//! Owns per-user Plex watchlist auto-request opt-in preferences (`plex_auto_request_movies`,
//! `plex_auto_request_tv`). Kept separate from `user_request_quotas` so watchlist sync owns
//! its own preference state without cross-querying request quota rows.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "user_watchlist_preferences")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: String,
    pub plex_auto_request_movies: bool,
    pub plex_auto_request_tv: bool,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

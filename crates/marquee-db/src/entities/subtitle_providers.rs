use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "subtitle_providers")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique)]
    pub name: String,
    pub provider_type: String,
    pub enabled: bool,
    pub priority: i32,
    pub base_url: String,
    pub config_json: String,
    pub secret_enc: Option<String>,
    pub allow_insecure_tls: bool,
    pub consecutive_failures: i32,
    pub backoff_until: Option<DateTimeWithTimeZone>,
    pub quota_remaining: Option<i32>,
    pub quota_reset_at: Option<DateTimeWithTimeZone>,
    pub last_error: Option<String>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "user_push_devices")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub user_id: String,
    pub session_id: String,
    pub platform: String,
    pub transport: String,
    pub push_provider: String,
    pub apns_environment: String,
    pub endpoint_or_token_enc: Option<String>,
    pub e2e_p256dh_b64: Option<String>,
    pub e2e_auth_secret_enc: Option<String>,
    pub app_version: Option<String>,
    pub last_error: Option<String>,
    pub last_delivered_at: Option<DateTimeWithTimeZone>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

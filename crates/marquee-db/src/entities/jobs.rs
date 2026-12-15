use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "jobs")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub kind: String,
    pub queue_class: String,
    pub dedup_key: Option<String>,
    pub priority: i32,
    pub payload_json: String,
    pub state: String,
    pub progress_current: i32,
    pub progress_total: i32,
    pub progress_message: Option<String>,
    pub result_json: Option<String>,
    pub error_message: Option<String>,
    pub attempts: i32,
    pub max_attempts: i32,
    pub run_after: DateTimeWithTimeZone,
    pub leased_until: Option<DateTimeWithTimeZone>,
    pub created_by_user_id: Option<String>,
    pub created_at: DateTimeWithTimeZone,
    pub started_at: Option<DateTimeWithTimeZone>,
    pub finished_at: Option<DateTimeWithTimeZone>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

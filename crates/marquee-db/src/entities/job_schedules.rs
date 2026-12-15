use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "job_schedules")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub task_key: String,
    pub enabled: bool,
    pub interval_secs: i32,
    pub last_run_at: Option<DateTimeWithTimeZone>,
    pub next_run_at: DateTimeWithTimeZone,
    pub last_status: Option<String>,
    pub last_message: Option<String>,
    pub last_duration_ms: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

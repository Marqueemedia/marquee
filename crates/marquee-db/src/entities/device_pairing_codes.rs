use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "device_pairing_codes")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub flow: String,
    #[sea_orm(unique)]
    pub code_hash: String,
    #[sea_orm(unique)]
    pub device_secret_hash: Option<String>,
    pub user_id: Option<String>,
    pub status: String,
    pub device_name: Option<String>,
    pub device_model: Option<String>,
    pub platform: Option<String>,
    pub app_version: Option<String>,
    pub expires_at: DateTimeWithTimeZone,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::UserId",
        to = "super::users::Column::Id",
        on_delete = "Cascade"
    )]
    User,
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}

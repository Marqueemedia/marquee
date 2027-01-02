//! Migration 0044: Add optional `default_label` column (`TEXT NULL`) to `quality_profiles`.
//!
//! Stores a short admin-curated version target label (1..=64 chars, validated in `marquee-core`)
//! used by Requests, Mobile/Quick-Add, `POST /media/{id}/targets`, Import Lists, Arr v3, Routing,
//! and Library Scanning (`ScanLabelMode::Auto`) when no explicit label or routing override is set.
//! Uses `TEXT` on both SQLite and PostgreSQL so no bounded `VARCHAR(N)` ratchet entry is added,
//! and has no FK/index/CHECK so `down()` cleanly drops the column on both engines.

use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        if !manager
            .has_column("quality_profiles", "default_label")
            .await?
        {
            db.execute_unprepared(
                "ALTER TABLE quality_profiles ADD COLUMN default_label TEXT NULL;",
            )
            .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        if manager
            .has_column("quality_profiles", "default_label")
            .await?
        {
            db.execute_unprepared("ALTER TABLE quality_profiles DROP COLUMN default_label;")
                .await?;
        }
        Ok(())
    }
}

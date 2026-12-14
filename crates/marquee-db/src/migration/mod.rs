pub use sea_orm_migration::prelude::*;

mod m20260101_000001_v2_initial;
mod m20261215_000002_library_routing;
mod m20261216_000003_scan_profile_best_match;
mod m20261217_000004_schema_hardening;
mod m20261218_000005_wave2_stability;
mod m20261219_000006_wave3_parity;
mod m20261220_000007_wave4_sqlite_check_parity;
mod sqlite_rebuild;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20260101_000001_v2_initial::Migration),
            Box::new(m20261215_000002_library_routing::Migration),
            Box::new(m20261216_000003_scan_profile_best_match::Migration),
            Box::new(m20261217_000004_schema_hardening::Migration),
            Box::new(m20261218_000005_wave2_stability::Migration),
            Box::new(m20261219_000006_wave3_parity::Migration),
            Box::new(m20261220_000007_wave4_sqlite_check_parity::Migration),
        ]
    }
}

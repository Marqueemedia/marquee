# SeaORM 2.0 & `DbPools` Cheatsheet (Marquee v2)

## 1. Read vs. Write Transaction Skeleton

```rust
use marquee_db::{DbPools, ReadDb, acquire_tx_advisory_locks};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

// Read-only query (allowed in HTTP GET)
pub async fn find_by_name(db: ReadDb<'_>, name: &str) -> Result<Option<libraries::Model>, DbErr> {
    libraries::Entity::find()
        .filter(libraries::Column::Name.eq(name))
        .one(db.conn())
        .await
}

// Idempotent write with retry on SQLite busy / PG 40P01 deadlock
pub async fn update_name(pools: &DbPools, id: i64, new_name: String) -> Result<(), CoreError> {
    pools
        .write_tx_retry(move |tx| {
            let new_name = new_name.clone();
            Box::pin(async move {
                // If advisory locks are needed, collect ALL keys and call once:
                // acquire_tx_advisory_locks(tx, &[("library", id)]).await?;
                let mut model: libraries::ActiveModel = libraries::Entity::find_by_id(id)
                    .one(tx)
                    .await?
                    .ok_or_else(|| CoreError::NotFound("library".into()))?
                    .into();
                model.name = Set(new_name);
                model.update(tx).await?;
                Ok(())
            })
        })
        .await
}
```

## 2. Batch `UPDATE` / `DELETE` & `OnConflict` Upsert

- Always sort + dedup ID slices before batch mutations to keep PostgreSQL row-lock acquisition order deterministic:
  ```rust
  let mut ids = raw_ids;
  ids.sort_unstable();
  ids.dedup();
  if ids.is_empty() {
      return Ok(0);
  }
  ```
- Dual-engine `OnConflict` upsert:
  ```rust
  use sea_orm::sea_query::OnConflict;

  entity::Entity::insert(active_model)
      .on_conflict(
          OnConflict::columns([entity::Column::ParentId, entity::Column::Key])
              .update_columns([entity::Column::Value, entity::Column::UpdatedAt])
              .to_owned(),
      )
      .exec(tx)
      .await?;
  ```
  - Make sure `(parent_id, key)` has an identical `UNIQUE` index/constraint on **both** SQLite and PostgreSQL.

## 3. Migration Skeleton (`sea-orm-migration 2.0`)

```rust
use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum MyTable {
    Table,
    MyCol,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("my_table", "my_col").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(MyTable::Table)
                        .add_column(ColumnDef::new(MyTable::MyCol).string().null().to_owned())
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("my_table", "my_col").await? {
            return Ok(());
        }
        let db = manager.get_connection();
        match db.get_database_backend() {
            DbBackend::Postgres => {
                db.execute_unprepared("ALTER TABLE my_table DROP COLUMN IF EXISTS my_col;").await?;
            }
            DbBackend::Sqlite => {
                db.execute_unprepared("ALTER TABLE my_table DROP COLUMN my_col;").await?;
            }
            _ => {
                manager
                    .alter_table(
                        Table::alter()
                            .table(MyTable::Table)
                            .drop_column(MyTable::MyCol)
                            .to_owned(),
                    )
                    .await?;
            }
        }
        Ok(())
    }
}
```

## 4. Common SeaORM 2.0 Pitfalls to Avoid
- **Never** use `DatabaseTransaction::begin` inside an already-open `write_tx` without considering SQLite savepoint semantics; keep transactions flat.
- **Never** drop/rebuild a SQLite table without recreating **every** index, unique index, and FK from earlier migrations (`sqlite_rebuild.rs`).
- **Always** register new migrations in `crates/marquee-db/src/migration/mod.rs` and new entities in `crates/marquee-db/src/entities/mod.rs`.
- **SQLite `BEGIN IMMEDIATE`:** `DbPools::begin_write()` automatically sets `SqliteTransactionMode::Immediate` — never bypass `DbPools` with raw `DatabaseConnection::begin()`.

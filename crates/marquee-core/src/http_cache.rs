//! Persistent HTTP ETag cache backed by the `http_metadata_cache` table.
//!
//! Owns dual SQLite + PostgreSQL read/upsert helpers for conditional GET (`If-None-Match`)
//! feeds such as Fribb anime mappings and IMDb title ratings. Does *not* own HTTP requests
//! or provider-specific parsing (owned by `marquee-integrations`).

use chrono::{Duration, Utc};
use marquee_db::DbPools;
use marquee_db::entities::http_metadata_cache;
use sea_orm::{EntityTrait, Set, sea_query::OnConflict};

use crate::error::CoreError;

/// Reads a non-expired cached HTTP ETag from `http_metadata_cache` using `ReadDb`.
pub async fn load_cached_etag(db: &DbPools, cache_key: &str) -> Result<Option<String>, CoreError> {
    let row = http_metadata_cache::Entity::find_by_id(cache_key)
        .one(db.read().conn())
        .await?;
    let now = Utc::now().fixed_offset();
    Ok(row
        .filter(|r| r.expires_at > now)
        .and_then(|r| r.etag)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

/// Upserts an HTTP ETag into `http_metadata_cache` with dual SQLite + PostgreSQL conflict handling.
pub async fn store_cached_etag(
    db: &DbPools,
    cache_key: &str,
    etag: &str,
    ttl: Duration,
) -> Result<(), CoreError> {
    let clean_etag = etag.trim();
    if clean_etag.is_empty() {
        return Ok(());
    }
    let now = Utc::now();
    let now_fixed = now.fixed_offset();
    let expires_at = (now + ttl).fixed_offset();
    let key_owned = cache_key.to_string();
    let etag_owned = clean_etag.to_string();
    db.write_tx(|tx| {
        Box::pin(async move {
            let model = http_metadata_cache::ActiveModel {
                cache_key: Set(key_owned),
                etag: Set(Some(etag_owned)),
                payload_json: Set("{}".to_string()),
                expires_at: Set(expires_at),
                updated_at: Set(now_fixed),
            };
            http_metadata_cache::Entity::insert(model)
                .on_conflict(
                    OnConflict::column(http_metadata_cache::Column::CacheKey)
                        .update_columns([
                            http_metadata_cache::Column::Etag,
                            http_metadata_cache::Column::PayloadJson,
                            http_metadata_cache::Column::ExpiresAt,
                            http_metadata_cache::Column::UpdatedAt,
                        ])
                        .to_owned(),
                )
                .exec_without_returning(tx)
                .await?;
            Ok::<(), CoreError>(())
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const TEST_KEY: &str = "anime:fribb_mappings";

    #[tokio::test]
    async fn http_metadata_cache_etag_round_trip_and_expiry() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("meta_etag.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();

        assert_eq!(load_cached_etag(&pools, TEST_KEY).await.unwrap(), None);

        store_cached_etag(&pools, TEST_KEY, "\"v1-etag\"", Duration::days(1))
            .await
            .unwrap();
        assert_eq!(
            load_cached_etag(&pools, TEST_KEY).await.unwrap().as_deref(),
            Some("\"v1-etag\"")
        );

        // Upsert replaces existing ETag.
        store_cached_etag(&pools, TEST_KEY, "\"v2-etag\"", Duration::days(1))
            .await
            .unwrap();
        assert_eq!(
            load_cached_etag(&pools, TEST_KEY).await.unwrap().as_deref(),
            Some("\"v2-etag\"")
        );

        // Expired entry is ignored.
        store_cached_etag(&pools, TEST_KEY, "\"expired\"", Duration::seconds(-10))
            .await
            .unwrap();
        assert_eq!(load_cached_etag(&pools, TEST_KEY).await.unwrap(), None);
    }
}

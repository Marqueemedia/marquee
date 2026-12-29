//! Persistent HTTP ETag cache backed by the `http_metadata_cache` table.
//!
//! Owns dual SQLite + PostgreSQL read/upsert/prune helpers for conditional GET (`If-None-Match`)
//! feeds such as Fribb anime mappings and IMDb title ratings. Does *not* own HTTP requests
//! or provider-specific parsing (owned by `marquee-integrations`).
//! Invariants: validates `cache_key` and `etag` against `VARCHAR(255)` length limits and
//! printable ASCII so SQLite and PostgreSQL behave identically.

use chrono::{Duration, Utc};
use marquee_db::DbPools;
use marquee_db::entities::http_metadata_cache;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set, sea_query::OnConflict};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;

const MAX_CACHE_KEY_LEN: usize = 255;
const MAX_ETAG_LEN: usize = 255;
const PRUNE_BATCH_SIZE: u64 = 500;
const PRUNE_MAX_BATCHES_PER_RUN: usize = 20;

fn is_valid_cache_key(key: &str) -> bool {
    !key.trim().is_empty()
        && key.len() <= MAX_CACHE_KEY_LEN
        && !key.bytes().any(|b| b.is_ascii_control())
}

fn is_valid_etag(etag: &str) -> bool {
    !etag.is_empty()
        && etag.len() <= MAX_ETAG_LEN
        && etag.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
}

/// Reads a non-expired cached HTTP ETag from `http_metadata_cache` using `ReadDb`.
pub async fn load_cached_etag(db: &DbPools, cache_key: &str) -> Result<Option<String>, CoreError> {
    if !is_valid_cache_key(cache_key) {
        return Ok(None);
    }
    let row = http_metadata_cache::Entity::find_by_id(cache_key)
        .one(db.read().conn())
        .await?;
    let now = Utc::now().fixed_offset();
    Ok(row
        .filter(|r| r.expires_at > now)
        .and_then(|r| r.etag)
        .map(|s| s.trim().to_string())
        .filter(|s| is_valid_etag(s)))
}

/// Upserts an HTTP ETag into `http_metadata_cache` with dual SQLite + PostgreSQL conflict handling.
///
/// Non-positive TTLs remove any existing entry rather than writing an already-expired row.
pub async fn store_cached_etag(
    db: &DbPools,
    cache_key: &str,
    etag: &str,
    ttl: Duration,
) -> Result<(), CoreError> {
    if !is_valid_cache_key(cache_key) {
        return Ok(());
    }
    if ttl <= Duration::zero() {
        let key_owned = cache_key.to_string();
        db.write_tx_retry(|tx| {
            let key_owned = key_owned.clone();
            Box::pin(async move {
                http_metadata_cache::Entity::delete_by_id(key_owned)
                    .exec(tx)
                    .await?;
                Ok::<(), CoreError>(())
            })
        })
        .await?;
        return Ok(());
    }
    let clean_etag = etag.trim();
    if !is_valid_etag(clean_etag) {
        let key_owned = cache_key.to_string();
        db.write_tx_retry(|tx| {
            let key_owned = key_owned.clone();
            Box::pin(async move {
                http_metadata_cache::Entity::delete_by_id(key_owned)
                    .exec(tx)
                    .await?;
                Ok::<(), CoreError>(())
            })
        })
        .await?;
        return Ok(());
    }
    let now = Utc::now();
    let now_fixed = now.fixed_offset();
    let expires_at = now
        .checked_add_signed(ttl)
        .unwrap_or_else(|| now + Duration::days(3650))
        .fixed_offset();
    let key_owned = cache_key.to_string();
    let etag_owned = clean_etag.to_string();
    db.write_tx_retry(|tx| {
        let key_owned = key_owned.clone();
        let etag_owned = etag_owned.clone();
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

/// Deletes expired `http_metadata_cache` rows in bounded batches (selecting keys on `ReadDb`
/// before deleting by primary key inside `write_tx_retry`).
pub async fn prune_expired(db: &DbPools, cancel: &CancellationToken) -> Result<u64, CoreError> {
    let now = Utc::now().fixed_offset();
    let mut total_pruned = 0u64;
    for _ in 0..PRUNE_MAX_BATCHES_PER_RUN {
        if cancel.is_cancelled() {
            break;
        }
        let keys: Vec<String> = http_metadata_cache::Entity::find()
            .select_only()
            .column(http_metadata_cache::Column::CacheKey)
            .filter(http_metadata_cache::Column::ExpiresAt.lte(now))
            .order_by_asc(http_metadata_cache::Column::ExpiresAt)
            .limit(PRUNE_BATCH_SIZE)
            .into_tuple::<String>()
            .all(db.read().conn())
            .await?;
        if keys.is_empty() {
            break;
        }
        let batch_len = keys.len() as u64;
        let deleted = db
            .write_tx_retry(|tx| {
                let keys = keys.clone();
                Box::pin(async move {
                    let res = http_metadata_cache::Entity::delete_many()
                        .filter(http_metadata_cache::Column::CacheKey.is_in(keys))
                        .filter(http_metadata_cache::Column::ExpiresAt.lte(now))
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        total_pruned += deleted;
        if batch_len < PRUNE_BATCH_SIZE {
            break;
        }
    }
    Ok(total_pruned)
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

        // Non-positive TTL removes the existing entry rather than writing an expired row.
        store_cached_etag(&pools, TEST_KEY, "\"expired\"", Duration::seconds(-10))
            .await
            .unwrap();
        assert_eq!(load_cached_etag(&pools, TEST_KEY).await.unwrap(), None);
        assert!(
            http_metadata_cache::Entity::find_by_id(TEST_KEY)
                .one(pools.read().conn())
                .await
                .unwrap()
                .is_none()
        );

        // Dual-DB VARCHAR(255) parity: 255 bytes accepted, 256 bytes rejected.
        let key_255 = "k".repeat(255);
        let key_256 = "k".repeat(256);
        let etag_255 = "e".repeat(255);
        let etag_256 = "e".repeat(256);
        store_cached_etag(&pools, &key_255, &etag_255, Duration::hours(1))
            .await
            .unwrap();
        assert_eq!(
            load_cached_etag(&pools, &key_255).await.unwrap().as_deref(),
            Some(etag_255.as_str())
        );
        store_cached_etag(&pools, &key_256, "\"ok\"", Duration::hours(1))
            .await
            .unwrap();
        assert_eq!(load_cached_etag(&pools, &key_256).await.unwrap(), None);
        store_cached_etag(&pools, "too_long_etag", &etag_256, Duration::hours(1))
            .await
            .unwrap();
        assert_eq!(load_cached_etag(&pools, "too_long_etag").await.unwrap(), None);

        // Non-ASCII ETag rejected.
        store_cached_etag(&pools, "non_ascii_etag", "\"caf\u{00e9}\"", Duration::hours(1))
            .await
            .unwrap();
        assert_eq!(
            load_cached_etag(&pools, "non_ascii_etag").await.unwrap(),
            None
        );

        // M3: invalid/oversized ETag update clears any previously stored stale ETag.
        store_cached_etag(&pools, "stale_key", "\"v1\"", Duration::hours(1))
            .await
            .unwrap();
        assert_eq!(
            load_cached_etag(&pools, "stale_key").await.unwrap().as_deref(),
            Some("\"v1\"")
        );
        store_cached_etag(&pools, "stale_key", &etag_256, Duration::hours(1))
            .await
            .unwrap();
        assert_eq!(load_cached_etag(&pools, "stale_key").await.unwrap(), None);

        // Expired rows inserted directly are pruned by prune_expired.
        let now = Utc::now().fixed_offset();
        pools
            .write_tx(|tx| {
                Box::pin(async move {
                    http_metadata_cache::Entity::insert(http_metadata_cache::ActiveModel {
                        cache_key: Set("expired:row".to_string()),
                        etag: Set(Some("\"old\"".to_string())),
                        payload_json: Set("{}".to_string()),
                        expires_at: Set(now - Duration::minutes(5)),
                        updated_at: Set(now - Duration::minutes(10)),
                    })
                    .exec_without_returning(tx)
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
            .unwrap();
        let pruned = prune_expired(&pools, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(pruned, 1);
        assert!(
            http_metadata_cache::Entity::find_by_id("expired:row")
                .one(pools.read().conn())
                .await
                .unwrap()
                .is_none()
        );
        // Unexpired entry remains untouched.
        assert!(load_cached_etag(&pools, &key_255).await.unwrap().is_some());
    }
}

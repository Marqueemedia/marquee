//! Cached, encrypted-at-rest key/value configuration store over the `settings` table.
//!
//! Owns `ConfigStore`, setting-bound ChaCha20-Poly1305 AAD encryption/decryption, atomic
//! public+secret JSON upserts, and epoch-guarded Moka caching (`INSTANCE_CLIENT_ID_SETTING_KEY`).
//! Does *not* own typed settings validation (`settings`) or backup/restore policy (`system::backups`).
//! Invariants: reads use `ReadDb`; writes run in `write_tx` with PG advisory locks preventing
//! plaintext overwrites of encrypted rows; invalidation evicts + drains pending tasks *before*
//! bumping `epoch` while holding `invalidation_lock` so stale reads can never re-enter cache.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::Utc;
use moka::future::Cache;
use sea_orm::{ActiveModelTrait, EntityTrait, Set, sea_query::OnConflict};
use secrecy::{ExposeSecret, SecretString};
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;
use zeroize::Zeroizing;

use marquee_db::{DbPools, PgLockExt, acquire_tx_advisory_locks, entities::settings};

use crate::crypto::SecretKey;
use crate::error::CoreError;

/// Canonical `settings` key storing this Marquee instance's stable client/device identifier
/// (shared across Plex `X-Plex-Client-Identifier` and Jellyfin/Emby `DeviceId` headers).
pub const INSTANCE_CLIENT_ID_SETTING_KEY: &str = "auth.plex_client_id";

/// Canonical `settings` key storing this Marquee instance's persistent UUIDv4 identity
/// (surfaced by `GET /api/v1/mobile/handshake` so mobile apps isolate caches across servers).
pub const SYSTEM_INSTANCE_ID_SETTING_KEY: &str = "system.instance_id";

#[derive(Clone, Debug)]
struct CachedSetting {
    schema_version: i32,
    value_text: String,
    encrypted: bool,
}

/// Instance-owned cached configuration store over the `settings` table.
#[derive(Clone)]
pub struct ConfigStore {
    db: DbPools,
    secret_key: Arc<SecretKey>,
    cache: Cache<String, Option<CachedSetting>>,
    epoch: Arc<AtomicU64>,
    invalidation_lock: Arc<tokio::sync::RwLock<()>>,
}

impl ConfigStore {
    pub fn new(db: DbPools, secret_key: Arc<SecretKey>) -> Self {
        let cache = Cache::builder()
            .max_capacity(512)
            .time_to_live(Duration::from_secs(300))
            .build();
        Self {
            db,
            secret_key,
            cache,
            epoch: Arc::new(AtomicU64::new(0)),
            invalidation_lock: Arc::new(tokio::sync::RwLock::new(())),
        }
    }

    async fn load_entry(&self, key: &str) -> Result<Option<CachedSetting>, CoreError> {
        if let Some(cached) = self.cache.get(key).await {
            return Ok(cached);
        }
        let before_epoch = self.epoch.load(Ordering::Acquire);
        let row = settings::Entity::find_by_id(key)
            .one(self.db.read().conn())
            .await?;
        let entry = row.map(|r| CachedSetting {
            schema_version: r.schema_version,
            value_text: r.value_text,
            encrypted: r.encrypted,
        });
        let _guard = self.invalidation_lock.read().await;
        if self.epoch.load(Ordering::Acquire) == before_epoch {
            self.cache.insert(key.to_string(), entry.clone()).await;
        }
        Ok(entry)
    }

    fn setting_aad(key: &str) -> Vec<u8> {
        format!("setting:{key}").into_bytes()
    }

    fn decrypt_entry(&self, key: &str, ciphertext: &str) -> Result<SecretString, CoreError> {
        let aad = Self::setting_aad(key);
        match self.secret_key.decrypt_with_aad(ciphertext, &aad) {
            Ok(sec) => Ok(sec),
            Err(primary_err) => {
                if ciphertext.starts_with("v1:")
                    && let Ok(sec) = self.secret_key.decrypt_with_aad(ciphertext, b"")
                {
                    return Ok(sec);
                }
                Err(CoreError::from(primary_err))
            }
        }
    }

    pub fn db(&self) -> &DbPools {
        &self.db
    }

    pub(crate) fn secret_key(&self) -> &Arc<SecretKey> {
        &self.secret_key
    }

    /// Invalidates every cached setting entry under the exclusive invalidation lock, draining
    /// pending Moka eviction tasks *before* bumping `epoch` so concurrent readers never observe
    /// stale pre-eviction entries stamped with the new epoch.
    pub async fn invalidate_all(&self) {
        let _guard = self.invalidation_lock.write().await;
        self.cache.invalidate_all();
        self.cache.run_pending_tasks().await;
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Invalidates a batch of cached setting keys atomically under one write lock and epoch bump.
    pub async fn invalidate_keys(&self, keys: &[&str]) {
        if keys.is_empty() {
            return;
        }
        let _guard = self.invalidation_lock.write().await;
        for key in keys {
            self.cache.invalidate(*key).await;
        }
        self.cache.run_pending_tasks().await;
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    pub fn can_decrypt_setting(&self, key: &str, ciphertext: &str) -> Result<(), CoreError> {
        self.decrypt_entry(key, ciphertext).map(|_| ())
    }

    pub(crate) fn decrypt_setting_value(
        &self,
        key: &str,
        ciphertext: &str,
    ) -> Result<SecretString, CoreError> {
        self.decrypt_entry(key, ciphertext)
    }

    pub(crate) fn encrypt_setting_value(
        &self,
        key: &str,
        plaintext: &str,
    ) -> Result<String, CoreError> {
        self.secret_key
            .encrypt_with_aad(plaintext, &Self::setting_aad(key))
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed to encrypt '{key}': {e}")))
    }

    pub async fn get_raw(&self, key: &str) -> Result<Option<String>, CoreError> {
        let Some(entry) = self.load_entry(key).await? else {
            return Ok(None);
        };
        if entry.encrypted {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "setting '{key}' is encrypted; call get_secret"
            )));
        }
        Ok(Some(entry.value_text))
    }

    pub async fn get_secret(&self, key: &str) -> Result<Option<SecretString>, CoreError> {
        let Some(entry) = self.load_entry(key).await? else {
            return Ok(None);
        };
        if entry.encrypted {
            let dec = self.decrypt_entry(key, &entry.value_text)?;
            Ok(Some(dec))
        } else {
            Ok(Some(SecretString::from(entry.value_text)))
        }
    }

    pub async fn set_raw(
        &self,
        key: &str,
        value: &str,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        self.upsert(key, value.to_string(), false, schema_version)
            .await
    }

    pub async fn set_secret(
        &self,
        key: &str,
        secret: &SecretString,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        let aad = Self::setting_aad(key);
        let encrypted = self
            .secret_key
            .encrypt_with_aad(secret.expose_secret(), &aad)?;
        self.upsert(key, encrypted, true, schema_version).await
    }

    pub async fn get_json<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<(i32, T)>, CoreError> {
        let Some(entry) = self.load_entry(key).await? else {
            return Ok(None);
        };
        if entry.encrypted {
            let dec = self.decrypt_entry(key, &entry.value_text)?;
            let parsed: T = serde_json::from_str(dec.expose_secret()).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "invalid encrypted JSON setting '{key}' (line {}, column {})",
                    e.line(),
                    e.column()
                ))
            })?;
            Ok(Some((entry.schema_version, parsed)))
        } else {
            let parsed: T = serde_json::from_str(&entry.value_text).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("invalid JSON setting '{key}': {e}"))
            })?;
            Ok(Some((entry.schema_version, parsed)))
        }
    }

    pub async fn set_json<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        if let Some(existing) = self.load_entry(key).await?
            && existing.encrypted
        {
            return Err(CoreError::validation(
                format!("Setting '{key}' is encrypted; use set_secret_json instead of set_json"),
                Some("key"),
            ));
        }
        let raw = serde_json::to_string(value).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("failed serializing setting '{key}': {e}"))
        })?;
        self.upsert(key, raw, false, schema_version).await
    }

    /// Upserts a non-encrypted JSON setting inside an existing write transaction.
    /// Callers MUST invoke [`Self::invalidate_key`] after the transaction commits.
    pub async fn set_json_in_tx<T: Serialize>(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        key: &str,
        value: &T,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        self.upsert_json_tx(tx, key, value, schema_version).await
    }

    pub async fn set_secret_json<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        let raw = Zeroizing::new(serde_json::to_string(value).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("failed serializing setting '{key}': {e}"))
        })?);
        let aad = Self::setting_aad(key);
        let encrypted = self.secret_key.encrypt_with_aad(&raw, &aad)?;
        self.upsert(key, encrypted, true, schema_version).await
    }

    /// Atomically persist both a public JSON setting and an encrypted JSON secret setting
    /// inside a single database transaction.
    pub async fn set_json_and_secret_json<P: Serialize, S: Serialize>(
        &self,
        public_key: &str,
        public_value: &P,
        secret_key_name: &str,
        secret_value: &S,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        if public_key == secret_key_name {
            return Err(CoreError::validation(
                "public_key and secret_key_name must be distinct setting keys",
                Some("key"),
            ));
        }
        if let Some(existing) = self.load_entry(public_key).await?
            && existing.encrypted
        {
            return Err(CoreError::validation(
                format!(
                    "Setting '{public_key}' is encrypted; use set_secret_json instead of set_json"
                ),
                Some("key"),
            ));
        }
        let public_raw = serde_json::to_string(public_value).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "failed serializing setting '{public_key}': {e}"
            ))
        })?;
        let secret_raw = Zeroizing::new(serde_json::to_string(secret_value).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "failed serializing setting '{secret_key_name}': {e}"
            ))
        })?);
        let aad = Self::setting_aad(secret_key_name);
        let encrypted = self.secret_key.encrypt_with_aad(&secret_raw, &aad)?;

        let pub_k = public_key.to_string();
        let sec_k = secret_key_name.to_string();

        self.db
            .write_tx_retry(|tx| {
                let pub_k = pub_k.clone();
                let public_raw = public_raw.clone();
                let sec_k = sec_k.clone();
                let encrypted = encrypted.clone();
                Box::pin(async move {
                    let lock_a = format!("setting:{pub_k}");
                    let lock_b = format!("setting:{sec_k}");
                    acquire_tx_advisory_locks(tx, &[&lock_a, &lock_b]).await?;
                    Self::upsert_raw_tx(tx, &pub_k, public_raw, false, schema_version).await?;
                    Self::upsert_raw_tx(tx, &sec_k, encrypted, true, schema_version).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        self.invalidate_keys(&[public_key, secret_key_name]).await;
        Ok(())
    }

    /// Returns this instance's persistent client/device identifier (`auth.plex_client_id`),
    /// creating and persisting one race-safely on first access.
    pub async fn get_or_create_instance_client_id(&self) -> Result<String, CoreError> {
        if let Some(raw) = self.get_raw(INSTANCE_CLIENT_ID_SETTING_KEY).await? {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
        get_or_create_instance_client_id_db(&self.db, Some(self)).await
    }

    /// Returns this instance's persistent UUIDv4 identifier (`system.instance_id`),
    /// strictly read-only (`ReadDb`) for HTTP `GET` handlers.
    pub async fn get_instance_id(&self) -> Result<String, CoreError> {
        if let Some(raw) = self.get_raw(SYSTEM_INSTANCE_ID_SETTING_KEY).await? {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
        Ok(uuid::Uuid::nil().to_string())
    }

    pub async fn delete(&self, key: &str) -> Result<(), CoreError> {
        let key_owned = key.to_string();
        self.db
            .write_tx_retry(|tx| {
                let k = key_owned.clone();
                Box::pin(async move {
                    let lock_key = format!("setting:{k}");
                    acquire_tx_advisory_locks(tx, &[&lock_key]).await?;
                    settings::Entity::delete_by_id(&k).exec(tx).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.invalidate_keys(&[key]).await;
        Ok(())
    }

    /// Invalidates a cached setting entry after an out-of-band transactional write
    /// (e.g., role rename updating `settings.auth` or CLI admin recovery).
    pub async fn invalidate_key(&self, key: &str) {
        self.invalidate_keys(&[key]).await;
    }

    /// Reads and parses a plaintext JSON setting inside an existing `DatabaseTransaction`.
    pub(crate) async fn get_json_tx<T: DeserializeOwned>(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        key: &str,
    ) -> Result<Option<T>, CoreError> {
        let Some(row) = settings::Entity::find_by_id(key).one(tx).await? else {
            return Ok(None);
        };
        if row.encrypted {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Setting '{key}' is encrypted; use get_secret_json_tx"
            )));
        }
        let parsed = serde_json::from_str(&row.value_text)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Corrupt JSON for '{key}': {e}")))?;
        Ok(Some(parsed))
    }

    /// Reads and decrypts a secret string setting inside an existing `DatabaseTransaction`.
    pub(crate) async fn get_secret_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        key: &str,
    ) -> Result<Option<SecretString>, CoreError> {
        let Some(row) = settings::Entity::find_by_id(key).one(tx).await? else {
            return Ok(None);
        };
        if row.encrypted {
            Ok(Some(self.decrypt_entry(key, &row.value_text)?))
        } else {
            Ok(Some(SecretString::from(row.value_text)))
        }
    }

    /// Reads and decrypts an AEAD-encrypted JSON setting inside an existing `DatabaseTransaction`.
    pub(crate) async fn get_secret_json_tx<T: DeserializeOwned>(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        key: &str,
    ) -> Result<Option<T>, CoreError> {
        let Some(row) = settings::Entity::find_by_id(key).one(tx).await? else {
            return Ok(None);
        };
        let plaintext = if row.encrypted {
            self.decrypt_entry(key, &row.value_text)?
        } else {
            SecretString::from(row.value_text)
        };
        let parsed = serde_json::from_str(plaintext.expose_secret()).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Corrupt encrypted JSON for '{key}' (line {}, column {})",
                e.line(),
                e.column()
            ))
        })?;
        Ok(Some(parsed))
    }

    /// Upserts a plaintext JSON setting inside an existing caller-managed `DatabaseTransaction`.
    /// Callers MUST invoke [`Self::invalidate_key`] after the transaction commits.
    pub(crate) async fn upsert_json_tx<T: Serialize>(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        key: &str,
        value: &T,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        let serialized = serde_json::to_string(value)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed to serialize '{key}': {e}")))?;
        Self::upsert_raw_tx(tx, key, serialized, false, schema_version).await
    }

    /// Upserts an AEAD-encrypted secret string setting inside an existing caller-managed
    /// `DatabaseTransaction`. Callers MUST invoke [`Self::invalidate_keys`] after commit.
    pub(crate) async fn upsert_secret_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        key: &str,
        secret: &SecretString,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        let encrypted = self
            .secret_key
            .encrypt_with_aad(secret.expose_secret(), &Self::setting_aad(key))
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed to encrypt '{key}': {e}")))?;
        Self::upsert_raw_tx(tx, key, encrypted, true, schema_version).await
    }

    /// Upserts an AEAD-encrypted JSON setting inside an existing caller-managed `DatabaseTransaction`.
    /// Callers MUST invoke [`Self::invalidate_key`] after the transaction commits.
    pub(crate) async fn upsert_secret_json_tx<T: Serialize>(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        key: &str,
        value: &T,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        let serialized = Zeroizing::new(serde_json::to_string(value).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed to serialize '{key}': {e}"))
        })?);
        let encrypted = self
            .secret_key
            .encrypt_with_aad(&serialized, &Self::setting_aad(key))
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed to encrypt '{key}': {e}")))?;
        Self::upsert_raw_tx(tx, key, encrypted, true, schema_version).await
    }

    pub(crate) async fn upsert_raw_tx(
        tx: &sea_orm::DatabaseTransaction,
        key: &str,
        value_text: String,
        encrypted: bool,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        // Serialize concurrent encrypted vs plaintext writes on PostgreSQL ReadCommitted.
        let lock_key = format!("setting:{key}");
        acquire_tx_advisory_locks(tx, &[&lock_key]).await?;
        Self::upsert_raw_unlocked_tx(tx, key, value_text, encrypted, schema_version).await
    }

    /// Upserts a raw `settings` row assuming the caller already acquired `setting:{key}` in a
    /// single upfront `acquire_tx_advisory_locks` call.
    pub(crate) async fn upsert_raw_unlocked_tx(
        tx: &sea_orm::DatabaseTransaction,
        key: &str,
        value_text: String,
        encrypted: bool,
        schema_version: i32,
    ) -> Result<(), CoreError> {

        if !encrypted
            && let Some(existing) = settings::Entity::find_by_id(key)
                .lock_exclusive_pg(tx)
                .one(tx)
                .await?
            && existing.encrypted
        {
            return Err(CoreError::validation(
                format!("Setting '{key}' is encrypted; plaintext overwrites are disallowed"),
                Some("key"),
            ));
        }

        let now = Utc::now().fixed_offset();
        let model = settings::ActiveModel {
            key: Set(key.to_string()),
            schema_version: Set(schema_version),
            value_text: Set(value_text),
            encrypted: Set(encrypted),
            updated_at: Set(now),
        };
        settings::Entity::insert(model)
            .on_conflict(
                OnConflict::column(settings::Column::Key)
                    .update_columns([
                        settings::Column::SchemaVersion,
                        settings::Column::ValueText,
                        settings::Column::Encrypted,
                        settings::Column::UpdatedAt,
                    ])
                    .to_owned(),
            )
            .exec_without_returning(tx)
            .await?;
        Ok(())
    }

    async fn upsert(
        &self,
        key: &str,
        value_text: String,
        encrypted: bool,
        schema_version: i32,
    ) -> Result<(), CoreError> {
        let key_owned = key.to_string();

        self.db
            .write_tx_retry(|tx| {
                let k = key_owned.clone();
                let v = value_text.clone();
                Box::pin(async move {
                    Self::upsert_raw_tx(tx, &k, v, encrypted, schema_version).await
                })
            })
            .await?;

        self.invalidate_keys(&[key]).await;
        Ok(())
    }
}

/// Strictly read-only lookup for this instance's persistent client/device identifier
/// (`auth.plex_client_id`), safe to invoke from HTTP `GET` handlers without performing DB writes.
/// Falls back to a deterministic process-safe identifier if bootstrap has not seeded the row.
pub(crate) async fn get_instance_client_id_readonly_db(
    db: &DbPools,
    config_store: Option<&ConfigStore>,
) -> Result<String, CoreError> {
    if let Some(store) = config_store
        && let Some(raw) = store.get_raw(INSTANCE_CLIENT_ID_SETTING_KEY).await?
    {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    } else if config_store.is_none()
        && let Some(row) = settings::Entity::find_by_id(INSTANCE_CLIENT_ID_SETTING_KEY)
            .one(db.read().conn())
            .await?
        && !row.encrypted
    {
        let trimmed = row.value_text.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    Ok("marquee-auth-readonly".to_string())
}

/// Returns this instance's persistent client/device identifier (`auth.plex_client_id`),
/// using `config_store`'s cache when available and falling back to a direct DB lookup/upsert
/// for standalone unit/integration tests that do not construct a `ConfigStore`.
pub(crate) async fn get_or_create_instance_client_id_db(
    db: &DbPools,
    config_store: Option<&ConfigStore>,
) -> Result<String, CoreError> {
    if let Some(store) = config_store
        && let Some(raw) = store.get_raw(INSTANCE_CLIENT_ID_SETTING_KEY).await?
    {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    } else if config_store.is_none()
        && let Some(row) = settings::Entity::find_by_id(INSTANCE_CLIENT_ID_SETTING_KEY)
            .one(db.read().conn())
            .await?
        && !row.encrypted
    {
        let trimmed = row.value_text.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    let generated = format!("marquee-auth-{}", Uuid::new_v4());
    let now = Utc::now().fixed_offset();
    let stored = db
        .write_tx_retry(|tx| {
            let generated = generated.clone();
            Box::pin(async move {
                let lock_key = format!("setting:{INSTANCE_CLIENT_ID_SETTING_KEY}");
                acquire_tx_advisory_locks(tx, &[&lock_key]).await?;
                if let Some(row) = settings::Entity::find_by_id(INSTANCE_CLIENT_ID_SETTING_KEY)
                    .lock_exclusive_pg(tx)
                    .one(tx)
                    .await?
                {
                    if row.encrypted {
                        return Err(CoreError::validation(
                            format!(
                                "Setting '{INSTANCE_CLIENT_ID_SETTING_KEY}' is encrypted; refusing plaintext access"
                            ),
                            Some("key"),
                        ));
                    }
                    let trimmed = row.value_text.trim();
                    if !trimmed.is_empty() {
                        return Ok::<String, CoreError>(trimmed.to_string());
                    }
                    let mut active: settings::ActiveModel = row.into();
                    active.value_text = Set(generated.clone());
                    active.updated_at = Set(now);
                    active.update(tx).await?;
                    return Ok(generated);
                }

                match settings::Entity::insert(settings::ActiveModel {
                    key: Set(INSTANCE_CLIENT_ID_SETTING_KEY.to_string()),
                    schema_version: Set(1),
                    value_text: Set(generated.clone()),
                    encrypted: Set(false),
                    updated_at: Set(now),
                })
                .on_conflict(
                    OnConflict::column(settings::Column::Key)
                        .do_nothing()
                        .to_owned(),
                )
                .exec(tx)
                .await
                {
                    Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                    Err(err) => return Err(CoreError::from(err)),
                }

                if let Some(row) = settings::Entity::find_by_id(INSTANCE_CLIENT_ID_SETTING_KEY)
                    .one(tx)
                    .await?
                {
                    let trimmed = row.value_text.trim();
                    if !trimmed.is_empty() {
                        return Ok(trimmed.to_string());
                    }
                }
                Ok(generated)
            })
        })
        .await?;

    if let Some(store) = config_store {
        store.invalidate_key(INSTANCE_CLIENT_ID_SETTING_KEY).await;
    }
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn config_store_guards_encrypted_rows_distinct_keys_and_sanitizes_json_errors() {
        let dir = TempDir::new().unwrap();
        let url = marquee_db::pools::sqlite_url_for_path(&dir.path().join("cfg_store.sqlite"));
        let db = DbPools::connect_and_migrate(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let store = ConfigStore::new(db.clone(), key);

        // set_json_and_secret_json rejects identical public & secret keys.
        assert!(
            store
                .set_json_and_secret_json("same.key", &serde_json::json!({}), "same.key", &serde_json::json!({}), 1)
                .await
                .is_err()
        );

        // Plaintext write cannot overwrite an encrypted key.
        store
            .set_secret("sec.key", &SecretString::from("super-secret-value".to_string()), 1)
            .await
            .unwrap();
        assert!(store.set_raw("sec.key", "plaintext", 1).await.is_err());
        assert!(store.set_json("sec.key", &serde_json::json!({"a": 1}), 1).await.is_err());

        // Corrupt JSON inside an encrypted setting must not leak decrypted text in error message.
        store
            .set_secret("sec.badjson", &SecretString::from("LEAK_TOKEN_XYZ".to_string()), 1)
            .await
            .unwrap();
        let err = store.get_json::<serde_json::Value>("sec.badjson").await.unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("LEAK_TOKEN_XYZ"), "error leaked secret: {msg}");

        // invalidate_all is async and clears cached values immediately.
        store.set_raw("plain.k", "v1", 1).await.unwrap();
        assert_eq!(store.get_raw("plain.k").await.unwrap().as_deref(), Some("v1"));
        store.invalidate_all().await;
        assert_eq!(store.get_raw("plain.k").await.unwrap().as_deref(), Some("v1"));

        db.close_gracefully().await;
    }
}

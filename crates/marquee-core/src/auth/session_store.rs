//! In-memory session cache and real-time revocation broadcast (`SessionStore`).
//!
//! Owns `AuthInvalidation`, `CachedSession`, and `SessionStore`. Does *not* own DB session
//! persistence (`auth::sessions`, `auth::local_login`).
//! Invariants: cache eviction + `run_pending_tasks()` ALWAYS complete *before* bumping
//! `invalidation_epoch` and broadcasting; `get_with_epoch` and `insert_if_epoch` hold
//! `invalidation_lock.read()` so a revoked session can never be stamped with a post-revocation epoch.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use moka::future::Cache;
use tokio::sync::broadcast;

use marquee_domain::{ApiKeyId, SessionId, UserId};

use super::AuthPrincipal;

const BATCH_ALL_INVALIDATION_THRESHOLD: usize = 64;

/// Real-time revocation notification emitted by [`SessionStore`] so long-lived streams
/// (such as SSE `/api/v1/events`) can terminate or re-evaluate permissions immediately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthInvalidation {
    Session { token_hash: String },
    User { user_id: UserId },
    ApiKey { api_key_id: ApiKeyId, user_id: UserId },
    All,
}

#[derive(Clone)]
pub(crate) struct CachedSession {
    pub session_id: Option<SessionId>,
    pub principal: AuthPrincipal,
    pub expires_at: DateTime<Utc>,
}

struct SessionStoreInner {
    cache: Cache<String, CachedSession>,
    revoked_hashes: Cache<String, ()>,
    invalidation_epoch: AtomicU64,
    invalidation_lock: tokio::sync::RwLock<()>,
    invalidations: broadcast::Sender<AuthInvalidation>,
}

#[derive(Clone)]
pub struct SessionStore {
    inner: Arc<SessionStoreInner>,
}

impl SessionStore {
    pub fn new() -> Self {
        let (invalidations, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(SessionStoreInner {
                cache: Cache::builder()
                    .max_capacity(2048)
                    .time_to_live(Duration::from_secs(30))
                    .support_invalidation_closures()
                    .build(),
                revoked_hashes: Cache::builder()
                    .max_capacity(10_000)
                    .time_to_live(Duration::from_secs(60))
                    .build(),
                invalidation_epoch: AtomicU64::new(0),
                invalidation_lock: tokio::sync::RwLock::new(()),
                invalidations,
            }),
        }
    }

    /// Returns `true` when `token_hash` was tombstoned by an immediate in-memory revocation
    /// (such as Forward-Auth mismatch on HTTP `GET` while DB deletion runs asynchronously).
    pub async fn is_token_hash_revoked(&self, token_hash: &str) -> bool {
        self.inner.revoked_hashes.get(token_hash).await.is_some()
    }

    /// Atomically tombstones and evicts `token_hash`, bumps the epoch, and notifies SSE streams
    /// so immediate replay fails closed even while DB row deletion completes asynchronously.
    pub async fn revoke_token_hash_immediately(&self, token_hash: String) -> u64 {
        let _guard = self.inner.invalidation_lock.write().await;
        self.inner.revoked_hashes.insert(token_hash.clone(), ()).await;
        self.inner.cache.invalidate(&token_hash).await;
        self.inner.cache.run_pending_tasks().await;
        let new_epoch = self.inner.invalidation_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self
            .inner
            .invalidations
            .send(AuthInvalidation::Session { token_hash });
        new_epoch
    }

    /// Tombstones `token_hash` and evicts every cached entry belonging to `session_id`
    /// (preventing a cancelled prior rotation's access token from remaining cached after replay).
    pub async fn revoke_session_id_and_hash(
        &self,
        session_id: SessionId,
        token_hash: String,
    ) -> u64 {
        let _guard = self.inner.invalidation_lock.write().await;
        self.inner.revoked_hashes.insert(token_hash.clone(), ()).await;
        self.inner.cache.invalidate(&token_hash).await;
        let _ = self
            .inner
            .cache
            .invalidate_entries_if(move |_, v| v.session_id == Some(session_id));
        self.inner.cache.run_pending_tasks().await;
        let new_epoch = self.inner.invalidation_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self
            .inner
            .invalidations
            .send(AuthInvalidation::Session { token_hash });
        new_epoch
    }

    pub fn subscribe_invalidations(&self) -> broadcast::Receiver<AuthInvalidation> {
        self.inner.invalidations.subscribe()
    }

    pub fn epoch(&self) -> u64 {
        self.inner.invalidation_epoch.load(Ordering::Acquire)
    }

    /// Reads a cached session entry together with the current `invalidation_epoch` under the
    /// shared read lock, preventing a concurrent revocation from stamping a post-revocation epoch
    /// onto a pre-eviction cache hit.
    pub(super) async fn get_with_epoch(&self, token_hash: &str) -> Option<(CachedSession, u64)> {
        let _guard = self.inner.invalidation_lock.read().await;
        let epoch = self.epoch();
        let entry = self.inner.cache.get(token_hash).await?;
        Some((entry, epoch))
    }

    /// Inserts a cached session only while holding the shared invalidation read lock and
    /// verifying that `epoch()` still equals `expected_epoch`, closing the TOCTOU window where
    /// a concurrent revocation could complete between the epoch check and `cache.insert`.
    pub(super) async fn insert_if_epoch(
        &self,
        token_hash: String,
        entry: CachedSession,
        expected_epoch: u64,
    ) {
        let _guard = self.inner.invalidation_lock.read().await;
        if self.epoch() == expected_epoch {
            self.inner.cache.insert(token_hash, entry).await;
        }
    }

    /// Atomically evicts `revoke_hashes`, bumps epoch once, and broadcasts invalidations.
    /// Inserts `new_entry` into the cache ONLY if the epoch observed under the write lock still
    /// matches `expected_epoch`, preventing concurrent revocations/disables from resurrecting.
    pub(super) async fn invalidate_and_insert(
        &self,
        revoke_hashes: &[String],
        new_hash: String,
        mut new_entry: CachedSession,
        expected_epoch: u64,
    ) -> u64 {
        let _guard = self.inner.invalidation_lock.write().await;
        let pre_epoch = self.epoch();
        for hash in revoke_hashes {
            self.inner.cache.invalidate(hash).await;
        }
        self.inner.cache.run_pending_tasks().await;
        let new_epoch = if revoke_hashes.is_empty() {
            pre_epoch
        } else {
            self.inner.invalidation_epoch.fetch_add(1, Ordering::AcqRel) + 1
        };
        if pre_epoch == expected_epoch {
            new_entry.principal.auth_epoch = new_epoch;
            self.inner.cache.insert(new_hash, new_entry).await;
        }
        if revoke_hashes.len() > BATCH_ALL_INVALIDATION_THRESHOLD {
            let _ = self.inner.invalidations.send(AuthInvalidation::All);
        } else {
            for hash in revoke_hashes {
                let _ = self.inner.invalidations.send(AuthInvalidation::Session {
                    token_hash: hash.clone(),
                });
            }
        }
        new_epoch
    }

    /// Invalidates a batch of session hashes and API keys under a single write lock and epoch
    /// bump. Emits a single `AuthInvalidation::All` when batch size exceeds 64 so SSE broadcast
    /// channels never lag-storm and disconnect healthy streams.
    pub async fn invalidate_batch(
        &self,
        session_hashes: &[String],
        api_keys: &[(ApiKeyId, UserId)],
    ) -> u64 {
        if session_hashes.is_empty() && api_keys.is_empty() {
            return self.epoch();
        }
        let _guard = self.inner.invalidation_lock.write().await;
        for hash in session_hashes {
            self.inner.cache.invalidate(hash).await;
        }
        self.inner.cache.run_pending_tasks().await;
        let new_epoch = self.inner.invalidation_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        if session_hashes.len().saturating_add(api_keys.len()) > BATCH_ALL_INVALIDATION_THRESHOLD {
            let _ = self.inner.invalidations.send(AuthInvalidation::All);
        } else {
            for hash in session_hashes {
                let _ = self.inner.invalidations.send(AuthInvalidation::Session {
                    token_hash: hash.clone(),
                });
            }
            for &(api_key_id, user_id) in api_keys {
                let _ = self.inner.invalidations.send(AuthInvalidation::ApiKey {
                    api_key_id,
                    user_id,
                });
            }
        }
        new_epoch
    }

    pub async fn invalidate(&self, token_hash: &str) {
        let _guard = self.inner.invalidation_lock.write().await;
        self.inner.cache.invalidate(token_hash).await;
        self.inner.cache.run_pending_tasks().await;
        self.inner.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.inner.invalidations.send(AuthInvalidation::Session {
            token_hash: token_hash.to_string(),
        });
    }

    pub async fn invalidate_user(&self, user_id: UserId) {
        let _guard = self.inner.invalidation_lock.write().await;
        let _ = self
            .inner
            .cache
            .invalidate_entries_if(move |_, v| v.principal.user_id == user_id);
        self.inner.cache.run_pending_tasks().await;
        self.inner.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.inner.invalidations.send(AuthInvalidation::User { user_id });
    }

    pub async fn invalidate_api_key(&self, api_key_id: ApiKeyId, user_id: UserId) {
        let _guard = self.inner.invalidation_lock.write().await;
        self.inner.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.inner.invalidations.send(AuthInvalidation::ApiKey {
            api_key_id,
            user_id,
        });
    }

    pub async fn invalidate_all(&self) {
        let _guard = self.inner.invalidation_lock.write().await;
        self.inner.cache.invalidate_all();
        self.inner.cache.run_pending_tasks().await;
        self.inner.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.inner.invalidations.send(AuthInvalidation::All);
    }
}

impl Default for SessionStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::auth::AuthMethod;

    #[tokio::test]
    async fn session_store_invalidate_all_and_get_with_epoch_prevent_stale_epochs() {
        let store = SessionStore::new();
        let mut rx = store.subscribe_invalidations();
        let uid = UserId::new_v7();
        let principal = AuthPrincipal {
            user_id: uid,
            username: "alice".to_string(),
            email: None,
            roles: vec!["Admin".to_string()],
            permissions: BTreeSet::new(),
            auth_method: AuthMethod::Session,
            api_key_id: None,
            session_token_hash: Some("hash-1".to_string()),
            session_provider: Some("local".to_string()),
            session_subject: None,
            credential_expires_at: None,
            auth_epoch: 0,
        };
        store
            .inner
            .cache
            .insert(
                "hash-1".to_string(),
                CachedSession {
                    session_id: None,
                    principal: principal.clone(),
                    expires_at: Utc::now() + chrono::Duration::hours(1),
                },
            )
            .await;
        let (_, ep1) = store.get_with_epoch("hash-1").await.unwrap();
        assert_eq!(ep1, store.epoch());

        store.invalidate_all().await;
        assert!(store.epoch() > ep1);
        assert!(store.get_with_epoch("hash-1").await.is_none());
        assert_eq!(rx.recv().await.unwrap(), AuthInvalidation::All);

        store.invalidate_api_key(ApiKeyId::new(7), uid).await;
        assert_eq!(
            rx.recv().await.unwrap(),
            AuthInvalidation::ApiKey {
                api_key_id: ApiKeyId::new(7),
                user_id: uid
            }
        );

        let fresh_epoch = store.epoch();
        let fresh_entry = CachedSession {
            session_id: None,
            principal: AuthPrincipal {
                session_token_hash: Some("hash-2".to_string()),
                auth_epoch: fresh_epoch,
                ..principal
            },
            expires_at: Utc::now() + chrono::Duration::hours(1),
        };
        store
            .insert_if_epoch("hash-2".to_string(), fresh_entry.clone(), fresh_epoch)
            .await;
        assert!(store.get_with_epoch("hash-2").await.is_some());

        store.invalidate_user(uid).await;
        assert!(store.get_with_epoch("hash-2").await.is_none());
        store
            .insert_if_epoch("hash-2".to_string(), fresh_entry.clone(), fresh_epoch)
            .await;
        assert!(
            store.get_with_epoch("hash-2").await.is_none(),
            "stale epoch insert_if_epoch must not resurrect a revoked session"
        );

        // invalidate_and_insert must evict revoke_hashes while refusing to cache new_entry on stale epoch.
        let valid_epoch = store.epoch();
        store
            .insert_if_epoch("old-hash".to_string(), fresh_entry.clone(), valid_epoch)
            .await;
        store.invalidate_user(uid).await;
        let _ = store
            .invalidate_and_insert(
                &["old-hash".to_string()],
                "resurrected-hash".to_string(),
                fresh_entry,
                valid_epoch,
            )
            .await;
        assert!(store.get_with_epoch("old-hash").await.is_none());
        assert!(
            store.get_with_epoch("resurrected-hash").await.is_none(),
            "stale epoch invalidate_and_insert must not resurrect a concurrently revoked session"
        );
    }

    #[tokio::test]
    async fn session_store_invalidate_batch_emits_all_above_threshold() {
        let store = SessionStore::new();
        let mut rx = store.subscribe_invalidations();
        let hashes: Vec<String> = (0..70).map(|i| format!("h-{i}")).collect();
        let before = store.epoch();
        let after = store.invalidate_batch(&hashes, &[]).await;
        assert_eq!(after, before + 1);
        assert_eq!(rx.recv().await.unwrap(), AuthInvalidation::All);
    }
}

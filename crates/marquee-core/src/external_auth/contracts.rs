//! Scoped Core ExternalAuth contracts and `IdentityMetadata` helper exposed to sidecars.
//!
//! Owns the single canonical `IdentityMetadata` serializer/parser for `user_identities.metadata_json`
//! and narrow provider-token / login-identity helpers (`get_provider_token`,
//! `list_active_provider_token_users`, `mark_token_stale`, `mark_token_stale_tx`,
//! `batch_login_provider_summaries_conn`, `get_login_provider_summary_conn`,
//! `has_login_identity_tx`, `link_identity_with_token_tx`).
//! Does *not* own sidecar tables (`user_watchlist_items`, `user_watchlist_links`, `user_invites`).
//! Invariants: filters `user_identities` strictly to login providers (`is_login_identity_provider`),
//! filters out disabled users on active token listings, and redacts access tokens in `Debug`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter,
    QuerySelect, Set,
};
use secrecy::SecretString;
use serde_json::{Map, Value, json};

use marquee_db::PgLockExt;
use marquee_db::entities::{user_identities, users};
use marquee_domain::{UserId, permissions::is_login_identity_provider};

use crate::error::{CoreError, is_unique_violation};

use super::{ExternalAuthService, plex_identity_token_aad};

/// Typed representation of `user_identities.metadata_json`, replacing ad-hoc JSON parsing
/// across `external_auth/`, `requests/`, and `watchlist/`.
#[derive(Debug, Clone, Default)]
pub(crate) struct IdentityMetadata {
    pub username: Option<String>,
    pub email: Option<String>,
    pub thumb: Option<String>,
    pub token_stale: bool,
    extra: Map<String, Value>,
}

impl IdentityMetadata {
    pub(crate) fn from_json(raw: Option<&str>) -> Self {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::default();
        };
        let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(raw) else {
            return Self::default();
        };
        let username = map
            .remove("username")
            .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty());
        let email = map
            .remove("email")
            .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty());
        let thumb = map
            .remove("thumb")
            .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty());
        let token_stale = map
            .remove("token_stale")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        Self {
            username,
            email,
            thumb,
            token_stale,
            extra: map,
        }
    }

    pub(crate) fn to_json_string(&self) -> String {
        let mut map = self.extra.clone();
        if let Some(ref u) = self.username {
            map.insert("username".to_string(), json!(u));
        }
        if let Some(ref e) = self.email {
            map.insert("email".to_string(), json!(e));
        }
        if let Some(ref t) = self.thumb {
            map.insert("thumb".to_string(), json!(t));
        }
        map.insert("token_stale".to_string(), json!(self.token_stale));
        Value::Object(map).to_string()
    }
}

/// Decrypted provider token handle returned to authorized sidecars (such as Plex Watchlist sync).
#[derive(Clone)]
pub(crate) struct ProviderTokenHandle {
    pub identity_id: i64,
    pub user_id: UserId,
    pub access_token: SecretString,
    pub raw_token_enc: String,
    pub instance_client_id: String,
    pub token_stale: bool,
}

impl fmt::Debug for ProviderTokenHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderTokenHandle")
            .field("identity_id", &self.identity_id)
            .field("user_id", &self.user_id)
            .field("access_token", &"[REDACTED]")
            .field("instance_client_id", &self.instance_client_id)
            .field("token_stale", &self.token_stale)
            .finish()
    }
}

/// Read-only login identity summary per user (for Request Policy UI badges without querying
/// `user_identities` from `requests/`).
#[derive(Debug, Clone, Default)]
pub(crate) struct LoginProviderSummary {
    pub providers: Vec<String>,
    pub plex_connected: bool,
    pub plex_token_stale: bool,
}

fn summarize_identities(rows: &[user_identities::Model]) -> LoginProviderSummary {
    let mut providers = BTreeSet::new();
    let mut plex_connected = false;
    let mut plex_token_stale = false;
    for ident in rows {
        if !is_login_identity_provider(&ident.provider) {
            continue;
        }
        providers.insert(ident.provider.clone());
        if ident.provider == "plex" {
            let has_token = ident
                .access_token_enc
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            if has_token {
                plex_connected = true;
                plex_token_stale = IdentityMetadata::from_json(ident.metadata_json.as_deref()).token_stale;
            }
        }
    }
    LoginProviderSummary {
        providers: providers.into_iter().collect(),
        plex_connected,
        plex_token_stale,
    }
}

impl ExternalAuthService {
    /// Returns a decrypted login-provider access token + stable instance client ID for `user_id`
    /// (e.g. `"plex"` for Plex Watchlist sync), or `Ok(None)` if unlinked, tokenless, or the user
    /// is disabled when `require_active` is true.
    pub(crate) async fn get_provider_token(
        &self,
        user_id: UserId,
        provider: &str,
        require_active: bool,
    ) -> Result<Option<ProviderTokenHandle>, CoreError> {
        if !is_login_identity_provider(provider) {
            return Ok(None);
        }
        let conn = self.db.read().conn();
        if require_active {
            let user_row = users::Entity::find_by_id(user_id.to_string())
                .one(conn)
                .await?;
            if user_row.is_none_or(|u| u.disabled) {
                return Ok(None);
            }
        }
        let Some(ident) = user_identities::Entity::find()
            .filter(user_identities::Column::UserId.eq(user_id.to_string()))
            .filter(user_identities::Column::Provider.eq(provider))
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let Some(enc) = ident
            .access_token_enc
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(None);
        };
        let aad = plex_identity_token_aad(ident.id);
        let access_token = self.secret_key.decrypt_with_aad(enc, aad.as_bytes())?;
        let token_stale = IdentityMetadata::from_json(ident.metadata_json.as_deref()).token_stale;
        let instance_client_id = self.instance_client_id().await?;
        Ok(Some(ProviderTokenHandle {
            identity_id: ident.id,
            user_id,
            access_token,
            raw_token_enc: enc.to_string(),
            instance_client_id,
            token_stale,
        }))
    }

    /// Lists all active (non-disabled) users who have a non-empty encrypted access token for
    /// `provider` (e.g. `"plex"`).
    pub(crate) async fn list_active_provider_token_users(
        &self,
        provider: &str,
    ) -> Result<Vec<UserId>, CoreError> {
        let conn = self.db.read().conn();
        let rows = user_identities::Entity::find()
            .filter(user_identities::Column::Provider.eq(provider))
            .filter(user_identities::Column::AccessTokenEnc.is_not_null())
            .all(conn)
            .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let mut seen_ids = HashSet::new();
        let user_ids: Vec<String> = rows
            .iter()
            .filter(|r| {
                r.access_token_enc
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
            })
            .map(|r| r.user_id.clone())
            .filter(|id| seen_ids.insert(id.clone()))
            .collect();
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut active_ids = HashSet::new();
        for chunk in user_ids.chunks(500) {
            let active: Vec<String> = users::Entity::find()
                .select_only()
                .column(users::Column::Id)
                .filter(users::Column::Id.is_in(chunk.to_vec()))
                .filter(users::Column::Disabled.eq(false))
                .into_tuple::<String>()
                .all(conn)
                .await?;
            active_ids.extend(active);
        }
        Ok(user_ids
            .into_iter()
            .filter(|id| active_ids.contains(id))
            .filter_map(|id| id.parse::<UserId>().ok())
            .collect())
    }

    /// Updates `metadata_json.token_stale` on a `user_identities` row inside an existing write tx.
    pub(crate) async fn mark_token_stale_tx(
        tx: &DatabaseTransaction,
        identity_id: i64,
        stale: bool,
    ) -> Result<(), CoreError> {
        let Some(row) = user_identities::Entity::find_by_id(identity_id)
            .one(tx)
            .await?
        else {
            return Ok(());
        };
        let mut meta = IdentityMetadata::from_json(row.metadata_json.as_deref());
        if meta.token_stale == stale {
            return Ok(());
        }
        meta.token_stale = stale;
        let mut am: user_identities::ActiveModel = row.into();
        am.metadata_json = Set(Some(meta.to_json_string()));
        am.updated_at = Set(Utc::now().fixed_offset());
        am.update(tx).await?;
        Ok(())
    }

    /// Updates `metadata_json.token_stale` only when `access_token_enc` still matches
    /// `expected_token_enc`, preventing a stale sync 401 from marking a freshly rotated token stale.
    pub(crate) async fn mark_token_stale_if_unchanged(
        &self,
        identity_id: i64,
        expected_token_enc: &str,
        stale: bool,
    ) -> Result<bool, CoreError> {
        let expected = expected_token_enc.to_string();
        self.db
            .write_tx(|tx| {
                let expected = expected.clone();
                Box::pin(async move {
                    let Some(row) = user_identities::Entity::find_by_id(identity_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Ok(false);
                    };
                    if row.access_token_enc.as_deref() != Some(expected.as_str()) {
                        return Ok(false);
                    }
                    let mut meta = IdentityMetadata::from_json(row.metadata_json.as_deref());
                    if meta.token_stale == stale {
                        return Ok(true);
                    }
                    meta.token_stale = stale;
                    let mut am: user_identities::ActiveModel = row.into();
                    am.metadata_json = Set(Some(meta.to_json_string()));
                    am.updated_at = Set(Utc::now().fixed_offset());
                    am.update(tx).await?;
                    Ok(true)
                })
            })
            .await
    }

    /// Returns `true` when `user_id` exists, is not disabled, and still owns `identity_id`
    /// with a non-empty encrypted access token (checked inside `write_tx` before sync commits).
    pub(crate) async fn has_active_provider_token_tx(
        tx: &DatabaseTransaction,
        identity_id: i64,
        user_id: UserId,
    ) -> Result<bool, CoreError> {
        let uid_str = user_id.to_string();
        let Some(user) = users::Entity::find_by_id(&uid_str).one(tx).await? else {
            return Ok(false);
        };
        if user.disabled {
            return Ok(false);
        }
        let Some(ident) = user_identities::Entity::find_by_id(identity_id)
            .lock_exclusive_pg(tx)
            .one(tx)
            .await?
        else {
            return Ok(false);
        };
        Ok(ident.user_id == uid_str
            && ident
                .access_token_enc
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()))
    }

    /// Batch-summarizes login identity providers per user (`user_id -> LoginProviderSummary`).
    pub(crate) async fn batch_login_provider_summaries_conn<C: ConnectionTrait>(
        conn: &C,
    ) -> Result<HashMap<String, LoginProviderSummary>, CoreError> {
        let rows = user_identities::Entity::find().all(conn).await?;
        let mut by_user: HashMap<String, Vec<user_identities::Model>> = HashMap::new();
        for row in rows {
            if is_login_identity_provider(&row.provider) {
                by_user.entry(row.user_id.clone()).or_default().push(row);
            }
        }
        Ok(by_user
            .into_iter()
            .map(|(uid, list)| (uid, summarize_identities(&list)))
            .collect())
    }

    /// Summarizes login identity providers for a single user.
    pub(crate) async fn get_login_provider_summary_conn<C: ConnectionTrait>(
        conn: &C,
        user_id: UserId,
    ) -> Result<LoginProviderSummary, CoreError> {
        let rows = user_identities::Entity::find()
            .filter(user_identities::Column::UserId.eq(user_id.to_string()))
            .all(conn)
            .await?;
        Ok(summarize_identities(&rows))
    }

    /// Returns `true` if `(provider, provider_subject)` is already linked to any user.
    pub(crate) async fn has_login_identity_tx(
        tx: &DatabaseTransaction,
        provider: &str,
        provider_subject: &str,
    ) -> Result<bool, CoreError> {
        let found = user_identities::Entity::find()
            .select_only()
            .column(user_identities::Column::Id)
            .filter(user_identities::Column::Provider.eq(provider))
            .filter(user_identities::Column::ProviderSubject.eq(provider_subject))
            .into_tuple::<i64>()
            .one(tx)
            .await?;
        Ok(found.is_some())
    }

    /// Inserts a login identity row and (when `access_token` is supplied) encrypts it with
    /// per-row AEAD AAD inside the caller's write transaction.
    ///
    /// Used by `invites/redeem.rs` (Plex invite acceptance) so `invites/` never touches
    /// `user_identities` directly.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn link_identity_with_token_tx(
        &self,
        tx: &DatabaseTransaction,
        user_id: UserId,
        provider: &str,
        provider_issuer: &str,
        provider_subject: &str,
        metadata_json: Option<String>,
        access_token: Option<&str>,
    ) -> Result<i64, CoreError> {
        let now = Utc::now().fixed_offset();
        let inserted = user_identities::ActiveModel {
            user_id: Set(user_id.to_string()),
            provider: Set(provider.to_string()),
            provider_issuer: Set(provider_issuer.to_string()),
            provider_subject: Set(provider_subject.to_string()),
            metadata_json: Set(metadata_json),
            access_token_enc: Set(None),
            token_updated_at: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await
        .map_err(|e| {
            if is_unique_violation(&e) {
                CoreError::Conflict("This external account is already linked".to_string())
            } else {
                CoreError::from(e)
            }
        })?;

        if let Some(raw_token) = access_token.map(str::trim).filter(|s| !s.is_empty()) {
            let aad = plex_identity_token_aad(inserted.id);
            let enc = self.secret_key.encrypt_with_aad(raw_token, aad.as_bytes())?;
            let mut am: user_identities::ActiveModel = inserted.clone().into();
            am.access_token_enc = Set(Some(enc));
            am.token_updated_at = Set(Some(now));
            am.updated_at = Set(now);
            am.update(tx).await?;
        }

        Ok(inserted.id)
    }

    /// Read-only batch lookup resolving `(provider, optional issuer, provider_subject)` tuples to
    /// Marquee `UserId` values so sidecars (e.g. `retention/`) never import `user_identities`.
    pub async fn resolve_users_by_provider_identities(
        &self,
        provider: &str,
        issuer: Option<&str>,
        subjects: &[String],
    ) -> Result<HashMap<String, UserId>, CoreError> {
        if subjects.is_empty() {
            return Ok(HashMap::new());
        }
        let mut q = user_identities::Entity::find()
            .filter(user_identities::Column::Provider.eq(provider))
            .filter(user_identities::Column::ProviderSubject.is_in(subjects.to_vec()));
        if let Some(iss) = issuer {
            q = q.filter(user_identities::Column::ProviderIssuer.eq(iss));
        }
        let rows = q.all(self.db.read().conn()).await?;
        let mut out = HashMap::with_capacity(rows.len());
        for row in rows {
            if let Ok(uid) = row.user_id.parse::<UserId>() {
                out.insert(row.provider_subject, uid);
            }
        }
        Ok(out)
    }
}

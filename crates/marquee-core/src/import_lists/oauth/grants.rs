//! Encrypted secret formats, actor-bound OAuth grant lifecycle, and relay token refresh.
//!
//! Owns stored secret DTOs (`TmdbV4StoredSecret`, `SimklStoredSecret`, `StoredOAuthTokenBundle`),
//! server-side `oauth_grant_id` claim/restore helpers, and single-flight refresh rotation for
//! MyAnimeList and MDBList via `RelayOAuthClient`. Does *not* own start/poll (`oauth/{start,poll}`).
//! Invariants: plaintext tokens never leave the server; per-list and per-grant mutexes serialize
//! rotation; CAS ciphertext checks + `lock_exclusive_pg` prevent resurrecting cleared secrets.

use std::sync::Arc;

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::import_lists;
use marquee_domain::{ImportListId, ImportListProviderType, UserId};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::{MalApiUnauthorizedError, MdbListApiError, TraktApiError};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use super::AuthorizedProviderOAuthGrant;
use crate::error::CoreError;
use crate::import_lists::ImportListService;
use crate::import_lists::types::ListOwnerScope;
use crate::import_lists::validation::{import_list_secret_aad, validate_oauth_handle};

const OAUTH_REFRESH_LEEWAY_SECS: i64 = 3_600;

/// Encrypted JSON structure stored in `import_lists.secret_enc` for TMDB v4 user OAuth lists.
#[derive(Clone, Serialize, Deserialize)]
pub(in crate::import_lists) struct TmdbV4StoredSecret {
    pub access_token: String,
    pub account_id: String,
}

/// Encrypted JSON structure stored in `import_lists.secret_enc` for Simkl OAuth lists when the
/// relay includes the app `client_id` required for `simkl-api-key`.
#[derive(Clone, Serialize, Deserialize)]
pub(in crate::import_lists) struct SimklStoredSecret {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

/// Encrypted JSON structure stored in `import_lists.secret_enc` for refreshable OAuth providers
/// (MyAnimeList, MDBList OAuth).
#[derive(Clone, Serialize, Deserialize)]
pub(in crate::import_lists) struct StoredOAuthTokenBundle {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl StoredOAuthTokenBundle {
    pub(in crate::import_lists) fn needs_refresh(&self, leeway_secs: i64) -> bool {
        let Some(exp) = self.expires_at else {
            return false;
        };
        Utc::now().timestamp() + leeway_secs >= exp
    }
}

/// Returns `true` when an adapter error indicates an expired/rejected OAuth token that may
/// succeed after a single forced refresh-token rotation.
pub(in crate::import_lists) fn is_oauth_unauthorized_error(
    provider: ImportListProviderType,
    err: &anyhow::Error,
) -> bool {
    match provider {
        ImportListProviderType::Trakt => err
            .downcast_ref::<TraktApiError>()
            .is_some_and(TraktApiError::is_unauthorized),
        ImportListProviderType::MdbList => err
            .downcast_ref::<MdbListApiError>()
            .is_some_and(MdbListApiError::is_unauthorized),
        ImportListProviderType::MyAnimeList => {
            err.downcast_ref::<MalApiUnauthorizedError>().is_some()
        }
        _ => false,
    }
}

impl ImportListService {
    pub(in crate::import_lists) async fn persist_provider_secret_for_list_scoped(
        &self,
        list_id: ImportListId,
        expected_provider: ImportListProviderType,
        secret_plain: &str,
        scope: ListOwnerScope,
    ) -> Result<(), CoreError> {
        self.persist_provider_secret_for_list_inner(
            list_id,
            expected_provider,
            secret_plain,
            Some(scope),
            None,
        )
        .await
    }

    async fn persist_provider_secret_for_list_inner(
        &self,
        list_id: ImportListId,
        expected_provider: ImportListProviderType,
        secret_plain: &str,
        scope: Option<ListOwnerScope>,
        expected_secret_enc: Option<Option<&str>>,
    ) -> Result<(), CoreError> {
        let aad = import_list_secret_aad(list_id.as_i64());
        let enc = self
            .secret_key
            .encrypt_with_aad(secret_plain, aad.as_bytes())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Encrypt OAuth secret failed: {e}")))?;
        let now = Utc::now().fixed_offset();
        let expected = expected_provider.as_str().to_string();
        let expected_ct = expected_secret_enc.map(|opt| opt.map(str::to_string));
        self.db
            .write_tx_retry(|tx| {
                let enc = enc.clone();
                let expected = expected.clone();
                let expected_ct = expected_ct.clone();
                Box::pin(async move {
                    let row = import_lists::Entity::find_by_id(list_id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Import list {} not found",
                                list_id.as_i64()
                            ))
                        })?;
                    if let Some(s) = scope
                        && !s.matches(row.owner_user_id.as_deref())
                    {
                        return Err(CoreError::NotFound(format!(
                            "Import list {} not found",
                            list_id.as_i64()
                        )));
                    }
                    if row.provider != expected {
                        return Err(CoreError::validation(
                            format!("Import list is not a {expected} provider"),
                            Some("saved_list_id"),
                        ));
                    }
                    if let Some(ref exp_ct) = expected_ct
                        && row.secret_enc.as_deref() != exp_ct.as_deref()
                    {
                        return Err(CoreError::Conflict(
                            "Import list OAuth credentials changed during refresh; retry sync"
                                .to_string(),
                        ));
                    }
                    let mut am: import_lists::ActiveModel = row.into();
                    am.secret_enc = Set(Some(enc));
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    /// Non-destructively resolves a server-side `oauth_grant_id` for read-only pre-save tests.
    pub(in crate::import_lists) async fn resolve_provider_grant_secret(
        &self,
        grant_id: &str,
        expected_provider: ImportListProviderType,
        actor_user_id: Option<UserId>,
    ) -> Result<Zeroizing<String>, CoreError> {
        let clean = validate_oauth_handle(grant_id, "oauth_grant_id")?;
        let Some(grant) = self.provider_oauth_grants.get(&clean).await else {
            return Err(CoreError::validation(
                "OAuth authorization expired; please reconnect and try again",
                Some("oauth_grant_id"),
            ));
        };
        if let Some(uid) = actor_user_id
            && grant.actor_user_id != uid
        {
            return Err(CoreError::Forbidden(
                "OAuth grant belongs to another user".to_string(),
            ));
        }
        if grant.provider != expected_provider {
            return Err(CoreError::validation(
                format!(
                    "OAuth grant belongs to provider '{}', not '{}'",
                    grant.provider.as_str(),
                    expected_provider.as_str()
                ),
                Some("oauth_grant_id"),
            ));
        }
        Ok(grant.secret_plain)
    }

    /// Atomically claims (removes) a server-side `oauth_grant_id` for save persistence.
    pub(in crate::import_lists) async fn claim_provider_grant_secret(
        &self,
        grant_id: &str,
        expected_provider: ImportListProviderType,
        actor_user_id: Option<UserId>,
    ) -> Result<(AuthorizedProviderOAuthGrant, Zeroizing<String>), CoreError> {
        let clean = validate_oauth_handle(grant_id, "oauth_grant_id")?;
        let Some(grant) = self.provider_oauth_grants.remove(&clean).await else {
            return Err(CoreError::validation(
                "OAuth authorization expired; please reconnect and try again",
                Some("oauth_grant_id"),
            ));
        };
        if let Some(uid) = actor_user_id
            && grant.actor_user_id != uid
        {
            self.provider_oauth_grants.insert(clean, grant).await;
            return Err(CoreError::Forbidden(
                "OAuth grant belongs to another user".to_string(),
            ));
        }
        if grant.provider != expected_provider {
            let actual = grant.provider.as_str();
            self.provider_oauth_grants.insert(clean, grant).await;
            return Err(CoreError::validation(
                format!(
                    "OAuth grant belongs to provider '{actual}', not '{}'",
                    expected_provider.as_str()
                ),
                Some("oauth_grant_id"),
            ));
        }
        let secret = grant.secret_plain.clone();
        Ok((grant, secret))
    }

    pub(in crate::import_lists) async fn restore_provider_grant(
        &self,
        grant_id: &str,
        grant: AuthorizedProviderOAuthGrant,
    ) {
        let clean = grant_id.trim();
        if !clean.is_empty() {
            self.provider_oauth_grants
                .insert(clean.to_string(), grant)
                .await;
        }
    }

    /// Resolves a Bearer access token for a refreshable relay-brokered OAuth provider
    /// (`MyAnimeList` or OAuth-connected `MdbList`), automatically refreshing and persisting
    /// rotated tokens when nearing expiry (or when `force_refresh == true`).
    pub(in crate::import_lists) async fn resolve_refreshable_oauth_token(
        &self,
        provider: ImportListProviderType,
        raw_secret: Option<&str>,
        saved_list_id: Option<ImportListId>,
        grant_id: Option<&str>,
        force_refresh: bool,
    ) -> Result<Option<SecretString>, CoreError> {
        let Some(raw) = raw_secret.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let Ok(bundle) = serde_json::from_str::<StoredOAuthTokenBundle>(raw) else {
            // Raw token or API key string (e.g. manual MDBList API key or static token).
            return Ok(Some(SecretString::from(raw.to_string())));
        };
        if !force_refresh && !bundle.needs_refresh(OAUTH_REFRESH_LEEWAY_SECS) {
            return Ok(Some(SecretString::from(bundle.access_token)));
        }
        let Some(refresh_tok) = bundle
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(Some(SecretString::from(bundle.access_token)));
        };

        let relay = self.require_relay_oauth_client().await?;
        if let Some(lid) = saved_list_id {
            let lock = self
                .oauth_refresh_locks
                .get_with(lid.as_i64(), async { Arc::new(tokio::sync::Mutex::new(())) })
                .await;
            let _guard = lock.lock().await;

            // Read both ciphertext (for CAS) and decrypted bundle under the single-flight lock.
            let (expected_ct, latest_plain) = self
                .read_list_secret_and_ciphertext(lid, provider)
                .await?;
            let Some(db_raw) = latest_plain else {
                return Err(CoreError::External(
                    "OAuth credentials were cleared or removed; please reconnect".to_string(),
                ));
            };
            let effective = serde_json::from_str::<StoredOAuthTokenBundle>(db_raw.trim())
                .map_err(|_| {
                    CoreError::External(
                        "Stored OAuth credentials changed format; please reconnect".to_string(),
                    )
                })?;
            // If another task already rotated the token pair, reuse it even on force_refresh
            // to avoid double-rotating a single-use refresh token.
            if (effective.access_token != bundle.access_token
                || effective.refresh_token != bundle.refresh_token)
                && !effective.needs_refresh(OAUTH_REFRESH_LEEWAY_SECS)
            {
                return Ok(Some(SecretString::from(effective.access_token)));
            }
            if !force_refresh && !effective.needs_refresh(OAUTH_REFRESH_LEEWAY_SECS) {
                return Ok(Some(SecretString::from(effective.access_token)));
            }
            let rt = effective
                .refresh_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::External(
                        "OAuth refresh token is missing; please reconnect".to_string(),
                    )
                })?;
            let refreshed = refresh_via_relay(&relay, provider, rt).await?;
            let next_bundle = StoredOAuthTokenBundle {
                access_token: refreshed.access_token.expose_secret().to_string(),
                refresh_token: refreshed
                    .refresh_token
                    .map(|r| r.expose_secret().to_string())
                    .or_else(|| effective.refresh_token.clone()),
                expires_at: refreshed.expires_in.map(|e| Utc::now().timestamp() + e),
            };
            let json = Zeroizing::new(serde_json::to_string(&next_bundle).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Serialize refreshed OAuth token failed: {e}"))
            })?);
            self.persist_provider_secret_for_list_inner(
                lid,
                provider,
                &json,
                None,
                Some(expected_ct.as_deref()),
            )
            .await?;
            return Ok(Some(SecretString::from(next_bundle.access_token)));
        }

        if let Some(gid) = grant_id.map(str::trim).filter(|s| !s.is_empty()) {
            let lock = self
                .grant_refresh_locks
                .get_with(gid.to_string(), async { Arc::new(tokio::sync::Mutex::new(())) })
                .await;
            let _guard = lock.lock().await;
            let Some(mut grant) = self.provider_oauth_grants.get(gid).await else {
                return Err(CoreError::validation(
                    "OAuth authorization expired; please reconnect and try again",
                    Some("oauth_grant_id"),
                ));
            };
            let effective = serde_json::from_str::<StoredOAuthTokenBundle>(grant.secret_plain.trim())
                .unwrap_or_else(|_| bundle.clone());
            if (effective.access_token != bundle.access_token
                || effective.refresh_token != bundle.refresh_token)
                && !effective.needs_refresh(OAUTH_REFRESH_LEEWAY_SECS)
            {
                return Ok(Some(SecretString::from(effective.access_token)));
            }
            if !force_refresh && !effective.needs_refresh(OAUTH_REFRESH_LEEWAY_SECS) {
                return Ok(Some(SecretString::from(effective.access_token)));
            }
            let rt = effective
                .refresh_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(refresh_tok);
            let refreshed = refresh_via_relay(&relay, provider, rt).await?;
            let next_bundle = StoredOAuthTokenBundle {
                access_token: refreshed.access_token.expose_secret().to_string(),
                refresh_token: refreshed
                    .refresh_token
                    .map(|r| r.expose_secret().to_string())
                    .or_else(|| effective.refresh_token.clone()),
                expires_at: refreshed.expires_in.map(|e| Utc::now().timestamp() + e),
            };
            let json = Zeroizing::new(serde_json::to_string(&next_bundle).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Serialize refreshed OAuth token failed: {e}"))
            })?);
            grant.secret_plain = json;
            self.provider_oauth_grants
                .insert(gid.to_string(), grant)
                .await;
            return Ok(Some(SecretString::from(next_bundle.access_token)));
        }

        let refreshed = refresh_via_relay(&relay, provider, refresh_tok).await?;
        Ok(Some(refreshed.access_token))
    }
}

async fn refresh_via_relay(
    relay: &marquee_integrations::lists::RelayOAuthClient,
    provider: ImportListProviderType,
    refresh_token: &str,
) -> Result<marquee_integrations::lists::RelayOAuthToken, CoreError> {
    let res = match provider {
        ImportListProviderType::MyAnimeList => relay.mal_refresh(refresh_token).await,
        ImportListProviderType::MdbList => relay.mdblist_refresh(refresh_token).await,
        other => {
            return Err(CoreError::validation(
                format!(
                    "Provider '{}' does not support relay token refresh",
                    other.as_str()
                ),
                Some("provider"),
            ));
        }
    };
    res.map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
}

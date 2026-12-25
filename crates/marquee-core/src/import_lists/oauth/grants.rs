//! Encrypted secret formats, actor-bound OAuth grant lifecycle, and relay token refresh
//! for Import Lists.
//!
//! Owns stored secret DTOs (`TmdbV4StoredSecret`, `SimklStoredSecret`, `StoredOAuthTokenBundle`),
//! server-side `oauth_grant_id` claim/restore helpers, single-flight refresh-token rotation for
//! MyAnimeList and MDBList via `RelayOAuthClient`, and `is_oauth_unauthorized_error`.
//! Does *not* own OAuth start/poll endpoints (`oauth::mod`) or list CRUD (`import_lists::service`).
//! Invariants: plaintext OAuth tokens are never returned to browsers; `grant_id` is actor-bound,
//! provider-bound, and atomically removed on save; single-flight per-list mutexes serialize
//! rotating refresh tokens.

use std::sync::Arc;

use chrono::Utc;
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
use crate::import_lists::validation::import_list_secret_aad;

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
    pub(in crate::import_lists) async fn persist_provider_secret_for_list(
        &self,
        list_id: ImportListId,
        expected_provider: ImportListProviderType,
        secret_plain: &str,
    ) -> Result<(), CoreError> {
        self.persist_provider_secret_for_list_inner(list_id, expected_provider, secret_plain, None)
            .await
    }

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
        )
        .await
    }

    async fn persist_provider_secret_for_list_inner(
        &self,
        list_id: ImportListId,
        expected_provider: ImportListProviderType,
        secret_plain: &str,
        scope: Option<ListOwnerScope>,
    ) -> Result<(), CoreError> {
        let aad = import_list_secret_aad(list_id.as_i64());
        let enc = self
            .secret_key
            .encrypt_with_aad(secret_plain, aad.as_bytes())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Encrypt OAuth secret failed: {e}")))?;
        let now = Utc::now().fixed_offset();
        let expected = expected_provider.as_str().to_string();
        self.db
            .write_tx_retry(|tx| {
                let enc = enc.clone();
                let expected = expected.clone();
                Box::pin(async move {
                    let row = import_lists::Entity::find_by_id(list_id.as_i64())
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
        let clean = grant_id.trim();
        let Some(grant) = self.provider_oauth_grants.get(clean).await else {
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
        let clean = grant_id.trim();
        let Some(grant) = self.provider_oauth_grants.remove(clean).await else {
            return Err(CoreError::validation(
                "OAuth authorization expired; please reconnect and try again",
                Some("oauth_grant_id"),
            ));
        };
        if let Some(uid) = actor_user_id
            && grant.actor_user_id != uid
        {
            self.provider_oauth_grants
                .insert(clean.to_string(), grant)
                .await;
            return Err(CoreError::Forbidden(
                "OAuth grant belongs to another user".to_string(),
            ));
        }
        if grant.provider != expected_provider {
            let actual = grant.provider.as_str();
            self.provider_oauth_grants
                .insert(clean.to_string(), grant)
                .await;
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
                .trakt_refresh_locks
                .get_with(lid.as_i64(), async { Arc::new(tokio::sync::Mutex::new(())) })
                .await;
            let _guard = lock.lock().await;

            let latest = match self
                .resolve_list_secret(None, Some(lid), Some(provider))
                .await?
            {
                Some(db_raw) => serde_json::from_str::<StoredOAuthTokenBundle>(db_raw.trim()).ok(),
                None => None,
            };
            let effective = latest.unwrap_or_else(|| bundle.clone());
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
            let json = serde_json::to_string(&next_bundle).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Serialize refreshed OAuth token failed: {e}"))
            })?;
            self.persist_provider_secret_for_list(lid, provider, &json)
                .await?;
            return Ok(Some(SecretString::from(next_bundle.access_token)));
        }

        let refreshed = refresh_via_relay(&relay, provider, refresh_tok).await?;
        let next_bundle = StoredOAuthTokenBundle {
            access_token: refreshed.access_token.expose_secret().to_string(),
            refresh_token: refreshed
                .refresh_token
                .map(|r| r.expose_secret().to_string())
                .or_else(|| bundle.refresh_token.clone()),
            expires_at: refreshed.expires_in.map(|e| Utc::now().timestamp() + e),
        };
        if let Some(gid) = grant_id.map(str::trim).filter(|s| !s.is_empty())
            && let Some(mut grant) = self.provider_oauth_grants.get(gid).await
            && let Ok(json) = serde_json::to_string(&next_bundle)
        {
            grant.secret_plain = Zeroizing::new(json);
            self.provider_oauth_grants
                .insert(gid.to_string(), grant)
                .await;
        }
        Ok(Some(SecretString::from(next_bundle.access_token)))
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

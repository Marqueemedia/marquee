//! Offline atomic database secret-key rotation (`marquee rotate-key`).
//!
//! Owns [`KeyRotationSummary`] and [`rotate_database_secret_key`], re-encrypting every
//! ChaCha20-Poly1305 ciphertext column across all 11 encrypted tables in a single write transaction.
//! Does *not* own JSON config backups (`backups/mod.rs`) or key-file loading (`crypto.rs`).

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};

use marquee_db::DbPools;
use marquee_db::entities::{
    download_clients, import_lists, indexers, media_servers, notification_channels,
    pending_delayed_grabs, settings, user_calendar_tokens, user_identities, user_invites,
    user_watchlist_links,
};

use crate::error::CoreError;

/// Summary of rows re-encrypted by [`rotate_database_secret_key`].
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct KeyRotationSummary {
    pub settings: usize,
    pub indexers: usize,
    pub download_clients: usize,
    pub pending_delayed_grabs: usize,
    pub media_servers: usize,
    pub notification_channels: usize,
    pub user_identities: usize,
    pub user_watchlist_links: usize,
    pub user_invites: usize,
    pub import_lists: usize,
    pub user_calendar_tokens: usize,
}

impl KeyRotationSummary {
    pub fn total(&self) -> usize {
        self.settings
            + self.indexers
            + self.download_clients
            + self.pending_delayed_grabs
            + self.media_servers
            + self.notification_channels
            + self.user_identities
            + self.user_watchlist_links
            + self.user_invites
            + self.import_lists
            + self.user_calendar_tokens
    }
}

fn decrypt_any_aad(
    reader_key: &crate::crypto::SecretKey,
    ciphertext: &str,
    primary_aad: &[u8],
    fallback_aads: &[&[u8]],
) -> Result<secrecy::SecretString, CoreError> {
    if let Ok(plain) = reader_key.decrypt_with_aad(ciphertext, primary_aad) {
        return Ok(plain);
    }
    for aad in fallback_aads {
        if let Ok(plain) = reader_key.decrypt_with_aad(ciphertext, aad) {
            return Ok(plain);
        }
    }
    reader_key
        .decrypt_with_aad(ciphertext, primary_aad)
        .map_err(CoreError::from)
}

/// Atomically re-encrypts every AEAD-encrypted database column from `old_key` (or already-rotated
/// `new_key`) onto `new_key` using each table's canonical per-row AAD inside one `write_tx`.
pub async fn rotate_database_secret_key(
    db: &DbPools,
    old_key: &crate::crypto::SecretKey,
    new_key: &crate::crypto::SecretKey,
) -> Result<KeyRotationSummary, CoreError> {
    let reader_key = new_key.clone().with_previous(old_key.clone());
    let new_key_owned = new_key.clone();

    db.write_tx(|tx| {
        let reader_key = reader_key.clone();
        let new_key = new_key_owned.clone();
        Box::pin(async move {
            let mut summary = KeyRotationSummary::default();

            // 1. settings (encrypted = true)
            let enc_settings = settings::Entity::find()
                .filter(settings::Column::Encrypted.eq(true))
                .all(tx)
                .await?;
            for row in enc_settings {
                let aad = format!("setting:{}", row.key).into_bytes();
                let mut fallbacks: Vec<&[u8]> = vec![b""];
                if row.key == crate::external_auth::discovery::PLEX_DISCOVERY_TOKEN_SETTING_KEY {
                    fallbacks.push(crate::external_auth::discovery::LEGACY_PLEX_DISCOVERY_TOKEN_AAD);
                }
                let plain = decrypt_any_aad(&reader_key, &row.value_text, &aad, &fallbacks)?;
                let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                let mut am: settings::ActiveModel = row.into();
                am.value_text = Set(reenc);
                am.update(tx).await?;
                summary.settings += 1;
            }

            // 2. indexers (api_key_enc, plus enc:-prefixed base_url and additional_params)
            for row in indexers::Entity::find().all(tx).await? {
                let row_id = row.id;
                let mut changed = false;
                let mut am: indexers::ActiveModel = row.clone().into();
                if let Some(ref ct) = row.api_key_enc
                    && !ct.is_empty()
                {
                    let aad = format!("indexers:api_key_enc:{row_id}").into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    am.api_key_enc = Set(Some(new_key.encrypt_with_aad(plain.expose_secret(), &aad)?));
                    changed = true;
                }
                if let Some(ct) = row.base_url.strip_prefix("enc:") {
                    let aad = format!("indexers:base_url:{row_id}").into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    am.base_url = Set(format!(
                        "enc:{}",
                        new_key.encrypt_with_aad(plain.expose_secret(), &aad)?
                    ));
                    changed = true;
                }
                if let Some(ref raw_params) = row.additional_params
                    && let Some(ct) = raw_params.strip_prefix("enc:")
                {
                    let aad = format!("indexers:additional_params:{row_id}").into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    am.additional_params = Set(Some(format!(
                        "enc:{}",
                        new_key.encrypt_with_aad(plain.expose_secret(), &aad)?
                    )));
                    changed = true;
                }
                if changed {
                    am.update(tx).await?;
                    summary.indexers += 1;
                }
            }

            // 3. download_clients (secret_enc)
            for row in download_clients::Entity::find().all(tx).await? {
                if let Some(ref ct) = row.secret_enc
                    && !ct.is_empty()
                {
                    let aad = format!("download_clients:secret_enc:{}", row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: download_clients::ActiveModel = row.into();
                    am.secret_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.download_clients += 1;
                }
            }

            // 4. pending_delayed_grabs (download_url_enc)
            for row in pending_delayed_grabs::Entity::find().all(tx).await? {
                if !row.download_url_enc.is_empty() {
                    let aad =
                        format!("pending_delayed_grabs:download_url_enc:{}", row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, &row.download_url_enc, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: pending_delayed_grabs::ActiveModel = row.into();
                    am.download_url_enc = Set(reenc);
                    am.update(tx).await?;
                    summary.pending_delayed_grabs += 1;
                }
            }

            // 5. media_servers (api_token_enc)
            for row in media_servers::Entity::find().all(tx).await? {
                if let Some(ref ct) = row.api_token_enc
                    && !ct.is_empty()
                {
                    let aad = format!("media_servers:{}:api_token", row.id).into_bytes();
                    let plain = decrypt_any_aad(
                        &reader_key,
                        ct,
                        &aad,
                        &[b"marquee:media_server:api_token"],
                    )?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: media_servers::ActiveModel = row.into();
                    am.api_token_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.media_servers += 1;
                }
            }

            // 6. notification_channels (secret_config_enc + enc:-prefixed config_json.url)
            for row in notification_channels::Entity::find().all(tx).await? {
                let row_id = row.id;
                let mut changed = false;
                let mut am: notification_channels::ActiveModel = row.clone().into();
                if let Some(ref ct) = row.secret_config_enc
                    && !ct.is_empty()
                {
                    let aad = format!("notification_channels:{row_id}:secret_config").into_bytes();
                    let plain = decrypt_any_aad(
                        &reader_key,
                        ct,
                        &aad,
                        &[b"marquee:notification_channel:secret_config"],
                    )?;
                    am.secret_config_enc =
                        Set(Some(new_key.encrypt_with_aad(plain.expose_secret(), &aad)?));
                    changed = true;
                }
                if let Ok(mut cfg) = serde_json::from_str::<
                    marquee_integrations::notifications::ChannelPublicConfig,
                >(&row.config_json)
                    && let Some(ref u) = cfg.url
                    && let Some(ct) = u.strip_prefix("enc:")
                {
                    let aad = format!("notification_channels:{row_id}:config_url").into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    cfg.url = Some(format!(
                        "enc:{}",
                        new_key.encrypt_with_aad(plain.expose_secret(), &aad)?
                    ));
                    am.config_json = Set(serde_json::to_string(&cfg).map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed re-serializing notification config: {e}"
                        ))
                    })?);
                    changed = true;
                }
                if changed {
                    am.update(tx).await?;
                    summary.notification_channels += 1;
                }
            }

            // 7. user_identities (access_token_enc)
            for row in user_identities::Entity::find().all(tx).await? {
                if let Some(ref ct) = row.access_token_enc
                    && !ct.is_empty()
                {
                    let aad = format!("user_identities:{}:access_token", row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: user_identities::ActiveModel = row.into();
                    am.access_token_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.user_identities += 1;
                }
            }

            // 8. user_watchlist_links (api_key_enc)
            for row in user_watchlist_links::Entity::find().all(tx).await? {
                if !row.api_key_enc.is_empty() {
                    let aad = if row.provider == "trakt" {
                        format!("user_watchlist_links:{}:trakt:oauth_token", row.user_id)
                            .into_bytes()
                    } else {
                        format!(
                            "user_watchlist_links:{}:{}:api_key",
                            row.user_id, row.provider
                        )
                        .into_bytes()
                    };
                    let legacy = format!("user_identity:{}:{}", row.user_id, row.provider);
                    let plain =
                        decrypt_any_aad(&reader_key, &row.api_key_enc, &aad, &[legacy.as_bytes()])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: user_watchlist_links::ActiveModel = row.into();
                    am.api_key_enc = Set(reenc);
                    am.update(tx).await?;
                    summary.user_watchlist_links += 1;
                }
            }

            // 9. user_invites (code_enc)
            for row in user_invites::Entity::find().all(tx).await? {
                if let Some(ref ct) = row.code_enc
                    && !ct.is_empty()
                {
                    let aad = format!("user_invites:{}:code", row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: user_invites::ActiveModel = row.into();
                    am.code_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.user_invites += 1;
                }
            }

            // 10. import_lists (secret_enc)
            for row in import_lists::Entity::find().all(tx).await? {
                if let Some(ref ct) = row.secret_enc
                    && !ct.is_empty()
                {
                    let aad = format!("import_list:{}:secret", row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: import_lists::ActiveModel = row.into();
                    am.secret_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.import_lists += 1;
                }
            }

            // 11. user_calendar_tokens (token_enc)
            for row in user_calendar_tokens::Entity::find().all(tx).await? {
                if !row.token_enc.is_empty() {
                    let aad = format!("user_calendar_tokens:{}", row.user_id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, &row.token_enc, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: user_calendar_tokens::ActiveModel = row.into();
                    am.token_enc = Set(reenc);
                    am.update(tx).await?;
                    summary.user_calendar_tokens += 1;
                }
            }

            Ok::<KeyRotationSummary, CoreError>(summary)
        })
    })
    .await
}

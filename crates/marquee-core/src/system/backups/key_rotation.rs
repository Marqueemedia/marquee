//! Offline atomic database secret-key rotation (`marquee rotate-key`).
//!
//! Owns [`KeyRotationSummary`] and [`rotate_database_secret_key`], re-encrypting every
//! ChaCha20-Poly1305 ciphertext column across all 15 encrypted tables in a single write transaction.
//! Does *not* own JSON config backups (`backups/archive.rs`) or key-file loading (`crypto.rs`).
//! Invariants: serializes concurrent writers on PostgreSQL via dedicated advisory lock +
//! `FOR UPDATE` row locks ordered deterministically by primary key; reuses canonical AAD constants.

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};

use marquee_db::entities::{
    activity_monitors, download_clients, import_lists, indexers, media_servers,
    notification_channels, pending_delayed_grabs, settings, subtitle_providers,
    user_calendar_tokens, user_identities, user_invites, user_live_activities, user_push_devices,
    user_watchlist_links,
};
use marquee_db::{DbPools, PgLockExt, acquire_tx_advisory_lock_key};

use crate::acquisition::{
    aad_download_client, aad_indexer, aad_indexer_additional_params, aad_indexer_base_url,
    aad_pending_grab,
};
use crate::error::CoreError;
use crate::external_auth::discovery::{
    LEGACY_PLEX_DISCOVERY_TOKEN_AAD, PLEX_DISCOVERY_TOKEN_SETTING_KEY,
};
use crate::activity_monitors::aad_activity_monitor_token;
use crate::media_servers::MEDIA_SERVER_TOKEN_AAD;
use crate::notifications::NOTIFICATION_SECRET_AAD;

/// Deterministic 64-bit PostgreSQL transaction advisory lock key (`"MQ_KEYRO"`) serializing
/// secret-key rotation against concurrent rotation runs.
const PG_KEY_ROTATION_LOCK_KEY: i64 = 0x4d51_5f4b_4559_524f;

/// Summary of rows re-encrypted by [`rotate_database_secret_key`].
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct KeyRotationSummary {
    pub settings: usize,
    pub indexers: usize,
    pub download_clients: usize,
    pub pending_delayed_grabs: usize,
    pub media_servers: usize,
    pub activity_monitors: usize,
    pub notification_channels: usize,
    pub user_identities: usize,
    pub user_watchlist_links: usize,
    pub user_invites: usize,
    pub import_lists: usize,
    pub user_calendar_tokens: usize,
    pub subtitle_providers: usize,
    pub user_push_devices: usize,
    pub user_live_activities: usize,
}

impl KeyRotationSummary {
    pub fn total(&self) -> usize {
        self.settings
            + self.indexers
            + self.download_clients
            + self.pending_delayed_grabs
            + self.media_servers
            + self.activity_monitors
            + self.notification_channels
            + self.user_identities
            + self.user_watchlist_links
            + self.user_invites
            + self.import_lists
            + self.user_calendar_tokens
            + self.subtitle_providers
            + self.user_push_devices
            + self.user_live_activities
    }
}

fn decrypt_any_aad(
    reader_key: &crate::crypto::SecretKey,
    ciphertext: &str,
    primary_aad: &[u8],
    fallback_aads: &[&[u8]],
) -> Result<secrecy::SecretString, CoreError> {
    match reader_key.decrypt_with_aad(ciphertext, primary_aad) {
        Ok(plain) => Ok(plain),
        Err(primary_err) => {
            for aad in fallback_aads {
                if let Ok(plain) = reader_key.decrypt_with_aad(ciphertext, aad) {
                    return Ok(plain);
                }
            }
            Err(CoreError::from(primary_err))
        }
    }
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
            acquire_tx_advisory_lock_key(tx, PG_KEY_ROTATION_LOCK_KEY).await?;
            let mut summary = KeyRotationSummary::default();

            // 1. settings (encrypted = true)
            let enc_settings = settings::Entity::find()
                .filter(settings::Column::Encrypted.eq(true))
                .order_by_asc(settings::Column::Key)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in enc_settings {
                let aad = format!("setting:{}", row.key).into_bytes();
                let mut fallbacks: Vec<&[u8]> = vec![b""];
                if row.key == PLEX_DISCOVERY_TOKEN_SETTING_KEY {
                    fallbacks.push(LEGACY_PLEX_DISCOVERY_TOKEN_AAD);
                }
                let plain = decrypt_any_aad(&reader_key, &row.value_text, &aad, &fallbacks)?;
                let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                let mut am: settings::ActiveModel = row.into();
                am.value_text = Set(reenc);
                am.update(tx).await?;
                summary.settings += 1;
            }

            // 2. indexers (api_key_enc, plus enc:-prefixed base_url and additional_params)
            let idx_rows = indexers::Entity::find()
                .order_by_asc(indexers::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in idx_rows {
                let row_id = row.id;
                let mut changed = false;
                let mut am: indexers::ActiveModel = row.clone().into();
                if let Some(ref ct) = row.api_key_enc
                    && !ct.trim().is_empty()
                {
                    let aad = aad_indexer(row_id);
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    am.api_key_enc =
                        Set(Some(new_key.encrypt_with_aad(plain.expose_secret(), &aad)?));
                    changed = true;
                }
                if let Some(ct) = row.base_url.strip_prefix("enc:") {
                    let aad = aad_indexer_base_url(row_id);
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
                    let aad = aad_indexer_additional_params(row_id);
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
            let dc_rows = download_clients::Entity::find()
                .filter(download_clients::Column::SecretEnc.is_not_null())
                .order_by_asc(download_clients::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in dc_rows {
                if let Some(ref ct) = row.secret_enc
                    && !ct.trim().is_empty()
                {
                    let aad = aad_download_client(row.id);
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: download_clients::ActiveModel = row.into();
                    am.secret_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.download_clients += 1;
                }
            }

            // 4. pending_delayed_grabs (download_url_enc)
            let pdg_rows = pending_delayed_grabs::Entity::find()
                .order_by_asc(pending_delayed_grabs::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in pdg_rows {
                if !row.download_url_enc.trim().is_empty() {
                    let aad = aad_pending_grab(row.id);
                    let plain = decrypt_any_aad(&reader_key, &row.download_url_enc, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: pending_delayed_grabs::ActiveModel = row.into();
                    am.download_url_enc = Set(reenc);
                    am.update(tx).await?;
                    summary.pending_delayed_grabs += 1;
                }
            }

            // 5. media_servers (api_token_enc) — reuse canonical legacy AAD constant!
            let ms_rows = media_servers::Entity::find()
                .filter(media_servers::Column::ApiTokenEnc.is_not_null())
                .order_by_asc(media_servers::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in ms_rows {
                if let Some(ref ct) = row.api_token_enc
                    && !ct.trim().is_empty()
                {
                    let aad = format!("media_servers:{}:api_token", row.id).into_bytes();
                    let plain =
                        decrypt_any_aad(&reader_key, ct, &aad, &[MEDIA_SERVER_TOKEN_AAD])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: media_servers::ActiveModel = row.into();
                    am.api_token_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.media_servers += 1;
                }
            }

            // 5b. activity_monitors (api_token_enc)
            let am_rows = activity_monitors::Entity::find()
                .order_by_asc(activity_monitors::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in am_rows {
                if !row.api_token_enc.trim().is_empty() {
                    let aad = aad_activity_monitor_token(row.id);
                    let plain = decrypt_any_aad(&reader_key, &row.api_token_enc, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: activity_monitors::ActiveModel = row.into();
                    am.api_token_enc = Set(reenc);
                    am.update(tx).await?;
                    summary.activity_monitors += 1;
                }
            }

            // 6. notification_channels (secret_config_enc + enc:-prefixed config_json.url)
            let nc_rows = notification_channels::Entity::find()
                .order_by_asc(notification_channels::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in nc_rows {
                let row_id = row.id;
                let mut changed = false;
                let mut am: notification_channels::ActiveModel = row.clone().into();
                if let Some(ref ct) = row.secret_config_enc
                    && !ct.trim().is_empty()
                {
                    let aad = format!("notification_channels:{row_id}:secret_config").into_bytes();
                    let plain =
                        decrypt_any_aad(&reader_key, ct, &aad, &[NOTIFICATION_SECRET_AAD])?;
                    am.secret_config_enc =
                        Set(Some(new_key.encrypt_with_aad(plain.expose_secret(), &aad)?));
                    changed = true;
                }
                match serde_json::from_str::<
                    marquee_integrations::notifications::ChannelPublicConfig,
                >(&row.config_json)
                {
                    Ok(mut cfg) => {
                        if let Some(ref u) = cfg.url
                            && let Some(ct) = u.strip_prefix("enc:")
                        {
                            let aad =
                                format!("notification_channels:{row_id}:config_url").into_bytes();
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
                    }
                    Err(err) if row.config_json.contains("enc:") => {
                        return Err(CoreError::Internal(anyhow::anyhow!(
                            "Notification channel {row_id} contains 'enc:' ciphertext in unparseable config_json; aborting key rotation: {err}"
                        )));
                    }
                    Err(_) => {}
                }
                if changed {
                    am.update(tx).await?;
                    summary.notification_channels += 1;
                }
            }

            // 7. user_identities (access_token_enc)
            let ui_rows = user_identities::Entity::find()
                .filter(user_identities::Column::AccessTokenEnc.is_not_null())
                .order_by_asc(user_identities::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in ui_rows {
                if let Some(ref ct) = row.access_token_enc
                    && !ct.trim().is_empty()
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
            let wl_rows = user_watchlist_links::Entity::find()
                .order_by_asc(user_watchlist_links::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in wl_rows {
                if !row.api_key_enc.trim().is_empty() {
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
            let inv_rows = user_invites::Entity::find()
                .filter(user_invites::Column::CodeEnc.is_not_null())
                .order_by_asc(user_invites::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in inv_rows {
                if let Some(ref ct) = row.code_enc
                    && !ct.trim().is_empty()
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
            let il_rows = import_lists::Entity::find()
                .filter(import_lists::Column::SecretEnc.is_not_null())
                .order_by_asc(import_lists::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in il_rows {
                if let Some(ref ct) = row.secret_enc
                    && !ct.trim().is_empty()
                {
                    let aad = crate::import_lists::import_list_secret_aad(row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: import_lists::ActiveModel = row.into();
                    am.secret_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.import_lists += 1;
                }
            }

            // 11. user_calendar_tokens (token_enc)
            let cal_rows = user_calendar_tokens::Entity::find()
                .order_by_asc(user_calendar_tokens::Column::UserId)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in cal_rows {
                if !row.token_enc.trim().is_empty() {
                    let aad = format!("user_calendar_tokens:{}", row.user_id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, &row.token_enc, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: user_calendar_tokens::ActiveModel = row.into();
                    am.token_enc = Set(reenc);
                    am.update(tx).await?;
                    summary.user_calendar_tokens += 1;
                }
            }

            // 12. subtitle_providers (secret_enc)
            let sp_rows = subtitle_providers::Entity::find()
                .order_by_asc(subtitle_providers::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in sp_rows {
                if let Some(ref ct) = row.secret_enc
                    && !ct.trim().is_empty()
                {
                    let aad = crate::subtitles::aad_subtitle_provider(row.id);
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: subtitle_providers::ActiveModel = row.into();
                    am.secret_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.subtitle_providers += 1;
                }
            }

            // 13. user_push_devices (endpoint_or_token_enc, e2e_auth_secret_enc)
            let pd_rows = user_push_devices::Entity::find()
                .order_by_asc(user_push_devices::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in pd_rows {
                let aad = crate::mobile_push::aad_mobile_push_device(row.id);
                let mut changed = false;
                let mut am: user_push_devices::ActiveModel = row.clone().into();
                if let Some(ref ct) = row.endpoint_or_token_enc
                    && !ct.trim().is_empty()
                {
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    am.endpoint_or_token_enc =
                        Set(Some(new_key.encrypt_with_aad(plain.expose_secret(), &aad)?));
                    changed = true;
                }
                if let Some(ref ct) = row.e2e_auth_secret_enc
                    && !ct.trim().is_empty()
                {
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    am.e2e_auth_secret_enc =
                        Set(Some(new_key.encrypt_with_aad(plain.expose_secret(), &aad)?));
                    changed = true;
                }
                if changed {
                    am.update(tx).await?;
                    summary.user_push_devices += 1;
                }
            }

            // 14. user_live_activities (push_token_enc)
            let la_rows = user_live_activities::Entity::find()
                .order_by_asc(user_live_activities::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in la_rows {
                if !row.push_token_enc.trim().is_empty() {
                    let aad = crate::mobile_push::aad_mobile_live_activity(row.id);
                    let plain = decrypt_any_aad(&reader_key, &row.push_token_enc, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: user_live_activities::ActiveModel = row.into();
                    am.push_token_enc = Set(reenc);
                    am.update(tx).await?;
                    summary.user_live_activities += 1;
                }
            }

            Ok::<KeyRotationSummary, CoreError>(summary)
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use tempfile::TempDir;

    use super::*;
    use crate::crypto::{SecretKey, SecretKeySource};

    #[tokio::test]
    async fn rotate_key_handles_legacy_media_server_aad_and_aborts_on_malformed_enc_config_json() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("rotate_legacy.sqlite");
        let url = marquee_db::pools::sqlite_url_for_path(&db_path);
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let old_key = SecretKey::from_bytes([0x33; 32], SecretKeySource::EnvVar);
        let new_key = SecretKey::from_bytes([0x44; 32], SecretKeySource::EnvVar);
        let now = Utc::now().fixed_offset();

        let ms_id = pools
            .write_tx(|tx| {
                let legacy_ct = old_key
                    .encrypt_with_aad("legacy-plex-token", MEDIA_SERVER_TOKEN_AAD)
                    .unwrap();
                Box::pin(async move {
                    let m = media_servers::ActiveModel {
                        name: Set("Legacy Plex".to_string()),
                        server_type: Set("plex".to_string()),
                        base_url: Set("http://127.0.0.1:32400".to_string()),
                        api_token_enc: Set(Some(legacy_ct)),
                        enabled: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<i64, CoreError>(m.id)
                })
            })
            .await
            .unwrap();

        let am_id = pools
            .write_tx(|tx| {
                let ct = old_key
                    .encrypt_with_aad("tracearr-secret", &aad_activity_monitor_token(1))
                    .unwrap();
                Box::pin(async move {
                    let m = activity_monitors::ActiveModel {
                        name: Set("Legacy Tracearr".to_string()),
                        monitor_type: Set("tracearr".to_string()),
                        base_url: Set("http://127.0.0.1:3000".to_string()),
                        api_token_enc: Set(ct),
                        allow_insecure_tls: Set(false),
                        enabled: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<i64, CoreError>(m.id)
                })
            })
            .await
            .unwrap();
        // Re-encrypt using the actual inserted row id AAD in case id != 1.
        pools
            .write_tx(|tx| {
                let ct = old_key
                    .encrypt_with_aad("tracearr-secret", &aad_activity_monitor_token(am_id))
                    .unwrap();
                Box::pin(async move {
                    let row = activity_monitors::Entity::find_by_id(am_id)
                        .one(tx)
                        .await?
                        .unwrap();
                    let mut am: activity_monitors::ActiveModel = row.into();
                    am.api_token_enc = Set(ct);
                    am.update(tx).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
            .unwrap();

        let summary = rotate_database_secret_key(&pools, &old_key, &new_key)
            .await
            .unwrap();
        assert_eq!(summary.media_servers, 1);
        assert_eq!(summary.activity_monitors, 1);
        let am_row = activity_monitors::Entity::find_by_id(am_id)
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            new_key
                .decrypt_with_aad(&am_row.api_token_enc, &aad_activity_monitor_token(am_id))
                .unwrap()
                .expose_secret(),
            "tracearr-secret"
        );
        let row = media_servers::Entity::find_by_id(ms_id)
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        let new_aad = format!("media_servers:{ms_id}:api_token").into_bytes();
        assert_eq!(
            new_key
                .decrypt_with_aad(row.api_token_enc.as_deref().unwrap(), &new_aad)
                .unwrap()
                .expose_secret(),
            "legacy-plex-token"
        );

        // Insert malformed notification config_json containing "enc:" -> rotation must abort.
        pools
            .write_tx(|tx| {
                Box::pin(async move {
                    notification_channels::ActiveModel {
                        name: Set("Broken Webhook".to_string()),
                        channel_type: Set("webhook".to_string()),
                        config_json: Set("{not-json-enc:v2:abc".to_string()),
                        enabled: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
            .unwrap();
        assert!(rotate_database_secret_key(&pools, &new_key, &old_key).await.is_err());

        pools.close_gracefully().await;
    }
}

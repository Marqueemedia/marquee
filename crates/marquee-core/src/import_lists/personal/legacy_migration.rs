//! One-time migration copying legacy `user_watchlist_links` (`mdblist`, `trakt`) into
//! personal `import_lists` rows.
//!
//! Owns `ImportListService::migrate_legacy_watchlist_links_if_needed`. Does *not* own active
//! personal list CRUD (`personal::mod`).
//! Invariant: updates `import_lists.settings.legacy_watchlist_migrated` inside an advisory-locked
//! `write_tx` so concurrent settings writes are never clobbered.

use std::str::FromStr;

use chrono::Utc;
use marquee_db::acquire_tx_advisory_locks;
use marquee_db::entities::{import_lists, user_watchlist_links};
use marquee_domain::{ImportListAction, ImportListMediaFilter, ImportListProviderType};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};
use secrecy::ExposeSecret;
use secrecy::zeroize::Zeroizing;

use super::{PERSONAL_MAX_ITEMS_PER_SYNC, PERSONAL_MIN_SYNC_INTERVAL_MINUTES};
use crate::error::CoreError;
use crate::import_lists::ImportListService;
use crate::import_lists::settings::{CONFIG_KEY_IMPORT_LISTS_SETTINGS, ImportListsSettings};
use crate::import_lists::validation::import_list_secret_aad;

impl ImportListService {
    /// One-time migration copying existing `user_watchlist_links` (`mdblist`, `trakt`) into
    /// personal `import_lists` rows so existing users keep their connections inside **My Lists**.
    pub async fn migrate_legacy_watchlist_links_if_needed(&self) -> Result<usize, CoreError> {
        let settings = self.get_settings().await?;
        if settings.legacy_watchlist_migrated {
            return Ok(0);
        }

        let links = user_watchlist_links::Entity::find()
            .all(self.db.read().conn())
            .await?;
        let mut migrated = 0usize;
        let now = Utc::now().fixed_offset();

        for link in links {
            let Ok(provider) = ImportListProviderType::from_str(&link.provider) else {
                continue;
            };
            if !matches!(
                provider,
                ImportListProviderType::Trakt | ImportListProviderType::MdbList
            ) {
                continue;
            }
            if link.api_key_enc.trim().is_empty() {
                continue;
            }
            let primary_aad = if link.provider == "trakt" {
                format!("user_watchlist_links:{}:trakt:oauth_token", link.user_id)
            } else {
                format!(
                    "user_watchlist_links:{}:{}:api_key",
                    link.user_id, link.provider
                )
            };
            let legacy_aad = format!("user_identity:{}:{}", link.user_id, link.provider);
            let decrypted = self
                .secret_key
                .decrypt_with_aad(&link.api_key_enc, primary_aad.as_bytes())
                .or_else(|_| {
                    self.secret_key
                        .decrypt_with_aad(&link.api_key_enc, legacy_aad.as_bytes())
                });
            let Ok(secret_plain) = decrypted else {
                tracing::warn!(
                    user_id = %link.user_id,
                    provider = %link.provider,
                    "Skipped migrating legacy watchlist link because secret decryption failed"
                );
                continue;
            };

            let (name, config_json) = match provider {
                ImportListProviderType::Trakt => (
                    "My Trakt Watchlist".to_string(),
                    serde_json::json!({
                        "list_kind": "user",
                        "user_feed": "watchlist",
                        "media_scope": "all",
                        "limit": 100
                    })
                    .to_string(),
                ),
                ImportListProviderType::MdbList => (
                    "My MDBList Watchlist".to_string(),
                    serde_json::json!({ "limit": 100 }).to_string(),
                ),
                _ => continue,
            };

            let action = if link.auto_request_enabled {
                ImportListAction::CreateRequest
            } else {
                ImportListAction::BrowseOnly
            };
            let user_id_str = link.user_id.clone();
            let secret_key = self.secret_key.clone();
            let plain_val = Zeroizing::new(secret_plain.expose_secret().to_string());

            let created = self
                .db
                .write_tx(|tx| {
                    let uid = user_id_str.clone();
                    let name = name.clone();
                    let config_json = config_json.clone();
                    let plain_val = plain_val.clone();
                    let secret_key = secret_key.clone();
                    Box::pin(async move {
                        let exists = import_lists::Entity::find()
                            .filter(import_lists::Column::OwnerUserId.eq(&uid))
                            .filter(import_lists::Column::Provider.eq(provider.as_str()))
                            .count(tx)
                            .await?
                            > 0;
                        if exists {
                            user_watchlist_links::Entity::delete_by_id(link.id)
                                .exec(tx)
                                .await?;
                            return Ok::<bool, CoreError>(false);
                        }
                        let inserted = import_lists::ActiveModel {
                            name: Set(name),
                            provider: Set(provider.as_str().to_string()),
                            enabled: Set(true),
                            action: Set(action.as_str().to_string()),
                            media_filter: Set(ImportListMediaFilter::All.as_str().to_string()),
                            config_json: Set(config_json),
                            secret_enc: Set(None),
                            show_on_discover: Set(true),
                            discover_sort_order: Set(100),
                            owner_user_id: Set(Some(uid.clone())),
                            shared_with_users: Set(false),
                            sync_level: Set("disabled".to_string()),
                            target_library_id: Set(None),
                            quality_profile_id: Set(None),
                            root_folder_id: Set(None),
                            monitored: Set(false),
                            search_on_add: Set(false),
                            min_rating: Set(None),
                            min_year: Set(None),
                            max_items_per_sync: Set(PERSONAL_MAX_ITEMS_PER_SYNC),
                            sync_interval_minutes: Set(PERSONAL_MIN_SYNC_INTERVAL_MINUTES),
                            request_user_id: Set(if action == ImportListAction::CreateRequest {
                                Some(uid)
                            } else {
                                None
                            }),
                            last_synced_at: Set(link.last_synced_at),
                            last_sync_status: Set(None),
                            last_sync_error: Set(None),
                            last_item_count: Set(0),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        let aad = import_list_secret_aad(inserted.id);
                        let enc = secret_key
                            .encrypt_with_aad(&plain_val, aad.as_bytes())
                            .map_err(|e| {
                                CoreError::Internal(anyhow::anyhow!("Encrypt secret failed: {e}"))
                            })?;
                        let mut up: import_lists::ActiveModel = inserted.into();
                        up.secret_enc = Set(Some(enc));
                        up.update(tx).await?;
                        user_watchlist_links::Entity::delete_by_id(link.id)
                            .exec(tx)
                            .await?;
                        Ok::<bool, CoreError>(true)
                    })
                })
                .await?;
            if created {
                migrated += 1;
            }
        }

        let store = self.config_store();
        self.db
            .write_tx(|tx| {
                let store = store.clone();
                Box::pin(async move {
                    acquire_tx_advisory_locks(tx, &["setting:import_lists.settings"]).await?;
                    let mut live: ImportListsSettings = store
                        .get_json_tx::<ImportListsSettings>(tx, CONFIG_KEY_IMPORT_LISTS_SETTINGS)
                        .await?
                        .unwrap_or_default();
                    live.legacy_watchlist_migrated = true;
                    store
                        .set_json_in_tx(tx, CONFIG_KEY_IMPORT_LISTS_SETTINGS, &live, 1)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        store.invalidate_key(CONFIG_KEY_IMPORT_LISTS_SETTINGS).await;
        Ok(migrated)
    }
}

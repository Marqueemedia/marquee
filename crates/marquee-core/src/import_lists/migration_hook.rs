//! Core-to-Sidecar migration hook implementation on `ImportListService`.
//!
//! Owns `ImportListMigrationHook` for `ImportListService`, enabling Core `arr_migration` to
//! inspect global import-list signatures (`ReadDb`) and commit migrated lists without importing
//! `import_lists` entities. Does *not* own `*arr` field mapping (`marquee-integrations::arr_import`).
//! Invariants: encrypts optional secrets strictly with `import_list_secret_aad(id)`, only touches
//! global lists (`owner_user_id IS NULL`), and never logs plaintext tokens.

use std::collections::{BTreeSet, HashMap};

use async_trait::async_trait;
use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::ExposeSecret;

use marquee_db::entities::{import_list_tags, import_lists, libraries, quality_profiles, root_folders, tags};

use crate::error::CoreError;
use crate::hooks::{
    ImportListMigrationHook, MigratedConflictMode, MigratedImportListInput,
    MigratedImportListOutcome, MigratedImportListStatus,
};

use super::ImportListService;
use super::validation::import_list_secret_aad;

const MAX_IMPORT_LIST_NAME_CHARS: usize = 128;

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        raw.to_string()
    } else {
        raw.chars().take(max_chars).collect()
    }
}

fn prefixed_name(base: &str, prefix: &str, max_chars: usize) -> String {
    let avail = max_chars.saturating_sub(prefix.chars().count());
    format!("{prefix}{}", truncate_chars(base, avail))
}

fn unique_prefixed_name(
    base: &str,
    prefix: &str,
    existing: &mut BTreeSet<String>,
    max_chars: usize,
) -> String {
    let candidate = prefixed_name(base, prefix, max_chars);
    if existing.insert(candidate.to_ascii_lowercase()) {
        return candidate;
    }
    for n in 2..=9999 {
        let suffix = format!(" ({n})");
        let avail = max_chars.saturating_sub(prefix.chars().count() + suffix.chars().count());
        let numbered = format!("{prefix}{}{suffix}", truncate_chars(base, avail));
        if existing.insert(numbered.to_ascii_lowercase()) {
            return numbered;
        }
    }
    let suffix = format!(" ({})", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let avail = max_chars.saturating_sub(prefix.chars().count() + suffix.chars().count());
    format!("{prefix}{}{suffix}", truncate_chars(base, avail))
}

#[async_trait]
impl ImportListMigrationHook for ImportListService {
    async fn existing_global_list_signatures(
        &self,
    ) -> Result<HashMap<String, (String, String)>, CoreError> {
        let rows = import_lists::Entity::find()
            .filter(import_lists::Column::OwnerUserId.is_null())
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.name.to_ascii_lowercase(), (r.provider, r.config_json)))
            .collect())
    }

    async fn commit_migrated_import_list(
        &self,
        input: MigratedImportListInput,
    ) -> Result<MigratedImportListOutcome, CoreError> {
        let base_name = truncate_chars(input.name.trim(), MAX_IMPORT_LIST_NAME_CHARS);
        if base_name.is_empty() {
            return Ok(MigratedImportListOutcome {
                status: MigratedImportListStatus::Skipped,
                local_id: None,
                final_name: String::new(),
            });
        }
        let config_json = serde_json::to_string(&input.config_json).map_err(|e| {
            CoreError::validation(format!("Invalid import list config JSON: {e}"), Some("config"))
        })?;
        let provider_str = input.provider.as_str().to_string();
        let secret_plain = input
            .secret
            .as_ref()
            .map(|s| s.expose_secret().trim().to_string())
            .filter(|s| !s.is_empty());
        let secret_key = self.secret_key.clone();
        let media_filter = input.media_filter.clone();
        let source_prefix = input.source_prefix.clone();
        let conflict_mode = input.conflict_mode;
        let requested_tag_ids: BTreeSet<i64> =
            input.tag_ids.into_iter().map(|t| t.as_i64()).collect();

        self.db
            .write_tx_retry(|tx| {
                let base_name = base_name.clone();
                let source_prefix = source_prefix.clone();
                let provider_str = provider_str.clone();
                let config_json = config_json.clone();
                let secret_plain = secret_plain.clone();
                let secret_key = secret_key.clone();
                let media_filter = media_filter.clone();
                let requested_tag_ids = requested_tag_ids.clone();
                Box::pin(async move {
                    let rows = import_lists::Entity::find()
                        .filter(import_lists::Column::OwnerUserId.is_null())
                        .all(tx)
                        .await?;
                    let mut by_name: HashMap<String, (i64, String, String, String)> = HashMap::new();
                    let mut used_names = BTreeSet::new();
                    for r in rows {
                        let key = r.name.to_ascii_lowercase();
                        used_names.insert(key.clone());
                        by_name.insert(key, (r.id, r.name, r.provider, r.config_json));
                    }

                    let key = base_name.to_ascii_lowercase();
                    let (final_name, status) = match by_name.get(&key) {
                        None => (base_name.clone(), MigratedImportListStatus::Created),
                        Some((id, existing_name, prov, cfg)) => match conflict_mode {
                            MigratedConflictMode::ReuseIdentical
                                if prov == &provider_str && cfg == &config_json =>
                            {
                                return Ok::<_, CoreError>(MigratedImportListOutcome {
                                    status: MigratedImportListStatus::Reused,
                                    local_id: Some(*id),
                                    final_name: existing_name.clone(),
                                });
                            }
                            MigratedConflictMode::ReuseIdentical => {
                                let pref = prefixed_name(
                                    &base_name,
                                    &source_prefix,
                                    MAX_IMPORT_LIST_NAME_CHARS,
                                );
                                let pref_key = pref.to_ascii_lowercase();
                                if let Some((pid, pname, pprov, pcfg)) = by_name.get(&pref_key)
                                    && pprov == &provider_str
                                    && pcfg == &config_json
                                {
                                    return Ok::<_, CoreError>(MigratedImportListOutcome {
                                        status: MigratedImportListStatus::Reused,
                                        local_id: Some(*pid),
                                        final_name: pname.clone(),
                                    });
                                }
                                (
                                    unique_prefixed_name(
                                        &base_name,
                                        &source_prefix,
                                        &mut used_names,
                                        MAX_IMPORT_LIST_NAME_CHARS,
                                    ),
                                    MigratedImportListStatus::Renamed,
                                )
                            }
                            MigratedConflictMode::PrefixWithSource => (
                                unique_prefixed_name(
                                    &base_name,
                                    &source_prefix,
                                    &mut used_names,
                                    MAX_IMPORT_LIST_NAME_CHARS,
                                ),
                                MigratedImportListStatus::Renamed,
                            ),
                            MigratedConflictMode::Skip => {
                                return Ok::<_, CoreError>(MigratedImportListOutcome {
                                    status: MigratedImportListStatus::Skipped,
                                    local_id: None,
                                    final_name: existing_name.clone(),
                                });
                            }
                        },
                    };

                    let target_library_id = match input.target_library_id {
                        Some(id)
                            if libraries::Entity::find_by_id(id.as_i64())
                                .one(tx)
                                .await?
                                .is_some() =>
                        {
                            Some(id.as_i64())
                        }
                        _ => None,
                    };
                    let quality_profile_id = match input.quality_profile_id {
                        Some(id)
                            if quality_profiles::Entity::find_by_id(id.as_i64())
                                .one(tx)
                                .await?
                                .is_some() =>
                        {
                            Some(id.as_i64())
                        }
                        _ => None,
                    };
                    let root_folder_id = match input.root_folder_id {
                        Some(id)
                            if root_folders::Entity::find_by_id(id.as_i64())
                                .one(tx)
                                .await?
                                .is_some() =>
                        {
                            Some(id.as_i64())
                        }
                        _ => None,
                    };

                    let now = Utc::now().fixed_offset();
                    let inserted = import_lists::ActiveModel {
                        name: Set(final_name.clone()),
                        provider: Set(provider_str),
                        enabled: Set(input.enabled),
                        action: Set("add_to_library".to_string()),
                        media_filter: Set(media_filter),
                        config_json: Set(config_json),
                        secret_enc: Set(None),
                        show_on_discover: Set(false),
                        discover_sort_order: Set(0),
                        target_library_id: Set(target_library_id),
                        quality_profile_id: Set(quality_profile_id),
                        root_folder_id: Set(root_folder_id),
                        monitored: Set(input.monitored),
                        search_on_add: Set(input.search_on_add),
                        min_rating: Set(None),
                        min_year: Set(None),
                        max_items_per_sync: Set(50),
                        sync_interval_minutes: Set(360),
                        request_user_id: Set(None),
                        owner_user_id: Set(None),
                        shared_with_users: Set(false),
                        sync_level: Set("disabled".to_string()),
                        last_synced_at: Set(None),
                        last_sync_status: Set(None),
                        last_sync_error: Set(None),
                        last_item_count: Set(0),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    if let Some(plain) = secret_plain {
                        let aad = import_list_secret_aad(inserted.id);
                        let enc = secret_key
                            .encrypt_with_aad(&plain, aad.as_bytes())
                            .map_err(|e| {
                                CoreError::Internal(anyhow::anyhow!(
                                    "Encrypt migrated import list secret failed: {e}"
                                ))
                            })?;
                        let mut up: import_lists::ActiveModel = inserted.clone().into();
                        up.secret_enc = Set(Some(enc));
                        up.update(tx).await?;
                    }

                    if !requested_tag_ids.is_empty() {
                        let valid_tags: BTreeSet<i64> = tags::Entity::find()
                            .filter(tags::Column::Id.is_in(requested_tag_ids.iter().copied()))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|t| t.id)
                            .collect();
                        for tid in valid_tags {
                            import_list_tags::ActiveModel {
                                import_list_id: Set(inserted.id),
                                tag_id: Set(tid),
                            }
                            .insert(tx)
                            .await?;
                        }
                    }

                    Ok::<_, CoreError>(MigratedImportListOutcome {
                        status,
                        local_id: Some(inserted.id),
                        final_name,
                    })
                })
            })
            .await
    }
}

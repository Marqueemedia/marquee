//! Transactional Phase-2 DB committers for migrated infrastructure and windowed activity history.
//!
//! Owns `commit_download_clients`, `commit_indexers`, `link_release_profile_indexers`,
//! `commit_media_servers_and_notifications`, `commit_import_lists`, and `commit_history_chunked`.
//! Does *not* perform HTTP requests (`marquee-integrations::arr_import`) or import sidecar
//! `import_lists` entities directly (delegates to `ImportListMigrationHook`).
//! Invariants: encrypts every secret with its table's canonical per-row AEAD AAD, inserts
//! masked-secret entities disabled while recording `ArrCredentialNeededItem`, checks `cancel` between
//! history chunks, and never leaks plaintext credentials in warnings or reports.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set};
use secrecy::ExposeSecret;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use marquee_db::{
    DbPools,
    entities::{
        activity_history, activity_history_episodes, download_client_tags, download_clients,
        indexer_tags, indexers, media_server_tags, media_servers, notification_channel_tags,
        notification_channels, release_profiles, tags,
    },
};
use marquee_domain::{LibraryId, QualityProfileId, RootFolderId, TagId};
use marquee_integrations::arr_import::{
    ArrCoreSnapshot, ArrSourceKind, MappedArrConnectionOutcome, MappedArrDownloadClient,
    MappedArrHistoryEvent, MappedArrIndexer, MappedArrIndexerOutcome, MappedArrMediaServer,
    MappedArrNotification, map_arr_connection, map_arr_download_client, map_arr_history_record,
    map_arr_import_list, map_arr_indexer,
};

use crate::acquisition::{aad_download_client, aad_indexer, aad_indexer_additional_params};
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::hooks::{
    ImportListMigrationHook, MigratedConflictMode, MigratedImportListInput,
    MigratedImportListStatus,
};
use crate::media_servers::media_server_row_aad;
use crate::notifications::{
    decrypt_notification_public_config_for_id, encrypt_notification_secrets_for_id,
    serialize_notification_public_config_for_id,
};

use super::commit_catalog::{ResolvedRootMapping, find_mapping, parse_rfc3339_opt};
use super::commit_rules::{RuleCommitMaps, prefixed_name, unique_prefixed_name};
use super::{
    ArrConflictPolicy, ArrMigrationReport, ArrMigrationScope, ArrCredentialNeededItem, truncate_chars,
    truncate_opt,
};

const HISTORY_CHUNK_SIZE: usize = 500;

fn map_conflict_mode(policy: ArrConflictPolicy) -> MigratedConflictMode {
    match policy {
        ArrConflictPolicy::ReuseIdentical => MigratedConflictMode::ReuseIdentical,
        ArrConflictPolicy::PrefixWithSource => MigratedConflictMode::PrefixWithSource,
        ArrConflictPolicy::Skip => MigratedConflictMode::Skip,
    }
}

async fn resolve_valid_tag_ids_tx(
    tx: &DatabaseTransaction,
    src_tags: &[i32],
    tag_map: &HashMap<i32, i64>,
) -> Result<BTreeSet<i64>, CoreError> {
    let mut candidate_ids = BTreeSet::new();
    for src_tid in src_tags {
        if let Some(&local_tid) = tag_map.get(src_tid) {
            candidate_ids.insert(local_tid);
        }
    }
    if candidate_ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let existing: BTreeSet<i64> = tags::Entity::find()
        .filter(tags::Column::Id.is_in(candidate_ids.iter().copied()))
        .all(tx)
        .await?
        .into_iter()
        .map(|t| t.id)
        .collect();
    Ok(existing)
}

async fn attach_dc_tags_tx(
    tx: &DatabaseTransaction,
    dc_id: i64,
    src_tags: &[i32],
    tag_map: &HashMap<i32, i64>,
) -> Result<(), CoreError> {
    let desired = resolve_valid_tag_ids_tx(tx, src_tags, tag_map).await?;
    if desired.is_empty() {
        return Ok(());
    }
    let existing: BTreeSet<i64> = download_client_tags::Entity::find()
        .filter(download_client_tags::Column::DownloadClientId.eq(dc_id))
        .all(tx)
        .await?
        .into_iter()
        .map(|r| r.tag_id)
        .collect();
    for tid in desired {
        if !existing.contains(&tid) {
            download_client_tags::ActiveModel {
                download_client_id: Set(dc_id),
                tag_id: Set(tid),
            }
            .insert(tx)
            .await?;
        }
    }
    Ok(())
}

async fn attach_indexer_tags_tx(
    tx: &DatabaseTransaction,
    indexer_id: i64,
    src_tags: &[i32],
    tag_map: &HashMap<i32, i64>,
) -> Result<(), CoreError> {
    let desired = resolve_valid_tag_ids_tx(tx, src_tags, tag_map).await?;
    if desired.is_empty() {
        return Ok(());
    }
    let existing: BTreeSet<i64> = indexer_tags::Entity::find()
        .filter(indexer_tags::Column::IndexerId.eq(indexer_id))
        .all(tx)
        .await?
        .into_iter()
        .map(|r| r.tag_id)
        .collect();
    for tid in desired {
        if !existing.contains(&tid) {
            indexer_tags::ActiveModel {
                indexer_id: Set(indexer_id),
                tag_id: Set(tid),
            }
            .insert(tx)
            .await?;
        }
    }
    Ok(())
}

async fn attach_media_server_tags_tx(
    tx: &DatabaseTransaction,
    server_id: i64,
    src_tags: &[i32],
    tag_map: &HashMap<i32, i64>,
) -> Result<(), CoreError> {
    let desired = resolve_valid_tag_ids_tx(tx, src_tags, tag_map).await?;
    if desired.is_empty() {
        return Ok(());
    }
    let existing: BTreeSet<i64> = media_server_tags::Entity::find()
        .filter(media_server_tags::Column::MediaServerId.eq(server_id))
        .all(tx)
        .await?
        .into_iter()
        .map(|r| r.tag_id)
        .collect();
    for tid in desired {
        if !existing.contains(&tid) {
            media_server_tags::ActiveModel {
                media_server_id: Set(server_id),
                tag_id: Set(tid),
            }
            .insert(tx)
            .await?;
        }
    }
    Ok(())
}

async fn attach_notification_tags_tx(
    tx: &DatabaseTransaction,
    channel_id: i64,
    src_tags: &[i32],
    tag_map: &HashMap<i32, i64>,
) -> Result<(), CoreError> {
    let desired = resolve_valid_tag_ids_tx(tx, src_tags, tag_map).await?;
    if desired.is_empty() {
        return Ok(());
    }
    let existing: BTreeSet<i64> = notification_channel_tags::Entity::find()
        .filter(notification_channel_tags::Column::ChannelId.eq(channel_id))
        .all(tx)
        .await?
        .into_iter()
        .map(|r| r.tag_id)
        .collect();
    for tid in desired {
        if !existing.contains(&tid) {
            notification_channel_tags::ActiveModel {
                channel_id: Set(channel_id),
                tag_id: Set(tid),
            }
            .insert(tx)
            .await?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DcSig {
    client_type: String,
    protocol: String,
    base_url_low: String,
}

pub(super) async fn commit_download_clients(
    db: &DbPools,
    secret_key: &SecretKey,
    snap: &ArrCoreSnapshot,
    tag_map: &HashMap<i32, i64>,
    policy: ArrConflictPolicy,
    report: &mut ArrMigrationReport,
) -> Result<HashMap<i64, i64>, CoreError> {
    let mut mapped_items: Vec<MappedArrDownloadClient> = Vec::new();
    for c in &snap.phase2.download_clients {
        match map_arr_download_client(c, snap.source_kind) {
            Ok(m) => {
                report.warnings.extend(m.warnings.clone());
                mapped_items.push(m);
            }
            Err(reason) => {
                report.warnings.push(reason);
                report.download_clients.to_skip += 1;
            }
        }
    }
    if mapped_items.is_empty() {
        return Ok(HashMap::new());
    }

    let mapped_items = Arc::new(mapped_items);
    let secret_key = secret_key.clone();
    let tag_map = tag_map.clone();
    let kind = snap.source_kind;

    let (dc_map, created, reused, renamed, skipped, secrets_needed) = db
        .write_tx_retry(|tx| {
            let mapped_items = Arc::clone(&mapped_items);
            let secret_key = secret_key.clone();
            let tag_map = tag_map.clone();
            Box::pin(async move {
                let rows = download_clients::Entity::find().all(tx).await?;
                let mut by_name: HashMap<String, (download_clients::Model, DcSig)> = HashMap::new();
                let mut used_names = BTreeSet::new();
                for r in rows {
                    let low = r.name.to_ascii_lowercase();
                    let sig = DcSig {
                        client_type: r.client_type.clone(),
                        protocol: r.protocol.clone(),
                        base_url_low: r.base_url.trim().trim_end_matches('/').to_ascii_lowercase(),
                    };
                    used_names.insert(low.clone());
                    by_name.insert(low, (r, sig));
                }

                let now = Utc::now().fixed_offset();
                let mut dc_map = HashMap::new();
                let mut secrets_needed = Vec::new();
                let (mut created, mut reused, mut renamed, mut skipped) = (0u64, 0u64, 0u64, 0u64);

                for m in mapped_items.iter() {
                    let base_name = truncate_chars(m.name.trim(), 128);
                    let base_url = truncate_chars(m.base_url.trim(), 512);
                    if base_name.is_empty() || base_url.is_empty() {
                        skipped += 1;
                        continue;
                    }
                    let sig = DcSig {
                        client_type: m.client_type.as_str().to_string(),
                        protocol: m.protocol.clone(),
                        base_url_low: base_url.trim_end_matches('/').to_ascii_lowercase(),
                    };
                    let key = base_name.to_ascii_lowercase();

                    let reuse_target = match by_name.get(&key) {
                        Some((existing, ex_sig))
                            if policy == ArrConflictPolicy::ReuseIdentical && ex_sig == &sig =>
                        {
                            Some(existing.clone())
                        }
                        Some(_) if policy == ArrConflictPolicy::ReuseIdentical => {
                            let pref = prefixed_name(&base_name, kind, 128).to_ascii_lowercase();
                            by_name
                                .get(&pref)
                                .filter(|(_, psig)| psig == &sig)
                                .map(|(p, _)| p.clone())
                        }
                        _ => None,
                    };

                    if let Some(existing) = reuse_target {
                        let mut changed = false;
                        let mut am: download_clients::ActiveModel = existing.clone().into();
                        if existing.category_movies.trim().is_empty()
                            && !m.category_movies.trim().is_empty()
                        {
                            am.category_movies = Set(truncate_chars(m.category_movies.trim(), 64));
                            changed = true;
                        }
                        if existing.category_tv.trim().is_empty()
                            && !m.category_tv.trim().is_empty()
                        {
                            am.category_tv = Set(truncate_chars(m.category_tv.trim(), 64));
                            changed = true;
                        }
                        if existing.category_anime.trim().is_empty()
                            && !m.category_anime.trim().is_empty()
                        {
                            am.category_anime = Set(truncate_chars(m.category_anime.trim(), 64));
                            changed = true;
                        }
                        if changed {
                            am.updated_at = Set(now);
                            am.update(tx).await?;
                        }
                        attach_dc_tags_tx(tx, existing.id, &m.source_tags, &tag_map).await?;
                        dc_map.insert(m.source_id, existing.id);
                        reused += 1;
                        continue;
                    }

                    let (final_name, is_rename) = match by_name.get(&key) {
                        None => {
                            used_names.insert(key);
                            (base_name.clone(), false)
                        }
                        Some(_) => match policy {
                            ArrConflictPolicy::Skip => {
                                skipped += 1;
                                continue;
                            }
                            ArrConflictPolicy::ReuseIdentical
                            | ArrConflictPolicy::PrefixWithSource => (
                                unique_prefixed_name(&base_name, kind, &mut used_names, 128),
                                true,
                            ),
                        },
                    };

                    let options_json = serde_json::to_string(&m.options_json)
                        .unwrap_or_else(|_| "{}".to_string());
                    let mut inserted = download_clients::ActiveModel {
                        name: Set(final_name.clone()),
                        client_type: Set(m.client_type.as_str().to_string()),
                        protocol: Set(m.protocol.clone()),
                        base_url: Set(base_url),
                        username: Set(truncate_opt(m.username.clone(), 128)),
                        secret_enc: Set(None),
                        category_movies: Set(truncate_chars(m.category_movies.trim(), 64)),
                        category_tv: Set(truncate_chars(m.category_tv.trim(), 64)),
                        category_anime: Set(truncate_chars(m.category_anime.trim(), 64)),
                        priority: Set(m.priority),
                        enabled: Set(m.enabled),
                        remove_completed: Set(m.remove_completed),
                        remove_failed: Set(m.remove_failed),
                        add_paused: Set(m.add_paused),
                        ignore_tls_errors: Set(false),
                        seed_relocate_path: Set(None),
                        options_json: Set(options_json),
                        last_error: Set(None),
                        last_checked_at: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    if let Some(ref sec) = m.secret {
                        let plain = sec.expose_secret().trim();
                        if !plain.is_empty() {
                            let enc = secret_key
                                .encrypt_with_aad(plain, &aad_download_client(inserted.id))?;
                            let mut am: download_clients::ActiveModel = inserted.clone().into();
                            am.secret_enc = Set(Some(enc));
                            inserted = am.update(tx).await?;
                        }
                    }

                    attach_dc_tags_tx(tx, inserted.id, &m.source_tags, &tag_map).await?;
                    dc_map.insert(m.source_id, inserted.id);
                    if !m.missing_secret_fields.is_empty() {
                        secrets_needed.push(ArrCredentialNeededItem {
                            category: "download_client".to_string(),
                            entity_id: inserted.id.to_string(),
                            name: final_name.clone(),
                            provider: m.client_type.as_str().to_string(),
                            missing_fields: m.missing_secret_fields.clone(),
                            settings_route: "/settings/downloads".to_string(),
                        });
                    }
                    by_name.insert(final_name.to_ascii_lowercase(), (inserted, sig));
                    if is_rename {
                        renamed += 1;
                    } else {
                        created += 1;
                    }
                }

                Ok::<_, CoreError>((dc_map, created, reused, renamed, skipped, secrets_needed))
            })
        })
        .await?;

    report.download_clients.to_create += created;
    report.download_clients.to_merge_or_reuse += reused;
    report.download_clients.to_rename += renamed;
    report.download_clients.to_skip += skipped;
    report.credentials_needed.extend(secrets_needed);
    Ok(dc_map)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IdxSig {
    protocol: String,
    base_url_low: String,
    api_path_low: String,
}

pub(super) async fn commit_indexers(
    db: &DbPools,
    secret_key: &SecretKey,
    snap: &ArrCoreSnapshot,
    dc_map: &HashMap<i64, i64>,
    tag_map: &HashMap<i32, i64>,
    policy: ArrConflictPolicy,
    report: &mut ArrMigrationReport,
) -> Result<HashMap<i64, i64>, CoreError> {
    let mut mapped_items: Vec<MappedArrIndexer> = Vec::new();
    let mut skipped_prowlarr = 0u64;
    for idx in &snap.phase2.indexers {
        match map_arr_indexer(idx) {
            MappedArrIndexerOutcome::Mapped(m) => {
                report.warnings.extend(m.warnings.clone());
                mapped_items.push(*m);
            }
            MappedArrIndexerOutcome::SkippedProwlarr { .. } => {
                skipped_prowlarr += 1;
                report.indexers.to_skip += 1;
            }
            MappedArrIndexerOutcome::Unsupported { reason, .. } => {
                report.warnings.push(reason);
                report.indexers.to_skip += 1;
            }
        }
    }
    if skipped_prowlarr > 0 {
        report.warnings.push(format!(
            "Skipped {skipped_prowlarr} Prowlarr-managed indexer proxy/proxies; connect Prowlarr directly in Settings → Indexers"
        ));
    }
    if mapped_items.is_empty() {
        return Ok(HashMap::new());
    }

    let mapped_items = Arc::new(mapped_items);
    let secret_key = secret_key.clone();
    let dc_map = dc_map.clone();
    let tag_map = tag_map.clone();
    let kind = snap.source_kind;

    let (idx_map, created, reused, renamed, skipped, secrets_needed) = db
        .write_tx_retry(|tx| {
            let mapped_items = Arc::clone(&mapped_items);
            let secret_key = secret_key.clone();
            let dc_map = dc_map.clone();
            let tag_map = tag_map.clone();
            Box::pin(async move {
                let rows = indexers::Entity::find().all(tx).await?;
                let mut by_name: HashMap<String, (i64, IdxSig)> = HashMap::new();
                let mut used_names = BTreeSet::new();
                for r in rows {
                    let low = r.name.to_ascii_lowercase();
                    let sig = IdxSig {
                        protocol: r.protocol.clone(),
                        base_url_low: r.base_url.trim().trim_end_matches('/').to_ascii_lowercase(),
                        api_path_low: r.api_path.trim().trim_end_matches('/').to_ascii_lowercase(),
                    };
                    used_names.insert(low.clone());
                    by_name.insert(low, (r.id, sig));
                }

                let now = Utc::now().fixed_offset();
                let mut idx_map = HashMap::new();
                let mut secrets_needed = Vec::new();
                let (mut created, mut reused, mut renamed, mut skipped) = (0u64, 0u64, 0u64, 0u64);

                for m in mapped_items.iter() {
                    let base_name = truncate_chars(m.name.trim(), 128);
                    let base_url = truncate_chars(m.base_url.trim(), 512);
                    let api_path = truncate_chars(
                        if m.api_path.trim().is_empty() {
                            "/api"
                        } else {
                            m.api_path.trim()
                        },
                        128,
                    );
                    if base_name.is_empty() || base_url.is_empty() {
                        skipped += 1;
                        continue;
                    }
                    let sig = IdxSig {
                        protocol: m.protocol.clone(),
                        base_url_low: base_url.trim_end_matches('/').to_ascii_lowercase(),
                        api_path_low: api_path.trim_end_matches('/').to_ascii_lowercase(),
                    };
                    let key = base_name.to_ascii_lowercase();

                    let reuse_id = match by_name.get(&key) {
                        Some((id, ex_sig))
                            if policy == ArrConflictPolicy::ReuseIdentical && ex_sig == &sig =>
                        {
                            Some(*id)
                        }
                        Some(_) if policy == ArrConflictPolicy::ReuseIdentical => {
                            let pref = prefixed_name(&base_name, kind, 128).to_ascii_lowercase();
                            by_name
                                .get(&pref)
                                .filter(|(_, psig)| psig == &sig)
                                .map(|(pid, _)| *pid)
                        }
                        _ => None,
                    };

                    if let Some(existing_id) = reuse_id {
                        attach_indexer_tags_tx(tx, existing_id, &m.source_tags, &tag_map).await?;
                        idx_map.insert(m.source_id, existing_id);
                        reused += 1;
                        continue;
                    }

                    let (final_name, is_rename) = match by_name.get(&key) {
                        None => {
                            used_names.insert(key);
                            (base_name.clone(), false)
                        }
                        Some(_) => match policy {
                            ArrConflictPolicy::Skip => {
                                skipped += 1;
                                continue;
                            }
                            ArrConflictPolicy::ReuseIdentical
                            | ArrConflictPolicy::PrefixWithSource => (
                                unique_prefixed_name(&base_name, kind, &mut used_names, 128),
                                true,
                            ),
                        },
                    };

                    let cats_json =
                        serde_json::to_string(&m.categories).unwrap_or_else(|_| "[]".to_string());
                    let local_dc_id = m
                        .source_download_client_id
                        .and_then(|sid| dc_map.get(&sid).copied());
                    let mut inserted = indexers::ActiveModel {
                        name: Set(final_name.clone()),
                        protocol: Set(m.protocol.clone()),
                        base_url: Set(base_url),
                        api_key_enc: Set(None),
                        categories_json: Set(cats_json),
                        enabled: Set(m.enabled),
                        enable_rss: Set(m.enable_rss),
                        enable_interactive_search: Set(m.enable_interactive_search),
                        enable_automatic_search: Set(m.enable_automatic_search),
                        priority: Set(m.priority),
                        rate_limit_per_min: Set(60),
                        minimum_seeders: Set(m.minimum_seeders),
                        use_proxy: Set(false),
                        download_client_id: Set(local_dc_id),
                        api_path: Set(api_path),
                        additional_params: Set(None),
                        retention_days: Set(None),
                        allow_insecure_tls: Set(false),
                        total_queries: Set(0),
                        total_failures: Set(0),
                        consecutive_failures: Set(0),
                        avg_response_ms: Set(0),
                        last_error: Set(None),
                        backoff_until: Set(None),
                        last_checked_at: Set(None),
                        seed_ratio_limit: Set(m.seed_ratio_limit),
                        seed_time_limit_mins: Set(m.seed_time_limit_mins),
                        season_pack_seed_time_mins: Set(m.season_pack_seed_time_mins),
                        freeleech_mode: Set("none".to_string()),
                        skip_stalled_strikes: Set(false),
                        last_rss_guid: Set(None),
                        last_rss_pub_date: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let trimmed_params = m
                        .additional_params
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let trimmed_key = m
                        .api_key
                        .as_ref()
                        .map(|s| s.expose_secret().trim())
                        .filter(|s| !s.is_empty());
                    if trimmed_key.is_some() || trimmed_params.is_some() {
                        let row_id = inserted.id;
                        let mut am: indexers::ActiveModel = inserted.clone().into();
                        if let Some(k) = trimmed_key {
                            let enc = secret_key.encrypt_with_aad(k, &aad_indexer(row_id))?;
                            am.api_key_enc = Set(Some(enc));
                        }
                        if let Some(p) = trimmed_params {
                            let enc = secret_key
                                .encrypt_with_aad(p, &aad_indexer_additional_params(row_id))?;
                            am.additional_params = Set(Some(format!("enc:{enc}")));
                        }
                        inserted = am.update(tx).await?;
                    }

                    attach_indexer_tags_tx(tx, inserted.id, &m.source_tags, &tag_map).await?;
                    idx_map.insert(m.source_id, inserted.id);
                    if !m.missing_secret_fields.is_empty() {
                        secrets_needed.push(ArrCredentialNeededItem {
                            category: "indexer".to_string(),
                            entity_id: inserted.id.to_string(),
                            name: final_name.clone(),
                            provider: m.protocol.clone(),
                            missing_fields: m.missing_secret_fields.clone(),
                            settings_route: "/settings/indexers".to_string(),
                        });
                    }
                    by_name.insert(final_name.to_ascii_lowercase(), (inserted.id, sig));
                    if is_rename {
                        renamed += 1;
                    } else {
                        created += 1;
                    }
                }

                Ok::<_, CoreError>((idx_map, created, reused, renamed, skipped, secrets_needed))
            })
        })
        .await?;

    report.indexers.to_create += created;
    report.indexers.to_merge_or_reuse += reused;
    report.indexers.to_rename += renamed;
    report.indexers.to_skip += skipped;
    report.credentials_needed.extend(secrets_needed);
    Ok(idx_map)
}

pub(super) async fn link_release_profile_indexers(
    db: &DbPools,
    links: &[(i64, i64, String)],
    indexer_map: &HashMap<i64, i64>,
    report: &mut ArrMigrationReport,
) -> Result<(), CoreError> {
    if links.is_empty() {
        return Ok(());
    }
    let mut resolved = Vec::new();
    for (rp_id, src_idx_id, rp_name) in links {
        if let Some(&local_idx_id) = indexer_map.get(src_idx_id) {
            resolved.push((*rp_id, local_idx_id));
        } else {
            report.warnings.push(format!(
                "Release Profile '{rp_name}': source indexer #{src_idx_id} was not migrated (e.g. Prowlarr proxy or unsupported); indexer scope left cleared"
            ));
        }
    }
    if resolved.is_empty() {
        return Ok(());
    }
    db.write_tx_retry(|tx| {
        let resolved = resolved.clone();
        Box::pin(async move {
            let now = Utc::now().fixed_offset();
            for (rp_id, local_idx_id) in resolved {
                if let Some(row) = release_profiles::Entity::find_by_id(rp_id).one(tx).await? {
                    let mut am: release_profiles::ActiveModel = row.into();
                    am.indexer_id = Set(Some(local_idx_id));
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                }
            }
            Ok::<_, CoreError>(())
        })
    })
    .await
}

pub(super) async fn commit_media_servers_and_notifications(
    db: &DbPools,
    secret_key: &SecretKey,
    snap: &ArrCoreSnapshot,
    tag_map: &HashMap<i32, i64>,
    policy: ArrConflictPolicy,
    scope: &ArrMigrationScope,
    report: &mut ArrMigrationReport,
) -> Result<(), CoreError> {
    let mut servers: Vec<MappedArrMediaServer> = Vec::new();
    let mut notifs: Vec<MappedArrNotification> = Vec::new();
    for n in &snap.phase2.notifications {
        match map_arr_connection(n) {
            MappedArrConnectionOutcome::MediaServer(ms) if scope.import_media_servers => {
                report.warnings.extend(ms.warnings.clone());
                servers.push(*ms);
            }
            MappedArrConnectionOutcome::Notification(nt) if scope.import_notifications => {
                report.warnings.extend(nt.warnings.clone());
                notifs.push(*nt);
            }
            MappedArrConnectionOutcome::Unsupported { reason, .. }
                if scope.import_notifications =>
            {
                report.warnings.push(reason);
                report.notifications.to_skip += 1;
            }
            _ => {}
        }
    }
    if servers.is_empty() && notifs.is_empty() {
        return Ok(());
    }

    let servers = Arc::new(servers);
    let notifs = Arc::new(notifs);
    let secret_key = secret_key.clone();
    let tag_map = tag_map.clone();
    let kind = snap.source_kind;

    let (ms_diff, nt_diff, secrets_needed) = db
        .write_tx_retry(|tx| {
            let servers = Arc::clone(&servers);
            let notifs = Arc::clone(&notifs);
            let secret_key = secret_key.clone();
            let tag_map = tag_map.clone();
            Box::pin(async move {
                let now = Utc::now().fixed_offset();
                let mut secrets_needed = Vec::new();

                // Media servers
                let (mut ms_c, mut ms_r, mut ms_rn, mut ms_sk) = (0u64, 0u64, 0u64, 0u64);
                if !servers.is_empty() {
                    let rows = media_servers::Entity::find().all(tx).await?;
                    let mut by_name: HashMap<String, (i64, String, String)> = HashMap::new();
                    let mut used_names = BTreeSet::new();
                    for r in rows {
                        let low = r.name.to_ascii_lowercase();
                        used_names.insert(low.clone());
                        by_name.insert(
                            low,
                            (
                                r.id,
                                r.server_type,
                                r.base_url.trim().trim_end_matches('/').to_ascii_lowercase(),
                            ),
                        );
                    }
                    for ms in servers.iter() {
                        let base_name = truncate_chars(ms.name.trim(), 128);
                        let base_url = truncate_chars(ms.base_url.trim(), 512);
                        if base_name.is_empty() || base_url.is_empty() {
                            ms_sk += 1;
                            continue;
                        }
                        let stype = ms.server_type.as_str().to_string();
                        let url_low = base_url.trim_end_matches('/').to_ascii_lowercase();
                        let key = base_name.to_ascii_lowercase();
                        let reuse_id = match by_name.get(&key) {
                            Some((id, st, ul))
                                if policy == ArrConflictPolicy::ReuseIdentical
                                    && st == &stype
                                    && ul == &url_low =>
                            {
                                Some(*id)
                            }
                            Some(_) if policy == ArrConflictPolicy::ReuseIdentical => {
                                let pref =
                                    prefixed_name(&base_name, kind, 128).to_ascii_lowercase();
                                by_name
                                    .get(&pref)
                                    .filter(|(_, st, ul)| st == &stype && ul == &url_low)
                                    .map(|(pid, _, _)| *pid)
                            }
                            _ => None,
                        };
                        if let Some(existing_id) = reuse_id {
                            attach_media_server_tags_tx(tx, existing_id, &ms.source_tags, &tag_map)
                                .await?;
                            ms_r += 1;
                            continue;
                        }
                        let (final_name, is_rename) = match by_name.get(&key) {
                            None => {
                                used_names.insert(key);
                                (base_name.clone(), false)
                            }
                            Some(_) => match policy {
                                ArrConflictPolicy::Skip => {
                                    ms_sk += 1;
                                    continue;
                                }
                                ArrConflictPolicy::ReuseIdentical
                                | ArrConflictPolicy::PrefixWithSource => (
                                    unique_prefixed_name(&base_name, kind, &mut used_names, 128),
                                    true,
                                ),
                            },
                        };
                        let mut inserted = media_servers::ActiveModel {
                            name: Set(final_name.clone()),
                            server_type: Set(stype.clone()),
                            base_url: Set(base_url),
                            api_token_enc: Set(None),
                            allow_insecure_tls: Set(false),
                            enabled: Set(ms.enabled),
                            notify_on_import: Set(ms.notify_on_import),
                            notify_on_upgrade: Set(ms.notify_on_upgrade),
                            notify_on_rename: Set(ms.notify_on_rename),
                            notify_on_delete: Set(ms.notify_on_delete),
                            path_mappings_json: Set("[]".to_string()),
                            server_name: Set(None),
                            server_version: Set(None),
                            machine_id: Set(None),
                            last_status: Set(None),
                            last_error: Set(None),
                            last_synced_at: Set(None),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        if let Some(ref tok) = ms.api_token {
                            let plain = tok.expose_secret().trim();
                            if !plain.is_empty() {
                                let enc = secret_key
                                    .encrypt_with_aad(plain, &media_server_row_aad(inserted.id))?;
                                let mut am: media_servers::ActiveModel = inserted.clone().into();
                                am.api_token_enc = Set(Some(enc));
                                inserted = am.update(tx).await?;
                            }
                        }
                        attach_media_server_tags_tx(tx, inserted.id, &ms.source_tags, &tag_map)
                            .await?;
                        if !ms.missing_secret_fields.is_empty() {
                            secrets_needed.push(ArrCredentialNeededItem {
                                category: "media_server".to_string(),
                                entity_id: inserted.id.to_string(),
                                name: final_name.clone(),
                                provider: stype.clone(),
                                missing_fields: ms.missing_secret_fields.clone(),
                                settings_route: "/settings/media-servers".to_string(),
                            });
                        }
                        by_name.insert(
                            final_name.to_ascii_lowercase(),
                            (inserted.id, stype, url_low),
                        );
                        if is_rename {
                            ms_rn += 1;
                        } else {
                            ms_c += 1;
                        }
                    }
                }

                // Notification channels
                let (mut nt_c, mut nt_r, mut nt_rn, mut nt_sk) = (0u64, 0u64, 0u64, 0u64);
                if !notifs.is_empty() {
                    let rows = notification_channels::Entity::find().all(tx).await?;
                    let mut by_name: HashMap<String, (i64, String, String)> = HashMap::new();
                    let mut used_names = BTreeSet::new();
                    for r in rows {
                        let low = r.name.to_ascii_lowercase();
                        used_names.insert(low.clone());
                        let canon_cfg = decrypt_notification_public_config_for_id(
                            &secret_key,
                            r.id,
                            &r.config_json,
                        )
                        .ok()
                        .and_then(|c| serde_json::to_string(&c).ok())
                        .unwrap_or(r.config_json);
                        by_name.insert(low, (r.id, r.channel_type, canon_cfg));
                    }
                    for nt in notifs.iter() {
                        let base_name = truncate_chars(nt.name.trim(), 128);
                        if base_name.is_empty() {
                            nt_sk += 1;
                            continue;
                        }
                        let ctype = nt.channel_type.as_str().to_string();
                        let plain_cfg_json = serde_json::to_string(&nt.public_config)
                            .unwrap_or_else(|_| "{}".to_string());
                        let key = base_name.to_ascii_lowercase();
                        let reuse_id = match by_name.get(&key) {
                            Some((id, ct, cfg))
                                if policy == ArrConflictPolicy::ReuseIdentical
                                    && ct == &ctype
                                    && cfg == &plain_cfg_json =>
                            {
                                Some(*id)
                            }
                            Some(_) if policy == ArrConflictPolicy::ReuseIdentical => {
                                let pref =
                                    prefixed_name(&base_name, kind, 128).to_ascii_lowercase();
                                by_name
                                    .get(&pref)
                                    .filter(|(_, ct, cfg)| ct == &ctype && cfg == &plain_cfg_json)
                                    .map(|(pid, _, _)| *pid)
                            }
                            _ => None,
                        };
                        if let Some(existing_id) = reuse_id {
                            attach_notification_tags_tx(
                                tx,
                                existing_id,
                                &nt.source_tags,
                                &tag_map,
                            )
                            .await?;
                            nt_r += 1;
                            continue;
                        }
                        let (final_name, is_rename) = match by_name.get(&key) {
                            None => {
                                used_names.insert(key);
                                (base_name.clone(), false)
                            }
                            Some(_) => match policy {
                                ArrConflictPolicy::Skip => {
                                    nt_sk += 1;
                                    continue;
                                }
                                ArrConflictPolicy::ReuseIdentical
                                | ArrConflictPolicy::PrefixWithSource => (
                                    unique_prefixed_name(&base_name, kind, &mut used_names, 128),
                                    true,
                                ),
                            },
                        };
                        let inserted = notification_channels::ActiveModel {
                            name: Set(final_name.clone()),
                            channel_type: Set(ctype.clone()),
                            enabled: Set(nt.enabled),
                            allow_insecure_tls: Set(false),
                            on_grab: Set(nt.on_grab),
                            on_import: Set(nt.on_import),
                            on_upgrade: Set(nt.on_upgrade),
                            on_rename: Set(nt.on_rename),
                            on_delete: Set(nt.on_delete),
                            on_download_failed: Set(nt.on_download_failed),
                            on_health_issue: Set(nt.on_health_issue),
                            on_request_pending: Set(false),
                            on_request_approved: Set(false),
                            on_request_declined: Set(false),
                            on_request_available: Set(false),
                            on_issue_created: Set(false),
                            on_issue_resolved: Set(false),
                            config_json: Set("{}".to_string()),
                            secret_config_enc: Set(None),
                            last_status: Set(None),
                            last_error: Set(None),
                            last_sent_at: Set(None),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        let cfg_json = serialize_notification_public_config_for_id(
                            &secret_key,
                            inserted.id,
                            &nt.public_config,
                        )?;
                        let sec_enc = encrypt_notification_secrets_for_id(
                            &secret_key,
                            inserted.id,
                            &nt.secret_config,
                        )?;
                        let mut am: notification_channels::ActiveModel = inserted.clone().into();
                        am.config_json = Set(cfg_json);
                        am.secret_config_enc = Set(sec_enc);
                        let updated = am.update(tx).await?;
                        attach_notification_tags_tx(tx, updated.id, &nt.source_tags, &tag_map)
                            .await?;
                        if !nt.missing_secret_fields.is_empty() {
                            secrets_needed.push(ArrCredentialNeededItem {
                                category: "notification".to_string(),
                                entity_id: updated.id.to_string(),
                                name: final_name.clone(),
                                provider: ctype.clone(),
                                missing_fields: nt.missing_secret_fields.clone(),
                                settings_route: "/settings/notifications".to_string(),
                            });
                        }
                        by_name.insert(
                            final_name.to_ascii_lowercase(),
                            (updated.id, ctype, plain_cfg_json),
                        );
                        if is_rename {
                            nt_rn += 1;
                        } else {
                            nt_c += 1;
                        }
                    }
                }

                Ok::<_, CoreError>(
                    (
                        (ms_c, ms_r, ms_rn, ms_sk),
                        (nt_c, nt_r, nt_rn, nt_sk),
                        secrets_needed,
                    ),
                )
            })
        })
        .await?;

    report.media_servers.to_create += ms_diff.0;
    report.media_servers.to_merge_or_reuse += ms_diff.1;
    report.media_servers.to_rename += ms_diff.2;
    report.media_servers.to_skip += ms_diff.3;
    report.notifications.to_create += nt_diff.0;
    report.notifications.to_merge_or_reuse += nt_diff.1;
    report.notifications.to_rename += nt_diff.2;
    report.notifications.to_skip += nt_diff.3;
    report.credentials_needed.extend(secrets_needed);
    Ok(())
}

pub(super) async fn commit_import_lists(
    hook: Option<&dyn ImportListMigrationHook>,
    snap: &ArrCoreSnapshot,
    mappings: &[ResolvedRootMapping],
    rules: &RuleCommitMaps,
    policy: ArrConflictPolicy,
    report: &mut ArrMigrationReport,
) -> Result<(), CoreError> {
    if snap.phase2.import_lists.is_empty() {
        return Ok(());
    }
    let Some(hook) = hook else {
        report.warnings.push(
            "Import list migration hook is not configured; skipped import lists".to_string(),
        );
        report.import_lists.to_skip += snap.phase2.import_lists.len() as u64;
        return Ok(());
    };
    let conflict_mode = map_conflict_mode(policy);
    let source_prefix = format!("[{}] ", snap.source_kind.display_name());

    for raw in &snap.phase2.import_lists {
        let mapped = match map_arr_import_list(raw, snap.source_kind) {
            Ok(m) => m,
            Err(reason) => {
                report.warnings.push(reason);
                report.import_lists.to_skip += 1;
                continue;
            }
        };
        report.warnings.extend(mapped.warnings.clone());
        let rf_match = mapped
            .source_root_folder_path
            .as_deref()
            .and_then(|rp| find_mapping(mappings, Some(rp), rp));
        let quality_profile_id = mapped
            .source_quality_profile_id
            .and_then(|sid| rules.profile_map.get(&sid).copied())
            .map(QualityProfileId::new);
        let tag_ids: Vec<TagId> = mapped
            .source_tags
            .iter()
            .filter_map(|tid| rules.tag_map.get(tid).copied().map(TagId::new))
            .collect();
        let provider_str = mapped.provider.as_str().to_string();
        let missing_fields = mapped.missing_secret_fields.clone();

        let outcome = hook
            .commit_migrated_import_list(MigratedImportListInput {
                name: mapped.name,
                source_prefix: source_prefix.clone(),
                conflict_mode,
                provider: mapped.provider,
                enabled: mapped.enabled,
                media_filter: mapped.media_filter,
                config_json: mapped.config_json,
                secret: mapped.secret,
                target_library_id: rf_match.map(|m| LibraryId::new(m.library_id)),
                quality_profile_id,
                root_folder_id: rf_match.map(|m| RootFolderId::new(m.root_folder_id)),
                monitored: mapped.monitored,
                search_on_add: mapped.search_on_add,
                tag_ids,
            })
            .await?;

        match outcome.status {
            MigratedImportListStatus::Created => report.import_lists.to_create += 1,
            MigratedImportListStatus::Reused => report.import_lists.to_merge_or_reuse += 1,
            MigratedImportListStatus::Renamed => report.import_lists.to_rename += 1,
            MigratedImportListStatus::Skipped => report.import_lists.to_skip += 1,
        }
        if !missing_fields.is_empty()
            && matches!(
                outcome.status,
                MigratedImportListStatus::Created | MigratedImportListStatus::Renamed
            )
            && let Some(local_id) = outcome.local_id
        {
            report.credentials_needed.push(ArrCredentialNeededItem {
                category: "import_list".to_string(),
                entity_id: local_id.to_string(),
                name: outcome.final_name,
                provider: provider_str,
                missing_fields,
                settings_route: "/settings/import-lists".to_string(),
            });
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn commit_history_chunked(
    db: &DbPools,
    kind: ArrSourceKind,
    raw_history: &[marquee_integrations::arr_import::ArrHistoryRecord],
    media_id_map: &HashMap<i64, i64>,
    target_id_map: &HashMap<i64, i64>,
    ep_id_map: &HashMap<i64, i64>,
    cancel: &CancellationToken,
    report: &mut ArrMigrationReport,
) -> Result<(), CoreError> {
    let mut mapped: Vec<MappedArrHistoryEvent> = Vec::new();
    for rec in raw_history {
        match map_arr_history_record(rec) {
            Some(ev) if !ev.source_title.trim().is_empty() => mapped.push(ev),
            _ => report.history.to_skip += 1,
        }
    }
    if mapped.is_empty() {
        return Ok(());
    }

    let kind_str = kind.as_str();
    for chunk in mapped.chunks(HISTORY_CHUNK_SIZE) {
        if cancel.is_cancelled() {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Arr migration cancelled during history import"
            )));
        }
        let owned_chunk = chunk.to_vec();
        let mid_map = media_id_map.clone();
        let tid_map = target_id_map.clone();
        let eid_map = ep_id_map.clone();
        let (created, reused) = db
            .write_tx_retry(|tx| {
                let owned_chunk = owned_chunk.clone();
                let mid_map = mid_map.clone();
                let tid_map = tid_map.clone();
                let eid_map = eid_map.clone();
                Box::pin(async move {
                    let titles: BTreeSet<String> = owned_chunk
                        .iter()
                        .map(|ev| truncate_chars(ev.source_title.trim(), 512))
                        .collect();
                    let existing_rows = activity_history::Entity::find()
                        .filter(activity_history::Column::SourceTitle.is_in(titles.iter().cloned()))
                        .all(tx)
                        .await?;
                    let mut existing_arr_ids: HashSet<i64> = HashSet::new();
                    let mut existing_tuples: HashSet<(String, String, i64)> = HashSet::new();
                    for row in existing_rows {
                        existing_tuples.insert((
                            row.event_type.clone(),
                            row.source_title.clone(),
                            row.created_at.timestamp(),
                        ));
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&row.details_json)
                            && val.get("arr_source_kind").and_then(|v| v.as_str()) == Some(kind_str)
                            && let Some(hid) = val.get("arr_history_id").and_then(|v| v.as_i64())
                        {
                            existing_arr_ids.insert(hid);
                        }
                    }

                    let now = Utc::now().fixed_offset();
                    let (mut created, mut reused) = (0u64, 0u64);
                    for ev in owned_chunk {
                        let source_title = truncate_chars(ev.source_title.trim(), 512);
                        let created_at = parse_rfc3339_opt(ev.date.as_deref()).unwrap_or(now);
                        let event_type_str = ev.event_type.as_str().to_string();
                        let tuple_key = (
                            event_type_str.clone(),
                            source_title.clone(),
                            created_at.timestamp(),
                        );
                        if (ev.source_id > 0 && existing_arr_ids.contains(&ev.source_id))
                            || existing_tuples.contains(&tuple_key)
                        {
                            reused += 1;
                            continue;
                        }
                        let mut details = ev.details_json;
                        if let Some(obj) = details.as_object_mut() {
                            obj.insert("arr_source_kind".to_string(), json!(kind_str));
                        }
                        let details_json =
                            serde_json::to_string(&details).unwrap_or_else(|_| "{}".to_string());
                        let src_item_id = ev.source_movie_id.or(ev.source_series_id);
                        let local_mid = src_item_id.and_then(|id| mid_map.get(&id).copied());
                        let local_vt = src_item_id.and_then(|id| tid_map.get(&id).copied());
                        let local_ep = ev
                            .source_episode_id
                            .and_then(|id| eid_map.get(&id).copied());

                        let inserted = activity_history::ActiveModel {
                            event_type: Set(event_type_str),
                            media_item_id: Set(local_mid),
                            version_target_id: Set(local_vt),
                            episode_id: Set(local_ep),
                            tracked_download_id: Set(None),
                            source_title: Set(source_title),
                            quality: Set(truncate_opt(ev.quality, 64)),
                            custom_format_score: Set(ev.custom_format_score),
                            protocol: Set(truncate_opt(ev.protocol, 16)),
                            indexer_name: Set(truncate_opt(ev.indexer_name, 128)),
                            download_client_name: Set(truncate_opt(ev.download_client_name, 128)),
                            details_json: Set(details_json),
                            created_at: Set(created_at),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        if let Some(eid) = local_ep {
                            activity_history_episodes::ActiveModel {
                                activity_history_id: Set(inserted.id),
                                episode_id: Set(eid),
                            }
                            .insert(tx)
                            .await?;
                        }
                        if ev.source_id > 0 {
                            existing_arr_ids.insert(ev.source_id);
                        }
                        existing_tuples.insert(tuple_key);
                        created += 1;
                    }
                    Ok::<_, CoreError>((created, reused))
                })
            })
            .await?;
        report.history.to_create += created;
        report.history.to_merge_or_reuse += reused;
    }
    Ok(())
}

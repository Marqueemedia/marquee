//! Chunked transactional DB committers for migrated root folders, catalog, files, and guardrails.
//!
//! Owns `resolve_or_create_root_folders`, `commit_collections`, `commit_movies_chunk`,
//! `commit_series_chunk`, and `commit_exclusions_and_blocklist`. Does *not* perform HTTP calls.
//! Invariants: chunks writes (`<= 200` movies, `<= 25` series per `write_tx_retry`), preserves
//! migrated `media_files.custom_format_score` via `recompute_target_rollups_with_policy(..., false, None)`,
//! and handles SQLite/PostgreSQL partial-unique indexes cleanly via lookup-before-insert.

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, FixedOffset, Utc};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set};

use marquee_db::{
    DbPools, acquire_tx_advisory_locks,
    entities::{
        collections, download_blocklist, download_blocklist_episodes, episodes, import_exclusions,
        libraries, media_external_ids, media_file_episodes, media_files, media_items, root_folders,
        seasons, series_details, version_target_episodes, version_target_tags, version_targets,
    },
    rollups::recompute_target_rollups_with_policy,
};
use marquee_domain::VersionTargetId;
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_integrations::arr_import::{
    ArrBlocklistRecord, ArrCollection, ArrEpisode, ArrEpisodeFile, ArrImportExclusion, ArrMovie,
    ArrSeries, ArrSourceKind, MappedArrMediaFile, map_arr_media_file_fields,
    normalize_arr_minimum_availability, remap_arr_folder_path, validate_arr_relative_path,
};

use crate::error::CoreError;
use crate::libraries::ROOT_FOLDERS_GLOBAL_LOCK;
use crate::libraries::validation::check_root_folder_lexical_overlap_sync;
use super::commit_rules::RuleCommitMaps;
use super::{ArrCutoverMode, ArrMigrationReport, ArrRootFolderMappingInput, truncate_chars, truncate_opt};

#[derive(Debug, Clone)]
pub(super) struct ResolvedRootMapping {
    pub(super) source_root: String,
    pub(super) library_id: i64,
    pub(super) library_media_type: String,
    pub(super) root_folder_id: i64,
    pub(super) target_root_path: String,
    pub(super) prefix_from: Option<String>,
    pub(super) prefix_to: Option<String>,
    pub(super) version_label: String,
}

fn norm_root_key(raw: &str) -> String {
    raw.trim().replace('\\', "/").trim_end_matches('/').to_ascii_lowercase()
}

pub(super) struct CatalogChunkResult {
    pub(super) media_id_map: HashMap<i64, i64>,
    pub(super) target_id_map: HashMap<i64, i64>,
    pub(super) ep_id_map: HashMap<i64, i64>,
    pub(super) need_refresh_ids: Vec<i64>,
}

pub(super) fn find_mapping<'a>(
    mappings: &'a [ResolvedRootMapping],
    item_root: Option<&str>,
    item_path: &str,
) -> Option<&'a ResolvedRootMapping> {
    if let Some(root) = item_root {
        let key = norm_root_key(root);
        if let Some(m) = mappings.iter().find(|m| norm_root_key(&m.source_root) == key) {
            return Some(m);
        }
    }
    let item_norm = norm_root_key(item_path);
    mappings.iter().filter(|m| item_norm.starts_with(&norm_root_key(&m.source_root))).max_by_key(|m| m.source_root.len())
}

pub(super) fn parse_rfc3339_opt(raw: Option<&str>) -> Option<DateTime<FixedOffset>> {
    raw.and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
}

fn normalize_blocklist_protocol(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() { "usenet" | "nzb" => "usenet", _ => "torrent" }
}

fn normalize_movie_status(raw: Option<&str>) -> String {
    match raw.unwrap_or("released").trim().to_ascii_lowercase().as_str() {
        "announced" | "tba" => "announced".to_string(),
        "incinemas" | "in_cinemas" => "in_cinemas".to_string(),
        _ => "released".to_string(),
    }
}

fn normalize_series_status(raw: Option<&str>) -> String {
    match raw.unwrap_or("continuing").trim().to_ascii_lowercase().as_str() {
        "ended" => "ended".to_string(),
        "upcoming" => "upcoming".to_string(),
        _ => "continuing".to_string(),
    }
}

fn normalize_series_type(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() { "daily" => "daily", "anime" => "anime", _ => "standard" }
}

fn clean_opt_str(raw: Option<String>) -> Option<String> {
    raw.filter(|s| !s.trim().is_empty())
}

async fn find_media_item_by_ext(
    tx: &DatabaseTransaction,
    lookups: &[(&'static str, String)],
    expected_media_type: &str,
    source_tvdb_id: Option<i32>,
) -> Result<Option<i64>, CoreError> {
    for (provider, ext_id) in lookups {
        let rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(*provider))
            .filter(media_external_ids::Column::ExternalId.eq(ext_id.as_str()))
            .all(tx)
            .await?;
        for row in rows {
            let Some(item) = media_items::Entity::find_by_id(row.media_item_id)
                .one(tx)
                .await?
            else {
                continue;
            };
            let mt_ok = item.media_type == expected_media_type;
            if !mt_ok {
                continue;
            }
            // Prevent split-cour anime with distinct TVDB IDs (but shared TMDB/IMDB) from colliding.
            if let Some(src_tvdb) = source_tvdb_id
                && *provider != "tvdb"
                && let Some(existing_tvdb) = media_external_ids::Entity::find()
                    .filter(media_external_ids::Column::MediaItemId.eq(item.id))
                    .filter(media_external_ids::Column::Provider.eq("tvdb"))
                    .one(tx)
                    .await?
                && existing_tvdb.external_id.trim() != src_tvdb.to_string()
            {
                continue;
            }
            return Ok(Some(item.id));
        }
    }
    Ok(None)
}

async fn resolve_target_for_mapping_tx(
    tx: &DatabaseTransaction,
    library_id: i64,
    media_item_id: i64,
    root_folder_id: i64,
    folder_path: &str,
    preferred_label: &str,
    source_kind: ArrSourceKind,
) -> Result<(Option<i64>, String), CoreError> {
    let existing = version_targets::Entity::find()
        .filter(version_targets::Column::LibraryId.eq(library_id))
        .filter(version_targets::Column::MediaItemId.eq(media_item_id))
        .all(tx)
        .await?;
    // First reuse an exact (root_folder_id, folder_path) match so re-runs are strictly idempotent.
    if let Some(exact) = existing
        .iter()
        .find(|vt| vt.root_folder_id == root_folder_id && vt.folder_path == folder_path)
    {
        return Ok((Some(exact.id), exact.label.clone()));
    }
    let taken: BTreeSet<String> = existing
        .iter()
        .map(|vt| vt.label.to_ascii_lowercase())
        .collect();
    let base = truncate_chars(preferred_label.trim(), 64);
    let base = if base.is_empty() { "Standard".to_string() } else { base };
    if !taken.contains(&base.to_ascii_lowercase()) {
        return Ok((None, base));
    }
    let prefix = format!("[{}] ", source_kind.display_name());
    let cand = format!("{prefix}{}", truncate_chars(&base, 64usize.saturating_sub(prefix.chars().count())));
    if !taken.contains(&cand.to_ascii_lowercase()) {
        return Ok((None, cand));
    }
    for n in 2..=999 {
        let suffix = format!(" ({n})");
        let numbered = format!(
            "{}{suffix}",
            truncate_chars(&base, 64usize.saturating_sub(suffix.chars().count()))
        );
        if !taken.contains(&numbered.to_ascii_lowercase()) {
            return Ok((None, numbered));
        }
    }
    let suffix = format!(" ({})", &uuid::Uuid::new_v4().simple().to_string()[..6]);
    Ok((
        None,
        format!(
            "{}{suffix}",
            truncate_chars(&base, 64usize.saturating_sub(suffix.chars().count()))
        ),
    ))
}

async fn ensure_external_id_tx(tx: &DatabaseTransaction, media_item_id: i64, provider: &str, external_id: &str) -> Result<(), CoreError> {
    if media_external_ids::Entity::find()
        .filter(media_external_ids::Column::Provider.eq(provider))
        .filter(media_external_ids::Column::ExternalId.eq(external_id))
        .one(tx)
        .await?
        .is_none()
    {
        media_external_ids::ActiveModel {
            media_item_id: Set(media_item_id),
            provider: Set(provider.to_string()),
            external_id: Set(external_id.to_string()),
            ..Default::default()
        }
        .insert(tx)
        .await?;
    }
    Ok(())
}

async fn attach_target_tags_tx(tx: &DatabaseTransaction, target_id: i64, src_tags: &[i32], tag_map: &HashMap<i32, i64>) -> Result<(), CoreError> {
    let mut existing: BTreeSet<i64> = version_target_tags::Entity::find()
        .filter(version_target_tags::Column::VersionTargetId.eq(target_id))
        .all(tx)
        .await?
        .into_iter()
        .map(|r| r.tag_id)
        .collect();
    for src_tid in src_tags {
        if let Some(&local_tid) = tag_map.get(src_tid) && existing.insert(local_tid) {
            version_target_tags::ActiveModel { version_target_id: Set(target_id), tag_id: Set(local_tid) }.insert(tx).await?;
        }
    }
    Ok(())
}

async fn insert_or_reuse_media_file_tx(
    tx: &DatabaseTransaction,
    target_id: i64,
    mapped: MappedArrMediaFile,
    discovered_at: DateTime<FixedOffset>,
) -> Result<(i64, bool), CoreError> {
    if let Some(existing) = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(target_id))
        .filter(media_files::Column::RelativePath.eq(mapped.relative_path.as_str()))
        .one(tx)
        .await?
    {
        return Ok((existing.id, false));
    }
    let flags_json = (!mapped.indexer_flags.is_empty())
        .then(|| serde_json::to_string(&mapped.indexer_flags).ok())
        .flatten();
    let created = media_files::ActiveModel {
        version_target_id: Set(target_id),
        relative_path: Set(mapped.relative_path),
        size_bytes: Set(mapped.size_bytes),
        resolution: Set(truncate_opt(mapped.resolution, 32)),
        video_codec: Set(truncate_opt(mapped.video_codec, 32)),
        hdr_format: Set(truncate_opt(mapped.hdr_format, 32)),
        audio_codec: Set(truncate_opt(mapped.audio_codec, 32)),
        audio_channels: Set(truncate_opt(mapped.audio_channels, 16)),
        audio_languages: Set(truncate_opt(mapped.audio_languages, 255)),
        subtitle_languages: Set(truncate_opt(mapped.subtitle_languages, 255)),
        release_group: Set(truncate_opt(mapped.release_group, 64)),
        quality_source: Set(truncate_opt(mapped.quality_source, 32)),
        quality_tier: Set(truncate_opt(mapped.quality_tier, 64)),
        custom_format_score: Set(mapped.custom_format_score),
        edition: Set(truncate_opt(mapped.edition, 128)),
        original_filename: Set(truncate_opt(mapped.original_filename, 512)),
        indexer_flags_json: Set(flags_json),
        revision: Set(truncate_opt(mapped.revision, 32)),
        discovered_at: Set(discovered_at),
        ..Default::default()
    }
    .insert(tx)
    .await?;
    Ok((created.id, true))
}

pub(super) async fn resolve_or_create_root_folders(db: &DbPools, inputs: &[ArrRootFolderMappingInput]) -> Result<Vec<ResolvedRootMapping>, CoreError> {
    let owned = inputs.to_vec();
    db.write_tx_retry(|tx| {
        let owned = owned.clone();
        Box::pin(async move {
            acquire_tx_advisory_locks(tx, &[ROOT_FOLDERS_GLOBAL_LOCK]).await?;
            let now = Utc::now().fixed_offset();
            let mut out = Vec::with_capacity(owned.len());
            for m in owned {
                let lib = libraries::Entity::find_by_id(m.library_id.as_i64())
                    .one(tx)
                    .await?
                    .ok_or_else(|| CoreError::NotFound(format!("Library {} not found", m.library_id)))?;
                let (rf_id, tgt_path) = if let Some(existing_id) = m.target_root_folder_id {
                    let row = root_folders::Entity::find_by_id(existing_id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("Root folder {existing_id} not found")))?;
                    if row.library_id != lib.id {
                        return Err(CoreError::Conflict(format!("Root folder {existing_id} does not belong to library '{}'", lib.name)));
                    }
                    (row.id, row.path)
                } else {
                    let new_path = m.create_target_root_path.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        .ok_or_else(|| CoreError::validation(format!("Missing target root folder for '{}'", m.source_root_path), Some("root_mappings")))?;
                    let norm_path = if new_path.len() > 1 {
                        new_path.trim_end_matches(['/', '\\']).to_string()
                    } else {
                        new_path.to_string()
                    };
                    if let Some(existing) = root_folders::Entity::find().filter(root_folders::Column::Path.eq(&norm_path)).one(tx).await? {
                        if existing.library_id != lib.id {
                            return Err(CoreError::Conflict(format!("Root folder '{norm_path}' belongs to another library")));
                        }
                        (existing.id, existing.path)
                    } else {
                        let all_existing: Vec<String> = root_folders::Entity::find()
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|r| r.path)
                            .collect();
                        check_root_folder_lexical_overlap_sync(&norm_path, &all_existing, "create_target_root_path")?;
                        let inserted = root_folders::ActiveModel {
                            library_id: Set(lib.id),
                            path: Set(norm_path),
                            is_default: Set(false),
                            created_at: Set(now),
                            ..Default::default()
                        }.insert(tx).await?;
                        (inserted.id, inserted.path)
                    }
                };
                let label = truncate_chars(
                    m.version_label.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Standard"),
                    64,
                );
                out.push(ResolvedRootMapping {
                    source_root: m.source_root_path.trim().to_string(),
                    library_id: lib.id,
                    library_media_type: lib.media_type,
                    root_folder_id: rf_id,
                    target_root_path: tgt_path,
                    prefix_from: m.path_prefix_from,
                    prefix_to: m.path_prefix_to,
                    version_label: label,
                });
            }
            Ok::<_, CoreError>(out)
        })
    }).await
}

pub(super) async fn commit_collections(
    db: &DbPools,
    arr_cols: &[ArrCollection],
    mappings: &[ResolvedRootMapping],
    rules: &RuleCommitMaps,
    report: &mut ArrMigrationReport,
) -> Result<HashMap<i32, i64>, CoreError> {
    if arr_cols.is_empty() { return Ok(HashMap::new()); }
    let (cols, maps, prof_map) = (arr_cols.to_vec(), mappings.to_vec(), rules.profile_map.clone());
    let (col_map, created, reused, skipped) = db.write_tx_retry(|tx| {
        let (cols, maps, prof_map) = (cols.clone(), maps.clone(), prof_map.clone());
        Box::pin(async move {
            let now = Utc::now().fixed_offset();
            let (mut col_map, mut created, mut reused, mut skipped) = (HashMap::new(), 0u64, 0u64, 0u64);
            for c in cols {
                if c.tmdb_id <= 0 { skipped += 1; continue; }
                if let Some(existing) = collections::Entity::find().filter(collections::Column::TmdbId.eq(c.tmdb_id)).one(tx).await? {
                    col_map.insert(c.tmdb_id, existing.id);
                    reused += 1;
                    continue;
                }
                let rf = c.root_folder_path.as_deref().and_then(|rp| find_mapping(&maps, Some(rp), rp));
                let inserted = collections::ActiveModel {
                    tmdb_id: Set(c.tmdb_id),
                    title: Set(truncate_chars(c.title.trim(), 255)),
                    overview: Set(clean_opt_str(c.overview)),
                    monitored: Set(c.monitored),
                    library_id: Set(rf.map(|m| m.library_id)),
                    root_folder_id: Set(rf.map(|m| m.root_folder_id)),
                    quality_profile_id: Set(prof_map.get(&c.quality_profile_id).copied()),
                    minimum_availability: Set(normalize_arr_minimum_availability(&c.minimum_availability).to_string()),
                    search_on_add: Set(c.search_on_add),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }.insert(tx).await?;
                col_map.insert(c.tmdb_id, inserted.id);
                created += 1;
            }
            Ok::<_, CoreError>((col_map, created, reused, skipped))
        })
    }).await?;
    report.collections.to_create += created;
    report.collections.to_merge_or_reuse += reused;
    report.collections.to_skip += skipped;
    Ok(col_map)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn commit_movies_chunk(
    db: &DbPools,
    chunk: &[ArrMovie],
    mappings: &[ResolvedRootMapping],
    rules: &RuleCommitMaps,
    col_map: &HashMap<i32, i64>,
    profiles: &HashMap<i64, QualityProfile>,
    ruleset: Option<&CompiledRuleset>,
    cutover_mode: ArrCutoverMode,
    report: &mut ArrMigrationReport,
) -> Result<CatalogChunkResult, CoreError> {
    let (movies, maps, tag_map, prof_map, prof_langs, cols, profs, rs) = (
        chunk.to_vec(), mappings.to_vec(), rules.tag_map.clone(),
        rules.profile_map.clone(), rules.profile_languages.clone(), col_map.clone(),
        profiles.clone(), ruleset.cloned(),
    );
    let (movie_id_map, target_id_map, need_refresh, ic, ir, tc, tr, fc, fr, sk, warns) = db.write_tx_retry(|tx| {
        let (movies, maps, tag_map, prof_map, prof_langs, cols, profs, rs) = (
            movies.clone(), maps.clone(), tag_map.clone(), prof_map.clone(), prof_langs.clone(),
            cols.clone(), profs.clone(), rs.clone(),
        );
        Box::pin(async move {
            let mut lock_keys: Vec<String> = Vec::new();
            for m in &movies {
                if m.tmdb_id > 0 { lock_keys.push(format!("catalog:ext:tmdb_movie:{}", m.tmdb_id)); }
                if let Some(imdb) = m.imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    lock_keys.push(format!("catalog:ext:imdb:{imdb}"));
                }
            }
            lock_keys.sort();
            lock_keys.dedup();
            if !lock_keys.is_empty() {
                let lock_refs: Vec<&str> = lock_keys.iter().map(String::as_str).collect();
                acquire_tx_advisory_locks(tx, &lock_refs).await?;
            }

            let now = Utc::now().fixed_offset();
            let (mut mid_map, mut tid_map, mut need_refresh, mut warns) = (HashMap::new(), HashMap::new(), Vec::new(), Vec::new());
            let (mut ic, mut ir, mut tc, mut tr, mut fc, mut fr, mut sk) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);

            for m in movies {
                let Some(mapping) = find_mapping(&maps, m.root_folder_path.as_deref(), &m.path) else {
                    warns.push(format!("Skipped movie '{}': no root folder mapping matched '{}'", m.title, m.path));
                    sk += 1; continue;
                };
                let folder_path = match remap_arr_folder_path(&m.path, &mapping.source_root, &mapping.target_root_path, mapping.prefix_from.as_deref(), mapping.prefix_to.as_deref()) {
                    Ok(fp) => truncate_chars(&fp, 512),
                    Err(e) => { warns.push(format!("Skipped movie '{}': {e}", m.title)); sk += 1; continue; }
                };
                let mut lookups = Vec::new();
                if m.tmdb_id > 0 { lookups.push(("tmdb_movie", m.tmdb_id.to_string())); }
                if let Some(imdb) = m.imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) { lookups.push(("imdb", imdb.to_string())); }

                let media_item_id = if let Some(id) = find_media_item_by_ext(tx, &lookups, "movie", None).await? { ir += 1; id } else {
                    let sort_title = m.sort_title.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        .map(str::to_ascii_lowercase).unwrap_or_else(|| m.title.to_ascii_lowercase());
                    let inserted = media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set(truncate_chars(m.title.trim(), 255)),
                        original_title: Set(truncate_opt(clean_opt_str(m.original_title), 255)),
                        sort_title: Set(truncate_chars(&sort_title, 255)),
                        year: Set(m.year.filter(|&y| y > 0)),
                        overview: Set(clean_opt_str(m.overview)),
                        status: Set(normalize_movie_status(m.status.as_deref())),
                        collection_id: Set(m.collection.as_ref().and_then(|c| cols.get(&c.tmdb_id).copied())),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }.insert(tx).await?;
                    for (prov, ext) in &lookups { ensure_external_id_tx(tx, inserted.id, prov, ext).await?; }
                    need_refresh.push(inserted.id); ic += 1; inserted.id
                };
                mid_map.insert(m.id, media_item_id);

                let (existing_vt_id, resolved_label) = resolve_target_for_mapping_tx(
                    tx, mapping.library_id, media_item_id, mapping.root_folder_id,
                    &folder_path, &mapping.version_label, ArrSourceKind::Radarr,
                ).await?;
                let local_qp_id = prof_map.get(&m.quality_profile_id).copied();
                let target_id = if let Some(vt_id) = existing_vt_id { tr += 1; vt_id } else {
                    let inserted = version_targets::ActiveModel {
                        media_item_id: Set(media_item_id),
                        library_id: Set(mapping.library_id),
                        root_folder_id: Set(mapping.root_folder_id),
                        label: Set(resolved_label),
                        folder_path: Set(folder_path),
                        quality_profile_id: Set(local_qp_id),
                        monitored: Set(m.monitored && cutover_mode != ArrCutoverMode::ImportUnmonitored),
                        monitor_preset: Set("all".to_string()),
                        monitor_new_items: Set("all".to_string()),
                        preferred_language: Set(prof_langs.get(&m.quality_profile_id).cloned()),
                        minimum_availability: Set(normalize_arr_minimum_availability(&m.minimum_availability).to_string()),
                        use_season_folders: Set(false),
                        source_kind: Set("arr_api".to_string()),
                        routing_mode: Set("pinned".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }.insert(tx).await?;
                    tc += 1; inserted.id
                };
                tid_map.insert(m.id, target_id);
                attach_target_tags_tx(tx, target_id, &m.tags, &tag_map).await?;

                if let Some(mf) = &m.movie_file {
                    match validate_arr_relative_path(&mf.relative_path) {
                        Ok(rel) if rel.chars().count() <= 512 => {
                            let mapped = map_arr_media_file_fields(
                                &rel, mf.size, mf.scene_name.as_deref(), mf.original_file_path.as_deref(),
                                mf.release_group.as_deref(), mf.edition.as_deref(), &mf.quality, mf.custom_format_score,
                                &mf.indexer_flags.0, mf.media_info.as_ref(),
                            );
                            let (_, created) = insert_or_reuse_media_file_tx(tx, target_id, mapped, parse_rfc3339_opt(mf.date_added.as_deref()).unwrap_or(now)).await?;
                            if created { fc += 1; } else { fr += 1; }
                        }
                        Ok(_) => warns.push(format!("Skipped movie file for '{}': relative_path exceeds 512 chars", m.title)),
                        Err(reason) => warns.push(format!("Skipped movie file for '{}': {reason}", m.title)),
                    }
                }
                let eff_qp = version_targets::Entity::find_by_id(target_id)
                    .one(tx).await?.and_then(|v| v.quality_profile_id)
                    .and_then(|pid| profs.get(&pid));
                // rescore_files=false preserves migrated custom_format_score while computing accurate cutoff_met.
                let _ = recompute_target_rollups_with_policy(tx, VersionTargetId::new(target_id), eff_qp, rs.as_ref(), false, None).await?;
            }
            Ok::<_, CoreError>((mid_map, tid_map, need_refresh, ic, ir, tc, tr, fc, fr, sk, warns))
        })
    }).await?;

    report.media_items.to_create += ic; report.media_items.to_merge_or_reuse += ir; report.media_items.to_skip += sk;
    report.version_targets.to_create += tc; report.version_targets.to_merge_or_reuse += tr;
    report.media_files.to_create += fc; report.media_files.to_merge_or_reuse += fr;
    report.warnings.extend(warns);
    Ok(CatalogChunkResult {
        media_id_map: movie_id_map,
        target_id_map,
        ep_id_map: HashMap::new(),
        need_refresh_ids: need_refresh,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn commit_series_chunk(
    db: &DbPools,
    chunk: &[ArrSeries],
    eps_by_series: &HashMap<i64, Vec<ArrEpisode>>,
    files_by_series: &HashMap<i64, Vec<ArrEpisodeFile>>,
    mappings: &[ResolvedRootMapping],
    rules: &RuleCommitMaps,
    profiles: &HashMap<i64, QualityProfile>,
    ruleset: Option<&CompiledRuleset>,
    cutover_mode: ArrCutoverMode,
    report: &mut ArrMigrationReport,
) -> Result<CatalogChunkResult, CoreError> {
    let (series_vec, maps, tag_map, prof_map, prof_langs, profs, rs) = (
        chunk.to_vec(), mappings.to_vec(), rules.tag_map.clone(),
        rules.profile_map.clone(), rules.profile_languages.clone(),
        profiles.clone(), ruleset.cloned(),
    );
    let local_eps: HashMap<i64, Vec<ArrEpisode>> = chunk.iter().filter_map(|s| eps_by_series.get(&s.id).map(|v| (s.id, v.clone()))).collect();
    let local_files: HashMap<i64, Vec<ArrEpisodeFile>> = chunk.iter().filter_map(|s| files_by_series.get(&s.id).map(|v| (s.id, v.clone()))).collect();

    let (sid_map, tid_map, eid_map, need_refresh, ic, ir, tc, tr, fc, fr, sk, warns) = db.write_tx_retry(|tx| {
        let (series_vec, maps, tag_map, prof_map, prof_langs, local_eps, local_files, profs, rs) = (
            series_vec.clone(), maps.clone(), tag_map.clone(), prof_map.clone(),
            prof_langs.clone(), local_eps.clone(), local_files.clone(), profs.clone(), rs.clone(),
        );
        Box::pin(async move {
            let mut lock_keys: Vec<String> = Vec::new();
            for s in &series_vec {
                if s.tvdb_id > 0 { lock_keys.push(format!("catalog:ext:tvdb:{}", s.tvdb_id)); }
                if let Some(tid) = s.tmdb_id.filter(|&id| id > 0) { lock_keys.push(format!("catalog:ext:tmdb_tv:{tid}")); }
                if let Some(imdb) = s.imdb_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                    lock_keys.push(format!("catalog:ext:imdb:{imdb}"));
                }
            }
            lock_keys.sort();
            lock_keys.dedup();
            if !lock_keys.is_empty() {
                let lock_refs: Vec<&str> = lock_keys.iter().map(String::as_str).collect();
                acquire_tx_advisory_locks(tx, &lock_refs).await?;
            }

            let now = Utc::now().fixed_offset();
            let (mut sid_map, mut tid_map, mut eid_map, mut need_refresh, mut warns) = (HashMap::new(), HashMap::new(), HashMap::new(), Vec::new(), Vec::new());
            let (mut ic, mut ir, mut tc, mut tr, mut fc, mut fr, mut sk) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);

            for s in series_vec {
                let Some(mapping) = find_mapping(&maps, s.root_folder_path.as_deref(), &s.path) else {
                    warns.push(format!("Skipped series '{}': no root folder mapping matched '{}'", s.title, s.path));
                    sk += 1; continue;
                };
                let folder_path = match remap_arr_folder_path(&s.path, &mapping.source_root, &mapping.target_root_path, mapping.prefix_from.as_deref(), mapping.prefix_to.as_deref()) {
                    Ok(fp) => truncate_chars(&fp, 512),
                    Err(e) => { warns.push(format!("Skipped series '{}': {e}", s.title)); sk += 1; continue; }
                };
                let mut lookups = Vec::new();
                if s.tvdb_id > 0 { lookups.push(("tvdb", s.tvdb_id.to_string())); }
                if let Some(tid) = s.tmdb_id.filter(|&id| id > 0) { lookups.push(("tmdb_tv", tid.to_string())); }
                if let Some(imdb) = s.imdb_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) { lookups.push(("imdb", imdb.to_string())); }

                let item_mt = if mapping.library_media_type == "anime" { "anime" } else { "series" };
                let src_tvdb = (s.tvdb_id > 0).then_some(s.tvdb_id);
                let media_item_id = if let Some(id) = find_media_item_by_ext(tx, &lookups, item_mt, src_tvdb).await? { ir += 1; id } else {
                    let sort_title = s.sort_title.as_deref().map(str::trim).filter(|v| !v.is_empty())
                        .map(str::to_ascii_lowercase).unwrap_or_else(|| s.title.to_ascii_lowercase());
                    let inserted = media_items::ActiveModel {
                        media_type: Set(item_mt.to_string()),
                        title: Set(truncate_chars(s.title.trim(), 255)),
                        sort_title: Set(truncate_chars(&sort_title, 255)),
                        year: Set(s.year.filter(|&y| y > 0)),
                        overview: Set(clean_opt_str(s.overview)),
                        status: Set(normalize_series_status(s.status.as_deref())),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }.insert(tx).await?;
                    for (prov, ext) in &lookups { ensure_external_id_tx(tx, inserted.id, prov, ext).await?; }
                    series_details::ActiveModel {
                        media_item_id: Set(inserted.id),
                        series_type: Set(normalize_series_type(&s.series_type).to_string()),
                        network_name: Set(truncate_opt(clean_opt_str(s.network), 128)),
                        air_time: Set(truncate_opt(clean_opt_str(s.air_time), 32)),
                        episode_ordering: Set("tvdb_aired".to_string()),
                        ..Default::default()
                    }.insert(tx).await?;
                    need_refresh.push(inserted.id); ic += 1; inserted.id
                };
                sid_map.insert(s.id, media_item_id);

                let (existing_vt_id, resolved_label) = resolve_target_for_mapping_tx(
                    tx, mapping.library_id, media_item_id, mapping.root_folder_id,
                    &folder_path, &mapping.version_label, ArrSourceKind::Sonarr,
                ).await?;
                let monitor_new_items = match s.monitor_new_items.as_deref().map(str::to_ascii_lowercase).as_deref() { Some("none") => "none", _ => "all" };
                let target_id = if let Some(vt_id) = existing_vt_id { tr += 1; vt_id } else {
                    let inserted = version_targets::ActiveModel {
                        media_item_id: Set(media_item_id),
                        library_id: Set(mapping.library_id),
                        root_folder_id: Set(mapping.root_folder_id),
                        label: Set(resolved_label),
                        folder_path: Set(folder_path),
                        quality_profile_id: Set(prof_map.get(&s.quality_profile_id).copied()),
                        monitored: Set(s.monitored && cutover_mode != ArrCutoverMode::ImportUnmonitored),
                        monitor_preset: Set("all".to_string()),
                        monitor_new_items: Set(monitor_new_items.to_string()),
                        preferred_language: Set(prof_langs.get(&s.quality_profile_id).cloned()),
                        minimum_availability: Set("released".to_string()),
                        use_season_folders: Set(s.season_folder),
                        source_kind: Set("arr_api".to_string()),
                        routing_mode: Set("pinned".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }.insert(tx).await?;
                    tc += 1; inserted.id
                };
                tid_map.insert(s.id, target_id);
                attach_target_tags_tx(tx, target_id, &s.tags, &tag_map).await?;

                let season_monitored: HashMap<i32, bool> = s.seasons.iter().map(|sn| (sn.season_number, sn.monitored)).collect();
                let mut season_ids: HashMap<i32, i64> = seasons::Entity::find().filter(seasons::Column::MediaItemId.eq(media_item_id)).all(tx).await?
                    .into_iter().map(|r| (r.season_number, r.id)).collect();
                let mut existing_eps: HashMap<(i32, i32), i64> = episodes::Entity::find().filter(episodes::Column::MediaItemId.eq(media_item_id)).all(tx).await?
                    .into_iter().map(|r| ((r.season_number, r.episode_number), r.id)).collect();
                let mut existing_vtes: BTreeSet<i64> = version_target_episodes::Entity::find().filter(version_target_episodes::Column::VersionTargetId.eq(target_id)).all(tx).await?
                    .into_iter().map(|r| r.episode_id).collect();
                let mut file_to_local_eps: HashMap<i64, Vec<i64>> = HashMap::new();

                for ep in local_eps.get(&s.id).cloned().unwrap_or_default() {
                    let season_id = if let Some(&id) = season_ids.get(&ep.season_number) { id } else {
                        let created = seasons::ActiveModel { media_item_id: Set(media_item_id), season_number: Set(ep.season_number), ..Default::default() }.insert(tx).await?;
                        season_ids.insert(ep.season_number, created.id); created.id
                    };
                    let local_ep_id = if let Some(&id) = existing_eps.get(&(ep.season_number, ep.episode_number)) { id } else {
                        let created = episodes::ActiveModel {
                            media_item_id: Set(media_item_id), season_id: Set(season_id),
                            season_number: Set(ep.season_number), episode_number: Set(ep.episode_number),
                            absolute_number: Set(ep.absolute_episode_number),
                            title: Set(truncate_opt(clean_opt_str(ep.title), 255)),
                            overview: Set(clean_opt_str(ep.overview)),
                            air_date: Set(truncate_opt(clean_opt_str(ep.air_date), 16)),
                            air_timestamp: Set(parse_rfc3339_opt(ep.air_date_utc.as_deref())),
                            runtime_mins: Set(ep.runtime.filter(|&r| r > 0)),
                            ..Default::default()
                        }.insert(tx).await?;
                        existing_eps.insert((ep.season_number, ep.episode_number), created.id); created.id
                    };
                    eid_map.insert(ep.id, local_ep_id);
                    let s_mon = season_monitored.get(&ep.season_number).copied().unwrap_or(true);
                    if existing_vtes.insert(local_ep_id) {
                        version_target_episodes::ActiveModel {
                            version_target_id: Set(target_id), episode_id: Set(local_ep_id),
                            monitored: Set(s_mon && ep.monitored && cutover_mode != ArrCutoverMode::ImportUnmonitored),
                            has_file: Set(false), cutoff_met: Set(false),
                        }.insert(tx).await?;
                    }
                    if let Some(arr_fid) = ep.episode_file_id.filter(|&id| id > 0) {
                        file_to_local_eps.entry(arr_fid).or_default().push(local_ep_id);
                    }
                }

                for ef in local_files.get(&s.id).cloned().unwrap_or_default() {
                    let rel = match validate_arr_relative_path(&ef.relative_path) {
                        Ok(r) if r.chars().count() <= 512 => r,
                        Ok(_) => { warns.push(format!("Skipped episode file for '{}': relative_path exceeds 512 chars", s.title)); continue; }
                        Err(reason) => { warns.push(format!("Skipped episode file for '{}': {reason}", s.title)); continue; }
                    };
                    let mapped = map_arr_media_file_fields(
                        &rel, ef.size, ef.scene_name.as_deref(), ef.original_file_path.as_deref(),
                        ef.release_group.as_deref(), None, &ef.quality, ef.custom_format_score,
                        &ef.indexer_flags.0, ef.media_info.as_ref(),
                    );
                    let (local_fid, created) = insert_or_reuse_media_file_tx(tx, target_id, mapped, parse_rfc3339_opt(ef.date_added.as_deref()).unwrap_or(now)).await?;
                    if created { fc += 1; } else { fr += 1; }
                    if let Some(ep_ids) = file_to_local_eps.get(&ef.id) {
                        let mut links: BTreeSet<i64> = media_file_episodes::Entity::find()
                            .filter(media_file_episodes::Column::MediaFileId.eq(local_fid))
                            .all(tx).await?.into_iter().map(|r| r.episode_id).collect();
                        for &eid in ep_ids {
                            if links.insert(eid) {
                                media_file_episodes::ActiveModel { media_file_id: Set(local_fid), episode_id: Set(eid) }.insert(tx).await?;
                            }
                        }
                    }
                }
                let eff_qp = version_targets::Entity::find_by_id(target_id)
                    .one(tx).await?.and_then(|v| v.quality_profile_id)
                    .and_then(|pid| profs.get(&pid));
                let _ = recompute_target_rollups_with_policy(tx, VersionTargetId::new(target_id), eff_qp, rs.as_ref(), false, None).await?;
            }
            Ok::<_, CoreError>((sid_map, tid_map, eid_map, need_refresh, ic, ir, tc, tr, fc, fr, sk, warns))
        })
    }).await?;

    report.media_items.to_create += ic; report.media_items.to_merge_or_reuse += ir; report.media_items.to_skip += sk;
    report.version_targets.to_create += tc; report.version_targets.to_merge_or_reuse += tr;
    report.media_files.to_create += fc; report.media_files.to_merge_or_reuse += fr;
    report.warnings.extend(warns);
    Ok(CatalogChunkResult {
        media_id_map: sid_map,
        target_id_map: tid_map,
        ep_id_map: eid_map,
        need_refresh_ids: need_refresh,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn commit_exclusions_and_blocklist(
    db: &DbPools,
    kind: ArrSourceKind,
    exclusion_media_type: &'static str,
    exclusions: &[ArrImportExclusion],
    blocklist: &[ArrBlocklistRecord],
    media_id_map: &HashMap<i64, i64>,
    ep_id_map: &HashMap<i64, i64>,
    report: &mut ArrMigrationReport,
) -> Result<(), CoreError> {
    let (excl, bl, mid_map, eid_map) = (exclusions.to_vec(), blocklist.to_vec(), media_id_map.clone(), ep_id_map.clone());
    let mt = exclusion_media_type;

    let (ex_c, ex_r, ex_s, bl_c, bl_r, bl_s) = db.write_tx_retry(|tx| {
        let (excl, bl, mid_map, eid_map) = (excl.clone(), bl.clone(), mid_map.clone(), eid_map.clone());
        Box::pin(async move {
            let now = Utc::now().fixed_offset();
            let (mut ex_c, mut ex_r, mut ex_s, mut bl_c, mut bl_r, mut bl_s) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
            for ex in excl {
                let (tmdb_id, tvdb_id) = (ex.tmdb_id.filter(|&id| id > 0), ex.tvdb_id.filter(|&id| id > 0));
                if tmdb_id.is_none() && tvdb_id.is_none() { ex_s += 1; continue; }
                let dup_tmdb = if let Some(tid) = tmdb_id {
                    import_exclusions::Entity::find().filter(import_exclusions::Column::MediaType.eq(mt)).filter(import_exclusions::Column::TmdbId.eq(tid)).one(tx).await?.is_some()
                } else { false };
                let dup_tvdb = if !dup_tmdb && let Some(vid) = tvdb_id {
                    import_exclusions::Entity::find().filter(import_exclusions::Column::MediaType.eq(mt)).filter(import_exclusions::Column::TvdbId.eq(vid)).one(tx).await?.is_some()
                } else { false };
                if dup_tmdb || dup_tvdb { ex_r += 1; continue; }
                import_exclusions::ActiveModel {
                    media_type: Set(mt.to_string()), tmdb_id: Set(tmdb_id), tvdb_id: Set(tvdb_id),
                    title: Set(truncate_chars(ex.title.trim(), 255)), year: Set(ex.movie_year.filter(|&y| y > 0)),
                    created_at: Set(now), ..Default::default()
                }.insert(tx).await?;
                ex_c += 1;
            }
            for b in bl {
                let title = truncate_chars(b.source_title.trim(), 512);
                if title.is_empty() { bl_s += 1; continue; }
                let local_mid = b.movie_id.or(b.series_id).and_then(|sid| mid_map.get(&sid).copied());
                let mut q = download_blocklist::Entity::find().filter(download_blocklist::Column::ReleaseTitle.eq(title.as_str()));
                q = match local_mid {
                    Some(mid) => q.filter(download_blocklist::Column::MediaItemId.eq(mid)),
                    None => q.filter(download_blocklist::Column::MediaItemId.is_null()),
                };
                if q.one(tx).await?.is_some() { bl_r += 1; continue; }
                let inserted = download_blocklist::ActiveModel {
                    media_item_id: Set(local_mid),
                    indexer_name: Set(truncate_opt(clean_opt_str(b.indexer), 128)),
                    protocol: Set(normalize_blocklist_protocol(&b.protocol).to_string()),
                    release_title: Set(title),
                    download_id: Set(None),
                    reason: Set(clean_opt_str(b.message).unwrap_or_else(|| format!("Migrated from {}", kind.display_name()))),
                    created_at: Set(parse_rfc3339_opt(b.date.as_deref()).unwrap_or(now)),
                    ..Default::default()
                }.insert(tx).await?;
                let mut seen_ep_ids = BTreeSet::new();
                for src_eid in b.episode_ids {
                    if let Some(&local_eid) = eid_map.get(&src_eid)
                        && seen_ep_ids.insert(local_eid)
                    {
                        download_blocklist_episodes::ActiveModel { blocklist_id: Set(inserted.id), episode_id: Set(local_eid) }.insert(tx).await?;
                    }
                }
                bl_c += 1;
            }
            Ok::<_, CoreError>((ex_c, ex_r, ex_s, bl_c, bl_r, bl_s))
        })
    }).await?;

    report.exclusions.to_create += ex_c; report.exclusions.to_merge_or_reuse += ex_r; report.exclusions.to_skip += ex_s;
    report.blocklist.to_create += bl_c; report.blocklist.to_merge_or_reuse += bl_r; report.blocklist.to_skip += bl_s;
    Ok(())
}

//! Real-time release push evaluation and grabbing (`AcquisitionService::evaluate_and_push_release`).
//!
//! Owns Autobrr / Arr v3 `/release/push` validation, external-ID and normalized-title target
//! matching, quality/CF/release-profile/blocklist/upgrade/claim evaluation, and delayed/immediate
//! grab dispatch. Does *not* own HTTP routing (`marquee-arr-v3`) or RSS polling (`rss_sync`).
//! Invariants: blocks in `read_only_mode`, enforces SSRF/scheme validation, and never leaks URL secrets.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Utc};
use marquee_db::entities::{
    active_download_claims, download_blocklist, download_clients, episodes, indexer_tags, indexers,
    libraries, media_aliases, media_external_ids, media_file_episodes, media_files, media_items,
    movie_details, version_target_episodes, version_target_tags, version_targets,
};
use marquee_domain::parser::{
    parse_release_name, release_matches_target_edition, release_matches_target_language,
};
use marquee_domain::quality::release_profiles::evaluate_release_profiles;
use marquee_domain::quality::{
    MatchedFormat, QualityProfile, ScoreContext, effective_profile_for_target_language,
    resolve_quality_name, score_release_with_context,
};
use marquee_domain::{
    DownloadClientId, DownloadProtocol, EpisodeId, FreeleechMode, IndexerId, LibraryId, MediaType,
    TagId, VersionTargetId,
};
use marquee_integrations::downloads::extract_magnet_infohash;
use marquee_integrations::http::{
    redact_url_secrets, redact_urls_in_text, reject_cloud_metadata_url,
};
use marquee_integrations::indexers::RawRelease;
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};
use serde::Serialize;

use crate::acquisition::grab::{
    GrabOutcome, GrabReleaseRequest, build_claim_keys, dedup_episode_ids,
    validate_grab_download_url,
};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE, clean_opt, validate_required_name};
use crate::error::CoreError;
use crate::quality::profile_view_to_domain;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::auto_sweep::{is_episode_pre_air, is_movie_pre_air};
use super::indexer_matches_target_tags;
use super::matching::{
    ExternalIdLookup, ItemExternalIds, UpgradeTargetContext, candidate_eval_for_upgrade,
    evaluate_upgrade_over_target, looks_like_tv_release, match_release_to_item_episodes,
    normalize_candidate_size_bytes, normalized_title_variants, release_external_id_matches,
};

const MAX_PUSH_URL_LEN: usize = 8192;
const MAX_PUSH_INFO_URL_LEN: usize = 2048;

/// Input payload for real-time release pushing (Autobrr / Arr v3 `POST /release/push`).
#[derive(Debug, Clone)]
pub struct PushReleaseRequest {
    pub title: String,
    pub download_url: String,
    pub protocol: DownloadProtocol,
    pub publish_date: Option<DateTime<Utc>>,
    pub guid: Option<String>,
    pub size_bytes: Option<i64>,
    pub indexer: Option<String>,
    pub indexer_id: Option<IndexerId>,
    pub download_client_id: Option<DownloadClientId>,
    pub info_url: Option<String>,
    pub magnet_url: Option<String>,
    pub seeders: Option<i32>,
    pub leechers: Option<i32>,
    pub indexer_flags: Option<u32>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<i64>,
    pub tvdb_id: Option<i64>,
    pub media_type_filter: Option<Vec<MediaType>>,
    pub library_id_filter: Option<LibraryId>,
}

/// Evaluation and grab outcome for a pushed release against a matched target (or rejection stub).
#[derive(Debug, Clone, Serialize)]
pub struct PushReleaseOutcome {
    pub guid: String,
    pub title: String,
    pub protocol: DownloadProtocol,
    pub download_url_redacted: String,
    pub info_url: Option<String>,
    pub size_bytes: Option<u64>,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: String,
    pub seeders: Option<i32>,
    pub leechers: Option<i32>,
    pub flags: Vec<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub age_hours: Option<f64>,
    pub quality: String,
    pub quality_rank: Option<usize>,
    pub matched_formats: Vec<MatchedFormat>,
    pub custom_format_score: i32,
    pub version_target_id: Option<VersionTargetId>,
    pub media_type: Option<MediaType>,
    pub matched_episode_ids: Vec<EpisodeId>,
    pub is_season_pack: bool,
    pub approved: bool,
    pub rejected: bool,
    pub rejections: Vec<String>,
    pub grabbed: bool,
    pub delayed: bool,
}

fn decode_arr_indexer_flags(mask: Option<u32>) -> (Vec<String>, bool) {
    const FLAG_BITS: &[(u32, &str)] = &[
        (1, "freeleech"),
        (2, "halfleech"),
        (4, "doubleupload"),
        (8, "ptp_golden"),
        (16, "ptp_approved"),
        (32, "internal"),
        (64, "scene"),
        (128, "freeleech75"),
        (256, "freeleech25"),
        (512, "nuked"),
    ];
    let Some(bits) = mask else {
        return (Vec::new(), false);
    };
    let mut flags = Vec::new();
    for &(bit, name) in FLAG_BITS {
        if (bits & bit) != 0 {
            flags.push(name.to_string());
        }
    }
    (flags, (bits & 1) != 0)
}

fn validate_optional_info_url(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > MAX_PUSH_INFO_URL_LEN || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "info_url is too long or contains control characters",
            Some("info_url"),
        ));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| CoreError::validation(format!("Invalid info_url: {e}"), Some("info_url")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::validation(
            format!("Unsupported info_url scheme '{}'", parsed.scheme()),
            Some("info_url"),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(CoreError::validation(
            "info_url missing host",
            Some("info_url"),
        ));
    }
    reject_cloud_metadata_url(trimmed).map_err(|e| {
        CoreError::validation(
            format!("Blocked info_url: {}", redact_urls_in_text(&e.to_string())),
            Some("info_url"),
        )
    })?;
    Ok(Some(redact_url_secrets(trimmed)))
}

fn validate_optional_magnet_url(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > MAX_PUSH_URL_LEN {
        return Err(CoreError::validation(
            "magnet_url exceeds maximum length",
            Some("magnet_url"),
        ));
    }
    validate_grab_download_url(DownloadProtocol::Torrent, trimmed).map_err(|e| match e {
        CoreError::Validation { message, .. } => {
            CoreError::validation(message.replace("download_url", "magnet_url"), Some("magnet_url"))
        }
        other => other,
    })?;
    Ok(Some(trimmed.to_string()))
}

fn unknown_target_rejection(
    media_type_filter: Option<&[MediaType]>,
    looks_like_tv: bool,
) -> String {
    match media_type_filter {
        Some([MediaType::Movie]) => "Unknown Movie".to_string(),
        Some(types)
            if !types.is_empty()
                && types
                    .iter()
                    .all(|t| matches!(t, MediaType::Series | MediaType::Anime)) =>
        {
            "Unknown Series".to_string()
        }
        _ if looks_like_tv => "Unknown Series".to_string(),
        _ => "Unknown Movie".to_string(),
    }
}

impl AcquisitionService {
    /// Evaluates a real-time pushed release (e.g., from Autobrr) against monitored targets in scope,
    /// running full quality/CF/release-profile/blocklist/upgrade/claim checks and calling
    /// [`Self::hold_or_grab_release`] for each approved target.
    pub async fn evaluate_and_push_release(
        &self,
        req: PushReleaseRequest,
    ) -> Result<Vec<PushReleaseOutcome>, CoreError> {
        if crate::media_fs::load_media_management_config(&self.config_store)
            .await?
            .read_only_mode
        {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; release push grabs are blocked".to_string(),
            ));
        }

        let title = validate_required_name(&req.title, 512, "title")?;
        let download_url = req.download_url.trim().to_string();
        if download_url.chars().count() > MAX_PUSH_URL_LEN {
            return Err(CoreError::validation(
                "download_url exceeds maximum length",
                Some("download_url"),
            ));
        }
        validate_grab_download_url(req.protocol, &download_url)?;
        let info_url_redacted = validate_optional_info_url(req.info_url.as_deref())?;
        let magnet_url = validate_optional_magnet_url(req.magnet_url.as_deref())?;

        let now = Utc::now();
        let download_url_redacted = redact_url_secrets(&download_url);
        let guid = clean_opt(req.guid.clone(), 512)
            .map(|g| redact_url_secrets(&g))
            .unwrap_or_else(|| download_url_redacted.clone());
        let info_hash = extract_magnet_infohash(&download_url)
            .or_else(|| magnet_url.as_deref().and_then(extract_magnet_infohash));
        let size_u64 = req
            .size_bytes
            .and_then(|s| u64::try_from(s).ok())
            .filter(|&s| s > 0);
        let age_hours = req
            .publish_date
            .map(|pub_dt| ((now - pub_dt).num_seconds().max(0) as f64) / 3600.0);
        let (flags, is_freeleech) = decode_arr_indexer_flags(req.indexer_flags);
        let parsed = parse_release_name(&title);
        let parsed_quality = resolve_quality_name(&parsed);
        let looks_like_tv = looks_like_tv_release(&parsed, &[]);

        let raw_rel = RawRelease {
            guid: guid.clone(),
            title: title.clone(),
            download_url: download_url.clone(),
            info_url: info_url_redacted.clone(),
            protocol: req.protocol,
            size_bytes: size_u64,
            seeders: req.seeders,
            leechers: req.leechers,
            peers: None,
            grabs: None,
            info_hash: info_hash.clone(),
            published_at: req.publish_date,
            age_hours,
            imdb_id: clean_opt(req.imdb_id.clone(), 32),
            tmdb_id: req
                .tmdb_id
                .filter(|&v| v > 0)
                .and_then(|v| i32::try_from(v).ok()),
            tvdb_id: req
                .tvdb_id
                .filter(|&v| v > 0)
                .and_then(|v| i32::try_from(v).ok()),
            categories: Vec::new(),
            is_freeleech,
            download_volume_factor: None,
            flags: flags.clone(),
            language: None,
        };

        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();

        // Phase 1: Read-only catalog & indexer/client lookup.
        let (
            matched_indexer,
            idx_tags,
            validated_client_id,
            scoped_targets,
            items_by_id,
            alias_map,
            ext_ids_by_item,
            ext_lookup,
        ) = {
            let conn = self.db.read().conn();

            let matched_indexer = if let Some(iid) = req.indexer_id {
                indexers::Entity::find_by_id(iid.as_i64()).one(conn).await?
            } else if let Some(ref raw_name) = req.indexer {
                let needle = raw_name.trim();
                if needle.is_empty() {
                    None
                } else {
                    indexers::Entity::find()
                        .all(conn)
                        .await?
                        .into_iter()
                        .find(|i| i.name.eq_ignore_ascii_case(needle))
                }
            } else {
                None
            };

            let idx_tags: Vec<TagId> = if let Some(ref idx_row) = matched_indexer {
                indexer_tags::Entity::find()
                    .filter(indexer_tags::Column::IndexerId.eq(idx_row.id))
                    .all(conn)
                    .await?
                    .into_iter()
                    .map(|jt| TagId::new(jt.tag_id))
                    .collect()
            } else {
                Vec::new()
            };

            let validated_client_id = if let Some(cid) = req.download_client_id {
                match download_clients::Entity::find_by_id(cid.as_i64())
                    .one(conn)
                    .await?
                {
                    Some(c) if c.enabled && c.protocol == req.protocol.as_str() => {
                        Some(DownloadClientId::new(c.id))
                    }
                    Some(c) => {
                        tracing::warn!(
                            download_client_id = c.id,
                            client_enabled = c.enabled,
                            client_protocol = %c.protocol,
                            release_protocol = %req.protocol,
                            "Ignoring push release download_client_id override because client is disabled or protocol mismatches"
                        );
                        None
                    }
                    None => {
                        tracing::warn!(
                            download_client_id = cid.as_i64(),
                            "Ignoring unknown push release download_client_id override"
                        );
                        None
                    }
                }
            } else {
                None
            };

            let all_libs = libraries::Entity::find().all(conn).await?;
            let allowed_lib_ids: Vec<i64> = all_libs
                .into_iter()
                .filter(|lib| {
                    if let Some(req_lib) = req.library_id_filter
                        && lib.id != req_lib.as_i64()
                    {
                        return false;
                    }
                    if let Some(ref allowed_types) = req.media_type_filter {
                        let Ok(mt) = lib.media_type.parse::<MediaType>() else {
                            return false;
                        };
                        if !allowed_types.contains(&mt) {
                            return false;
                        }
                    }
                    true
                })
                .map(|l| l.id)
                .collect();

            if allowed_lib_ids.is_empty() {
                (
                    matched_indexer,
                    idx_tags,
                    validated_client_id,
                    Vec::new(),
                    HashMap::new(),
                    HashMap::new(),
                    HashMap::new(),
                    ExternalIdLookup::default(),
                )
            } else {
                let mut scoped_targets = Vec::new();
                for chunk in allowed_lib_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    scoped_targets.extend(
                        version_targets::Entity::find()
                            .filter(version_targets::Column::LibraryId.is_in(chunk.iter().copied()))
                            .order_by_asc(version_targets::Column::Id)
                            .all(conn)
                            .await?,
                    );
                }

                let item_ids: Vec<i64> = scoped_targets
                    .iter()
                    .map(|t| t.media_item_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();

                let mut items_by_id: HashMap<i64, media_items::Model> = HashMap::new();
                for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    for item in media_items::Entity::find()
                        .filter(media_items::Column::Id.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?
                    {
                        items_by_id.insert(item.id, item);
                    }
                }

                let mut alias_map: HashMap<String, Vec<i64>> = HashMap::new();
                for item in items_by_id.values() {
                    for norm in normalized_title_variants(&item.title) {
                        alias_map.entry(norm).or_default().push(item.id);
                    }
                }
                for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    for alias in media_aliases::Entity::find()
                        .filter(media_aliases::Column::MediaItemId.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?
                    {
                        for norm in normalized_title_variants(&alias.alias) {
                            alias_map.entry(norm).or_default().push(alias.media_item_id);
                        }
                    }
                }

                let mut ext_by_item_rows: HashMap<i64, Vec<media_external_ids::Model>> =
                    HashMap::new();
                for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    for row in media_external_ids::Entity::find()
                        .filter(
                            media_external_ids::Column::MediaItemId.is_in(chunk.iter().copied()),
                        )
                        .all(conn)
                        .await?
                    {
                        ext_by_item_rows
                            .entry(row.media_item_id)
                            .or_default()
                            .push(row);
                    }
                }
                let mut ext_ids_by_item: HashMap<i64, ItemExternalIds> = HashMap::new();
                let mut ext_lookup = ExternalIdLookup::default();
                for (iid, rows) in ext_by_item_rows {
                    let parsed_ext = ItemExternalIds::from_rows(&rows);
                    for v in &parsed_ext.tmdb_ids {
                        ext_lookup.tmdb.entry(*v).or_default().push(iid);
                    }
                    for v in &parsed_ext.tvdb_ids {
                        ext_lookup.tvdb.entry(*v).or_default().push(iid);
                    }
                    for v in &parsed_ext.imdb_ids {
                        ext_lookup.imdb.entry(v.clone()).or_default().push(iid);
                    }
                    ext_ids_by_item.insert(iid, parsed_ext);
                }

                (
                    matched_indexer,
                    idx_tags,
                    validated_client_id,
                    scoped_targets,
                    items_by_id,
                    alias_map,
                    ext_ids_by_item,
                    ext_lookup,
                )
            }
        };

        let effective_indexer_id = matched_indexer.as_ref().map(|i| IndexerId::new(i.id));
        let effective_indexer_name = clean_opt(req.indexer.clone(), 128)
            .or_else(|| matched_indexer.as_ref().map(|i| i.name.clone()))
            .unwrap_or_default();

        let make_rejected_stub =
            |target_id: Option<VersionTargetId>,
             media_type: Option<MediaType>,
             rejections: Vec<String>| PushReleaseOutcome {
                guid: guid.clone(),
                title: title.clone(),
                protocol: req.protocol,
                download_url_redacted: download_url_redacted.clone(),
                info_url: info_url_redacted.clone(),
                size_bytes: size_u64,
                indexer_id: effective_indexer_id,
                indexer_name: effective_indexer_name.clone(),
                seeders: req.seeders,
                leechers: req.leechers,
                flags: flags.clone(),
                published_at: req.publish_date,
                age_hours,
                quality: parsed_quality.clone(),
                quality_rank: None,
                matched_formats: Vec::new(),
                custom_format_score: 0,
                version_target_id: target_id,
                media_type,
                matched_episode_ids: Vec::new(),
                is_season_pack: false,
                approved: false,
                rejected: true,
                rejections,
                grabbed: false,
                delayed: false,
            };

        if scoped_targets.is_empty() {
            return Ok(vec![make_rejected_stub(
                None,
                None,
                vec![unknown_target_rejection(
                    req.media_type_filter.as_deref(),
                    looks_like_tv,
                )],
            )]);
        }

        // Phase 2: Match candidate media items (prefer exact external ID match over title match).
        let ext_matched_ids = ext_lookup.find_matches(&raw_rel);
        let mut candidate_item_ids: BTreeSet<i64> = if !ext_matched_ids.is_empty() {
            ext_matched_ids.iter().copied().collect()
        } else {
            let mut ids = BTreeSet::new();
            for variant in normalized_title_variants(&parsed.title) {
                if let Some(found) = alias_map.get(&variant) {
                    ids.extend(found.iter().copied());
                }
            }
            ids
        };

        candidate_item_ids.retain(|item_id| {
            let Some(item) = items_by_id.get(item_id) else {
                return false;
            };
            if item.media_type == "movie" && looks_like_tv {
                return false;
            }
            if let Some(ext) = ext_ids_by_item.get(item_id)
                && release_external_id_matches(ext, &raw_rel) == Some(false)
            {
                return false;
            }
            let ext_confirmed = ext_matched_ids.contains(item_id);
            if !ext_confirmed
                && let (Some(ry), Some(iy)) = (parsed.year, item.year)
                && (ry - iy).abs() > 1
            {
                return false;
            }
            true
        });

        if candidate_item_ids.is_empty() {
            return Ok(vec![make_rejected_stub(
                None,
                None,
                vec![unknown_target_rejection(
                    req.media_type_filter.as_deref(),
                    looks_like_tv,
                )],
            )]);
        }

        let mut targets_by_item: HashMap<i64, Vec<version_targets::Model>> = HashMap::new();
        for t in scoped_targets {
            if candidate_item_ids.contains(&t.media_item_id) {
                targets_by_item.entry(t.media_item_id).or_default().push(t);
            }
        }

        let mut matched_monitored: Vec<(&media_items::Model, version_targets::Model)> = Vec::new();
        let mut first_unmonitored: Option<(VersionTargetId, Option<MediaType>)> = None;
        for item_id in &candidate_item_ids {
            let Some(item) = items_by_id.get(item_id) else {
                continue;
            };
            let Some(item_targets) = targets_by_item.remove(item_id) else {
                continue;
            };
            let mt = item.media_type.parse::<MediaType>().ok();
            for target in item_targets {
                if target.monitored {
                    matched_monitored.push((item, target));
                } else if first_unmonitored.is_none() {
                    first_unmonitored = Some((VersionTargetId::new(target.id), mt));
                }
            }
        }

        if matched_monitored.is_empty() {
            let (tid, mt) = first_unmonitored.unwrap_or((VersionTargetId::new(0), None));
            let tid_opt = (tid.as_i64() > 0).then_some(tid);
            return Ok(vec![make_rejected_stub(
                tid_opt,
                mt,
                vec!["Not monitored".to_string()],
            )]);
        }

        // Phase 3: Load quality ruleset, profiles, bad groups, and per-target evaluation state.
        let ruleset = self.quality.compiled_ruleset().await?;
        let global_limits = self.quality.global_size_limits().await?;
        let mut profiles_cache: HashMap<i64, QualityProfile> = HashMap::new();
        for prof in self.quality.list_profiles().await? {
            let effective = profile_view_to_domain(&prof).with_global_size_limits(&global_limits);
            profiles_cache.insert(prof.id.as_i64(), effective);
        }
        let bad_groups = self.quality.active_bad_groups().await;

        let matched_item_ids: Vec<i64> = matched_monitored
            .iter()
            .map(|(item, _)| item.id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let matched_target_ids: Vec<i64> = matched_monitored.iter().map(|(_, t)| t.id).collect();

        let (
            tags_by_target,
            block_titles,
            block_hashes,
            movie_details_by_item,
            episodes_by_item,
            existing_by_target,
            file_ep_by_target,
            ep_mon_by_target,
        ) = {
            let conn = self.db.read().conn();

            let mut tags_by_target: HashMap<i64, Vec<TagId>> = HashMap::new();
            for chunk in matched_target_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for jt in version_target_tags::Entity::find()
                    .filter(version_target_tags::Column::VersionTargetId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    tags_by_target
                        .entry(jt.version_target_id)
                        .or_default()
                        .push(TagId::new(jt.tag_id));
                }
            }

            let mut blocklist_rows = download_blocklist::Entity::find()
                .filter(download_blocklist::Column::MediaItemId.is_null())
                .all(conn)
                .await?;
            for chunk in matched_item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                blocklist_rows.extend(
                    download_blocklist::Entity::find()
                        .filter(download_blocklist::Column::MediaItemId.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?,
                );
            }
            let mut block_titles: HashMap<Option<i64>, HashSet<String>> = HashMap::new();
            let mut block_hashes: HashMap<Option<i64>, HashSet<String>> = HashMap::new();
            for b in blocklist_rows {
                block_titles
                    .entry(b.media_item_id)
                    .or_default()
                    .insert(b.release_title.trim().to_ascii_lowercase());
                if let Some(h) = b.download_id.as_deref() {
                    let h_norm = h.trim().to_ascii_lowercase();
                    if !h_norm.is_empty() {
                        block_hashes
                            .entry(b.media_item_id)
                            .or_default()
                            .insert(h_norm);
                    }
                }
            }

            let mut movie_details_by_item: HashMap<i64, movie_details::Model> = HashMap::new();
            if auto_cfg.broadcast_pre_air_guard_enabled {
                for chunk in matched_item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    for md in movie_details::Entity::find()
                        .filter(movie_details::Column::MediaItemId.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?
                    {
                        movie_details_by_item.insert(md.media_item_id, md);
                    }
                }
            }

            let mut episodes_by_item: HashMap<i64, Vec<episodes::Model>> = HashMap::new();
            let episodic_item_ids: Vec<i64> = matched_monitored
                .iter()
                .filter(|(item, _)| item.media_type != "movie")
                .map(|(item, _)| item.id)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            for chunk in episodic_item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for ep in episodes::Entity::find()
                    .filter(episodes::Column::MediaItemId.is_in(chunk.iter().copied()))
                    .order_by_asc(episodes::Column::SeasonNumber)
                    .order_by_asc(episodes::Column::EpisodeNumber)
                    .all(conn)
                    .await?
                {
                    episodes_by_item.entry(ep.media_item_id).or_default().push(ep);
                }
            }

            let mut existing_by_target: HashMap<i64, Vec<media_files::Model>> = HashMap::new();
            let mut all_file_ids: Vec<i64> = Vec::new();
            let mut file_to_target: HashMap<i64, i64> = HashMap::new();
            for chunk in matched_target_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for f in media_files::Entity::find()
                    .filter(media_files::Column::VersionTargetId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    all_file_ids.push(f.id);
                    file_to_target.insert(f.id, f.version_target_id);
                    existing_by_target
                        .entry(f.version_target_id)
                        .or_default()
                        .push(f);
                }
            }

            let mut file_ep_by_target: HashMap<i64, HashMap<i64, Vec<i64>>> = HashMap::new();
            for chunk in all_file_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for j in media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    if let Some(&tid) = file_to_target.get(&j.media_file_id) {
                        file_ep_by_target
                            .entry(tid)
                            .or_default()
                            .entry(j.media_file_id)
                            .or_default()
                            .push(j.episode_id);
                    }
                }
            }

            let mut ep_mon_by_target: HashMap<i64, HashMap<i64, bool>> = HashMap::new();
            for chunk in matched_target_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for vte in version_target_episodes::Entity::find()
                    .filter(
                        version_target_episodes::Column::VersionTargetId
                            .is_in(chunk.iter().copied()),
                    )
                    .all(conn)
                    .await?
                {
                    ep_mon_by_target
                        .entry(vte.version_target_id)
                        .or_default()
                        .insert(vte.episode_id, vte.monitored);
                }
            }

            (
                tags_by_target,
                block_titles,
                block_hashes,
                movie_details_by_item,
                episodes_by_item,
                existing_by_target,
                file_ep_by_target,
                ep_mon_by_target,
            )
        };

        let title_lower = title.to_ascii_lowercase();
        let hash_lower = info_hash.as_deref().map(|h| h.trim().to_ascii_lowercase());
        let empty_fmap: HashMap<i64, Vec<i64>> = HashMap::new();
        let empty_mon: HashMap<i64, bool> = HashMap::new();
        let mut seadex_by_item: HashMap<
            i64,
            Option<marquee_integrations::quality_sync::SeaDexEntry>,
        > = HashMap::new();

        // Phase 4: Evaluate each matched monitored target and grab/hold when approved.
        let mut outcomes = Vec::with_capacity(matched_monitored.len());
        for (item, target) in matched_monitored {
            let mut rejections = Vec::new();
            let media_type = item.media_type.parse::<MediaType>().ok();
            let tag_ids = tags_by_target
                .get(&target.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let is_blocklisted = [None, Some(item.id)].into_iter().any(|scope_id| {
                block_titles
                    .get(&scope_id)
                    .is_some_and(|set| set.contains(&title_lower))
                    || hash_lower.as_deref().is_some_and(|h| {
                        block_hashes
                            .get(&scope_id)
                            .is_some_and(|set| set.contains(h))
                    })
            });
            if is_blocklisted {
                rejections.push("Release is on the download blocklist".to_string());
            }

            if let Some(ref idx_row) = matched_indexer {
                if !indexer_matches_target_tags(&idx_tags, tag_ids) {
                    rejections.push("Indexer tags do not match target tags".to_string());
                }
                if req.protocol == DownloadProtocol::Torrent
                    && idx_row.minimum_seeders > 0
                    && req.seeders.unwrap_or(0) < idx_row.minimum_seeders
                {
                    rejections.push(format!(
                        "Insufficient seeders ({} < minimum {})",
                        req.seeders.unwrap_or(0),
                        idx_row.minimum_seeders
                    ));
                }
                let fl_mode = idx_row
                    .freeleech_mode
                    .parse::<FreeleechMode>()
                    .unwrap_or(FreeleechMode::None);
                if fl_mode == FreeleechMode::Only && !is_freeleech {
                    rejections.push("Indexer requires freeleech releases only".to_string());
                }
            }

            if auto_cfg.broadcast_pre_air_guard_enabled
                && item.media_type == "movie"
                && is_movie_pre_air(
                    &target.minimum_availability,
                    movie_details_by_item.get(&item.id),
                    now.date_naive(),
                )
            {
                rejections.push("Movie has not reached minimum availability yet".to_string());
            }

            let rp_rejections =
                evaluate_release_profiles(&title, effective_indexer_id, tag_ids, &ruleset);
            rejections.extend(rp_rejections);

            let target_ep_mon = ep_mon_by_target.get(&target.id).unwrap_or(&empty_mon);
            let (ep_ids, is_season_pack) = if item.media_type == "movie" {
                (Vec::new(), false)
            } else {
                let item_eps = episodes_by_item
                    .get(&item.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let (eps, sp) =
                    match_release_to_item_episodes(&item.media_type, &parsed, item_eps);
                if eps.is_empty() {
                    rejections.push("Could not match release to any known episode".to_string());
                } else {
                    if !eps
                        .iter()
                        .any(|eid| target_ep_mon.get(&eid.as_i64()).copied().unwrap_or(true))
                    {
                        rejections.push("Matched episode(s) are not monitored".to_string());
                    }
                    if auto_cfg.broadcast_pre_air_guard_enabled
                        && eps.iter().all(|eid| {
                            item_eps
                                .iter()
                                .find(|e| e.id == eid.as_i64())
                                .is_some_and(|e| is_episode_pre_air(e, now))
                        })
                    {
                        rejections.push("Matched episode(s) have not aired yet".to_string());
                    }
                }
                (eps, sp)
            };

            if let Some(req_lang) = target
                .preferred_language
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && !release_matches_target_language(&title, &parsed, req_lang)
            {
                rejections.push(format!("Target requires language '{req_lang}'"));
            }
            if let Some(req_ed) = target
                .edition
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && !release_matches_target_edition(&title, &parsed, req_ed)
            {
                rejections.push(format!("Target requires edition '{req_ed}'"));
            }

            let seadex_match = if auto_cfg.seadex_enabled && item.media_type == "anime" {
                if let std::collections::hash_map::Entry::Vacant(e) = seadex_by_item.entry(item.id)
                {
                    let fetched = self.resolve_seadex_entry_for_item(item, None).await;
                    e.insert(fetched);
                }
                seadex_by_item
                    .get(&item.id)
                    .and_then(|opt| opt.as_ref())
                    .and_then(|entry| {
                        marquee_integrations::quality_sync::match_release_to_seadex(
                            entry,
                            info_hash.as_deref(),
                            &parsed,
                        )
                    })
            } else {
                None
            };

            let normalized_size = normalize_candidate_size_bytes(size_u64, ep_ids.len());
            let (quality, quality_rank, matched_formats, custom_format_score) = if let Some(
                profile,
            ) = target
                .quality_profile_id
                .and_then(|pid| profiles_cache.get(&pid))
            {
                let eff_profile = effective_profile_for_target_language(
                    profile,
                    target.preferred_language.as_deref(),
                );
                let score_ctx = ScoreContext {
                    size_bytes: normalized_size,
                    runtime_mins: item.runtime_mins,
                    indexer_flags: &flags,
                    original_language: item.original_language.as_deref(),
                    community_bad_groups: &bad_groups,
                    seadex_match: seadex_match.as_ref(),
                    seadex_best_bonus: Some(auto_cfg.seadex_best_bonus),
                    seadex_preferred_bonus: Some(auto_cfg.seadex_preferred_bonus),
                };
                let eval =
                    score_release_with_context(&title, eff_profile.as_ref(), &ruleset, &score_ctx);
                rejections.extend(eval.rejection_reasons.clone());

                if item.media_type == "movie" || !ep_ids.is_empty() {
                    let target_files = existing_by_target
                        .get(&target.id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let f_ep_map = file_ep_by_target.get(&target.id).unwrap_or(&empty_fmap);
                    let upgrade_eval = candidate_eval_for_upgrade(
                        &title,
                        &eval,
                        &flags,
                        normalized_size,
                        item.runtime_mins,
                        item.original_language.as_deref(),
                        &bad_groups,
                        seadex_match.as_ref(),
                        Some(auto_cfg.seadex_best_bonus),
                        Some(auto_cfg.seadex_preferred_bonus),
                        eff_profile.as_ref(),
                        &ruleset,
                    );
                    let (upgrade_ok, _, upgrade_reason) = evaluate_upgrade_over_target(
                        &upgrade_eval,
                        &UpgradeTargetContext {
                            matched_ep_ids: &ep_ids,
                            existing_files: target_files,
                            file_ep_map: f_ep_map,
                            target_ep_mon,
                            runtime_mins: item.runtime_mins,
                            original_language: item.original_language.as_deref(),
                            community_bad_groups: &bad_groups,
                            profile: eff_profile.as_ref(),
                            ruleset: &ruleset,
                        },
                    );
                    if !upgrade_ok {
                        rejections.push(upgrade_reason.unwrap_or_else(|| {
                            "Existing files already meet quality cutoff".to_string()
                        }));
                    }
                }

                (
                    eval.quality,
                    eval.quality_rank,
                    eval.matched_formats,
                    eval.custom_format_score,
                )
            } else {
                rejections.push("Target has no quality profile assigned".to_string());
                (parsed_quality.clone(), None, Vec::new(), 0)
            };

            // Active download claim check (matches grab_release / delayed hold guard).
            if rejections.is_empty() && (item.media_type == "movie" || !ep_ids.is_empty()) {
                let ep_ids_raw = dedup_episode_ids(&ep_ids);
                let claim_keys = build_claim_keys(target.id, &item.media_type, &ep_ids_raw);
                let conn = self.db.read().conn();
                let mut has_claim = false;
                for chunk in claim_keys.chunks(SQL_IN_CHUNK_SIZE) {
                    if active_download_claims::Entity::find()
                        .filter(
                            active_download_claims::Column::ClaimKey.is_in(chunk.iter().cloned()),
                        )
                        .count(conn)
                        .await?
                        > 0
                    {
                        has_claim = true;
                        break;
                    }
                }
                if has_claim {
                    rejections.push(
                        "An active download claim already exists for this target or episode"
                            .to_string(),
                    );
                }
            }

            let mut grabbed = false;
            let mut delayed = false;
            if rejections.is_empty() {
                let grab_req = GrabReleaseRequest {
                    version_target_id: VersionTargetId::new(target.id),
                    episode_ids: ep_ids.clone(),
                    release_title: title.clone(),
                    download_url: download_url.clone(),
                    protocol: req.protocol,
                    indexer_id: effective_indexer_id,
                    indexer_name: (!effective_indexer_name.is_empty())
                        .then(|| effective_indexer_name.clone()),
                    download_client_id: validated_client_id,
                    quality: Some(quality.clone()),
                    custom_format_score: Some(custom_format_score),
                    size_bytes: req.size_bytes,
                    published_at: req.publish_date,
                    info_hash: info_hash.clone(),
                    is_season_pack,
                    bypass_delay: false,
                    fallback_triggered: false,
                };
                match self.hold_or_grab_release(grab_req).await {
                    Ok(GrabOutcome::Grabbed(_)) => {
                        grabbed = true;
                    }
                    Ok(GrabOutcome::Delayed(_)) => {
                        delayed = true;
                    }
                    Err(CoreError::Forbidden(msg)) => {
                        return Err(CoreError::Forbidden(msg));
                    }
                    Err(err) => {
                        rejections.push(redact_urls_in_text(&err.to_string()));
                    }
                }
            }

            let approved = rejections.is_empty();
            outcomes.push(PushReleaseOutcome {
                guid: guid.clone(),
                title: title.clone(),
                protocol: req.protocol,
                download_url_redacted: download_url_redacted.clone(),
                info_url: info_url_redacted.clone(),
                size_bytes: size_u64,
                indexer_id: effective_indexer_id,
                indexer_name: effective_indexer_name.clone(),
                seeders: req.seeders,
                leechers: req.leechers,
                flags: flags.clone(),
                published_at: req.publish_date,
                age_hours,
                quality,
                quality_rank,
                matched_formats,
                custom_format_score,
                version_target_id: Some(VersionTargetId::new(target.id)),
                media_type,
                matched_episode_ids: ep_ids,
                is_season_pack,
                approved,
                rejected: !approved,
                rejections,
                grabbed,
                delayed,
            });
        }

        Ok(outcomes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_arr_indexer_flags_maps_bitmask_bits() {
        let (flags, is_fl) = decode_arr_indexer_flags(Some(1 | 32 | 64));
        assert!(is_fl);
        assert_eq!(flags, vec!["freeleech", "internal", "scene"]);

        let (flags2, is_fl2) = decode_arr_indexer_flags(Some(512));
        assert!(!is_fl2);
        assert_eq!(flags2, vec!["nuked"]);

        let (empty, is_fl3) = decode_arr_indexer_flags(None);
        assert!(!is_fl3);
        assert!(empty.is_empty());
    }

    #[test]
    fn validate_optional_info_url_blocks_metadata_and_redacts_secrets() {
        assert!(
            validate_optional_info_url(Some("http://169.254.169.254/latest/meta-data")).is_err()
        );
        assert!(validate_optional_info_url(Some("file:///etc/passwd")).is_err());
        let ok = validate_optional_info_url(Some(
            "https://tracker.example/details?id=42&passkey=supersecret",
        ))
        .unwrap()
        .unwrap();
        assert!(!ok.contains("supersecret"));
    }
}

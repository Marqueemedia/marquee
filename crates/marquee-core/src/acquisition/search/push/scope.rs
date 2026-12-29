//! Read-only scope and evaluation-state snapshot loaders for pushed releases.
//!
//! Owns `PushScopeSnapshot`, `PushEvalState`, `load_push_scope`, and `load_push_eval_state`.
//! Does *not* evaluate or grab releases (`push::target_eval`).
//! Invariant: when explicit external IDs (`imdb_id`, `tmdb_id`, `tvdb_id`) match scoped items,
//! narrows `CatalogMatchIndex::load` directly via `media_external_ids` instead of loading the
//! full library catalog.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use marquee_db::entities::{
    download_clients, episodes, indexer_tags, indexers, libraries, media_external_ids,
    media_file_episodes, media_files, media_items, movie_details, series_details,
    version_target_episodes, version_target_tags, version_targets,
};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{DownloadClientId, ExternalIdProvider, MediaType, TagId};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder};

use super::PushReleaseRequest;
use crate::acquisition::search::matching::{
    BlocklistLookup, CatalogMatchIndex, load_effective_quality_profiles,
};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::CoreError;
use crate::quality::DelayProfileView;

pub(super) struct PushScopeSnapshot {
    pub(super) matched_indexer: Option<indexers::Model>,
    pub(super) idx_tags: Vec<TagId>,
    pub(super) validated_client_id: Option<DownloadClientId>,
    pub(super) scoped_targets: Vec<version_targets::Model>,
    pub(super) catalog: CatalogMatchIndex,
}

pub(super) struct PushEvalState {
    pub(super) ruleset: Arc<CompiledRuleset>,
    pub(super) delay_profiles: Vec<DelayProfileView>,
    pub(super) profiles_cache: HashMap<i64, QualityProfile>,
    pub(super) bad_groups: Vec<String>,
    pub(super) tags_by_target: HashMap<i64, Vec<TagId>>,
    pub(super) blocklist: BlocklistLookup,
    pub(super) movie_details_by_item: HashMap<i64, movie_details::Model>,
    pub(super) episodes_by_item: HashMap<i64, Vec<episodes::Model>>,
    pub(super) is_daily_by_item: HashMap<i64, bool>,
    pub(super) existing_by_target: HashMap<i64, Vec<media_files::Model>>,
    pub(super) file_ep_by_target: HashMap<i64, HashMap<i64, Vec<i64>>>,
    pub(super) ep_mon_by_target: HashMap<i64, HashMap<i64, bool>>,
}

async fn lookup_scoped_items_by_external_ids(
    conn: &sea_orm::DatabaseConnection,
    req: &PushReleaseRequest,
    scoped_item_ids: &BTreeSet<i64>,
) -> Result<Vec<i64>, CoreError> {
    let mut cond = Condition::any();
    let mut any_filter = false;
    if let Some(imdb) = req.imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        cond = cond.add(
            Condition::all()
                .add(media_external_ids::Column::Provider.eq(ExternalIdProvider::Imdb.as_str()))
                .add(media_external_ids::Column::ExternalId.eq(imdb.to_ascii_lowercase())),
        );
        any_filter = true;
    }
    if let Some(tid) = req.tmdb_id.filter(|&v| v > 0) {
        let tid_str = tid.to_string();
        cond = cond.add(
            Condition::all()
                .add(
                    media_external_ids::Column::Provider.is_in([
                        ExternalIdProvider::TmdbMovie.as_str(),
                        ExternalIdProvider::TmdbTv.as_str(),
                    ]),
                )
                .add(media_external_ids::Column::ExternalId.eq(tid_str)),
        );
        any_filter = true;
    }
    if let Some(tvdb) = req.tvdb_id.filter(|&v| v > 0) {
        cond = cond.add(
            Condition::all()
                .add(media_external_ids::Column::Provider.eq(ExternalIdProvider::Tvdb.as_str()))
                .add(media_external_ids::Column::ExternalId.eq(tvdb.to_string())),
        );
        any_filter = true;
    }
    if !any_filter {
        return Ok(Vec::new());
    }
    let rows = media_external_ids::Entity::find()
        .filter(cond)
        .all(conn)
        .await?;
    let mut narrowed = BTreeSet::new();
    for r in rows {
        if scoped_item_ids.contains(&r.media_item_id) {
            narrowed.insert(r.media_item_id);
        }
    }
    Ok(narrowed.into_iter().collect())
}

impl AcquisitionService {
    pub(super) async fn load_push_scope(
        &self,
        req: &PushReleaseRequest,
    ) -> Result<PushScopeSnapshot, CoreError> {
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
                Some(c) if !c.enabled => {
                    return Err(CoreError::validation(
                        format!("Pinned download client {} is disabled", cid.as_i64()),
                        Some("download_client_id"),
                    ));
                }
                Some(c) if c.protocol != req.protocol.as_str() => {
                    return Err(CoreError::validation(
                        format!(
                            "Pinned download client protocol '{}' does not match release protocol '{}'",
                            c.protocol, req.protocol
                        ),
                        Some("download_client_id"),
                    ));
                }
                Some(c) => Some(DownloadClientId::new(c.id)),
                None => {
                    return Err(CoreError::NotFound(format!(
                        "Download client {} not found",
                        cid.as_i64()
                    )));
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
            return Ok(PushScopeSnapshot {
                matched_indexer,
                idx_tags,
                validated_client_id,
                scoped_targets: Vec::new(),
                catalog: CatalogMatchIndex::default(),
            });
        }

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

        let scoped_item_set: BTreeSet<i64> =
            scoped_targets.iter().map(|t| t.media_item_id).collect();
        let narrowed = lookup_scoped_items_by_external_ids(conn, req, &scoped_item_set).await?;
        let item_ids: Vec<i64> = if !narrowed.is_empty() {
            narrowed
        } else {
            scoped_item_set.into_iter().collect()
        };
        let catalog = CatalogMatchIndex::load(conn, &item_ids, true).await?;

        Ok(PushScopeSnapshot {
            matched_indexer,
            idx_tags,
            validated_client_id,
            scoped_targets,
            catalog,
        })
    }

    pub(super) async fn load_push_eval_state(
        &self,
        matched_monitored: &[(&media_items::Model, version_targets::Model)],
        broadcast_pre_air_guard_enabled: bool,
    ) -> Result<PushEvalState, CoreError> {
        let ruleset = self.quality.compiled_ruleset().await?;
        let delay_profiles = self.quality.list_delay_profiles().await.unwrap_or_default();
        let profiles_cache = load_effective_quality_profiles(&self.quality).await?;
        let bad_groups = self.quality.active_bad_groups().await;

        let matched_item_ids: Vec<i64> = matched_monitored
            .iter()
            .map(|(item, _)| item.id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let matched_target_ids: Vec<i64> = matched_monitored.iter().map(|(_, t)| t.id).collect();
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

        let blocklist = BlocklistLookup::load(conn, &matched_item_ids).await?;

        let mut movie_details_by_item: HashMap<i64, movie_details::Model> = HashMap::new();
        if broadcast_pre_air_guard_enabled {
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
        let mut is_daily_by_item: HashMap<i64, bool> = HashMap::new();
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
            for sd in series_details::Entity::find()
                .filter(series_details::Column::MediaItemId.is_in(chunk.iter().copied()))
                .all(conn)
                .await?
            {
                is_daily_by_item.insert(
                    sd.media_item_id,
                    sd.series_type.eq_ignore_ascii_case("daily"),
                );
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
                    version_target_episodes::Column::VersionTargetId.is_in(chunk.iter().copied()),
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

        Ok(PushEvalState {
            ruleset,
            delay_profiles,
            profiles_cache,
            bad_groups,
            tags_by_target,
            blocklist,
            movie_details_by_item,
            episodes_by_item,
            is_daily_by_item,
            existing_by_target,
            file_ep_by_target,
            ep_mon_by_target,
        })
    }
}

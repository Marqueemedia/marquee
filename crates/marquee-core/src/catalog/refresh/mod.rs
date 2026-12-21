//! Catalog metadata refresh and TMDB rematch orchestration (`refresh_media_item`, `rematch_media_item`).
//!
//! Owns top-level refresh/rematch scheduling, rematch target-owner merge (`maybe_merge_rematch_owner_in_tx`),
//! and shared field updates. Does *not* own movie-specific (`refresh::movie`), series-specific
//! (`refresh::series`), or enrichment/rating sync (`refresh::enrich`) details.
//! Invariant: all external TMDB/TVDB/anime HTTP fetches complete before opening DB write transactions.

mod enrich;
mod movie;
mod series;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use chrono::{DateTime, FixedOffset, Utc};
use marquee_db::entities::{media_external_ids, media_items, version_targets};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx, recompute_target_rollups_with_options,
};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    ExternalIdProvider, MediaItemId, MediaType, QualityProfileId, QueueClass, UserId,
    VersionTargetId,
};
use marquee_integrations::metadata::TmdbClient;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter,
    Set,
};

use super::CatalogService;
use super::merge::merge_media_items_in_tx;
use super::types::{MediaItemDetail, UpsertAliasInput, UpsertSeasonInput};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::hooks::TargetLifecycleHook;
use crate::jobs::EnqueueJobRequest;
use crate::quality::{QualityService, load_compiled_ruleset_from_db};
use crate::scanner::JOB_LIBRARY_RESCAN;
use crate::settings::SettingsService;

/// Heuristic to auto-detect `SeriesType::Daily` (e.g. *The Daily Show*, *The Late Show*,
/// *Jeopardy!*) without misclassifying weekly talk/news shows (e.g. *Last Week Tonight*):
/// requires talk/news metadata AND at least one regular season with >= 3 distinct episode
/// air dates falling within a 7-day window.
pub(crate) fn detect_daily_series(
    show_type: Option<&str>,
    genres: &[String],
    seasons: &[UpsertSeasonInput],
) -> bool {
    let is_talk_or_news = show_type.is_some_and(|st| {
        let low = st.trim().to_ascii_lowercase();
        matches!(low.as_str(), "talk show" | "news")
    }) || genres.iter().any(|g| {
        let low = g.trim().to_ascii_lowercase();
        matches!(low.as_str(), "talk" | "news")
    });
    if !is_talk_or_news {
        return false;
    }

    for season in seasons.iter().filter(|s| s.season_number > 0) {
        let mut dates: Vec<chrono::NaiveDate> = season
            .episodes
            .iter()
            .filter_map(|e| e.air_date.as_deref())
            .filter_map(|d| chrono::NaiveDate::parse_from_str(d.trim(), "%Y-%m-%d").ok())
            .collect();
        if dates.len() < 3 {
            continue;
        }
        dates.sort_unstable();
        dates.dedup();
        if dates
            .windows(3)
            .any(|w| (w[2] - w[0]).num_days() <= 7)
        {
            return true;
        }
    }
    false
}

/// Deletes any orphaned ghost `media_items` (rows with zero `version_targets`) that currently
/// hold one of `ext_ids`, so matching/rematching is never blocked by stale leftovers from
/// previously deleted libraries.
pub(super) async fn reclaim_orphaned_external_id_owners_in_tx(
    tx: &DatabaseTransaction,
    current_media_item_id: i64,
    ext_ids: &[(ExternalIdProvider, String)],
) -> Result<(), CoreError> {
    let mut candidate_owners: BTreeSet<i64> = BTreeSet::new();
    for (provider, val) in ext_ids {
        if let Some(row) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(val))
            .one(tx)
            .await?
            && row.media_item_id != current_media_item_id
        {
            candidate_owners.insert(row.media_item_id);
        }
    }
    for owner_id in candidate_owners {
        let target_count = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(owner_id))
            .count(tx)
            .await?;
        if target_count == 0 {
            media_items::Entity::delete_by_id(owner_id).exec(tx).await?;
        }
    }
    Ok(())
}

pub(super) async fn rescore_item_targets_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: MediaItemId,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    rescore_files: bool,
) -> Result<(), CoreError> {
    let targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
        .all(tx)
        .await?;
    if targets.is_empty() {
        return Ok(());
    }
    let ruleset = if let Some(rs) = preloaded_ruleset {
        Some(rs)
    } else if targets.iter().any(|t| t.quality_profile_id.is_some()) {
        Some(Arc::new(load_compiled_ruleset_from_db(tx).await?))
    } else {
        None
    };
    let mut profiles_cache: HashMap<i64, Option<QualityProfile>> = HashMap::new();
    for target in targets {
        let profile_opt = if let Some(pid) = target.quality_profile_id {
            if let Some(cached) = profiles_cache.get(&pid) {
                cached.as_ref()
            } else {
                let loaded =
                    load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid)).await?;
                profiles_cache.insert(pid, loaded);
                profiles_cache.get(&pid).and_then(|o| o.as_ref())
            }
        } else {
            None
        };
        recompute_target_rollups_with_options(
            tx,
            VersionTargetId::new(target.id),
            profile_opt,
            ruleset.as_deref(),
            rescore_files,
        )
        .await?;
    }
    Ok(())
}

/// Checks inside `write_tx` whether a rematch with `merge_if_exists` now collides with an
/// active sibling item holding `(provider, new_tmdb_id)` and, if so, merges `id` into it.
#[allow(clippy::too_many_arguments)]
pub(super) async fn maybe_merge_rematch_owner_in_tx(
    tx: &DatabaseTransaction,
    id: MediaItemId,
    provider: ExternalIdProvider,
    new_tmdb_id: i32,
    is_rematch: bool,
    merge_if_exists: bool,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    target_hooks: &[Arc<dyn TargetLifecycleHook>],
) -> Result<Option<MediaItemId>, CoreError> {
    if !is_rematch || !merge_if_exists {
        return Ok(None);
    }
    let Some(owner) = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
        .filter(media_external_ids::Column::ExternalId.eq(new_tmdb_id.to_string()))
        .one(tx)
        .await?
    else {
        return Ok(None);
    };
    if owner.media_item_id == id.as_i64() {
        return Ok(None);
    }
    let owner_targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(owner.media_item_id))
        .count(tx)
        .await?;
    if owner_targets == 0 {
        return Ok(None);
    }
    let dest_id = MediaItemId::new(owner.media_item_id);
    merge_media_items_in_tx(tx, id, dest_id, preloaded_ruleset, now_utc, target_hooks).await?;
    Ok(Some(dest_id))
}

pub(super) struct RefreshedMediaFields {
    pub(super) title: String,
    pub(super) sort_title: String,
    pub(super) year: Option<i32>,
    pub(super) overview: Option<String>,
    pub(super) status: String,
    pub(super) poster_url: Option<String>,
    pub(super) backdrop_url: Option<String>,
    pub(super) runtime_mins: Option<i32>,
    pub(super) content_rating: Option<String>,
    pub(super) tmdb_rating: Option<f64>,
    pub(super) tmdb_votes: Option<i32>,
    pub(super) original_language: Option<String>,
}

/// Applies refreshed metadata fields onto an existing `media_items::Model` and persists it.
/// Returns the prior `collection_id` (or `None` when `clear_collection_on_rematch && is_rematch`).
pub(super) async fn apply_refreshed_media_item_fields(
    tx: &DatabaseTransaction,
    id: MediaItemId,
    fields: RefreshedMediaFields,
    is_rematch: bool,
    clear_collection_on_rematch: bool,
    now: DateTime<FixedOffset>,
) -> Result<Option<i64>, CoreError> {
    let model = media_items::Entity::find_by_id(id.as_i64())
        .one(tx)
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("Media item {id} not found")))?;
    let current_collection_id = if clear_collection_on_rematch && is_rematch {
        None
    } else {
        model.collection_id
    };
    let mut am: media_items::ActiveModel = model.into();
    am.title = Set(fields.title);
    am.sort_title = Set(fields.sort_title);
    am.year = Set(fields.year);
    am.overview = Set(fields.overview);
    am.status = Set(fields.status);
    am.poster_url = Set(fields.poster_url);
    am.backdrop_url = Set(fields.backdrop_url);
    am.runtime_mins = Set(fields.runtime_mins);
    am.content_rating = Set(fields.content_rating);
    if fields.tmdb_rating.is_some() || is_rematch {
        am.tmdb_rating = Set(fields.tmdb_rating);
    }
    if fields.tmdb_votes.is_some() || is_rematch {
        am.tmdb_votes = Set(fields.tmdb_votes);
    }
    if is_rematch {
        am.imdb_rating = Set(None);
        am.imdb_votes = Set(None);
    }
    am.original_language = Set(fields.original_language);
    if clear_collection_on_rematch && is_rematch {
        am.collection_id = Set(None);
    }
    am.last_metadata_sync_at = Set(Some(now));
    am.metadata_refresh_failed_at = Set(None);
    am.updated_at = Set(now);
    am.update(tx).await?;
    Ok(current_collection_id)
}

pub(super) fn collect_tmdb_aliases(
    title: &str,
    original_title: Option<&str>,
    original_language: &Option<String>,
    alternative_titles: &[String],
) -> Vec<UpsertAliasInput> {
    let mut raw_aliases = Vec::new();
    if let Some(orig) = original_title
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(title))
    {
        raw_aliases.push(UpsertAliasInput {
            alias: orig.to_string(),
            language: original_language.clone(),
            source: "tmdb".to_string(),
        });
    }
    for alt in alternative_titles {
        if !alt.eq_ignore_ascii_case(title) {
            raw_aliases.push(UpsertAliasInput {
                alias: alt.clone(),
                language: None,
                source: "tmdb".to_string(),
            });
        }
    }
    raw_aliases
}

impl CatalogService {
    /// Refreshes a media item's metadata using the configured TMDB provider in `settings`.
    pub async fn refresh_media_metadata(
        &self,
        id: MediaItemId,
        quality: Option<&QualityService>,
        settings: &SettingsService,
    ) -> Result<MediaItemDetail, CoreError> {
        let tmdb = settings.tmdb_client().await?;
        self.refresh_metadata_with_settings(id, &tmdb, None, quality, Some(settings))
            .await
    }

    /// Re-matches a media item to `tmdb_id` using the configured TMDB provider in `settings`,
    /// scheduling a post-rematch rescan for episodic items.
    pub async fn rematch_media_item(
        &self,
        id: MediaItemId,
        tmdb_id: i32,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: &SettingsService,
        created_by_user_id: Option<UserId>,
    ) -> Result<MediaItemDetail, CoreError> {
        let tmdb = settings.tmdb_client().await?;
        self.rematch_media_item_and_schedule_rescan(
            id,
            &tmdb,
            tmdb_id,
            merge_if_exists,
            quality,
            Some(settings),
            created_by_user_id,
        )
        .await
    }

    /// Resolves a TVDB ID to a TMDB TV ID via the configured TMDB provider.
    /// Returns `Ok(None)` when TMDB is not configured or has no match.
    pub async fn resolve_tv_tmdb_by_tvdb(
        &self,
        tvdb_id: i32,
        settings: &SettingsService,
    ) -> Result<Option<i32>, CoreError> {
        let Ok(tmdb) = settings.tmdb_client().await else {
            return Ok(None);
        };
        let hit = tmdb
            .find_tv_by_tvdb_id(tvdb_id)
            .await
            .map_err(|e| CoreError::External(e.to_string()))?;
        Ok(hit.map(|h| h.tmdb_id).filter(|id| *id > 0))
    }

    /// Resolves an IMDb ID to a TMDB Movie ID via the configured TMDB provider.
    /// Returns `Ok(None)` when TMDB is not configured or has no match.
    pub async fn resolve_movie_tmdb_by_imdb(
        &self,
        imdb_id: &str,
        settings: &SettingsService,
    ) -> Result<Option<i32>, CoreError> {
        let Ok(tmdb) = settings.tmdb_client().await else {
            return Ok(None);
        };
        let hit = tmdb
            .find_movie_by_imdb_id(imdb_id)
            .await
            .map_err(|e| CoreError::External(e.to_string()))?;
        Ok(hit.map(|h| h.tmdb_id).filter(|id| *id > 0))
    }

    pub async fn refresh_metadata_with_tmdb(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_metadata_with_settings(id, tmdb, override_tmdb_id, None, None)
            .await
    }

    pub async fn refresh_metadata_with_tmdb_and_quality(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        quality: Option<&QualityService>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_metadata_with_settings(id, tmdb, override_tmdb_id, quality, None)
            .await
    }

    pub async fn refresh_metadata_with_settings(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_or_rematch_inner(id, tmdb, override_tmdb_id, false, quality, settings)
            .await
    }

    pub async fn rematch_media_item_with_settings(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        tmdb_id: i32,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_or_rematch_inner(id, tmdb, Some(tmdb_id), merge_if_exists, quality, settings)
            .await
    }

    /// Re-match a media item to `tmdb_id` and, for non-movie items, enqueue a deduplicated
    /// post-rematch library rescan job so episode file linkages catch up with the new episode tree.
    #[allow(clippy::too_many_arguments)]
    pub async fn rematch_media_item_and_schedule_rescan(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        tmdb_id: i32,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
        created_by_user_id: Option<UserId>,
    ) -> Result<MediaItemDetail, CoreError> {
        let updated = self
            .rematch_media_item_with_settings(
                id,
                tmdb,
                tmdb_id,
                merge_if_exists,
                quality,
                settings,
            )
            .await?;
        let surviving_id = updated.id;
        if updated.media_type != MediaType::Movie
            && let Some(ref jobs) = self.jobs
            && let Err(err) = jobs
                .enqueue(EnqueueJobRequest {
                    kind: JOB_LIBRARY_RESCAN.to_string(),
                    queue_class: QueueClass::DiskIo,
                    dedup_key: Some(format!("rescan:media:{surviving_id}")),
                    priority: 5,
                    payload: serde_json::json!({ "media_item_id": surviving_id }),
                    max_attempts: 1,
                    created_by_user_id,
                })
                .await
        {
            tracing::warn!(
                media_item_id = %surviving_id,
                error = %err,
                "failed enqueuing post-rematch library rescan job"
            );
        }
        Ok(updated)
    }

    async fn resolve_refresh_tmdb_id(
        existing: &MediaItemDetail,
        existing_tmdb_id: Option<i32>,
        existing_tvdb_id: Option<i32>,
        existing_imdb_id: Option<&str>,
        override_tmdb_id: Option<i32>,
        tmdb: &TmdbClient,
    ) -> Result<i32, CoreError> {
        match override_tmdb_id {
            Some(tid) if tid > 0 => Ok(tid),
            Some(_) => Err(CoreError::validation(
                "tmdb_id must be positive",
                Some("tmdb_id"),
            )),
            None => match existing_tmdb_id {
                Some(tid) => Ok(tid),
                None => {
                    // Resolve missing TMDB ID from TVDB / IMDb external IDs outside any DB tx.
                    let mut resolved: Option<i32> = None;
                    if existing.media_type == MediaType::Movie {
                        if let Some(imdb) = existing_imdb_id
                            && let Ok(Some(hit)) = tmdb.find_movie_by_imdb_id(imdb).await
                            && hit.tmdb_id > 0
                        {
                            resolved = Some(hit.tmdb_id);
                        }
                    } else {
                        if let Some(tvdb) = existing_tvdb_id
                            && let Ok(Some(hit)) = tmdb.find_tv_by_tvdb_id(tvdb).await
                            && hit.tmdb_id > 0
                        {
                            resolved = Some(hit.tmdb_id);
                        }
                        if resolved.is_none()
                            && let Some(imdb) = existing_imdb_id
                            && let Ok(Some(hit)) = tmdb.find_tv_by_imdb_id(imdb).await
                            && hit.tmdb_id > 0
                        {
                            resolved = Some(hit.tmdb_id);
                        }
                    }
                    resolved.ok_or_else(|| {
                        CoreError::BadRequest(
                            "No TMDB ID is linked to this item yet. Use Fix Match to identify it first."
                                .to_string(),
                        )
                    })
                }
            },
        }
    }

    async fn check_pre_fetch_rematch_conflict(
        &self,
        id: MediaItemId,
        provider: ExternalIdProvider,
        tmdb_id: i32,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
    ) -> Result<Option<MediaItemDetail>, CoreError> {
        let Some(owner) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(tmdb_id.to_string()))
            .one(self.db.read().conn())
            .await?
        else {
            return Ok(None);
        };
        if owner.media_item_id == id.as_i64() {
            return Ok(None);
        }
        let owner_target_count = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(owner.media_item_id))
            .count(self.db.read().conn())
            .await?;
        if owner_target_count == 0 {
            return Ok(None);
        }

        let dest_id = MediaItemId::new(owner.media_item_id);
        if !merge_if_exists {
            let owner_desc = match media_items::Entity::find_by_id(owner.media_item_id)
                .one(self.db.read().conn())
                .await?
            {
                Some(item) => match item.year {
                    Some(y) => format!("\"{}\" ({y})", item.title),
                    None => format!("\"{}\"", item.title),
                },
                None => format!("#{}", owner.media_item_id),
            };
            return Err(CoreError::Conflict(format!(
                "Another media item in your library ({owner_desc}) already uses this TMDB ID"
            )));
        }

        let preloaded_ruleset = match quality {
            Some(qs) => Some(qs.compiled_ruleset().await?),
            None => None,
        };
        let now_utc = Utc::now();
        let target_hooks = self.target_hooks.clone();
        self.db
            .write_tx(|tx| {
                let preloaded_ruleset = preloaded_ruleset.clone();
                let target_hooks = target_hooks.clone();
                Box::pin(async move {
                    merge_media_items_in_tx(
                        tx,
                        id,
                        dest_id,
                        preloaded_ruleset,
                        now_utc,
                        &target_hooks,
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: id,
            reason: "merged".to_string(),
        });
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: dest_id,
            reason: "merged".to_string(),
        });
        Ok(Some(self.get_item(dest_id).await?))
    }

    async fn refresh_or_rematch_inner(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
    ) -> Result<MediaItemDetail, CoreError> {
        let existing = self.get_item(id).await?;
        let provider = ExternalIdProvider::tmdb_for(existing.media_type);
        let existing_tmdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == provider)
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&n| n > 0);
        let existing_tvdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == ExternalIdProvider::Tvdb)
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&n| n > 0);
        let existing_imdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == ExternalIdProvider::Imdb)
            .map(|e| e.external_id.trim().to_string())
            .filter(|s| !s.is_empty());

        let tmdb_id = Self::resolve_refresh_tmdb_id(
            &existing,
            existing_tmdb_id,
            existing_tvdb_id,
            existing_imdb_id.as_deref(),
            override_tmdb_id,
            tmdb,
        )
        .await?;
        let is_rematch = override_tmdb_id.is_some() && existing_tmdb_id != Some(tmdb_id);

        if is_rematch
            && let Some(merged) = self
                .check_pre_fetch_rematch_conflict(id, provider, tmdb_id, merge_if_exists, quality)
                .await?
        {
            return Ok(merged);
        }

        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();

        let surviving_id = if existing.media_type == MediaType::Movie {
            self.refresh_movie_from_tmdb(
                id,
                &existing,
                tmdb,
                tmdb_id,
                is_rematch,
                merge_if_exists,
                quality,
                now_utc,
                now,
            )
            .await?
        } else {
            self.refresh_series_from_tmdb(
                id,
                &existing,
                existing_tvdb_id,
                existing_imdb_id,
                tmdb,
                tmdb_id,
                is_rematch,
                merge_if_exists,
                quality,
                settings,
                now_utc,
                now,
            )
            .await?
        };

        if surviving_id != id {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: id,
                reason: "merged".to_string(),
            });
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: surviving_id,
                reason: "merged".to_string(),
            });
        } else {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: id,
                reason: if override_tmdb_id.is_some() {
                    "rematched".to_string()
                } else {
                    "metadata_refreshed".to_string()
                },
            });
        }

        self.get_item(surviving_id).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use marquee_domain::{EpisodeOrdering, SeriesType};
    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::metadata::FribbEntry;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::catalog::{UpsertEpisodeInput, UpsertSeriesInput};
    use crate::config_store::ConfigStore;
    use crate::crypto::SecretKey;
    use crate::events::EventBus;
    use crate::settings::{MetadataSettings, SettingsService, UpdateMetadataSettingsInput};

    #[tokio::test]
    async fn refresh_supports_episode_group_tvdb_aired_tvdb_resolution_and_rematch_cleanup() {
        let server = MockServer::start().await;

        // 1. TVDB-only show resolves TMDB ID via /find/424536
        Mock::given(method("GET"))
            .and(path("/tmdb/find/424536"))
            .and(query_param("external_source", "tvdb_id"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movie_results": [],
                "tv_results": [{
                    "id": 209867,
                    "name": "Frieren",
                    "first_air_date": "2023-09-29"
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tmdb/tv/209867"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 209867,
                "name": "Frieren: Beyond Journey's End",
                "original_name": "葬送のフリーレン",
                "first_air_date": "2023-09-29",
                "status": "Returning Series",
                "original_language": "ja",
                "external_ids": { "tvdb_id": 424536, "imdb_id": "tt22248376" },
                "seasons": [{ "season_number": 1, "name": "Season 1" }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tmdb/tv/episode_group/grp-arcs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "grp-arcs",
                "name": "Story Arcs",
                "type": 5,
                "groups": [{
                    "order": 1,
                    "name": "Arc 1",
                    "episodes": [{
                        "order": 0,
                        "episode_number": 1,
                        "name": "Arc Ep 1",
                        "air_date": "2023-09-29"
                    }]
                }]
            })))
            .mount(&server)
            .await;

        // TVDB mock for TvdbAired + prefer_english_titles ("eng")
        Mock::given(method("POST"))
            .and(path("/tvdb/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "token": "tvdb-jwt" }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/tvdb/series/424536/episodes/default/eng"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "episodes": [{
                        "id": 9001,
                        "name": "TVDB English Title",
                        "aired": "2023-09-29",
                        "runtime": 25,
                        "seasonNumber": 1,
                        "number": 1,
                        "absoluteNumber": 1
                    }]
                },
                "links": { "next": null }
            })))
            .mount(&server)
            .await;

        // Rematch target TMDB 300001
        Mock::given(method("GET"))
            .and(path("/tmdb/tv/300001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 300001,
                "name": "New Show",
                "original_name": "Original New Show",
                "first_air_date": "2024-01-01",
                "status": "Ended",
                "original_language": "en",
                "seasons": [{ "season_number": 1, "name": "Season 1" }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/tmdb/tv/300001/season/1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "episodes": [{
                    "season_number": 1,
                    "episode_number": 1,
                    "name": "Pilot",
                    "air_date": "2024-01-01"
                }]
            })))
            .mount(&server)
            .await;

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let catalog = CatalogService::new(db.clone(), EventBus::new());
        let config = ConfigStore::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let settings = SettingsService::new(config, HttpClientFactory::new_default());
        settings
            .update_metadata(UpdateMetadataSettingsInput {
                settings: MetadataSettings {
                    tmdb_base_url: format!("{}/tmdb", server.uri()),
                    tvdb_base_url: format!("{}/tvdb", server.uri()),
                    prefer_english_titles: true,
                    tvmaze_enabled: false,
                    ..Default::default()
                },
                tmdb_api_key: Some("tmdb-key".to_string()),
                tvdb_api_key: Some("tvdb-key".to_string()),
                tvdb_pin: None,
                mdblist_api_key: None,
            })
            .await
            .unwrap();

        // Seed Fribb mapping so refresh discovers AniList/AniDB/MAL IDs
        catalog
            .replace_fribb_mappings(&[FribbEntry {
                id: "fribb:al:154587".to_string(),
                anilist_id: Some(154587),
                anidb_id: Some(17617),
                mal_id: Some(52991),
                tmdb_id: Some(209867),
                tvdb_id: Some(424536),
                imdb_id: Some("tt22248376".to_string()),
                media_type: "tv".to_string(),
                season_tmdb: Some(1),
                season_tvdb: Some(1),
            }])
            .await
            .unwrap();

        // Create a TVDB-only show configured with TmdbEpisodeGroup + a manual alias and a metadata alias
        let show = catalog
            .upsert_series(UpsertSeriesInput {
                media_type: MediaType::Anime,
                title: "Frieren".to_string(),
                year: Some(2023),
                overview: None,
                status: Some("continuing".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                series_type: SeriesType::Anime,
                broadcast_type: None,
                network_name: None,
                episode_ordering: EpisodeOrdering::TmdbEpisodeGroup,
                tmdb_episode_group_id: Some("grp-arcs".to_string()),
                external_ids: vec![(ExternalIdProvider::Tvdb, "424536".to_string())],
                aliases: vec![
                    UpsertAliasInput {
                        alias: "My Custom Alias".to_string(),
                        language: None,
                        source: "manual".to_string(),
                    },
                    UpsertAliasInput {
                        alias: "Old Auto Alias".to_string(),
                        language: None,
                        source: "tmdb".to_string(),
                    },
                ],
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        let tmdb = settings.tmdb_client().await.unwrap();

        // Refresh 1: resolves TMDB via TVDB ID, fetches Episode Group, discovers AniList/AniDB/MAL + original_name alias!
        let refreshed = catalog
            .refresh_metadata_with_settings(show.id, &tmdb, None, None, None)
            .await
            .unwrap();
        assert_eq!(refreshed.seasons[0].name.as_deref(), Some("Arc 1"));
        assert_eq!(
            refreshed.seasons[0].episodes[0].title.as_deref(),
            Some("Arc Ep 1")
        );
        assert!(refreshed
            .external_ids
            .iter()
            .any(|e| e.provider == ExternalIdProvider::TmdbTv && e.external_id == "209867"));
        assert!(refreshed
            .external_ids
            .iter()
            .any(|e| e.provider == ExternalIdProvider::Anilist && e.external_id == "154587"));
        assert!(refreshed
            .aliases
            .iter()
            .any(|a| a.alias == "葬送のフリーレン" && a.source == "tmdb"));

        // Switch ordering to TvdbAired and refresh WITH settings -> uses TVDB /episodes/default/eng!
        catalog
            .update_media_item(
                show.id,
                crate::catalog::UpdateMediaItemInput {
                    episode_ordering: Some(EpisodeOrdering::TvdbAired),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let tvdb_refreshed = catalog
            .refresh_metadata_with_settings(show.id, &tmdb, None, None, Some(&settings))
            .await
            .unwrap();
        assert_eq!(
            tvdb_refreshed.seasons[0].episodes[0].title.as_deref(),
            Some("TVDB English Title")
        );
        assert_eq!(tvdb_refreshed.seasons[0].episodes[0].absolute_number, Some(1));

        // Rematch to 300001 -> resets episode_ordering = TmdbAired, clears group_id, purges non-manual aliases, keeps manual alias!
        let rematched = catalog
            .refresh_metadata_with_settings(show.id, &tmdb, Some(300001), None, None)
            .await
            .unwrap();
        let sd = rematched.series_details.unwrap();
        assert_eq!(sd.episode_ordering, EpisodeOrdering::TmdbAired);
        assert_eq!(sd.tmdb_episode_group_id, None);
        assert!(rematched
            .aliases
            .iter()
            .any(|a| a.alias == "My Custom Alias" && a.source == "manual"));
        assert!(!rematched
            .aliases
            .iter()
            .any(|a| a.alias == "Old Auto Alias" || a.alias == "葬送のフリーレン"));
        assert!(rematched
            .aliases
            .iter()
            .any(|a| a.alias == "Original New Show" && a.source == "tmdb"));
    }

    #[test]
    fn detect_daily_series_distinguishes_daily_talk_from_weekly_and_scripted() {
        let mk_season = |dates: &[&str]| UpsertSeasonInput {
            season_number: 1,
            name: None,
            overview: None,
            poster_url: None,
            air_date: None,
            episodes: dates
                .iter()
                .enumerate()
                .map(|(i, d)| UpsertEpisodeInput {
                    episode_number: (i + 1) as i32,
                    absolute_number: None,
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: None,
                    overview: None,
                    air_date: Some((*d).to_string()),
                    air_timestamp: None,
                    runtime_mins: None,
                })
                .collect(),
        };

        // True daily talk show (Mon/Tue/Wed in same week) -> Daily
        let daily_seasons = vec![mk_season(&["2026-03-16", "2026-03-17", "2026-03-18"])];
        assert!(detect_daily_series(
            Some("Talk Show"),
            &["Talk".to_string()],
            &daily_seasons
        ));

        // Weekly talk show (1 ep/week like Last Week Tonight) -> NOT Daily
        let weekly_seasons = vec![mk_season(&["2026-03-01", "2026-03-08", "2026-03-15"])];
        assert!(!detect_daily_series(
            Some("Talk Show"),
            &["Talk".to_string()],
            &weekly_seasons
        ));

        // Scripted binge-drop (all eps on same day, not Talk/News) -> NOT Daily
        let binge_seasons = vec![mk_season(&["2026-03-01", "2026-03-01", "2026-03-01"])];
        assert!(!detect_daily_series(
            Some("Scripted"),
            &["Drama".to_string()],
            &binge_seasons
        ));
    }
}

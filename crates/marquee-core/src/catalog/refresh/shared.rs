//! Shared helpers for catalog metadata refresh and TMDB/TVDB rematch orchestration.
//!
//! Owns `detect_daily_series`, `reclaim_orphaned_external_id_owners_in_tx`,
//! `rescore_item_targets_in_tx`, `maybe_merge_rematch_owner_in_tx`, `RefreshedMediaFields`,
//! `apply_refreshed_media_item_fields`, and `collect_tmdb_aliases`.
//! Does *not* own movie/series refresh flows or remote API fetching.
//! Invariant: reclaim is restricted to primary IDs and invokes `before_media_deleted_tx`.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use chrono::{DateTime, FixedOffset, Utc};
use marquee_db::entities::{media_external_ids, media_items, version_targets};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx, recompute_target_rollups_with_options,
};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    ExternalIdProvider, MediaItemId, QualityProfileId, VersionTargetId,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter,
    Set,
};

use crate::catalog::merge::merge_media_items_in_tx;
use crate::catalog::types::{UpsertAliasInput, UpsertSeasonInput};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::hooks::TargetLifecycleHook;
use crate::quality::load_compiled_ruleset_from_db;

pub(in crate::catalog::refresh) const METADATA_ETAG_TTL_DAYS: i64 = 30;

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
pub(in crate::catalog::refresh) async fn reclaim_orphaned_external_id_owners_in_tx(
    tx: &DatabaseTransaction,
    current_media_item_id: i64,
    ext_ids: &[(ExternalIdProvider, String)],
    target_hooks: &[Arc<dyn TargetLifecycleHook>],
) -> Result<(), CoreError> {
    let mut candidate_owners: BTreeSet<i64> = BTreeSet::new();
    for (provider, val) in ext_ids {
        // Only reclaim on primary provider IDs so secondary Fribb/IMDb collisions never wipe live items.
        if !matches!(
            provider,
            ExternalIdProvider::TmdbMovie | ExternalIdProvider::TmdbTv | ExternalIdProvider::Tvdb
        ) {
            continue;
        }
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
            let owner_mid = MediaItemId::new(owner_id);
            for hook in target_hooks {
                let _ = hook.before_media_deleted_tx(tx, owner_mid).await?;
            }
            media_items::Entity::delete_by_id(owner_id).exec(tx).await?;
        }
    }
    Ok(())
}

pub(in crate::catalog::refresh) async fn rescore_item_targets_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: MediaItemId,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    rescore_files: bool,
) -> Result<(), CoreError> {
    use sea_orm::QueryOrder;
    let targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
        .order_by_asc(version_targets::Column::Id)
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
pub(in crate::catalog::refresh) async fn maybe_merge_rematch_owner_in_tx(
    tx: &DatabaseTransaction,
    id: MediaItemId,
    provider: ExternalIdProvider,
    new_tmdb_id: i32,
    is_rematch: bool,
    merge_if_exists: bool,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    target_hooks: &[Arc<dyn TargetLifecycleHook>],
) -> Result<Option<(MediaItemId, Vec<DomainEvent>)>, CoreError> {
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
    let (_, hook_events) =
        merge_media_items_in_tx(tx, id, dest_id, preloaded_ruleset, now_utc, target_hooks).await?;
    Ok(Some((dest_id, hook_events)))
}


#[derive(Clone)]
pub(in crate::catalog::refresh) struct RefreshedMediaFields {
    pub(in crate::catalog::refresh) title: String,
    pub(in crate::catalog::refresh) original_title: Option<String>,
    pub(in crate::catalog::refresh) sort_title: String,
    pub(in crate::catalog::refresh) year: Option<i32>,
    pub(in crate::catalog::refresh) overview: Option<String>,
    pub(in crate::catalog::refresh) status: String,
    pub(in crate::catalog::refresh) poster_url: Option<String>,
    pub(in crate::catalog::refresh) backdrop_url: Option<String>,
    pub(in crate::catalog::refresh) banner_url: Option<String>,
    pub(in crate::catalog::refresh) clearlogo_url: Option<String>,
    pub(in crate::catalog::refresh) runtime_mins: Option<i32>,
    pub(in crate::catalog::refresh) content_rating: Option<String>,
    pub(in crate::catalog::refresh) tmdb_rating: Option<f64>,
    pub(in crate::catalog::refresh) tmdb_votes: Option<i32>,
    pub(in crate::catalog::refresh) original_language: Option<String>,
}

/// Applies refreshed metadata fields onto an existing `media_items::Model` and persists it.
/// Returns the prior `collection_id` (or `None` when `clear_collection_on_rematch && is_rematch`).
pub(in crate::catalog::refresh) async fn apply_refreshed_media_item_fields(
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
    if fields.original_title.is_some() || is_rematch {
        am.original_title = Set(fields.original_title);
    }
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
        marquee_db::entities::media_ratings::Entity::delete_many()
            .filter(marquee_db::entities::media_ratings::Column::MediaItemId.eq(id.as_i64()))
            .exec(tx)
            .await?;
    }
    am.original_language = Set(fields.original_language);
    if clear_collection_on_rematch && is_rematch {
        am.collection_id = Set(None);
    }
    am.last_metadata_sync_at = Set(Some(now));
    am.metadata_refresh_failed_at = Set(None);
    am.updated_at = Set(now);
    let updated = am.update(tx).await?;
    let _ = crate::artwork::sync_media_item_artwork_unlocked_tx(
        tx,
        id.as_i64(),
        updated.poster_url.as_deref(),
        updated.backdrop_url.as_deref(),
        now,
    )
    .await?;
    let _ = crate::artwork::sync_media_item_extra_artwork_unlocked_tx(
        tx,
        id.as_i64(),
        fields.banner_url.as_deref(),
        fields.clearlogo_url.as_deref(),
        is_rematch,
        now,
    )
    .await?;
    Ok(current_collection_id)
}

pub(in crate::catalog::refresh) fn collect_tmdb_aliases(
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


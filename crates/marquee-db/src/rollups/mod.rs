//! Transactional `version_targets` and `version_target_episodes` rollup maintenance.
//!
//! Owns `RollupPolicy`, `TargetRollupSnapshot`, and `recompute_target_rollups*` inside an active
//! `DatabaseTransaction` on both SQLite and PostgreSQL. Does *not* own scoring/cutoff heuristics
//! (`rollups::scoring`) or profile loading (`rollups::profile_loader`).
//! Invariant: skips redundant `version_targets` writes when computed snapshots are unchanged.

mod profile_loader;
mod scoring;

use std::collections::{BTreeMap, HashMap};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseTransaction, DbErr,
    EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set, sea_query::Expr,
};

use marquee_domain::quality::{
    BadGroupsFeed, CompiledRuleset, QualityProfile, effective_profile_for_target_language,
};
use marquee_domain::VersionTargetId;

use crate::entities::{
    anime_id_mappings, episodes, media_external_ids, media_file_episodes, media_files,
    media_items, series_details, version_target_episodes, version_targets,
};

use self::profile_loader::load_bad_groups_in_tx;
pub use self::profile_loader::load_domain_quality_profile_in_tx;
pub use self::scoring::{
    extract_explicit_audio_languages, file_source_name, parse_file_with_metadata,
};
use self::scoring::{
    compute_file_cf_score, compute_series_target_cutoff_met, episode_has_aired,
    evaluate_file_simple, file_meets_cutoff, hdr_rank, resolution_rank,
};

/// Default score delta above offline Simple scoring that indicates a persisted SeaDex bonus
/// (`+1500` Alt / `+3000` Best) when rescoring without live SeaDex metadata.
pub const DEFAULT_SEADEX_MIN_BONUS_DELTA: i32 = 1500;

/// Determines whether `media_item_id` should be evaluated under Anime-aware Simple Profile rules
/// (`media_type == "anime"`, `series_details.series_type == "anime"`, an `anilist` external ID, or
/// a mapped row in `anime_id_mappings` — including Anime Movies in standard `movie` libraries).
pub async fn is_item_anime_content_conn<C: ConnectionTrait>(
    conn: &C,
    media_item_id: i64,
    media_type: &str,
) -> Result<bool, DbErr> {
    if media_type.eq_ignore_ascii_case("anime") {
        return Ok(true);
    }
    if media_type != "movie"
        && let Some(sd) = series_details::Entity::find_by_id(media_item_id)
            .one(conn)
            .await?
        && sd.series_type.eq_ignore_ascii_case("anime")
    {
        return Ok(true);
    }
    let ext_rows = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::MediaItemId.eq(media_item_id))
        .all(conn)
        .await?;
    if ext_rows
        .iter()
        .any(|r| r.provider.eq_ignore_ascii_case("anilist"))
    {
        return Ok(true);
    }
    let preferred_tmdb = if media_type == "movie" {
        "tmdb_movie"
    } else {
        "tmdb_tv"
    };
    let fallback_tmdb = if media_type == "movie" {
        "tmdb_tv"
    } else {
        "tmdb_movie"
    };
    let tmdb_id = ext_rows
        .iter()
        .find(|r| r.provider.eq_ignore_ascii_case(preferred_tmdb))
        .or_else(|| {
            ext_rows
                .iter()
                .find(|r| r.provider.eq_ignore_ascii_case(fallback_tmdb))
        })
        .and_then(|r| r.external_id.trim().parse::<i32>().ok())
        .filter(|&id| id > 0);
    let tvdb_id = ext_rows
        .iter()
        .find(|r| r.provider.eq_ignore_ascii_case("tvdb"))
        .and_then(|r| r.external_id.trim().parse::<i32>().ok())
        .filter(|&id| id > 0);
    if tmdb_id.is_none() && tvdb_id.is_none() {
        return Ok(false);
    }
    let mut id_cond = sea_orm::Condition::any();
    if let Some(id) = tmdb_id {
        id_cond = id_cond.add(anime_id_mappings::Column::TmdbId.eq(id));
    }
    if let Some(id) = tvdb_id {
        id_cond = id_cond.add(anime_id_mappings::Column::TvdbId.eq(id));
    }
    let media_type_filter = if media_type == "movie" {
        anime_id_mappings::Column::MediaType.eq("movie")
    } else {
        anime_id_mappings::Column::MediaType.ne("movie")
    };
    let found = anime_id_mappings::Entity::find()
        .filter(media_type_filter)
        .filter(id_cond)
        .one(conn)
        .await?;
    Ok(found.is_some())
}

async fn is_item_anime_content_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    media_type: &str,
) -> Result<bool, DbErr> {
    is_item_anime_content_conn(tx, media_item_id, media_type).await
}

/// Policy inputs resolved by `marquee-core` and injected into rollup/cutoff evaluation.
///
/// Passing `Some(&policy)` to [`recompute_target_rollups_with_policy`] avoids implicit settings
/// lookups inside `marquee-db` and lets `marquee-core` remain the single source of truth for
/// scoring policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollupPolicy {
    pub bad_groups: Vec<String>,
    pub seadex_min_bonus_delta: i32,
}

impl Default for RollupPolicy {
    fn default() -> Self {
        Self {
            bad_groups: BadGroupsFeed::default().groups,
            seadex_min_bonus_delta: DEFAULT_SEADEX_MIN_BONUS_DELTA,
        }
    }
}

impl RollupPolicy {
    /// Load effective rollup policy from the current transaction when a caller did not inject one.
    pub async fn load_from_tx(tx: &DatabaseTransaction) -> Result<Self, DbErr> {
        Ok(Self {
            bad_groups: load_bad_groups_in_tx(tx).await?,
            seadex_min_bonus_delta: DEFAULT_SEADEX_MIN_BONUS_DELTA,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetRollupSnapshot {
    pub file_count: i32,
    pub total_size_bytes: i64,
    pub monitored_episode_count: i32,
    pub available_episode_count: i32,
    pub missing_monitored_count: i32,
    pub best_resolution: Option<String>,
    pub best_hdr: Option<String>,
    pub cutoff_met: bool,
}

/// Recompute episode availability/cutoff status and `version_targets` rollup columns
/// atomically inside the active `DatabaseTransaction`.
pub async fn recompute_target_rollups(
    tx: &DatabaseTransaction,
    version_target_id: VersionTargetId,
    profile: Option<&QualityProfile>,
    ruleset: Option<&CompiledRuleset>,
) -> Result<Option<TargetRollupSnapshot>, DbErr> {
    recompute_target_rollups_with_options(tx, version_target_id, profile, ruleset, false).await
}

/// Recompute episode availability/cutoff status and `version_targets` rollup columns inside `tx`,
/// optionally re-scoring all attached `media_files.custom_format_score` values against the current
/// `profile` and `ruleset`.
pub async fn recompute_target_rollups_with_options(
    tx: &DatabaseTransaction,
    version_target_id: VersionTargetId,
    profile: Option<&QualityProfile>,
    ruleset: Option<&CompiledRuleset>,
    rescore_files: bool,
) -> Result<Option<TargetRollupSnapshot>, DbErr> {
    recompute_target_rollups_with_policy(
        tx,
        version_target_id,
        profile,
        ruleset,
        rescore_files,
        None,
    )
    .await
}

/// Recompute episode availability/cutoff status and `version_targets` rollup columns inside `tx`
/// using an explicit [`RollupPolicy`] resolved by `marquee-core` (or falling back to loading
/// defaults from `tx` when `policy` is `None`).
pub async fn recompute_target_rollups_with_policy(
    tx: &DatabaseTransaction,
    version_target_id: VersionTargetId,
    profile: Option<&QualityProfile>,
    ruleset: Option<&CompiledRuleset>,
    rescore_files: bool,
    policy: Option<&RollupPolicy>,
) -> Result<Option<TargetRollupSnapshot>, DbErr> {
    // Serialize concurrent rollup updates for the same target on PostgreSQL (SQLite already
    // serializes all write transactions via `BEGIN IMMEDIATE` on its single-connection pool).
    let mut vt_query = version_targets::Entity::find_by_id(version_target_id.as_i64());
    if tx.get_database_backend() == DatabaseBackend::Postgres {
        vt_query = vt_query.lock_exclusive();
    }
    let Some(target) = vt_query.one(tx).await? else {
        return Ok(None);
    };

    let item = media_items::Entity::find_by_id(target.media_item_id)
        .one(tx)
        .await?;
    let media_type = item
        .as_ref()
        .map(|m| m.media_type.as_str())
        .unwrap_or("movie");
    let runtime_mins = item.as_ref().and_then(|m| m.runtime_mins);
    let original_language = item.as_ref().and_then(|m| m.original_language.as_deref());
    let is_anime_content = is_item_anime_content_in_tx(tx, target.media_item_id, media_type).await?;
    let effective_profile = profile
        .map(|p| effective_profile_for_target_language(p, target.preferred_language.as_deref()));
    let profile = effective_profile.as_deref();

    let needs_bad_groups = profile
        .and_then(|p| p.simple_config.as_ref())
        .is_some_and(|c| c.enabled && c.block_known_bad_groups);
    let (community_bad_groups, seadex_min_bonus_delta) = match policy {
        Some(p) => (
            if needs_bad_groups {
                p.bad_groups.clone()
            } else {
                Vec::new()
            },
            p.seadex_min_bonus_delta,
        ),
        None => (
            if needs_bad_groups {
                load_bad_groups_in_tx(tx).await?
            } else {
                Vec::new()
            },
            DEFAULT_SEADEX_MIN_BONUS_DELTA,
        ),
    };

    let mut files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(target.id))
        .order_by_asc(media_files::Column::Id)
        .all(tx)
        .await?;

    let mut file_ep_joins: Vec<media_file_episodes::Model> = Vec::new();
    let mut file_ep_counts: HashMap<i64, usize> = HashMap::new();
    if media_type != "movie" && !files.is_empty() {
        let file_ids: Vec<i64> = files.iter().map(|f| f.id).collect();
        for chunk in file_ids.chunks(500) {
            let joins = media_file_episodes::Entity::find()
                .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                .all(tx)
                .await?;
            for j in joins {
                *file_ep_counts.entry(j.media_file_id).or_insert(0) += 1;
                file_ep_joins.push(j);
            }
        }
    }

    if rescore_files && let Some(prof) = profile {
        let active_simple = prof.simple_config.as_ref().filter(|c| c.enabled);
        if active_simple.is_some() || ruleset.is_some() {
            let mut score_buckets: BTreeMap<i32, Vec<i64>> = BTreeMap::new();
            for file in &mut files {
                let new_score = if let Some(simple_cfg) = active_simple {
                    let (computed, accepted) = evaluate_file_simple(
                        file,
                        original_language,
                        simple_cfg,
                        &community_bad_groups,
                        is_anime_content,
                    );
                    if simple_cfg.allows_seadex_for_content(is_anime_content)
                        && seadex_min_bonus_delta > 0
                        && accepted
                        && let Some(prev) = file.custom_format_score
                        && prev >= computed.saturating_add(seadex_min_bonus_delta)
                    {
                        // Preserve SeaDex-boosted score when rescoring offline without live SeaDex data.
                        prev
                    } else {
                        computed
                    }
                } else if let Some(rs) = ruleset {
                    let ep_cnt = file_ep_counts.get(&file.id).copied().unwrap_or(1);
                    // Offline Advanced rescoring always reflects the active profile/ruleset
                    // (live upgrade checks apply SeaDex dynamically via `score_media_file`).
                    compute_file_cf_score(
                        file,
                        ep_cnt,
                        runtime_mins,
                        original_language,
                        prof,
                        rs,
                        &community_bad_groups,
                        is_anime_content,
                    )
                } else {
                    continue;
                };

                if file.custom_format_score != Some(new_score) {
                    score_buckets.entry(new_score).or_default().push(file.id);
                    file.custom_format_score = Some(new_score);
                }
            }

            for (new_score, file_ids) in score_buckets {
                for chunk in file_ids.chunks(500) {
                    media_files::Entity::update_many()
                        .col_expr(
                            media_files::Column::CustomFormatScore,
                            Expr::value(Some(new_score)),
                        )
                        .filter(media_files::Column::Id.is_in(chunk.to_vec()))
                        .exec(tx)
                        .await?;
                }
            }
        }
    }

    let file_count = i32::try_from(files.len()).unwrap_or(i32::MAX);
    let total_size_bytes = files
        .iter()
        .fold(0i64, |acc, f| acc.saturating_add(f.size_bytes.max(0)));

    let mut best_resolution: Option<(u8, String)> = None;
    let mut best_hdr: Option<(u8, String)> = None;
    let mut file_cutoff_map: HashMap<i64, bool> = HashMap::with_capacity(files.len());

    for file in &files {
        if let Some(res) = file
            .resolution
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let rank = resolution_rank(res);
            if rank > 0
                && best_resolution
                    .as_ref()
                    .is_none_or(|(best_r, _)| rank > *best_r)
            {
                best_resolution = Some((rank, res.to_string()));
            }
        }
        if let Some(hdr) = file
            .hdr_format
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let rank = hdr_rank(hdr);
            if rank > 0 && best_hdr.as_ref().is_none_or(|(best_r, _)| rank > *best_r) {
                best_hdr = Some((rank, hdr.to_string()));
            }
        }
        let ep_cnt = file_ep_counts.get(&file.id).copied().unwrap_or(1);
        file_cutoff_map.insert(
            file.id,
            file_meets_cutoff(
                file,
                ep_cnt,
                runtime_mins,
                original_language,
                profile,
                ruleset,
                &community_bad_groups,
                seadex_min_bonus_delta,
                is_anime_content,
            ),
        );
    }

    let (
        monitored_episode_count,
        available_episode_count,
        missing_monitored_count,
        cutoff_met,
    ) = if media_type == "movie" {
        let missing = if target.monitored && file_count == 0 {
            1
        } else {
            0
        };
        let met = file_count > 0 && files.iter().any(|f| file_cutoff_map[&f.id]);
        (0, 0, missing, met)
    } else {
        let mut ep_has_any_file: HashMap<i64, bool> = HashMap::new();
        let mut ep_meets_cutoff: HashMap<i64, bool> = HashMap::new();

        for j in file_ep_joins {
            ep_has_any_file.insert(j.episode_id, true);
            if file_cutoff_map.get(&j.media_file_id).copied().unwrap_or(false) {
                ep_meets_cutoff.insert(j.episode_id, true);
            }
        }

        let target_eps = version_target_episodes::Entity::find()
            .filter(version_target_episodes::Column::VersionTargetId.eq(target.id))
            .all(tx)
            .await?;

        let now = Utc::now();
        type EpisodeAirMetaRow = (
            i64,
            i32,
            Option<String>,
            Option<chrono::DateTime<chrono::FixedOffset>>,
        );
        let mut ep_meta: HashMap<i64, (i32, bool)> = HashMap::with_capacity(target_eps.len());
        if !target_eps.is_empty() {
            let all_ep_ids: Vec<i64> = target_eps.iter().map(|vte| vte.episode_id).collect();
            for chunk in all_ep_ids.chunks(500) {
                let ep_rows: Vec<EpisodeAirMetaRow> = episodes::Entity::find()
                    .select_only()
                    .column(episodes::Column::Id)
                    .column(episodes::Column::SeasonNumber)
                    .column(episodes::Column::AirDate)
                    .column(episodes::Column::AirTimestamp)
                    .filter(episodes::Column::Id.is_in(chunk.to_vec()))
                    .into_tuple()
                    .all(tx)
                    .await?;
                for (ep_id, season_number, air_date, air_timestamp) in ep_rows {
                    let aired = episode_has_aired(air_date.as_deref(), air_timestamp, now);
                    ep_meta.insert(ep_id, (season_number, aired));
                }
            }
        }

        let mut mon_cnt = 0i32;
        let mut mon_avail_cnt = 0i32;
        let mut aired_mon_cnt = 0i32;
        let mut regular_avail_cnt = 0i32;
        let mut missing_cnt = 0i32;
        let mut all_monitored_met = true;
        let mut all_regular_available_met = true;
        let mut buckets: [Vec<i64>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];

        for vte in target_eps {
            let new_has_file = ep_has_any_file.get(&vte.episode_id).copied().unwrap_or(false);
            let new_cutoff_met = ep_meets_cutoff
                .get(&vte.episode_id)
                .copied()
                .unwrap_or(false);
            let was_monitored = vte.monitored;
            let (season_number, is_aired) = ep_meta
                .get(&vte.episode_id)
                .copied()
                .unwrap_or((1, false));
            let is_special = season_number == 0;

            if (vte.has_file, vte.cutoff_met) != (new_has_file, new_cutoff_met) {
                let idx = (usize::from(new_has_file) << 1) | usize::from(new_cutoff_met);
                buckets[idx].push(vte.episode_id);
            }

            if was_monitored {
                mon_cnt = mon_cnt.saturating_add(1);
                if new_has_file {
                    mon_avail_cnt = mon_avail_cnt.saturating_add(1);
                }
                if is_aired {
                    aired_mon_cnt = aired_mon_cnt.saturating_add(1);
                    if !new_has_file {
                        if target.monitored {
                            missing_cnt = missing_cnt.saturating_add(1);
                        }
                        all_monitored_met = false;
                    } else if !new_cutoff_met {
                        all_monitored_met = false;
                    }
                } else if new_has_file && !new_cutoff_met {
                    all_monitored_met = false;
                }
            }

            if new_has_file && !is_special {
                regular_avail_cnt = regular_avail_cnt.saturating_add(1);
                if !new_cutoff_met {
                    all_regular_available_met = false;
                }
            }
        }

        for (idx, ep_ids) in buckets.into_iter().enumerate() {
            if ep_ids.is_empty() {
                continue;
            }
            let new_has_file = (idx & 2) != 0;
            let new_cutoff_met = (idx & 1) != 0;
            for chunk in ep_ids.chunks(500) {
                version_target_episodes::Entity::update_many()
                    .col_expr(
                        version_target_episodes::Column::HasFile,
                        Expr::value(new_has_file),
                    )
                    .col_expr(
                        version_target_episodes::Column::CutoffMet,
                        Expr::value(new_cutoff_met),
                    )
                    .filter(version_target_episodes::Column::VersionTargetId.eq(target.id))
                    .filter(version_target_episodes::Column::EpisodeId.is_in(chunk.to_vec()))
                    .exec(tx)
                    .await?;
            }
        }

        let avail_cnt = if mon_cnt > 0 {
            mon_avail_cnt
        } else {
            regular_avail_cnt
        };

        let target_cutoff_met = compute_series_target_cutoff_met(
            aired_mon_cnt,
            mon_cnt,
            mon_avail_cnt,
            regular_avail_cnt,
            all_monitored_met,
            all_regular_available_met,
        );

        (mon_cnt, avail_cnt, missing_cnt, target_cutoff_met)
    };

    let snapshot = TargetRollupSnapshot {
        file_count,
        total_size_bytes,
        monitored_episode_count,
        available_episode_count,
        missing_monitored_count,
        best_resolution: best_resolution.map(|(_, v)| v),
        best_hdr: best_hdr.map(|(_, v)| v),
        cutoff_met,
    };

    let unchanged = target.file_count == snapshot.file_count
        && target.total_size_bytes == snapshot.total_size_bytes
        && target.monitored_episode_count == snapshot.monitored_episode_count
        && target.available_episode_count == snapshot.available_episode_count
        && target.missing_monitored_count == snapshot.missing_monitored_count
        && target.best_resolution == snapshot.best_resolution
        && target.best_hdr == snapshot.best_hdr
        && target.cutoff_met == snapshot.cutoff_met;
    if !unchanged {
        let mut active: version_targets::ActiveModel = target.into();
        active.file_count = Set(snapshot.file_count);
        active.total_size_bytes = Set(snapshot.total_size_bytes);
        active.monitored_episode_count = Set(snapshot.monitored_episode_count);
        active.available_episode_count = Set(snapshot.available_episode_count);
        active.missing_monitored_count = Set(snapshot.missing_monitored_count);
        active.best_resolution = Set(snapshot.best_resolution.clone());
        active.best_hdr = Set(snapshot.best_hdr.clone());
        active.cutoff_met = Set(snapshot.cutoff_met);
        active.updated_at = Set(Utc::now().fixed_offset());
        active.update(tx).await?;
    }

    Ok(Some(snapshot))
}

#[cfg(test)]
mod tests;

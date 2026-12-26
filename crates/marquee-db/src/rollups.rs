//! Transactional `version_targets` and `version_target_episodes` rollup maintenance.
//!
//! Owns atomic rollup recomputation (file counts, sizes, best resolution/HDR, episode availability,
//! and cutoff status) inside an active `DatabaseTransaction` on both SQLite and PostgreSQL.
//! Does *not* own quality profile CRUD or settings management (`marquee-core::quality`); callers
//! can pass an explicit [`RollupPolicy`] resolved by `marquee-core` so scoring/cutoff policy is
//! injected rather than hardcoded inside `marquee-db`.

use std::collections::{BTreeMap, HashMap};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseTransaction, DbErr,
    EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set, sea_query::Expr,
};

use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::{
    BadGroupsFeed, CompiledRuleset, QualityProfile, QualityTierConfig, ScoreContext,
    SimpleProfileConfig, effective_cutoff_rank, effective_profile_for_target_language,
    effective_quality_rank, evaluate_simple_rules, resolve_quality_name,
    score_release_with_context,
};
use marquee_domain::{CustomFormatId, QualityProfileId, VersionTargetId};

use crate::entities::{
    episodes, media_file_episodes, media_files, media_items, quality_profile_format_scores,
    quality_profile_items, quality_profiles, settings, version_target_episodes, version_targets,
};

const CONFIG_KEY_BAD_GROUPS_FEED: &str = "quality.bad_groups_feed";
const CONFIG_KEY_AUTOMATION: &str = "settings.automation";
/// Default score delta above offline Simple scoring that indicates a persisted SeaDex bonus
/// (`+1500` Alt / `+3000` Best) when rescoring without live SeaDex metadata.
pub const DEFAULT_SEADEX_MIN_BONUS_DELTA: i32 = 1500;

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

fn episode_has_aired(
    air_date: Option<&str>,
    air_timestamp: Option<chrono::DateTime<chrono::FixedOffset>>,
    now: chrono::DateTime<Utc>,
) -> bool {
    if let Some(ts) = air_timestamp {
        return ts.with_timezone(&Utc) <= now;
    }
    if let Some(date_str) = air_date.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(d) = chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
            return d <= now.date_naive();
        }
        if let Ok(ts) = chrono::DateTime::parse_from_rfc3339(date_str) {
            return ts.with_timezone(&Utc) <= now;
        }
    }
    false
}

fn resolution_rank(raw: &str) -> u8 {
    match raw.trim().to_ascii_lowercase().as_str() {
        "4320p" | "8k" => 12,
        "2160p" | "4k" | "uhd" => 10,
        "1080p" => 8,
        "1080i" => 7,
        "720p" => 6,
        "720i" => 5,
        "576p" => 4,
        "576i" => 3,
        "480p" => 2,
        "480i" | "sd" => 1,
        _ => 0,
    }
}

fn hdr_rank(raw: &str) -> u8 {
    let lower = raw.trim().to_ascii_lowercase();
    let has_dv = lower.contains("dolby vision")
        || lower.contains("dovi")
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == "dv");
    let has_hdr10_plus = lower.contains("hdr10+") || lower.contains("hdr10plus");
    let has_hdr10 = lower.contains("hdr10");
    let has_hlg = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == "hlg");

    if has_dv && has_hdr10_plus {
        7
    } else if has_dv && has_hdr10 {
        6
    } else if has_dv {
        5
    } else if has_hdr10_plus {
        4
    } else if has_hdr10 {
        3
    } else if has_hlg {
        2
    } else if lower.contains("hdr") {
        1
    } else {
        0
    }
}

fn file_source_name(file: &media_files::Model) -> &str {
    file.original_filename
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&file.relative_path)
}

async fn load_bad_groups_in_tx(tx: &DatabaseTransaction) -> Result<Vec<String>, DbErr> {
    if let Some(auto_row) = settings::Entity::find_by_id(CONFIG_KEY_AUTOMATION)
        .one(tx)
        .await?
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&auto_row.value_text)
        && val
            .get("bad_groups_enabled")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
    {
        return Ok(Vec::new());
    }
    let row = settings::Entity::find_by_id(CONFIG_KEY_BAD_GROUPS_FEED)
        .one(tx)
        .await?;
    if let Some(row) = row {
        match serde_json::from_str::<BadGroupsFeed>(&row.value_text) {
            Ok(feed) if !feed.groups.is_empty() => return Ok(feed.groups),
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "invalid quality.bad_groups_feed JSON; falling back to built-in list"
                );
            }
        }
    }
    Ok(BadGroupsFeed::default().groups)
}

fn evaluate_file_simple(
    file: &media_files::Model,
    original_language: Option<&str>,
    simple_cfg: &SimpleProfileConfig,
    community_bad_groups: &[String],
) -> (i32, bool) {
    let source_name = file_source_name(file);
    let parsed = parse_release_name(source_name);
    let (score, _matched, rejections) = evaluate_simple_rules(
        source_name,
        &parsed,
        simple_cfg,
        community_bad_groups,
        original_language,
        None,
    );
    (score, rejections.is_empty())
}

fn compute_file_cf_score(
    file: &media_files::Model,
    runtime_mins: Option<i32>,
    original_language: Option<&str>,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
    community_bad_groups: &[String],
) -> i32 {
    let source_name = file_source_name(file);
    let stored_flags: Vec<String> = file
        .indexer_flags_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .unwrap_or_default();
    let ctx = ScoreContext {
        size_bytes: u64::try_from(file.size_bytes).ok().filter(|&s| s > 0),
        runtime_mins,
        original_language,
        indexer_flags: &stored_flags,
        community_bad_groups,
        skip_unscored_cfs: true,
        ..Default::default()
    };
    score_release_with_context(source_name, profile, ruleset, &ctx).custom_format_score
}

fn file_meets_cutoff(
    file: &media_files::Model,
    runtime_mins: Option<i32>,
    original_language: Option<&str>,
    profile: Option<&QualityProfile>,
    ruleset: Option<&CompiledRuleset>,
    community_bad_groups: &[String],
    seadex_min_bonus_delta: i32,
) -> bool {
    let Some(profile) = profile else {
        return true;
    };

    let tier = file
        .quality_tier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| resolve_quality_name(&parse_release_name(file_source_name(file))));

    let is_allowed = profile
        .qualities
        .iter()
        .find(|q| q.name.eq_ignore_ascii_case(&tier))
        .is_some_and(|q| q.allowed);
    if !is_allowed {
        return false;
    }

    let Some(file_rank) = effective_quality_rank(&profile.qualities, &tier) else {
        return false;
    };

    if !profile.upgrade_allowed {
        return true;
    }

    let Some(cutoff_rank) = effective_cutoff_rank(&profile.qualities, &profile.cutoff_quality)
    else {
        return false;
    };

    // Lower rank index = higher quality. Any file below cutoff quality does not meet cutoff.
    if file_rank > cutoff_rank {
        return false;
    }

    if let Some(simple_cfg) = profile.simple_config.as_ref().filter(|c| c.enabled) {
        let (computed_score, accepted) =
            evaluate_file_simple(file, original_language, simple_cfg, community_bad_groups);
        if !accepted {
            return false;
        }
        let file_score = if simple_cfg.prefer_seadex
            && let Some(prev) = file.custom_format_score
            && prev >= computed_score.saturating_add(seadex_min_bonus_delta)
        {
            prev
        } else {
            computed_score
        };
        return file_score >= profile.effective_cutoff_format_score_with_seadex(false);
    }

    let file_score = match file.custom_format_score {
        Some(score) => score,
        None => ruleset
            .map(|rs| {
                compute_file_cf_score(
                    file,
                    runtime_mins,
                    original_language,
                    profile,
                    rs,
                    community_bad_groups,
                )
            })
            .unwrap_or(0),
    };

    file_score >= profile.min_format_score && file_score >= profile.effective_cutoff_format_score()
}

/// Load a complete domain [`QualityProfile`] inside an active database transaction.
///
/// Only profiles with `mode == "simple"` receive `simple_config` so switching a profile
/// from `simple` to `advanced` never leaks stale simple rules during cutoff or upgrade checks.
pub async fn load_domain_quality_profile_in_tx(
    tx: &DatabaseTransaction,
    profile_id: QualityProfileId,
) -> Result<Option<QualityProfile>, DbErr> {
    let Some(row) = quality_profiles::Entity::find_by_id(profile_id.as_i64())
        .one(tx)
        .await?
    else {
        return Ok(None);
    };

    let items = quality_profile_items::Entity::find()
        .filter(quality_profile_items::Column::QualityProfileId.eq(row.id))
        .order_by_asc(quality_profile_items::Column::Position)
        .all(tx)
        .await?;
    let scores = quality_profile_format_scores::Entity::find()
        .filter(quality_profile_format_scores::Column::QualityProfileId.eq(row.id))
        .all(tx)
        .await?;

    let qualities = items
        .into_iter()
        .map(|item| QualityTierConfig {
            name: item.quality_name,
            allowed: item.allowed,
            min_mb_per_min: item.min_mb_per_min,
            max_mb_per_min: item.max_mb_per_min,
            preferred_mb_per_min: item.preferred_mb_per_min,
            group: item.group_name,
        })
        .collect();

    let mut format_scores = BTreeMap::new();
    for score in scores {
        format_scores.insert(CustomFormatId::new(score.custom_format_id), score.score);
    }

    let simple_config = if row.mode.eq_ignore_ascii_case("simple") {
        let cfg = match row.simple_config_json.as_deref() {
            Some(raw) if !raw.trim().is_empty() => {
                match serde_json::from_str::<SimpleProfileConfig>(raw) {
                    Ok(parsed) => parsed,
                    Err(err) => {
                        tracing::warn!(
                            profile_id = row.id,
                            error = %err,
                            "invalid simple_config_json on quality profile; falling back to default"
                        );
                        SimpleProfileConfig::default()
                    }
                }
            }
            _ => SimpleProfileConfig::default(),
        };
        Some(cfg)
    } else {
        None
    };

    Ok(Some(QualityProfile {
        id: QualityProfileId::new(row.id),
        name: row.name,
        media_type: row.media_type,
        language: row.language,
        upgrade_allowed: row.upgrade_allowed,
        cutoff_quality: row.cutoff_quality,
        min_format_score: row.min_format_score,
        cutoff_format_score: row.cutoff_format_score,
        min_upgrade_increment: row.min_upgrade_increment,
        qualities,
        format_scores,
        source: row.source,
        external_id: row.external_id,
        simple_config,
    }))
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
                    );
                    if simple_cfg.prefer_seadex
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
                    compute_file_cf_score(
                        file,
                        runtime_mins,
                        original_language,
                        prof,
                        rs,
                        &community_bad_groups,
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
        file_cutoff_map.insert(
            file.id,
            file_meets_cutoff(
                file,
                runtime_mins,
                original_language,
                profile,
                ruleset,
                &community_bad_groups,
                seadex_min_bonus_delta,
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

        if !files.is_empty() {
            let file_ids: Vec<i64> = files.iter().map(|f| f.id).collect();
            for chunk in file_ids.chunks(500) {
                let joins = media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                    .all(tx)
                    .await?;
                for j in joins {
                    ep_has_any_file.insert(j.episode_id, true);
                    if file_cutoff_map.get(&j.media_file_id).copied().unwrap_or(false) {
                        ep_meets_cutoff.insert(j.episode_id, true);
                    }
                }
            }
        }

        let target_eps = version_target_episodes::Entity::find()
            .filter(version_target_episodes::Column::VersionTargetId.eq(target.id))
            .all(tx)
            .await?;

        let now = Utc::now();
        // Map episode_id -> (season_number, is_aired) using a narrow column projection.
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

        // When episodes are monitored, count only monitored available episodes so
        // `available_episode_count <= monitored_episode_count` always holds (preventing >100%
        // progress or unmonitored Season 0 specials inflating progress). When no episodes are
        // monitored, fall back to regular (non-special) episodes on disk.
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

    Ok(Some(snapshot))
}

fn compute_series_target_cutoff_met(
    aired_mon_cnt: i32,
    mon_cnt: i32,
    mon_avail_cnt: i32,
    regular_avail_cnt: i32,
    all_monitored_met: bool,
    all_regular_available_met: bool,
) -> bool {
    if aired_mon_cnt > 0 {
        all_monitored_met
    } else if mon_cnt > 0 {
        (mon_avail_cnt > 0 || regular_avail_cnt > 0) && all_monitored_met
    } else {
        regular_avail_cnt > 0 && all_regular_available_met
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::{episode_has_aired, hdr_rank, resolution_rank};

    #[test]
    fn resolution_and_hdr_ranks_order_cleanly() {
        assert!(resolution_rank("4320p") > resolution_rank("2160p"));
        assert!(resolution_rank("8K") == resolution_rank("4320p"));
        assert!(resolution_rank("1080p") > resolution_rank("1080i"));
        assert!(resolution_rank("1080i") > resolution_rank("720p"));
        assert!(resolution_rank("480p") > resolution_rank("480i"));

        assert!(hdr_rank("DV HDR10+") > hdr_rank("DV HDR10"));
        assert!(hdr_rank("DV HDR10") > hdr_rank("DV"));
        assert!(hdr_rank("HDR10/DV") > hdr_rank("DV"));
        assert!(hdr_rank("HDR10+DV") > hdr_rank("DV"));
        assert!(hdr_rank("DV") > hdr_rank("HDR10+"));
        assert!(hdr_rank("HDR10+") > hdr_rank("HDR10"));
        assert!(hdr_rank("HDR10") > hdr_rank("HLG"));
        assert!(hdr_rank("HLG") > hdr_rank("HDR"));
        assert_eq!(hdr_rank("SDR"), 0);
    }

    #[test]
    fn episode_has_aired_supports_date_and_rfc3339() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
        assert!(episode_has_aired(Some("2026-06-15"), None, now));
        assert!(!episode_has_aired(Some("2026-06-16"), None, now));
        assert!(episode_has_aired(Some("2026-06-15T11:59:59Z"), None, now));
        assert!(!episode_has_aired(Some("2026-06-15T12:00:01Z"), None, now));
        assert!(!episode_has_aired(None, None, now));
    }

    #[test]
    fn anime_archival_bd_and_dual_audio_cutoff_do_not_stall_without_seadex() {
        use std::collections::BTreeMap;

        use chrono::Utc;
        use marquee_domain::QualityProfileId;
        use marquee_domain::quality::{QualityProfile, SimpleProfileConfig, default_all_tiers};

        use super::file_meets_cutoff;
        use crate::entities::media_files;

        let now = Utc::now().fixed_offset();
        let make_file = |name: &str, tier: &str, score: Option<i32>| media_files::Model {
            id: 1,
            version_target_id: 1,
            relative_path: name.to_string(),
            size_bytes: 2_000_000_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("HEVC".to_string()),
            hdr_format: None,
            audio_codec: Some("FLAC".to_string()),
            audio_channels: Some("2.0".to_string()),
            audio_languages: None,
            subtitle_languages: None,
            release_group: Some("Judas".to_string()),
            quality_source: Some("Bluray".to_string()),
            quality_tier: Some(tier.to_string()),
            custom_format_score: score,
            edition: None,
            original_filename: Some(name.to_string()),
            indexer_flags_json: None,
            revision: None,
            media_info_json: None,
            discovered_at: now,
        };

        let archival = QualityProfile {
            id: QualityProfileId::new(1),
            name: "Anime Archival".to_string(),
            media_type: "anime".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: SimpleProfileConfig::for_anime_preset("archival_bd"),
        };
        let regular_bd = make_file(
            "[Judas] Frieren - 01 [1080p BluRay 10bit FLAC].mkv",
            "Bluray-1080p",
            Some(400),
        );
        assert!(
            file_meets_cutoff(
                &regular_bd,
                Some(24),
                Some("ja"),
                Some(&archival),
                None,
                &[],
                super::DEFAULT_SEADEX_MIN_BONUS_DELTA,
            ),
            "archival_bd Bluray-1080p must meet cutoff without live SeaDex matching"
        );

        let dual_audio = QualityProfile {
            id: QualityProfileId::new(2),
            name: "Anime Dual Audio".to_string(),
            simple_config: SimpleProfileConfig::for_anime_preset("dual_audio"),
            ..archival
        };
        let subbed_bd = make_file(
            "[SubsPlease] Frieren - 01 [1080p BluRay 10bit].mkv",
            "Bluray-1080p",
            Some(400),
        );
        assert!(
            !file_meets_cutoff(
                &subbed_bd,
                Some(24),
                Some("ja"),
                Some(&dual_audio),
                None,
                &[],
                super::DEFAULT_SEADEX_MIN_BONUS_DELTA,
            ),
            "subbed-only file must remain below dual_audio cutoff (2000)"
        );
        let dual_bd = make_file(
            "[Judas] Frieren - 01 [1080p BluRay Dual Audio 10bit].mkv",
            "Bluray-1080p",
            Some(2400),
        );
        assert!(
            file_meets_cutoff(
                &dual_bd,
                Some(24),
                Some("ja"),
                Some(&dual_audio),
                None,
                &[],
                super::DEFAULT_SEADEX_MIN_BONUS_DELTA,
            ),
            "Dual Audio Bluray-1080p must meet dual_audio cutoff without waiting for unreachable SeaDex +3000"
        );
    }

    #[test]
    fn simple_rollup_self_heals_disallowed_cutoff_and_ignores_stale_negative_cf_score() {
        use std::collections::BTreeMap;

        use chrono::Utc;
        use marquee_domain::QualityProfileId;
        use marquee_domain::quality::{
            QualityProfile, SimpleProfileConfig, apply_simple_stage_groups, default_all_tiers,
        };

        use super::file_meets_cutoff;
        use crate::entities::media_files;

        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if matches!(t.name.as_str(), "WEBDL-1080p" | "WEBRip-1080p") {
                t.allowed = true;
            }
        }
        apply_simple_stage_groups("movie", &mut tiers);

        let profile = QualityProfile {
            id: QualityProfileId::new(10),
            name: "1080p Movies".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            // Simulate legacy DB row where Bluray-1080p was unchecked but cutoff_quality stayed stale
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers,
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig::default()),
        };

        let file = media_files::Model {
            id: 42,
            version_target_id: 1,
            relative_path: "Movie (2024)/Movie.2024.1080p.WEB-DL.HEVC.AAC5.1-GRP.mkv".to_string(),
            size_bytes: 4_500_000_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("HEVC".to_string()),
            hdr_format: None,
            audio_codec: Some("AAC".to_string()),
            audio_channels: Some("5.1".to_string()),
            audio_languages: None,
            subtitle_languages: None,
            release_group: Some("GRP".to_string()),
            quality_source: Some("WEBDL".to_string()),
            quality_tier: Some("WEBDL-1080p".to_string()),
            // Simulate stale negative score from a prior profile before rescoring
            custom_format_score: Some(-500),
            edition: None,
            original_filename: Some("Movie.2024.1080p.WEB-DL.HEVC.AAC5.1-GRP.mkv".to_string()),
            indexer_flags_json: None,
            revision: None,
            media_info_json: None,
            discovered_at: Utc::now().fixed_offset(),
        };

        assert!(
            file_meets_cutoff(
                &file,
                Some(120),
                Some("en"),
                Some(&profile),
                None,
                &[],
                super::DEFAULT_SEADEX_MIN_BONUS_DELTA,
            ),
            "1080p WEB-DL file must meet cutoff even with stale disallowed Bluray-1080p cutoff and stale negative CF score"
        );
    }

    #[test]
    fn series_target_cutoff_met_handles_future_episodes_preset_without_false_upgrade_wanted() {
        use super::compute_series_target_cutoff_met;

        // Fallout (2024) with Future Episodes: S1 & S2 on disk (unmonitored, regular_avail_cnt = 16),
        // only unaired S3 monitored (mon_cnt = 1, aired_mon_cnt = 0, mon_avail_cnt = 0).
        assert!(
            compute_series_target_cutoff_met(0, 1, 0, 16, true, true),
            "unaired future-only monitored episodes with existing aired files on disk should be cutoff met"
        );

        // Pre-air monitored file below cutoff still flags upgrade wanted (cutoff_met = false).
        assert!(!compute_series_target_cutoff_met(0, 1, 1, 16, false, true));

        // Brand-new unaired show with 0 files on disk must NOT falsely claim cutoff met.
        assert!(!compute_series_target_cutoff_met(0, 1, 0, 0, true, true));

        // Aired monitored episodes: governed strictly by all_monitored_met.
        assert!(compute_series_target_cutoff_met(8, 9, 8, 16, true, true));
        assert!(!compute_series_target_cutoff_met(8, 9, 8, 16, false, true));
    }
}

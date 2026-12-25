//! Release-to-episode matching, upgrade eligibility scoring, and external-ID/title correlation.
//!
//! Owns `match_release_to_item_episodes`, per-episode size normalization, upgrade comparison
//! against on-disk `media_files`, and title/external-ID match helpers. Does *not* query indexers
//! (`query_and_rank`) or mutate DB state (`grab/`).
//! Invariants: enforces strict scene-first precedence for episodes and strips transient `indexer_flags` in upgrade comparisons.

use std::collections::{BTreeSet, HashMap, HashSet};

use marquee_db::entities::{
    download_blocklist, episodes, media_aliases, media_external_ids, media_files, media_items,
};
use marquee_domain::EpisodeId;
use marquee_domain::parser::ParsedRelease;
use marquee_domain::quality::{
    QualityProfile, ReleaseEvaluation, ScoreContext, is_upgrade_with_policy,
    score_release_with_context,
};
use marquee_domain::PropersRepacksPolicy;
use marquee_integrations::indexers::{RawRelease, sanitize_indexer_search_query};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use crate::acquisition::SQL_IN_CHUNK_SIZE;
use crate::error::CoreError;
use crate::quality::{QualityService, profile_view_to_domain};

pub(crate) fn match_release_to_item_episodes(
    media_type: &str,
    parsed: &ParsedRelease,
    item_episodes: &[episodes::Model],
) -> (Vec<EpisodeId>, bool) {
    if item_episodes.is_empty() {
        return (Vec::new(), false);
    }

    let mut matched = BTreeSet::new();
    let mut is_season_pack = false;

    if let Some(s) = parsed.season {
        let ep_nums: Vec<i32> = if !parsed.episodes.is_empty() {
            parsed.episodes.clone()
        } else if let Some(ep) = parsed.episode {
            vec![ep]
        } else {
            Vec::new()
        };

        if !ep_nums.is_empty() {
            // Strict scene-first precedence: if ANY episode matches via
            // (scene_season_number, scene_episode_number), use ONLY scene matches
            // so offset shows never double-match canonical & scene episodes.
            let mut scene_matched = BTreeSet::new();
            for &ep_num in &ep_nums {
                for ep in item_episodes {
                    if ep.scene_season_number == Some(s) && ep.scene_episode_number == Some(ep_num)
                    {
                        scene_matched.insert(ep.id);
                    }
                }
            }
            if !scene_matched.is_empty() {
                matched = scene_matched;
            } else {
                for &ep_num in &ep_nums {
                    for ep in item_episodes {
                        if ep.season_number == s && ep.episode_number == ep_num {
                            matched.insert(ep.id);
                        }
                    }
                }
            }
        } else if parsed.is_batch {
            // Strict scene-first precedence for season packs
            let mut scene_matched = BTreeSet::new();
            for ep in item_episodes {
                if ep.scene_season_number == Some(s) {
                    scene_matched.insert(ep.id);
                }
            }
            if !scene_matched.is_empty() {
                matched = scene_matched;
            } else {
                for ep in item_episodes {
                    if ep.season_number == s {
                        matched.insert(ep.id);
                    }
                }
            }
            if !matched.is_empty() {
                is_season_pack = true;
            }
        }
    }

    if matched.is_empty()
        && let Some(ref air_date) = parsed.air_date
    {
        for ep in item_episodes {
            if ep.air_date.as_deref() == Some(air_date.as_str()) {
                matched.insert(ep.id);
            }
        }
    }

    if matched.is_empty()
        && (media_type == "anime" || parsed.season.is_none())
        && let Some(abs_start) = parsed.absolute_episode
    {
        let abs_end = parsed
            .absolute_episode_end
            .filter(|&end| end >= abs_start && end - abs_start <= 50)
            .unwrap_or(abs_start);
        if abs_end > abs_start || parsed.is_batch {
            is_season_pack = true;
        }
        let mut scene_matched = BTreeSet::new();
        for abs_num in abs_start..=abs_end {
            for ep in item_episodes {
                if ep.scene_absolute_number == Some(abs_num) {
                    scene_matched.insert(ep.id);
                }
            }
        }
        if !scene_matched.is_empty() {
            matched = scene_matched;
        } else {
            for abs_num in abs_start..=abs_end {
                for ep in item_episodes {
                    if ep.absolute_number == Some(abs_num) {
                        matched.insert(ep.id);
                    }
                }
            }
        }
    }

    (matched.into_iter().map(EpisodeId::new).collect(), is_season_pack)
}

/// Normalize a candidate release's total byte size to a per-episode byte size when the release
/// covers multiple episodes (e.g., a season pack or multi-episode release), so MB/min and
/// `SizeSpecification` rules compare apples-to-apples with single-episode `media_files`.
pub(super) fn normalize_candidate_size_bytes(
    size_bytes: Option<u64>,
    matched_episode_count: usize,
) -> Option<u64> {
    let bytes = size_bytes.filter(|&b| b > 0)?;
    if matched_episode_count > 1 {
        Some((bytes / (matched_episode_count as u64)).max(1))
    } else {
        Some(bytes)
    }
}

/// Score a candidate release for upgrade comparison against on-disk `media_files` without
/// non-persisted `indexer_flags` (e.g. `G_Freeleech`, `Internal`) so transient indexer flags
/// cannot trigger infinite upgrade loops while still contributing to acceptance and ranking.
#[allow(clippy::too_many_arguments)]
pub(super) fn candidate_eval_for_upgrade<'a>(
    raw_title: &str,
    base_eval: &ReleaseEvaluation,
    indexer_flags: &[String],
    size_bytes: Option<u64>,
    runtime_mins: Option<i32>,
    original_language: Option<&'a str>,
    community_bad_groups: &'a [String],
    seadex_match: Option<&'a marquee_domain::quality::SeaDexMatch>,
    seadex_best_bonus: Option<i32>,
    seadex_preferred_bonus: Option<i32>,
    profile: &QualityProfile,
    ruleset: &marquee_domain::quality::CompiledRuleset,
) -> ReleaseEvaluation {
    if indexer_flags.is_empty() {
        return base_eval.clone();
    }
    let ctx = ScoreContext {
        size_bytes,
        runtime_mins,
        indexer_flags: &[],
        original_language,
        release_year: None,
        community_bad_groups,
        seadex_match,
        seadex_best_bonus,
        seadex_preferred_bonus,
    };
    let mut eval = score_release_with_context(raw_title, profile, ruleset, &ctx);
    eval.accepted = base_eval.accepted;
    eval
}

fn score_media_file(
    f: &media_files::Model,
    runtime_mins: Option<i32>,
    original_language: Option<&str>,
    community_bad_groups: &[String],
    profile: &QualityProfile,
    ruleset: &marquee_domain::quality::CompiledRuleset,
) -> ReleaseEvaluation {
    let name = f
        .original_filename
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&f.relative_path);
    let ctx = ScoreContext {
        size_bytes: u64::try_from(f.size_bytes).ok().filter(|&s| s > 0),
        runtime_mins,
        indexer_flags: &[],
        original_language,
        community_bad_groups,
        ..Default::default()
    };
    score_release_with_context(name, profile, ruleset, &ctx)
}

fn pick_best_eval<'a>(evals: impl Iterator<Item = &'a ReleaseEvaluation>) -> Option<&'a ReleaseEvaluation> {
    let mut best: Option<&ReleaseEvaluation> = None;
    for eval in evals {
        let better = match best {
            None => true,
            Some(prev) => {
                let r_new = eval.quality_rank.unwrap_or(usize::MAX);
                let r_old = prev.quality_rank.unwrap_or(usize::MAX);
                r_new < r_old || (r_new == r_old && eval.custom_format_score > prev.custom_format_score)
            }
        };
        if better {
            best = Some(eval);
        }
    }
    best
}

pub(crate) struct UpgradeTargetContext<'a> {
    pub matched_ep_ids: &'a [EpisodeId],
    pub existing_files: &'a [media_files::Model],
    pub file_ep_map: &'a HashMap<i64, Vec<i64>>,
    pub target_ep_mon: &'a HashMap<i64, bool>,
    pub runtime_mins: Option<i32>,
    pub original_language: Option<&'a str>,
    pub community_bad_groups: &'a [String],
    pub profile: &'a QualityProfile,
    pub ruleset: &'a marquee_domain::quality::CompiledRuleset,
    pub propers_repacks_policy: PropersRepacksPolicy,
}

pub(crate) fn evaluate_upgrade_over_target(
    cand_eval: &ReleaseEvaluation,
    target_ctx: &UpgradeTargetContext<'_>,
) -> (bool, bool, Option<String>) {
    let matched_ep_ids = target_ctx.matched_ep_ids;
    let existing_files = target_ctx.existing_files;
    let file_ep_map = target_ctx.file_ep_map;
    let target_ep_mon = target_ctx.target_ep_mon;
    let runtime_mins = target_ctx.runtime_mins;
    let original_language = target_ctx.original_language;
    let community_bad_groups = target_ctx.community_bad_groups;
    let profile = target_ctx.profile;
    let ruleset = target_ctx.ruleset;
    let propers_repacks_policy = target_ctx.propers_repacks_policy;
    if matched_ep_ids.is_empty() {
        if existing_files.is_empty() {
            return (true, false, None);
        }
        let evals: Vec<ReleaseEvaluation> = existing_files
            .iter()
            .map(|f| {
                score_media_file(
                    f,
                    runtime_mins,
                    original_language,
                    community_bad_groups,
                    profile,
                    ruleset,
                )
            })
            .collect();
        if let Some(best_cur) = pick_best_eval(evals.iter()) {
            let decision =
                is_upgrade_with_policy(best_cur, cand_eval, profile, propers_repacks_policy);
            if decision.should_upgrade {
                return (true, true, None);
            }
            return (false, false, Some(decision.reason));
        }
        return (true, false, None);
    }

    let monitored_matched: Vec<i64> = matched_ep_ids
        .iter()
        .map(|e| e.as_i64())
        .filter(|eid| target_ep_mon.get(eid).copied().unwrap_or(true))
        .collect();
    let check_eps: Vec<i64> = if monitored_matched.is_empty() {
        matched_ep_ids.iter().map(|e| e.as_i64()).collect()
    } else {
        monitored_matched
    };

    let matched_set: HashSet<i64> = check_eps.iter().copied().collect();
    let mut file_evals: HashMap<i64, ReleaseEvaluation> = HashMap::new();
    let mut ep_files: HashMap<i64, Vec<i64>> = HashMap::new();
    for f in existing_files {
        if let Some(f_eps) = file_ep_map.get(&f.id) {
            let overlaps = f_eps.iter().any(|eid| matched_set.contains(eid));
            if overlaps {
                file_evals.insert(
                    f.id,
                    score_media_file(
                        f,
                        runtime_mins,
                        original_language,
                        community_bad_groups,
                        profile,
                        ruleset,
                    ),
                );
                for &eid in f_eps {
                    if matched_set.contains(&eid) {
                        ep_files.entry(eid).or_default().push(f.id);
                    }
                }
            }
        }
    }

    let cand_rank = cand_eval.quality_rank.unwrap_or(usize::MAX);
    let mut any_missing = false;
    let mut any_upgraded = false;
    let mut last_reason: Option<String> = None;

    for eid in check_eps {
        let Some(fids) = ep_files.get(&eid) else {
            any_missing = true;
            continue;
        };
        let Some(best_cur) = pick_best_eval(fids.iter().filter_map(|fid| file_evals.get(fid))) else {
            any_missing = true;
            continue;
        };
        let decision =
            is_upgrade_with_policy(best_cur, cand_eval, profile, propers_repacks_policy);
        if decision.should_upgrade {
            any_upgraded = true;
            continue;
        }
        let cur_rank = best_cur.quality_rank.unwrap_or(usize::MAX);
        let is_downgrade = cand_rank > cur_rank
            || (cand_rank == cur_rank
                && cand_eval.custom_format_score < best_cur.custom_format_score);
        if is_downgrade {
            return (
                false,
                false,
                Some(format!("Would downgrade existing episode: {}", decision.reason)),
            );
        }
        last_reason = Some(decision.reason);
    }

    if any_missing || any_upgraded {
        (true, any_upgraded, None)
    } else {
        (
            false,
            false,
            last_reason.or_else(|| Some("Existing episode files already meet target".to_string())),
        )
    }
}

pub(crate) fn is_candidate_upgrade_over_target(
    cand_eval: &ReleaseEvaluation,
    target_ctx: &UpgradeTargetContext<'_>,
) -> bool {
    evaluate_upgrade_over_target(cand_eval, target_ctx).0
}

pub(super) fn looks_like_tv_release(parsed: &ParsedRelease, categories: &[i32]) -> bool {
    if parsed.season.is_some()
        || parsed.episode.is_some()
        || !parsed.episodes.is_empty()
        || parsed.air_date.is_some()
        || parsed.is_batch
    {
        return true;
    }
    if !categories.is_empty() {
        let has_tv = categories.iter().any(|c| (5000..6000).contains(c));
        let has_movie = categories.iter().any(|c| (2000..3000).contains(c));
        if has_tv && !has_movie {
            return true;
        }
    }
    false
}

#[derive(Debug, Default)]
pub(super) struct ItemExternalIds {
    pub(super) tmdb_ids: Vec<i32>,
    pub(super) tvdb_ids: Vec<i32>,
    pub(super) imdb_ids: Vec<String>,
}

impl ItemExternalIds {
    pub(super) fn from_rows(rows: &[media_external_ids::Model]) -> Self {
        let mut out = Self::default();
        for ext in rows {
            match ext.provider.as_str() {
                "tmdb_movie" | "tmdb_tv" => {
                    if let Ok(v) = ext.external_id.trim().parse::<i32>() {
                        out.tmdb_ids.push(v);
                    }
                }
                "tvdb" => {
                    if let Ok(v) = ext.external_id.trim().parse::<i32>() {
                        out.tvdb_ids.push(v);
                    }
                }
                "imdb" => {
                    if let Some(norm) = normalize_imdb_id(&ext.external_id) {
                        out.imdb_ids.push(norm);
                    }
                }
                _ => {}
            }
        }
        out
    }
}

#[derive(Debug, Default)]
pub(super) struct ExternalIdLookup {
    pub(super) tmdb: HashMap<i32, Vec<i64>>,
    pub(super) tvdb: HashMap<i32, Vec<i64>>,
    pub(super) imdb: HashMap<String, Vec<i64>>,
}

impl ExternalIdLookup {
    pub(super) fn find_matches(&self, rel: &RawRelease) -> HashSet<i64> {
        let mut out = HashSet::new();
        if let Some(v) = rel.tmdb_id
            && let Some(ids) = self.tmdb.get(&v)
        {
            out.extend(ids.iter().copied());
        }
        if let Some(v) = rel.tvdb_id
            && let Some(ids) = self.tvdb.get(&v)
        {
            out.extend(ids.iter().copied());
        }
        if let Some(ref raw_imdb) = rel.imdb_id
            && let Some(norm) = normalize_imdb_id(raw_imdb)
            && let Some(ids) = self.imdb.get(&norm)
        {
            out.extend(ids.iter().copied());
        }
        out
    }
}

fn normalize_imdb_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let digits = trimmed.strip_prefix("tt").unwrap_or(&trimmed).trim_start_matches('0');
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(digits.to_string())
}

pub(super) fn release_external_id_matches(item: &ItemExternalIds, rel: &RawRelease) -> Option<bool> {
    let mut compared = false;
    let mut any_match = false;
    if let Some(ref raw_imdb) = rel.imdb_id
        && let Some(norm) = normalize_imdb_id(raw_imdb)
        && !item.imdb_ids.is_empty()
    {
        compared = true;
        if item.imdb_ids.iter().any(|x| x == &norm) {
            any_match = true;
        }
    }
    if let Some(v) = rel.tmdb_id
        && !item.tmdb_ids.is_empty()
    {
        compared = true;
        if item.tmdb_ids.contains(&v) {
            any_match = true;
        }
    }
    if let Some(v) = rel.tvdb_id
        && !item.tvdb_ids.is_empty()
    {
        compared = true;
        if item.tvdb_ids.contains(&v) {
            any_match = true;
        }
    }
    if !compared {
        None
    } else {
        Some(any_match)
    }
}

pub(super) fn normalize_match_title(raw: &str) -> String {
    sanitize_indexer_search_query(raw)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Returns all normalized lookup keys for an item title/alias (canonical normalized form plus an
/// `and`-omitted variant when present, so both `Dungeons.and.Dragons` and `Dungeons.Dragons` match
/// `Dungeons & Dragons`).
pub(crate) fn normalized_title_variants(raw: &str) -> Vec<String> {
    let norm = normalize_match_title(raw);
    if norm.is_empty() {
        return Vec::new();
    }
    let mut out = vec![norm.clone()];
    if norm.contains(" and ") {
        let dropped = norm
            .split_whitespace()
            .filter(|&w| w != "and")
            .collect::<Vec<_>>()
            .join(" ");
        if !dropped.is_empty() && dropped != norm {
            out.push(dropped);
        }
    }
    out
}

/// Validates that a non-ID-matched release's parsed title (and movie year) plausibly matches the
/// target media item or one of its aliases. Returns `None` on match, or `Some(reason)` on mismatch.
pub(super) fn release_title_and_year_matches_item(
    media_type: &str,
    item_title: &str,
    item_year: Option<i32>,
    aliases: &[String],
    parsed: &ParsedRelease,
) -> Option<String> {
    let mut target_norms: Vec<String> = Vec::new();
    for raw in std::iter::once(item_title).chain(aliases.iter().map(String::as_str)) {
        for v in normalized_title_variants(raw) {
            if !target_norms.contains(&v) {
                target_norms.push(v);
            }
        }
    }
    if target_norms.is_empty() {
        return None;
    }

    let rel_norm = normalize_match_title(&parsed.title);
    if rel_norm.is_empty() {
        return Some(format!(
            "Release title could not be matched to '{}'",
            item_title.trim()
        ));
    }
    let rel_compact = rel_norm.replace(' ', "");
    let rel_no_and = if rel_norm.contains(" and ") {
        Some(
            rel_norm
                .split_whitespace()
                .filter(|&w| w != "and")
                .collect::<Vec<_>>()
                .join(" "),
        )
    } else {
        None
    };

    let title_matched = target_norms.iter().any(|t| {
        if rel_norm == *t || rel_compact == t.replace(' ', "") {
            return true;
        }
        if let Some(ref r_no_and) = rel_no_and
            && r_no_and == t
        {
            return true;
        }
        if let Some(y) = item_year {
            let with_year = format!("{t} {y}");
            if rel_norm == with_year {
                return true;
            }
        }
        false
    });

    if !title_matched {
        return Some(format!(
            "Release title '{}' does not match '{}'",
            parsed.title.trim(),
            item_title.trim()
        ));
    }

    if media_type == "movie"
        && let (Some(ry), Some(iy)) = (parsed.year, item_year)
        && (ry - iy).abs() > 1
    {
        return Some(format!(
            "Release year {ry} does not match expected year {iy}"
        ));
    }

    None
}

/// Shared read-only catalog lookup tables for correlating releases/files against monitored items.
#[derive(Default)]
pub(crate) struct CatalogMatchIndex {
    pub(crate) items_by_id: HashMap<i64, media_items::Model>,
    pub(crate) alias_map: HashMap<String, Vec<i64>>,
    pub(super) ext_ids_by_item: HashMap<i64, ItemExternalIds>,
    pub(super) ext_lookup: ExternalIdLookup,
}

impl CatalogMatchIndex {
    /// Loads `media_items`, `media_aliases`, and optionally `media_external_ids` in `SQL_IN_CHUNK_SIZE` chunks.
    pub(crate) async fn load(
        conn: &DatabaseConnection,
        item_ids: &[i64],
        include_external_ids: bool,
    ) -> Result<Self, CoreError> {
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

        let mut ext_ids_by_item: HashMap<i64, ItemExternalIds> = HashMap::new();
        let mut ext_lookup = ExternalIdLookup::default();
        if include_external_ids {
            let mut ext_by_item_rows: HashMap<i64, Vec<media_external_ids::Model>> = HashMap::new();
            for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for row in media_external_ids::Entity::find()
                    .filter(media_external_ids::Column::MediaItemId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    ext_by_item_rows
                        .entry(row.media_item_id)
                        .or_default()
                        .push(row);
                }
            }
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
        }

        Ok(Self {
            items_by_id,
            alias_map,
            ext_ids_by_item,
            ext_lookup,
        })
    }
}

/// Shared global + per-item download blocklist lookup table (`rss_sync` and `push`).
#[derive(Default)]
pub(super) struct BlocklistLookup {
    titles: HashMap<Option<i64>, HashSet<String>>,
    hashes: HashMap<Option<i64>, HashSet<String>>,
}

impl BlocklistLookup {
    pub(super) async fn load(
        conn: &DatabaseConnection,
        item_ids: &[i64],
    ) -> Result<Self, CoreError> {
        let mut rows = download_blocklist::Entity::find()
            .filter(download_blocklist::Column::MediaItemId.is_null())
            .all(conn)
            .await?;
        for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
            rows.extend(
                download_blocklist::Entity::find()
                    .filter(download_blocklist::Column::MediaItemId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?,
            );
        }
        let mut titles: HashMap<Option<i64>, HashSet<String>> = HashMap::new();
        let mut hashes: HashMap<Option<i64>, HashSet<String>> = HashMap::new();
        for b in rows {
            titles
                .entry(b.media_item_id)
                .or_default()
                .insert(b.release_title.trim().to_ascii_lowercase());
            if let Some(h) = b.download_id.as_deref() {
                let h_norm = h.trim().to_ascii_lowercase();
                if !h_norm.is_empty() {
                    hashes.entry(b.media_item_id).or_default().insert(h_norm);
                }
            }
        }
        Ok(Self { titles, hashes })
    }

    pub(super) fn is_blocked(
        &self,
        item_id: i64,
        title_lower: &str,
        hash_lower: Option<&str>,
    ) -> bool {
        [None, Some(item_id)].into_iter().any(|scope| {
            self.titles
                .get(&scope)
                .is_some_and(|set| set.contains(title_lower))
                || hash_lower.is_some_and(|h| {
                    self.hashes
                        .get(&scope)
                        .is_some_and(|set| set.contains(h))
                })
        })
    }
}

/// Verifies a candidate catalog item is compatible with a parsed release (rejecting TV releases
/// for movies, contradicting external IDs, and unconfirmed `> 1` year mismatches).
pub(super) fn release_matches_item_constraints(
    item: &media_items::Model,
    parsed: &ParsedRelease,
    looks_like_tv: bool,
    ext: Option<&ItemExternalIds>,
    rel: &RawRelease,
    ext_confirmed: bool,
) -> bool {
    if item.media_type == "movie" && looks_like_tv {
        return false;
    }
    if let Some(ext) = ext
        && release_external_id_matches(ext, rel) == Some(false)
    {
        return false;
    }
    if !ext_confirmed
        && let (Some(ry), Some(iy)) = (parsed.year, item.year)
        && (ry - iy).abs() > 1
    {
        return false;
    }
    true
}

/// Loads all quality profiles hydrated with media-type-appropriate global size limits into an ID-keyed cache.
pub(super) async fn load_effective_quality_profiles(
    quality: &QualityService,
) -> Result<HashMap<i64, QualityProfile>, CoreError> {
    let movie_limits = quality.global_size_limits_for_media_type("movie").await?;
    let series_limits = quality.global_size_limits_for_media_type("series").await?;
    let mut profiles_cache: HashMap<i64, QualityProfile> = HashMap::new();
    for prof in quality.list_profiles().await? {
        let limits = match prof.media_type {
            marquee_domain::VirtualMediaType::Series | marquee_domain::VirtualMediaType::Anime => {
                &series_limits
            }
            _ => &movie_limits,
        };
        let effective = profile_view_to_domain(&prof).with_global_size_limits(limits);
        profiles_cache.insert(prof.id.as_i64(), effective);
    }
    Ok(profiles_cache)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use chrono::Utc;
    use marquee_db::entities::media_files;
    use marquee_domain::quality::{
        CompiledRuleset, CustomFormat, FormatCondition, QualityProfile, ScoreContext,
        SimpleProfileConfig, default_all_tiers, score_release_with_context,
    };
    use marquee_domain::{CustomFormatId, QualityProfileId};

    use super::{
        UpgradeTargetContext, candidate_eval_for_upgrade, evaluate_upgrade_over_target,
        normalize_candidate_size_bytes,
    };

    fn make_media_file(id: i64, original_filename: &str, size_bytes: i64) -> media_files::Model {
        let now = Utc::now().fixed_offset();
        media_files::Model {
            id,
            version_target_id: 1,
            relative_path: original_filename.to_string(),
            size_bytes,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("x264".to_string()),
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: Some("WEB-DL".to_string()),
            quality_tier: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: Some(original_filename.to_string()),
            indexer_flags_json: None,
            revision: None,
            media_info_json: None,
            discovered_at: now,
        }
    }

    #[test]
    fn season_pack_size_is_normalized_per_episode() {
        assert_eq!(normalize_candidate_size_bytes(Some(12_000_000_000), 12), Some(1_000_000_000));
        assert_eq!(normalize_candidate_size_bytes(Some(2_000_000_000), 1), Some(2_000_000_000));
        assert_eq!(normalize_candidate_size_bytes(Some(2_000_000_000), 0), Some(2_000_000_000));
        assert_eq!(normalize_candidate_size_bytes(Some(0), 10), None);
        assert_eq!(normalize_candidate_size_bytes(None, 10), None);
    }

    #[test]
    fn indexer_flag_points_do_not_cause_infinite_upgrade_loop_against_on_disk_file() {
        let fl_cf = CustomFormat {
            id: CustomFormatId::new(11),
            name: "Freeleech".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Freeleech Flag".to_string(),
                condition_type: "indexer_flag".to_string(),
                pattern: "G_Freeleech".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };
        let profile = QualityProfile {
            id: QualityProfileId::new(1),
            name: "CF Freeleech".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 100,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::from([(CustomFormatId::new(11), 50)]),
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let ruleset = CompiledRuleset::from_custom_formats(&[fl_cf]);
        let flags = vec!["G_Freeleech".to_string()];

        let title = "Dune.Part.Two.2024.1080p.WEB-DL.x264-GRP";
        let full_eval = score_release_with_context(
            title,
            &profile,
            &ruleset,
            &ScoreContext {
                indexer_flags: &flags,
                ..Default::default()
            },
        );
        // Full score keeps +50 for ranking/tie-breaking
        assert_eq!(full_eval.custom_format_score, 50);

        // Upgrade eval strips non-persisted indexer flags
        let upgrade_eval = candidate_eval_for_upgrade(
            title,
            &full_eval,
            &flags,
            None,
            Some(120),
            Some("en"),
            &[],
            None,
            None,
            None,
            &profile,
            &ruleset,
        );
        assert_eq!(upgrade_eval.custom_format_score, 0);

        let on_disk = make_media_file(1, "Dune.Part.Two.2024.1080p.WEB-DL.x264-OTHER.mkv", 4_000_000_000);
        let (ok, is_upg, _reason) = evaluate_upgrade_over_target(
            &upgrade_eval,
            &UpgradeTargetContext {
                matched_ep_ids: &[],
                existing_files: &[on_disk],
                file_ep_map: &HashMap::new(),
                target_ep_mon: &HashMap::new(),
                runtime_mins: Some(120),
                original_language: Some("en"),
                community_bad_groups: &[],
                profile: &profile,
                ruleset: &ruleset,
                propers_repacks_policy: marquee_domain::PropersRepacksPolicy::PreferAndUpgrade,
            },
        );
        assert!(!ok && !is_upg, "Freeleech flag alone must not trigger upgrade loop");
    }

    #[test]
    fn bad_group_existing_file_is_upgraded_symmetrically_in_simple_mode() {
        let profile = QualityProfile {
            id: QualityProfileId::new(2),
            name: "Simple 1080p".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig::default()),
        };
        let ruleset = CompiledRuleset::default();
        let bad_groups = vec!["YTS".to_string()];

        let cand = score_release_with_context(
            "Movie.2024.1080p.WEB-DL.x264-NTb",
            &profile,
            &ruleset,
            &ScoreContext {
                community_bad_groups: &bad_groups,
                ..Default::default()
            },
        );
        assert!(cand.accepted);

        let existing_yts = make_media_file(1, "Movie.2024.1080p.WEB-DL.x264-YTS.mkv", 2_000_000_000);
        let (ok, is_upg, _) = evaluate_upgrade_over_target(
            &cand,
            &UpgradeTargetContext {
                matched_ep_ids: &[],
                existing_files: &[existing_yts],
                file_ep_map: &HashMap::new(),
                target_ep_mon: &HashMap::new(),
                runtime_mins: Some(120),
                original_language: Some("en"),
                community_bad_groups: &bad_groups,
                profile: &profile,
                ruleset: &ruleset,
                propers_repacks_policy: marquee_domain::PropersRepacksPolicy::PreferAndUpgrade,
            },
        );
        assert!(
            ok && is_upg,
            "existing bad-group YTS file must be rejected symmetrically so good NTb release upgrades it"
        );
    }

    fn make_episode(
        id: i64,
        season: i32,
        episode: i32,
        abs: Option<i32>,
        scene_s: Option<i32>,
        scene_e: Option<i32>,
        scene_abs: Option<i32>,
    ) -> marquee_db::entities::episodes::Model {
        marquee_db::entities::episodes::Model {
            id,
            media_item_id: 1,
            season_id: season as i64,
            season_number: season,
            episode_number: episode,
            absolute_number: abs,
            scene_season_number: scene_s,
            scene_episode_number: scene_e,
            scene_absolute_number: scene_abs,
            title: None,
            overview: None,
            air_date: None,
            air_timestamp: None,
            runtime_mins: None,
        }
    }

    #[test]
    fn scene_episode_matching_uses_strict_scene_first_precedence() {
        use super::match_release_to_item_episodes;
        use marquee_domain::EpisodeId;
        use marquee_domain::parser::parse_release_name;

        // Offset show: canonical S01E13 has scene S02E01, while canonical S02E01 also exists
        let eps = vec![
            make_episode(101, 1, 13, Some(13), Some(2), Some(1), Some(14)),
            make_episode(201, 2, 1, Some(14), Some(3), Some(1), Some(26)),
        ];

        // 1. Single episode S02E01 -> MUST match ONLY scene S02E01 (id=101), NOT canonical S02E01 (id=201)
        let parsed = parse_release_name("Offset.Show.S02E01.1080p.WEB-DL.mkv");
        let (matched, is_pack) = match_release_to_item_episodes("series", &parsed, &eps);
        assert_eq!(matched, vec![EpisodeId::new(101)]);
        assert!(!is_pack);

        // 2. Season pack S02 -> MUST match ONLY scene season 2 (id=101), NOT canonical season 2 (id=201)
        let parsed_pack = parse_release_name("Offset.Show.S02.Complete.1080p.WEB-DL");
        let (matched_pack, is_pack) = match_release_to_item_episodes("series", &parsed_pack, &eps);
        assert_eq!(matched_pack, vec![EpisodeId::new(101)]);
        assert!(is_pack);

        // 3. Absolute #14 -> MUST match ONLY scene_absolute=14 (id=101), NOT canonical absolute=14 (id=201)
        let parsed_abs = parse_release_name("[SubsPlease] Offset Show - 14 (1080p).mkv");
        let (matched_abs, _) = match_release_to_item_episodes("anime", &parsed_abs, &eps);
        assert_eq!(matched_abs, vec![EpisodeId::new(101)]);

        // 4. Fallback to canonical when no scene match exists (S01E13 has no scene S01E13)
        let parsed_canon = parse_release_name("Offset.Show.S01E13.1080p.WEB-DL.mkv");
        let (matched_canon, _) = match_release_to_item_episodes("series", &parsed_canon, &eps);
        assert_eq!(matched_canon, vec![EpisodeId::new(101)]);
    }

    #[test]
    fn normalize_match_title_aligns_ampersands_apostrophes_and_diacritics() {
        use super::{normalize_match_title, normalized_title_variants};

        assert_eq!(
            normalize_match_title("Dungeons & Dragons: Honor Among Thieves"),
            normalize_match_title("Dungeons.and.Dragons.Honor.Among.Thieves")
        );
        assert_eq!(
            normalize_match_title("Ocean's Eleven"),
            normalize_match_title("Oceans.Eleven")
        );
        assert_eq!(
            normalize_match_title("Pokémon: Detective Pikachu"),
            normalize_match_title("Pokemon.Detective.Pikachu")
        );
        assert_eq!(
            normalize_match_title("Amélie"),
            normalize_match_title("Amelie")
        );
        assert_eq!(
            normalized_title_variants("Dungeons & Dragons: Honor Among Thieves"),
            vec![
                "dungeons and dragons honor among thieves".to_string(),
                "dungeons dragons honor among thieves".to_string(),
            ]
        );
    }

    #[test]
    fn release_title_and_year_guard_accepts_matches_and_rejects_wrong_movies() {
        use super::release_title_and_year_matches_item;
        use marquee_domain::parser::parse_release_name;

        let aliases = vec!["Honor Among Thieves".to_string()];

        // Matching scene release with `and`
        let ok1 = parse_release_name("Dungeons.and.Dragons.Honor.Among.Thieves.2023.1080p.BluRay-GRP");
        assert!(
            release_title_and_year_matches_item(
                "movie",
                "Dungeons & Dragons: Honor Among Thieves",
                Some(2023),
                &aliases,
                &ok1,
            )
            .is_none()
        );

        // Matching scene release that dropped `&`/`and`
        let ok2 = parse_release_name("Dungeons.Dragons.Honor.Among.Thieves.2023.2160p.WEB-DL-GRP");
        assert!(
            release_title_and_year_matches_item(
                "movie",
                "Dungeons & Dragons: Honor Among Thieves",
                Some(2023),
                &aliases,
                &ok2,
            )
            .is_none()
        );

        // ±1 year tolerance for festival/wide release mismatch
        let ok_year_off_one = parse_release_name("Dungeons.and.Dragons.Honor.Among.Thieves.2022.1080p.WEB-DL");
        assert!(
            release_title_and_year_matches_item(
                "movie",
                "Dungeons & Dragons: Honor Among Thieves",
                Some(2023),
                &aliases,
                &ok_year_off_one,
            )
            .is_none()
        );

        // Alias match
        let ok_alias = parse_release_name("Honor.Among.Thieves.2023.1080p.WEB-DL-GRP");
        assert!(
            release_title_and_year_matches_item(
                "movie",
                "Dungeons & Dragons: Honor Among Thieves",
                Some(2023),
                &aliases,
                &ok_alias,
            )
            .is_none()
        );

        // Wrong movie (different title)
        let bad_title = parse_release_name("Dungeons.and.Dragons.Wrath.of.the.Dragon.God.2005.1080p.BluRay");
        assert!(
            release_title_and_year_matches_item(
                "movie",
                "Dungeons & Dragons: Honor Among Thieves",
                Some(2023),
                &aliases,
                &bad_title,
            )
            .is_some()
        );

        // Remake with same title but wrong year (Dune 1984 vs Dune 2021)
        let bad_year = parse_release_name("Dune.1984.1080p.BluRay.x264-GRP");
        let reason = release_title_and_year_matches_item("movie", "Dune", Some(2021), &[], &bad_year);
        assert!(
            reason.as_deref().is_some_and(|r| r.contains("1984") && r.contains("2021")),
            "expected year mismatch rejection, got {reason:?}"
        );
    }
}

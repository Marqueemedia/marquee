//! Catalog title/alias index, external-ID correlation, blocklist lookup, and profile loading.
//!
//! Owns `ItemExternalIds`, `ExternalIdLookup`, `CatalogMatchIndex` (with year-suffixed and
//! compact alias keys), `BlocklistLookup`, `normalized_title_variants`,
//! `release_title_and_year_matches_item`, `release_matches_item_constraints`, and
//! `load_effective_quality_profiles`. Does *not* own episode/upgrade scoring (`matching::upgrade`).
//! Invariant: chunks all SQL `IN` lookups via `SQL_IN_CHUNK_SIZE`.

use std::collections::{BTreeSet, HashMap, HashSet};

use marquee_db::entities::{download_blocklist, media_aliases, media_external_ids, media_items};
use marquee_domain::parser::ParsedRelease;
use marquee_domain::quality::QualityProfile;
use marquee_integrations::indexers::{RawRelease, sanitize_indexer_search_query};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use crate::acquisition::SQL_IN_CHUNK_SIZE;
use crate::error::CoreError;
use crate::quality::{QualityService, profile_view_to_domain};

#[derive(Debug, Default)]
pub(in crate::acquisition::search) struct ItemExternalIds {
    pub(super) tmdb_ids: Vec<i32>,
    pub(super) tvdb_ids: Vec<i32>,
    pub(super) imdb_ids: Vec<String>,
}

impl ItemExternalIds {
    pub(in crate::acquisition::search) fn from_rows(rows: &[media_external_ids::Model]) -> Self {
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
pub(in crate::acquisition::search) struct ExternalIdLookup {
    pub(super) tmdb: HashMap<i32, Vec<i64>>,
    pub(super) tvdb: HashMap<i32, Vec<i64>>,
    pub(super) imdb: HashMap<String, Vec<i64>>,
}

impl ExternalIdLookup {
    pub(in crate::acquisition::search) fn find_matches(&self, rel: &RawRelease) -> HashSet<i64> {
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

pub(in crate::acquisition::search) fn release_external_id_matches(item: &ItemExternalIds, rel: &RawRelease) -> Option<bool> {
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
pub(in crate::acquisition::search) fn release_title_and_year_matches_item(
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
    pub(crate) compact_alias_map: HashMap<String, Vec<i64>>,
    pub(in crate::acquisition::search) ext_ids_by_item: HashMap<i64, ItemExternalIds>,
    pub(in crate::acquisition::search) ext_lookup: ExternalIdLookup,
}

impl CatalogMatchIndex {
    fn index_title_key(
        alias_map: &mut HashMap<String, Vec<i64>>,
        compact_alias_map: &mut HashMap<String, Vec<i64>>,
        raw: &str,
        year: Option<i32>,
        item_id: i64,
    ) {
        for norm in normalized_title_variants(raw) {
            if let Some(y) = year {
                alias_map
                    .entry(format!("{norm} {y}"))
                    .or_default()
                    .push(item_id);
            }
            let compact = norm.replace(' ', "");
            if compact.len() >= 4 {
                compact_alias_map.entry(compact).or_default().push(item_id);
            }
            alias_map.entry(norm).or_default().push(item_id);
        }
    }

    pub(crate) fn find_by_title(&self, parsed_title: &str) -> BTreeSet<i64> {
        let mut out = BTreeSet::new();
        for variant in normalized_title_variants(parsed_title) {
            if let Some(ids) = self.alias_map.get(&variant) {
                out.extend(ids.iter().copied());
            }
            let compact = variant.replace(' ', "");
            if compact.len() >= 4
                && let Some(ids) = self.compact_alias_map.get(&compact)
            {
                out.extend(ids.iter().copied());
            }
        }
        out
    }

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
        let mut compact_alias_map: HashMap<String, Vec<i64>> = HashMap::new();
        for item in items_by_id.values() {
            Self::index_title_key(
                &mut alias_map,
                &mut compact_alias_map,
                &item.title,
                item.year,
                item.id,
            );
        }
        for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
            for alias in media_aliases::Entity::find()
                .filter(media_aliases::Column::MediaItemId.is_in(chunk.iter().copied()))
                .all(conn)
                .await?
            {
                let item_year = items_by_id
                    .get(&alias.media_item_id)
                    .and_then(|item| item.year);
                Self::index_title_key(
                    &mut alias_map,
                    &mut compact_alias_map,
                    &alias.alias,
                    item_year,
                    alias.media_item_id,
                );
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
            compact_alias_map,
            ext_ids_by_item,
            ext_lookup,
        })
    }
}

/// Shared global + per-item download blocklist lookup table (`rss_sync` and `push`).
#[derive(Default)]
pub(in crate::acquisition::search) struct BlocklistLookup {
    titles: HashMap<Option<i64>, HashSet<String>>,
    hashes: HashMap<Option<i64>, HashSet<String>>,
}

impl BlocklistLookup {
    pub(in crate::acquisition::search) async fn load(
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

    pub(in crate::acquisition::search) fn is_blocked(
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
pub(in crate::acquisition::search) fn release_matches_item_constraints(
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
    if item.media_type == "movie"
        && !ext_confirmed
        && let (Some(ry), Some(iy)) = (parsed.year, item.year)
        && (ry - iy).abs() > 1
    {
        return false;
    }
    true
}

/// Loads all quality profiles hydrated with media-type-appropriate global size limits into an ID-keyed cache.
pub(in crate::acquisition::search) async fn load_effective_quality_profiles(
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
    use super::*;

    #[test]
    fn catalog_match_index_find_by_title_supports_compact_and_year_keys() {
        let mut idx = CatalogMatchIndex::default();
        CatalogMatchIndex::index_title_key(
            &mut idx.alias_map,
            &mut idx.compact_alias_map,
            "WALL·E",
            Some(2008),
            1,
        );
        CatalogMatchIndex::index_title_key(
            &mut idx.alias_map,
            &mut idx.compact_alias_map,
            "Dungeons & Dragons",
            Some(2023),
            2,
        );
        CatalogMatchIndex::index_title_key(
            &mut idx.alias_map,
            &mut idx.compact_alias_map,
            "Doctor Who",
            Some(2005),
            3,
        );
        assert!(idx.find_by_title("WALLE").contains(&1));
        assert!(idx.find_by_title("Dungeons Dragons").contains(&2));
        assert!(idx.find_by_title("Doctor Who 2005").contains(&3));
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

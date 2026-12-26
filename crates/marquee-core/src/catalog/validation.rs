//! Input validation, normalization, and transactional relation-sync helpers for `CatalogService`.
//!
//! Owns title/status/external-ID/alias sanitization, LIKE escaping, and in-TX upserts for
//! `genres`, `people`, `media_item_credits`, `media_external_ids`, and `media_aliases`.
//! Does *not* own HTTP image fetching or top-level catalog service entry points (`catalog::media_items`).
//! Invariants: strips control characters, bounds column lengths, and batches writes in `CATALOG_BATCH_CHUNK_SIZE`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use marquee_db::entities::{
    genres, media_aliases, media_external_ids, media_item_credits, media_item_genres, media_items,
    people,
};
use marquee_domain::parser::make_sort_title;
use marquee_domain::{ExternalIdProvider, MediaType};
use marquee_integrations::metadata::TmdbCreditPerson;
use sea_orm::sea_query::{Expr, ExprTrait, Func, OnConflict};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set,
};

use super::CATALOG_BATCH_CHUNK_SIZE;
use super::types::UpsertAliasInput;
use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};

pub(super) const MAX_TITLE_CHARS: usize = 255;
pub(super) const MAX_STATUS_CHARS: usize = 32;
pub(super) const MAX_DATE_CHARS: usize = 32;
pub(super) const MAX_CONTENT_RATING_CHARS: usize = 32;
pub(super) const MAX_LANGUAGE_CHARS: usize = 32;
pub(super) const MAX_BROADCAST_TYPE_CHARS: usize = 32;
pub(super) const MAX_NETWORK_NAME_CHARS: usize = 128;
pub(super) const MAX_EPISODE_GROUP_CHARS: usize = 64;
pub(super) const MAX_IMAGE_URL_CHARS: usize = 1024;
pub(super) const MAX_GENRE_CHARS: usize = 64;
pub(super) const MAX_EXTERNAL_ID_CHARS: usize = 64;
pub(super) const MAX_SOURCE_CHARS: usize = 32;

pub(super) fn validate_title(raw: &str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Media title cannot contain control characters",
            Some("title"),
        ));
    }
    let clean = raw.trim().to_string();
    let char_count = clean.chars().count();
    if char_count == 0 || char_count > MAX_TITLE_CHARS {
        return Err(CoreError::validation(
            "Media title must be between 1 and 255 characters",
            Some("title"),
        ));
    }
    Ok(clean)
}

pub(super) fn validate_collection_title(raw: &str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Collection title cannot contain control characters",
            Some("title"),
        ));
    }
    let clean = raw.trim().to_string();
    let char_count = clean.chars().count();
    if char_count == 0 || char_count > MAX_TITLE_CHARS {
        return Err(CoreError::validation(
            "Collection title must be between 1 and 255 characters",
            Some("title"),
        ));
    }
    Ok(clean)
}

pub(super) fn validate_runtime_mins(runtime_mins: Option<i32>) -> Result<Option<i32>, CoreError> {
    if let Some(r) = runtime_mins
        && r < 0
    {
        return Err(CoreError::validation(
            "runtime_mins cannot be negative",
            Some("runtime_mins"),
        ));
    }
    Ok(runtime_mins)
}

pub(super) fn sanitize_title_for_sync(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_TITLE_CHARS)
        .collect();
    if cleaned.is_empty() {
        fallback.trim().chars().take(MAX_TITLE_CHARS).collect()
    } else {
        cleaned
    }
}

pub(super) fn clean_status(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .chars()
        .take(MAX_STATUS_CHARS)
        .collect()
}

pub(super) fn compute_sort_title(title: &str) -> String {
    let generated = make_sort_title(title);
    let clean = generated.trim();
    if clean.is_empty() {
        title
            .trim()
            .to_ascii_lowercase()
            .chars()
            .take(MAX_TITLE_CHARS)
            .collect()
    } else {
        clean.chars().take(MAX_TITLE_CHARS).collect()
    }
}

pub(super) fn clean_opt_len(raw: Option<String>, max_len: usize) -> Option<String> {
    raw.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(max_len).collect())
}

pub(super) fn clean_opt_text(raw: Option<String>) -> Option<String> {
    raw.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(super) fn escape_like_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '\0' => {}
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

pub(super) fn normalize_external_ids(
    raw: &[(ExternalIdProvider, String)],
) -> Result<Vec<(ExternalIdProvider, String)>, CoreError> {
    let mut map: BTreeMap<ExternalIdProvider, String> = BTreeMap::new();
    for (provider, val) in raw {
        if val.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "External ID cannot contain control characters",
                Some("external_ids"),
            ));
        }
        let clean = val.trim().to_string();
        if clean.is_empty() {
            continue;
        }
        if clean.chars().count() > MAX_EXTERNAL_ID_CHARS {
            return Err(CoreError::validation(
                "External ID must not exceed 64 characters",
                Some("external_ids"),
            ));
        }
        map.insert(*provider, clean);
    }
    Ok(map.into_iter().collect())
}

pub(super) fn normalize_aliases(
    raw: &[UpsertAliasInput],
) -> Vec<(String, String, Option<String>, String)> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in raw {
        let alias = item.alias.trim();
        if alias.is_empty() {
            continue;
        }
        let alias_capped: String = alias.chars().take(MAX_TITLE_CHARS).collect();
        let norm = alias_capped.to_lowercase();
        if !seen.insert(norm.clone()) {
            continue;
        }
        let source = item
            .source
            .trim()
            .chars()
            .take(MAX_SOURCE_CHARS)
            .collect::<String>();
        let source = if source.is_empty() {
            "metadata".to_string()
        } else {
            source
        };
        out.push((
            alias_capped,
            norm,
            clean_opt_len(item.language.clone(), MAX_LANGUAGE_CHARS),
            source,
        ));
    }
    out
}

pub(super) fn normalize_genres(raw: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for g in raw {
        let clean = g.trim();
        if clean.is_empty() {
            continue;
        }
        let capped: String = clean.chars().take(MAX_GENRE_CHARS).collect();
        if seen.insert(capped.to_lowercase()) {
            out.push(capped);
        }
    }
    out
}

pub(super) fn provider_display_label(provider: ExternalIdProvider) -> &'static str {
    match provider {
        ExternalIdProvider::TmdbMovie | ExternalIdProvider::TmdbTv => "TMDB ID",
        ExternalIdProvider::Tvdb => "TVDB ID",
        ExternalIdProvider::Imdb => "IMDb ID",
        ExternalIdProvider::Tvmaze => "TVMaze ID",
        ExternalIdProvider::Anilist => "AniList ID",
        ExternalIdProvider::Anidb => "AniDB ID",
        ExternalIdProvider::Mal => "MyAnimeList ID",
    }
}

pub(super) async fn resolve_existing_item_id(
    tx: &DatabaseTransaction,
    expected_type: MediaType,
    ext_ids: &[(ExternalIdProvider, String)],
) -> Result<Option<i64>, CoreError> {
    let mut matched_ids = BTreeSet::new();
    for (provider, val) in ext_ids {
        if let Some(row) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(val))
            .one(tx)
            .await?
        {
            matched_ids.insert(row.media_item_id);
        }
    }
    if matched_ids.len() > 1 {
        return Err(CoreError::Conflict(
            "Supplied external IDs resolve to different existing media items".to_string(),
        ));
    }
    if let Some(&item_id) = matched_ids.iter().next() {
        if let Some(existing) = media_items::Entity::find_by_id(item_id).one(tx).await? {
            let existing_is_movie = existing.media_type == MediaType::Movie.as_str();
            let expected_is_movie = expected_type == MediaType::Movie;
            if existing_is_movie != expected_is_movie {
                return Err(CoreError::Conflict(format!(
                    "External ID belongs to a '{}' media item, incompatible with '{}'",
                    existing.media_type,
                    expected_type.as_str()
                )));
            }
        }
        return Ok(Some(item_id));
    }
    Ok(None)
}

/// Upserts external IDs for a media item.
///
/// When `replace_all` is `true` (used during Fix Match / rematch), all prior external IDs on the
/// item are removed first so stale IDs from the old match cannot leak. When `false`, only supplied
/// providers are inserted or updated in place.
pub(super) async fn upsert_external_ids(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    ext_ids: &[(ExternalIdProvider, String)],
    replace_all: bool,
) -> Result<(), CoreError> {
    let mut existing_by_provider: HashMap<String, media_external_ids::Model> = if replace_all {
        media_external_ids::Entity::delete_many()
            .filter(media_external_ids::Column::MediaItemId.eq(media_item_id))
            .exec(tx)
            .await?;
        HashMap::new()
    } else if ext_ids.is_empty() {
        return Ok(());
    } else {
        media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.eq(media_item_id))
            .all(tx)
            .await?
            .into_iter()
            .map(|r| (r.provider.clone(), r))
            .collect()
    };

    for (provider, val) in ext_ids {
        let map_conflict = |e: sea_orm::DbErr| {
            if is_unique_violation(&e) {
                CoreError::Conflict(format!(
                    "Another media item in your library already uses this {}",
                    provider_display_label(*provider)
                ))
            } else {
                map_catalog_db_err(e)
            }
        };

        if let Some(row) = existing_by_provider.remove(provider.as_str()) {
            if row.external_id != *val {
                let mut active: media_external_ids::ActiveModel = row.into();
                active.external_id = Set(val.clone());
                active.update(tx).await.map_err(map_conflict)?;
            }
        } else {
            media_external_ids::ActiveModel {
                media_item_id: Set(media_item_id),
                provider: Set(provider.as_str().to_string()),
                external_id: Set(val.clone()),
                ..Default::default()
            }
            .insert(tx)
            .await
            .map_err(map_conflict)?;
        }
    }
    Ok(())
}

pub(super) async fn replace_aliases(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    aliases: &[(String, String, Option<String>, String)],
) -> Result<(), CoreError> {
    let existing = media_aliases::Entity::find()
        .filter(media_aliases::Column::MediaItemId.eq(media_item_id))
        .all(tx)
        .await?;
    let desired_norms: BTreeSet<&str> = aliases.iter().map(|(_, norm, _, _)| norm.as_str()).collect();
    let mut existing_norms: BTreeSet<String> = BTreeSet::new();
    let mut stale_ids: Vec<i64> = Vec::new();
    for row in existing {
        if !desired_norms.contains(row.normalized_alias.as_str()) {
            stale_ids.push(row.id);
        } else {
            existing_norms.insert(row.normalized_alias);
        }
    }
    for chunk in stale_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
        media_aliases::Entity::delete_many()
            .filter(media_aliases::Column::Id.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    let mut to_insert = Vec::new();
    for (alias, norm, lang, source) in aliases {
        if existing_norms.insert(norm.clone()) {
            to_insert.push(media_aliases::ActiveModel {
                media_item_id: Set(media_item_id),
                alias: Set(alias.clone()),
                normalized_alias: Set(norm.clone()),
                language: Set(lang.clone()),
                source: Set(source.clone()),
                ..Default::default()
            });
        }
    }
    // 5 columns per row => 180 rows keeps SQLite bind params <= 900.
    for chunk in to_insert.chunks(180) {
        match media_aliases::Entity::insert_many(chunk.to_vec())
            .on_conflict(
                OnConflict::columns([
                    media_aliases::Column::MediaItemId,
                    media_aliases::Column::NormalizedAlias,
                    media_aliases::Column::Source,
                ])
                .do_nothing()
                .to_owned(),
            )
            .exec(tx)
            .await
        {
            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(super) async fn sync_aliases(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    aliases: &[(String, String, Option<String>, String)],
) -> Result<(), CoreError> {
    if aliases.is_empty() {
        return Ok(());
    }
    let mut existing_norms: BTreeSet<String> = media_aliases::Entity::find()
        .filter(media_aliases::Column::MediaItemId.eq(media_item_id))
        .all(tx)
        .await?
        .into_iter()
        .map(|a| a.normalized_alias)
        .collect();
    let mut to_insert = Vec::new();
    for (alias, norm, lang, source) in aliases {
        if existing_norms.insert(norm.clone()) {
            to_insert.push(media_aliases::ActiveModel {
                media_item_id: Set(media_item_id),
                alias: Set(alias.clone()),
                normalized_alias: Set(norm.clone()),
                language: Set(lang.clone()),
                source: Set(source.clone()),
                ..Default::default()
            });
        }
    }
    for chunk in to_insert.chunks(180) {
        match media_aliases::Entity::insert_many(chunk.to_vec())
            .on_conflict(
                OnConflict::columns([
                    media_aliases::Column::MediaItemId,
                    media_aliases::Column::NormalizedAlias,
                    media_aliases::Column::Source,
                ])
                .do_nothing()
                .to_owned(),
            )
            .exec(tx)
            .await
        {
            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(super) async fn sync_genres(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    genre_names: &[String],
) -> Result<(), CoreError> {
    if genre_names.is_empty() {
        media_item_genres::Entity::delete_many()
            .filter(media_item_genres::Column::MediaItemId.eq(media_item_id))
            .exec(tx)
            .await?;
        return Ok(());
    }

    let lower_names: Vec<String> = genre_names
        .iter()
        .map(|g| g.to_lowercase())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    // Match existing genres case-insensitively first so "sci-fi" reuses "Sci-Fi"
    // rather than creating case-duplicate rows in `genres`.
    let mut existing_rows = Vec::new();
    for chunk in lower_names.chunks(CATALOG_BATCH_CHUNK_SIZE) {
        let mut batch = genres::Entity::find()
            .filter(Expr::expr(Func::lower(Expr::col(genres::Column::Name))).is_in(chunk.to_vec()))
            .all(tx)
            .await?;
        existing_rows.append(&mut batch);
    }
    let mut id_by_lower: HashMap<String, i64> = HashMap::with_capacity(existing_rows.len());
    for row in existing_rows {
        id_by_lower
            .entry(row.name.to_lowercase())
            .or_insert(row.id);
    }

    let missing_models: Vec<genres::ActiveModel> = genre_names
        .iter()
        .filter(|name| !id_by_lower.contains_key(&name.to_lowercase()))
        .map(|name| genres::ActiveModel {
            name: Set(name.clone()),
            ..Default::default()
        })
        .collect();

    if !missing_models.is_empty() {
        for chunk in missing_models.chunks(CATALOG_BATCH_CHUNK_SIZE) {
            match genres::Entity::insert_many(chunk.to_vec())
                .on_conflict(OnConflict::column(genres::Column::Name).do_nothing().to_owned())
                .exec(tx)
                .await
            {
                Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                Err(e) => return Err(e.into()),
            }
        }
        for chunk in lower_names.chunks(CATALOG_BATCH_CHUNK_SIZE) {
            let refreshed = genres::Entity::find()
                .filter(
                    Expr::expr(Func::lower(Expr::col(genres::Column::Name))).is_in(chunk.to_vec()),
                )
                .all(tx)
                .await?;
            for row in refreshed {
                id_by_lower
                    .entry(row.name.to_lowercase())
                    .or_insert(row.id);
            }
        }
    }

    media_item_genres::Entity::delete_many()
        .filter(media_item_genres::Column::MediaItemId.eq(media_item_id))
        .exec(tx)
        .await?;

    let genre_ids: BTreeSet<i64> = genre_names
        .iter()
        .filter_map(|name| id_by_lower.get(&name.to_lowercase()).copied())
        .collect();
    if !genre_ids.is_empty() {
        let joins: Vec<media_item_genres::ActiveModel> = genre_ids
            .into_iter()
            .map(|gid| media_item_genres::ActiveModel {
                media_item_id: Set(media_item_id),
                genre_id: Set(gid),
            })
            .collect();
        for chunk in joins.chunks(CATALOG_BATCH_CHUNK_SIZE) {
            media_item_genres::Entity::insert_many(chunk.to_vec())
                .exec(tx)
                .await?;
        }
    }
    Ok(())
}

const MAX_PERSON_NAME_CHARS: usize = 256;
const MAX_DEPARTMENT_CHARS: usize = 64;
const MAX_JOB_CHARS: usize = 128;
const MAX_CHARACTER_CHARS: usize = 256;

pub(super) async fn sync_credits(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    credits: &[TmdbCreditPerson],
) -> Result<(), CoreError> {
    media_item_credits::Entity::delete_many()
        .filter(media_item_credits::Column::MediaItemId.eq(media_item_id))
        .exec(tx)
        .await?;
    if credits.is_empty() {
        return Ok(());
    }

    let now = chrono::Utc::now().fixed_offset();
    let mut unique_people: HashMap<i32, (&str, Option<String>, Option<String>)> = HashMap::new();
    for c in credits {
        if c.tmdb_id <= 0 {
            continue;
        }
        let name = c.name.trim();
        if name.is_empty() {
            continue;
        }
        let profile = clean_opt_len(c.profile_url.clone(), MAX_IMAGE_URL_CHARS);
        let dept = clean_opt_len(c.department.clone(), MAX_DEPARTMENT_CHARS);
        unique_people
            .entry(c.tmdb_id)
            .and_modify(|entry| {
                if entry.1.is_none() && profile.is_some() {
                    entry.1 = profile.clone();
                }
                if entry.2.is_none() && dept.is_some() {
                    entry.2 = dept.clone();
                }
            })
            .or_insert((name, profile, dept));
    }
    if unique_people.is_empty() {
        return Ok(());
    }

    let people_models: Vec<people::ActiveModel> = unique_people
        .iter()
        .map(|(&tmdb_id, (name, profile_url, dept))| {
            let clean_name: String = name.chars().take(MAX_PERSON_NAME_CHARS).collect();
            let norm = clean_name.to_lowercase();
            people::ActiveModel {
                tmdb_id: Set(tmdb_id),
                name: Set(clean_name),
                normalized_name: Set(norm),
                profile_url: Set(profile_url.clone()),
                known_for_department: Set(dept.clone()),
                updated_at: Set(now),
                ..Default::default()
            }
        })
        .collect();

    // 6 columns per row => 150 rows keeps SQLite bind params <= 900.
    for chunk in people_models.chunks(150) {
        people::Entity::insert_many(chunk.to_vec())
            .on_conflict(
                OnConflict::column(people::Column::TmdbId)
                    .update_columns([
                        people::Column::Name,
                        people::Column::NormalizedName,
                        people::Column::ProfileUrl,
                        people::Column::KnownForDepartment,
                        people::Column::UpdatedAt,
                    ])
                    .to_owned(),
            )
            .exec(tx)
            .await?;
    }

    let tmdb_ids: Vec<i32> = unique_people.keys().copied().collect();
    let mut person_rows = Vec::new();
    for chunk in tmdb_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
        let mut batch = people::Entity::find()
            .filter(people::Column::TmdbId.is_in(chunk.to_vec()))
            .all(tx)
            .await?;
        person_rows.append(&mut batch);
    }
    let person_id_by_tmdb: HashMap<i32, i64> =
        person_rows.into_iter().map(|p| (p.tmdb_id, p.id)).collect();

    let credit_models: Vec<media_item_credits::ActiveModel> = credits
        .iter()
        .filter_map(|c| {
            let person_id = *person_id_by_tmdb.get(&c.tmdb_id)?;
            let credit_type = match c.credit_type.as_str() {
                "cast" => "cast",
                "crew" => "crew",
                _ => return None,
            };
            Some(media_item_credits::ActiveModel {
                media_item_id: Set(media_item_id),
                person_id: Set(person_id),
                credit_type: Set(credit_type.to_string()),
                department: Set(clean_opt_len(c.department.clone(), MAX_DEPARTMENT_CHARS)),
                job: Set(clean_opt_len(c.job.clone(), MAX_JOB_CHARS)),
                character_name: Set(clean_opt_len(
                    c.character_name.clone(),
                    MAX_CHARACTER_CHARS,
                )),
                billing_order: Set(std::cmp::Ord::max(c.billing_order, 0)),
                ..Default::default()
            })
        })
        .collect();

    // 7 columns per row => 125 rows keeps SQLite bind params <= 875.
    for chunk in credit_models.chunks(125) {
        media_item_credits::Entity::insert_many(chunk.to_vec())
            .exec(tx)
            .await?;
    }
    Ok(())
}

pub(super) fn map_catalog_db_err(err: sea_orm::DbErr) -> CoreError {
    if is_unique_violation(&err) {
        CoreError::Conflict(
            "Duplicate external ID or unique catalog constraint violated".to_string(),
        )
    } else if is_foreign_key_violation(&err) {
        CoreError::validation(
            "Referenced collection or foreign key does not exist",
            None::<&str>,
        )
    } else {
        CoreError::from(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_title_uses_character_count_for_cjk_and_rejects_control_chars() {
        // 100 CJK chars = 300 UTF-8 bytes, well within 255 characters
        let cjk = "進".repeat(100);
        assert_eq!(validate_title(&cjk).unwrap(), cjk);

        let too_long = "進".repeat(256);
        assert!(validate_title(&too_long).is_err());

        assert!(validate_title("   ").is_err());
        assert!(validate_title("Bad\nTitle").is_err());
        assert!(validate_title("Bad\0Title").is_err());
    }

    #[test]
    fn normalize_genres_deduplicates_case_insensitively_and_caps_len() {
        let out = normalize_genres(&[
            "  Sci-Fi ".to_string(),
            "sci-fi".to_string(),
            "".to_string(),
            "Action".to_string(),
            "X".repeat(80),
        ]);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0], "Sci-Fi");
        assert_eq!(out[1], "Action");
        assert_eq!(out[2].chars().count(), MAX_GENRE_CHARS);
    }

    #[test]
    fn normalize_external_ids_trims_skips_empty_and_rejects_control_chars() {
        let out = normalize_external_ids(&[
            (ExternalIdProvider::TmdbMovie, " 1234 ".to_string()),
            (ExternalIdProvider::Imdb, "   ".to_string()),
            (ExternalIdProvider::TmdbMovie, "5678".to_string()),
        ])
        .unwrap();
        assert_eq!(out, vec![(ExternalIdProvider::TmdbMovie, "5678".to_string())]);

        assert!(
            normalize_external_ids(&[(ExternalIdProvider::Imdb, "tt123\n".to_string())]).is_err()
        );
        assert!(
            normalize_external_ids(&[(ExternalIdProvider::Imdb, "x".repeat(65))]).is_err()
        );
    }

    #[test]
    fn escape_like_literal_escapes_wildcards_and_strips_nul() {
        assert_eq!(escape_like_literal("100%_\\test\0"), "100\\%\\_\\\\test");
    }

    #[test]
    fn validate_runtime_mins_rejects_negative() {
        assert_eq!(validate_runtime_mins(None).unwrap(), None);
        assert_eq!(validate_runtime_mins(Some(0)).unwrap(), Some(0));
        assert_eq!(validate_runtime_mins(Some(120)).unwrap(), Some(120));
        assert!(validate_runtime_mins(Some(-1)).is_err());
    }
}

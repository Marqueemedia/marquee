//! Path confinement, input validation, and model-to-view hydration helpers for `targets`.
//!
//! Owns label/folder/relative-path validators (`ensure_folder_within_root`,
//! `validate_relative_file_path`) and SeaORM row-to-DTO builders for targets, files, episodes,
//! and import exclusions. Does *not* own filesystem I/O (`media_fs`, `targets::relocation_disk`).
//! Invariants: rejects control characters, `..` traversal, drive-relative paths, and paths escaping
//! the selected root folder lexically before any DB write.

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use marquee_domain::{
    EpisodeId, ImportExclusionId, LibraryId, MediaFileId, MediaItemId, MediaType,
    MinimumAvailability, MonitorNewItems, MonitorPreset, QualityProfileId, RootFolderId,
    RoutingMode, RoutingRuleId, SourceKind, TagId, VersionTargetId,
};
use marquee_db::PgLockExt;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, QueryOrder,
};

use marquee_db::entities::{
    episodes, import_exclusions, media_file_episodes, media_files, tags, version_target_episodes,
    version_target_tags, version_targets,
};

use crate::error::CoreError;
use super::types::{
    ImportExclusionView, MediaFileView, TargetEpisodeView, VersionTargetSummary,
};


/// Sanitizes a catalog title and optional release year into a safe default relative folder name,
/// stripping control characters and OS-forbidden path separators.
pub fn sanitize_default_folder_name(title: &str, year: Option<i32>, fallback_id: i64) -> String {
    let safe_title: String = title
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        .collect();
    let cleaned = safe_title.trim().trim_matches('.');
    let base = if cleaned.is_empty() {
        format!("media-{fallback_id}")
    } else {
        cleaned.to_string()
    };
    match year {
        Some(y) => format!("{base} ({y})"),
        None => base,
    }
}

pub(super) fn validate_label(raw: &str) -> Result<String, CoreError> {
    let clean = raw.trim().to_string();
    if clean.is_empty() || clean.chars().count() > 64 || clean.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Target label must be between 1 and 64 printable characters",
            Some("label"),
        ));
    }
    Ok(clean)
}

pub(super) fn validate_folder_path(raw: &str) -> Result<String, CoreError> {
    let clean = raw.trim().to_string();
    if clean.is_empty() || clean.chars().count() > 512 {
        return Err(CoreError::validation(
            "folder_path must be between 1 and 512 characters",
            Some("folder_path"),
        ));
    }
    if clean.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "folder_path must not contain control characters or NUL bytes",
            Some("folder_path"),
        ));
    }
    if clean.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(CoreError::validation(
            "folder_path must not contain '..' traversal segments",
            Some("folder_path"),
        ));
    }
    Ok(clean)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LexicalRootKind {
    Posix,
    Drive(String),
    Unc(String, String),
    Relative,
}

pub(super) fn split_lexical_path(raw: &str) -> Result<(LexicalRootKind, Vec<String>), &'static str> {
    let norm = raw.trim().replace('\\', "/");
    let stripped = norm.strip_prefix("//?/").unwrap_or(&norm);
    let (kind, rest) = if let Some(after_unc) = stripped.strip_prefix("//") {
        let mut parts = after_unc.splitn(3, '/');
        let srv = parts.next().unwrap_or("");
        let share = parts.next().unwrap_or("");
        if srv.is_empty() || share.is_empty() {
            return Err("invalid UNC path");
        }
        (
            LexicalRootKind::Unc(srv.to_ascii_lowercase(), share.to_ascii_lowercase()),
            parts.next().unwrap_or(""),
        )
    } else if let Some(rest_posix) = stripped.strip_prefix('/') {
        (LexicalRootKind::Posix, rest_posix)
    } else if stripped.len() >= 2
        && stripped.as_bytes()[0].is_ascii_alphabetic()
        && stripped.as_bytes()[1] == b':'
    {
        let drive = stripped[..2].to_ascii_lowercase();
        let after = &stripped[2..];
        let rest_drive = after
            .strip_prefix('/')
            .ok_or("drive-relative path is not allowed")?;
        (LexicalRootKind::Drive(drive), rest_drive)
    } else {
        (LexicalRootKind::Relative, stripped)
    };

    let mut comps = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err("path contains '..' traversal");
        }
        comps.push(seg.to_string());
    }
    Ok((kind, comps))
}

pub(super) fn ensure_folder_within_root(folder_path: &str, root_path: &str) -> Result<(), CoreError> {
    let (f_kind, f_comps) = split_lexical_path(folder_path)
        .map_err(|msg| CoreError::validation(format!("Invalid folder_path: {msg}"), Some("folder_path")))?;
    if f_kind == LexicalRootKind::Relative {
        if f_comps.is_empty() {
            return Err(CoreError::validation(
                "Relative folder_path must not be empty",
                Some("folder_path"),
            ));
        }
        if f_comps.first().is_some_and(|s| {
            s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':'
        }) {
            return Err(CoreError::validation(
                "folder_path must not start with a drive-relative prefix",
                Some("folder_path"),
            ));
        }
        return Ok(());
    }

    let (r_kind, r_comps) = split_lexical_path(root_path).map_err(|_| {
        CoreError::validation("Root folder has an invalid path", Some("root_folder_id"))
    })?;
    if r_kind == LexicalRootKind::Relative || f_kind != r_kind || f_comps.len() <= r_comps.len() {
        return Err(CoreError::validation(
            "folder_path must be a subdirectory inside the selected root folder",
            Some("folder_path"),
        ));
    }
    let case_insensitive = matches!(
        r_kind,
        LexicalRootKind::Drive(_) | LexicalRootKind::Unc(_, _)
    );
    let matches_prefix = r_comps.iter().zip(f_comps.iter()).all(|(r, f)| {
        if case_insensitive {
            r.eq_ignore_ascii_case(f)
        } else {
            r == f
        }
    });
    if !matches_prefix {
        return Err(CoreError::validation(
            "folder_path must reside inside the selected root folder",
            Some("folder_path"),
        ));
    }
    Ok(())
}

pub(super) fn validate_relative_file_path(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err(CoreError::validation(
            "relative_path must be between 1 and 512 characters",
            Some("relative_path"),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "relative_path must not contain control characters or NUL bytes",
            Some("relative_path"),
        ));
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.starts_with('/') || normalized.ends_with('/') {
        return Err(CoreError::validation(
            "relative_path must be a clean relative path without leading or trailing slashes",
            Some("relative_path"),
        ));
    }
    let mut segments = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(CoreError::validation(
                "relative_path must contain only normal path segments",
                Some("relative_path"),
            ));
        }
        segments.push(seg);
    }
    if segments.first().is_some_and(|s| s.contains(':')) {
        return Err(CoreError::validation(
            "relative_path must not contain a drive or stream prefix",
            Some("relative_path"),
        ));
    }
    Ok(segments.join("/"))
}

pub(super) fn clean_opt_len(raw: Option<String>, max_len: usize) -> Option<String> {
    raw.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(max_len).collect())
}

pub(super) fn dedup_tag_ids(raw: Vec<TagId>) -> Vec<TagId> {
    raw.into_iter()
        .map(TagId::as_i64)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(TagId::new)
        .collect()
}

const SQL_IN_CHUNK_SIZE: usize = 500;

pub(super) fn canonical_relative_folder_key(folder_path: &str, root_path: &str) -> String {
    let clean = |raw: &str| {
        let mut parts = Vec::new();
        let replaced = raw.trim().replace('\\', "/");
        for seg in replaced.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            parts.push(seg);
        }
        parts.join("/")
    };
    let root_norm = clean(root_path);
    let mut folder_norm = clean(folder_path);
    if !root_norm.is_empty() {
        let root_lc = root_norm.to_ascii_lowercase();
        let folder_lc = folder_norm.to_ascii_lowercase();
        if folder_lc == root_lc {
            folder_norm.clear();
        } else if let Some(rest) = folder_lc.strip_prefix(&format!("{root_lc}/")) {
            let start = folder_norm.len() - rest.len();
            folder_norm = folder_norm[start..].to_string();
        }
    }
    folder_norm.to_ascii_lowercase()
}

pub(super) async fn verify_tags_exist_conn<C: ConnectionTrait>(
    conn: &C,
    tag_ids: &[TagId],
) -> Result<(), CoreError> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    let mut raw: Vec<i64> = tag_ids.iter().map(|t| t.as_i64()).collect();
    raw.sort_unstable();
    raw.dedup();
    let mut found = 0usize;
    for chunk in raw.chunks(SQL_IN_CHUNK_SIZE) {
        found += tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?
            .len();
    }
    if found != raw.len() {
        return Err(CoreError::validation(
            "One or more referenced tag IDs do not exist",
            Some("tag_ids"),
        ));
    }
    Ok(())
}

pub(super) async fn verify_and_lock_tags_exist_tx(
    tx: &DatabaseTransaction,
    tag_ids: &[TagId],
) -> Result<(), CoreError> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    let mut raw: Vec<i64> = tag_ids.iter().map(|t| t.as_i64()).collect();
    raw.sort_unstable();
    raw.dedup();
    let mut found = 0usize;
    for chunk in raw.chunks(SQL_IN_CHUNK_SIZE) {
        found += tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.to_vec()))
            .order_by_asc(tags::Column::Id)
            .lock_shared_pg(tx)
            .all(tx)
            .await?
            .len();
    }
    if found != raw.len() {
        return Err(CoreError::validation(
            "One or more referenced tag IDs do not exist",
            Some("tag_ids"),
        ));
    }
    Ok(())
}

pub(super) async fn verify_tags_exist(tx: &DatabaseTransaction, tag_ids: &[TagId]) -> Result<(), CoreError> {
    verify_tags_exist_conn(tx, tag_ids).await
}

pub(super) async fn load_target_tags(conn: &DatabaseConnection, target_id: i64) -> Result<Vec<TagId>, CoreError> {
    let rows = version_target_tags::Entity::find()
        .filter(version_target_tags::Column::VersionTargetId.eq(target_id))
        .all(conn)
        .await?;
    let mut ids: Vec<TagId> = rows.into_iter().map(|r| TagId::new(r.tag_id)).collect();
    ids.sort_by_key(|t| t.as_i64());
    Ok(ids)
}

pub(super) async fn load_targets_tags_map(
    conn: &DatabaseConnection,
    targets: &[version_targets::Model],
) -> Result<HashMap<i64, Vec<TagId>>, CoreError> {
    if targets.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<i64> = targets.iter().map(|t| t.id).collect();
    let mut map: HashMap<i64, Vec<TagId>> = HashMap::new();
    for chunk in ids.chunks(SQL_IN_CHUNK_SIZE) {
        let rows = version_target_tags::Entity::find()
            .filter(version_target_tags::Column::VersionTargetId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for r in rows {
            map.entry(r.version_target_id)
                .or_default()
                .push(TagId::new(r.tag_id));
        }
    }
    for v in map.values_mut() {
        v.sort_by_key(|t| t.as_i64());
    }
    Ok(map)
}

pub(super) async fn load_target_files(
    conn: &DatabaseConnection,
    target_id: i64,
) -> Result<Vec<MediaFileView>, CoreError> {
    let files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(target_id))
        .order_by_asc(media_files::Column::RelativePath)
        .all(conn)
        .await?;
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let file_ids: Vec<i64> = files.iter().map(|f| f.id).collect();
    let mut ep_map: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
    for chunk in file_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let joins = media_file_episodes::Entity::find()
            .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for j in joins {
            ep_map
                .entry(j.media_file_id)
                .or_default()
                .push(EpisodeId::new(j.episode_id));
        }
    }
    for v in ep_map.values_mut() {
        v.sort_by_key(|e| e.as_i64());
    }
    Ok(files
        .into_iter()
        .map(|f| {
            let eps = ep_map.remove(&f.id).unwrap_or_default();
            model_to_media_file_view(f, eps)
        })
        .collect())
}

pub(super) async fn load_target_episodes(
    conn: &DatabaseConnection,
    target_id: i64,
) -> Result<Vec<TargetEpisodeView>, CoreError> {
    let vtes = version_target_episodes::Entity::find()
        .filter(version_target_episodes::Column::VersionTargetId.eq(target_id))
        .all(conn)
        .await?;
    if vtes.is_empty() {
        return Ok(Vec::new());
    }
    let ep_ids: Vec<i64> = vtes.iter().map(|v| v.episode_id).collect();
    let mut ep_map: HashMap<i64, (i32, i32)> = HashMap::with_capacity(ep_ids.len());
    for chunk in ep_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let ep_rows = episodes::Entity::find()
            .filter(episodes::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for e in ep_rows {
            ep_map.insert(e.id, (e.season_number, e.episode_number));
        }
    }
    let mut out: Vec<TargetEpisodeView> = vtes
        .into_iter()
        .filter_map(|v| {
            ep_map.get(&v.episode_id).map(|&(s, e)| TargetEpisodeView {
                episode_id: EpisodeId::new(v.episode_id),
                season_number: s,
                episode_number: e,
                monitored: v.monitored,
                has_file: v.has_file,
                cutoff_met: v.cutoff_met,
            })
        })
        .collect();
    out.sort_by_key(|v| (v.season_number, v.episode_number));
    Ok(out)
}

pub(super) fn validate_preferred_language(
    raw: Option<String>,
) -> Result<Option<String>, CoreError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    if s.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "preferred_language cannot contain control characters",
            Some("preferred_language"),
        ));
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Some(canonical) = marquee_domain::parser::normalize_target_language(trimmed) {
        return Ok(Some(canonical.to_string()));
    }
    Err(CoreError::validation(
        format!("Unsupported preferred_language '{trimmed}'"),
        Some("preferred_language"),
    ))
}

pub(super) fn model_to_target_summary(row: version_targets::Model, tag_ids: Vec<TagId>) -> VersionTargetSummary {
    VersionTargetSummary {
        id: VersionTargetId::new(row.id),
        media_item_id: MediaItemId::new(row.media_item_id),
        library_id: LibraryId::new(row.library_id),
        root_folder_id: RootFolderId::new(row.root_folder_id),
        label: row.label,
        folder_path: row.folder_path,
        quality_profile_id: row.quality_profile_id.map(QualityProfileId::new),
        monitored: row.monitored,
        monitor_preset: row
            .monitor_preset
            .parse::<MonitorPreset>()
            .unwrap_or(MonitorPreset::All),
        monitor_new_items: row
            .monitor_new_items
            .parse::<MonitorNewItems>()
            .unwrap_or(MonitorNewItems::All),
        edition: row.edition,
        preferred_language: row.preferred_language,
        minimum_availability: row
            .minimum_availability
            .parse::<MinimumAvailability>()
            .unwrap_or(MinimumAvailability::Released),
        use_season_folders: row.use_season_folders,
        source_kind: row.source_kind.parse::<SourceKind>().unwrap_or(SourceKind::Manual),
        file_count: row.file_count,
        total_size_bytes: row.total_size_bytes,
        monitored_episode_count: row.monitored_episode_count,
        available_episode_count: row.available_episode_count,
        missing_monitored_count: row.missing_monitored_count,
        best_resolution: row.best_resolution,
        best_hdr: row.best_hdr,
        cutoff_met: row.cutoff_met,
        routing_mode: row
            .routing_mode
            .parse::<RoutingMode>()
            .unwrap_or(RoutingMode::Auto),
        routed_by_rule_id: row.routed_by_rule_id.map(RoutingRuleId::new),
        tag_ids,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    }
}

pub(super) fn model_to_media_file_view(f: media_files::Model, episode_ids: Vec<EpisodeId>) -> MediaFileView {
    MediaFileView {
        id: MediaFileId::new(f.id),
        version_target_id: VersionTargetId::new(f.version_target_id),
        relative_path: f.relative_path,
        size_bytes: f.size_bytes,
        part_number: f.part_number,
        resolution: f.resolution,
        video_codec: f.video_codec,
        hdr_format: f.hdr_format,
        audio_codec: f.audio_codec,
        audio_channels: f.audio_channels,
        audio_languages: f.audio_languages,
        subtitle_languages: f.subtitle_languages,
        release_group: f.release_group,
        quality_source: f.quality_source,
        quality_tier: f.quality_tier,
        custom_format_score: f.custom_format_score,
        edition: f.edition,
        original_filename: f.original_filename,
        indexer_flags: f
            .indexer_flags_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default(),
        revision: f.revision,
        media_info_json: f.media_info_json,
        episode_ids,
        discovered_at: f.discovered_at.with_timezone(&Utc),
    }
}

pub(super) fn model_to_exclusion_view(m: import_exclusions::Model) -> ImportExclusionView {
    ImportExclusionView {
        id: ImportExclusionId::new(m.id),
        media_type: m.media_type.parse::<MediaType>().unwrap_or(MediaType::Movie),
        tmdb_id: m.tmdb_id,
        tvdb_id: m.tvdb_id,
        title: m.title,
        year: m.year,
        created_at: m.created_at.with_timezone(&Utc),
    }
}

#[cfg(test)]
mod tests {
    use super::ensure_folder_within_root;

    #[test]
    fn ensure_folder_within_root_rejects_equal_root_and_accepts_subdir() {
        assert!(ensure_folder_within_root("/movies", "/movies").is_err());
        assert!(ensure_folder_within_root("/movies/", "/movies").is_err());
        assert!(ensure_folder_within_root("/movies2", "/movies").is_err());
        assert!(ensure_folder_within_root("/movies/Inception (2010)", "/movies").is_ok());
        assert!(ensure_folder_within_root("Inception (2010)", "/movies").is_ok());
    }
}

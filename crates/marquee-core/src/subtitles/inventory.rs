//! Subtitle inventory parsing, disk discovery, DB reconciliation, lifecycle hook, atomic writer,
//! and deterministic unflagged forced-track extraction.
//!
//! Owns `SubtitleFileLifecycleHook`, `sync_media_file_subtitles_tx`, `write_subtitle_atomic`,
//! `discover_sidecar_subtitles_for_video`, and `extract_unflagged_forced_subtitles_for_file`.
//! Does *not* own provider HTTP APIs or DP timing alignment (Waves S2/S3).
//! Invariants: `SubtitleFileLifecycleHook` performs pure DB writes inside the caller's TX (zero
//! disk I/O); all filesystem writes run inside `spawn_blocking` with `ensure_within_root`,
//! symlink rejection, optional `rename_noreplace`, and `sync_parent_dir`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Write;
use std::path::Path;

use async_trait::async_trait;
use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};
use uuid::Uuid;

use marquee_db::DbPools;
use marquee_db::entities::{media_files, media_subtitles, subtitle_history};
use marquee_domain::{MediaFileId, MediaItemId, VersionTargetId};
use marquee_integrations::mediainfo::{MediaInfoProber, ProbedMediaInfo};

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::hooks::FileLifecycleHook;
use crate::media_fs::{
    apply_file_permissions, apply_group_ownership, ensure_within_root, normalize_rel_path,
    rename_noreplace, sync_parent_dir,
};

const SUBTITLE_SIDECAR_EXTS: &[(&str, &str)] = &[
    ("srt", "srt"),
    ("ass", "ass"),
    ("ssa", "ass"),
    ("vtt", "vtt"),
    ("sub", "vobsub"),
    ("idx", "vobsub"),
];

/// Parsed language, format, and modifier metadata from an external subtitle sidecar filename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSidecarTags {
    pub language: String,
    pub format: String,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub is_default: bool,
    /// Trailing suffix after `video_stem` (e.g. `.en.forced.srt`), preserved verbatim on rename.
    pub suffix: String,
}

/// External subtitle file discovered alongside a video file, relative to the target folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSidecarSubtitle {
    pub relative_path: String,
    pub language: String,
    pub format: String,
    pub forced: bool,
    pub hearing_impaired: bool,
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let mut s_chars = s.char_indices();
    for p_ch in prefix.chars() {
        let (_, s_ch) = s_chars.next()?;
        if !s_ch.eq_ignore_ascii_case(&p_ch) {
            return None;
        }
    }
    let rest_idx = s_chars.next().map_or(s.len(), |(i, _)| i);
    Some(&s[rest_idx..])
}

fn canonicalize_lang_token(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.len() > 16 {
        return None;
    }
    let mapped = match lower.as_str() {
        "en" | "eng" | "english" => "en",
        "es" | "spa" | "spanish" => "es",
        "es-419" | "es-mx" | "es-la" | "lat" | "spl" => "es-419",
        "es-es" => "es-ES",
        "fr" | "fre" | "fra" | "french" => "fr",
        "fr-ca" => "fr-CA",
        "de" | "ger" | "deu" | "german" => "de",
        "it" | "ita" | "italian" => "it",
        "pt" | "por" | "portuguese" => "pt",
        "pt-br" | "pb" | "pob" | "pobr" => "pt-BR",
        "pt-pt" => "pt-PT",
        "ja" | "jpn" | "japanese" => "ja",
        "ko" | "kor" | "korean" => "ko",
        "zh" | "chi" | "zho" | "chinese" => "zh",
        "zh-cn" | "zh-hans" | "zh-sg" | "chs" | "sc" => "zh-Hans",
        "zh-tw" | "zh-hant" | "zh-hk" | "cht" | "tc" => "zh-Hant",
        "ru" | "rus" | "russian" => "ru",
        "pl" | "pol" | "polish" => "pl",
        "nl" | "dut" | "nld" | "dutch" => "nl",
        "sv" | "swe" | "swedish" => "sv",
        "nb" | "nob" | "nor" | "no" | "norwegian" => "nb",
        "da" | "dan" | "danish" => "da",
        "fi" | "fin" | "finnish" => "fi",
        "ar" | "ara" | "arabic" => "ar",
        "he" | "heb" | "iw" | "hebrew" => "he",
        "hi" | "hin" | "hindi" => "hi",
        "tr" | "tur" | "turkish" => "tr",
        "uk" | "ukr" | "ukrainian" => "uk",
        "cs" | "cze" | "ces" | "czech" => "cs",
        "el" | "gre" | "ell" | "greek" => "el",
        "ro" | "rum" | "ron" | "romanian" => "ro",
        "hu" | "hun" | "hungarian" => "hu",
        "vi" | "vie" | "vietnamese" => "vi",
        "th" | "tha" | "thai" => "th",
        "id" | "ind" | "indonesian" => "id",
        "fa" | "per" | "fas" | "farsi" | "persian" => "fa",
        "bg" | "bul" | "bulgarian" => "bg",
        "hr" | "hrv" | "croatian" => "hr",
        "sr" | "srp" | "serbian" => "sr",
        "sk" | "slo" | "slk" | "slovak" => "sk",
        "sl" | "slv" | "slovenian" => "sl",
        "und" | "unk" => "und",
        other => {
            // Accept strict 2/3-letter ISO-639 or `ll-RR`/`ll-Ssss`/`ll-NNN` BCP-47 tags.
            let mut parts = other.split('-');
            let primary = parts.next()?;
            let primary_ok =
                (2..=3).contains(&primary.len()) && primary.bytes().all(|b| b.is_ascii_lowercase());
            if !primary_ok {
                return None;
            }
            if let Some(sub) = parts.next() {
                if parts.next().is_some() {
                    return None;
                }
                let sub_ok = (sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_lowercase()))
                    || (sub.len() == 3 && sub.bytes().all(|b| b.is_ascii_digit()))
                    || (sub.len() == 4 && sub.bytes().all(|b| b.is_ascii_lowercase()));
                if !sub_ok {
                    return None;
                }
                if sub.len() == 2 {
                    return Some(format!("{primary}-{}", sub.to_ascii_uppercase()));
                }
                if sub.len() == 4 {
                    let mut chars = sub.chars();
                    let first = chars.next()?.to_ascii_uppercase();
                    return Some(format!("{primary}-{first}{}", chars.as_str()));
                }
                return Some(format!("{primary}-{sub}"));
            }
            return Some(primary.to_string());
        }
    };
    Some(mapped.to_string())
}

fn subtitle_format_from_ext(ext_lower: &str) -> Option<&'static str> {
    SUBTITLE_SIDECAR_EXTS
        .iter()
        .find(|(e, _)| *e == ext_lower)
        .map(|(_, f)| *f)
}

/// Parses compound subtitle tags from `filename` relative to `video_stem` (e.g.
/// `Movie.2024.pt-BR.forced.srt`). Returns `None` if the filename does not belong to `video_stem`
/// or carries unrecognized middle segments.
pub fn parse_sidecar_subtitle_tags(video_stem: &str, filename: &str) -> Option<ParsedSidecarTags> {
    if video_stem.is_empty() || filename.is_empty() {
        return None;
    }
    let suffix = strip_prefix_ci(filename, video_stem)?;
    if !suffix.starts_with('.') {
        return None;
    }
    let body = &suffix[1..];
    let (middle, ext) = match body.rsplit_once('.') {
        Some((m, e)) => (m, e),
        None => ("", body),
    };
    let ext_lower = ext.to_ascii_lowercase();
    let format = subtitle_format_from_ext(&ext_lower)?.to_string();

    let mut forced = false;
    let mut hearing_impaired = false;
    let mut is_default = false;
    let mut language: Option<String> = None;
    let mut saw_hi_ambiguous = false;

    if !middle.is_empty() {
        for raw_seg in middle.split('.') {
            if raw_seg.is_empty() {
                return None;
            }
            let lower = raw_seg.to_ascii_lowercase();
            match lower.as_str() {
                "forced" => forced = true,
                "sdh" | "cc" => hearing_impaired = true,
                "default" => is_default = true,
                "hi" => {
                    // `.en.hi.srt` means English Hearing Impaired; bare `.hi.srt` means Hindi.
                    saw_hi_ambiguous = true;
                }
                _ => {
                    if language.is_none()
                        && let Some(lang) = canonicalize_lang_token(raw_seg)
                    {
                        language = Some(lang);
                    } else {
                        return None;
                    }
                }
            }
        }
    }

    if saw_hi_ambiguous {
        if language.is_some() {
            hearing_impaired = true;
        } else {
            language = Some("hi".to_string());
        }
    }

    Some(ParsedSidecarTags {
        language: language.unwrap_or_else(|| "und".to_string()),
        format,
        forced,
        hearing_impaired,
        is_default,
        suffix: suffix.to_string(),
    })
}

fn scan_dir_for_sidecars(
    dir: &Path,
    target_dir: &Path,
    video_stem: &str,
    longer_sibling_stems_lower: &[String],
    out: &mut Vec<DiscoveredSidecarSubtitle>,
    seen: &mut HashSet<String>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let name_lower = name.to_ascii_lowercase();
        if longer_sibling_stems_lower
            .iter()
            .any(|sib| name_lower.starts_with(sib) && name_lower[sib.len()..].starts_with('.'))
        {
            continue;
        }
        let Some(tags) = parse_sidecar_subtitle_tags(video_stem, name) else {
            continue;
        };
        let abs = entry.path();
        let Ok(rel) = abs.strip_prefix(target_dir) else {
            continue;
        };
        let Ok(rel_norm) = normalize_rel_path(rel) else {
            continue;
        };
        if rel_norm.chars().count() > 512 || !seen.insert(rel_norm.clone()) {
            continue;
        }
        out.push(DiscoveredSidecarSubtitle {
            relative_path: rel_norm,
            language: tags.language,
            format: tags.format,
            forced: tags.forced,
            hearing_impaired: tags.hearing_impaired,
        });
    }
}

/// Discovers external subtitle sidecars belonging to `video_rel_path` in the video's parent
/// directory and immediate `Subs/` or `Subtitles/` subdirectories.
///
/// Runs all filesystem I/O inside `tokio::task::spawn_blocking`, skips symlinks, and refuses
/// sidecars whose stem matches a longer sibling video file.
pub async fn discover_sidecar_subtitles_for_video(
    root_path: &Path,
    target_dir: &Path,
    video_rel_path: &str,
) -> Result<Vec<DiscoveredSidecarSubtitle>, CoreError> {
    let root_path = root_path.to_path_buf();
    let target_dir = target_dir.to_path_buf();
    let video_rel_path = video_rel_path.to_string();

    tokio::task::spawn_blocking(move || {
        let canon_target = ensure_within_root(&root_path, &target_dir)?;
        let video_abs = ensure_within_root(&root_path, &canon_target.join(&video_rel_path))?;
        let Some(video_dir) = video_abs.parent() else {
            return Ok(Vec::new());
        };
        let Some(video_stem) = video_abs.file_stem().and_then(|s| s.to_str()) else {
            return Ok(Vec::new());
        };
        let stem_lower = video_stem.to_ascii_lowercase();

        let mut longer_siblings = Vec::new();
        let mut sub_dirs = Vec::new();
        if let Ok(entries) = std::fs::read_dir(video_dir) {
            for entry in entries.filter_map(Result::ok) {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() {
                    continue;
                }
                let p = entry.path();
                if ft.is_dir()
                    && let Some(dir_name) = entry.file_name().to_str()
                    && (dir_name.eq_ignore_ascii_case("subs")
                        || dir_name.eq_ignore_ascii_case("subtitles"))
                {
                    sub_dirs.push(p);
                } else if ft.is_file()
                    && p != video_abs
                    && marquee_domain::parser::is_video_file(&p)
                    && let Some(sib_stem) = p.file_stem().and_then(|s| s.to_str())
                {
                    let sib_lower = sib_stem.to_ascii_lowercase();
                    if sib_lower.len() > stem_lower.len() && sib_lower.starts_with(&stem_lower) {
                        longer_siblings.push(sib_lower);
                    }
                }
            }
        }

        let mut out = Vec::new();
        let mut seen = HashSet::new();
        scan_dir_for_sidecars(
            video_dir,
            &canon_target,
            video_stem,
            &longer_siblings,
            &mut out,
            &mut seen,
        );
        for sub_dir in sub_dirs {
            scan_dir_for_sidecars(
                &sub_dir,
                &canon_target,
                video_stem,
                &longer_siblings,
                &mut out,
                &mut seen,
            );
        }
        out.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(out)
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("subtitle discovery join failed: {e}")))?
}

fn normalize_probed_sub_lang(raw: Option<&str>) -> String {
    raw.and_then(canonicalize_lang_token)
        .unwrap_or_else(|| "und".to_string())
}

/// Reconciles `media_subtitles` rows for `media_file_id` purely inside `tx` (zero disk I/O).
///
/// - When `probed` is `Some`, syncs `source = 'embedded'` rows by `(media_file_id, stream_index)`.
/// - When `sidecars` is `Some`, inserts newly discovered disk files as `source = 'sidecar'`,
///   preserves existing `'provider' | 'manual' | 'extracted'` metadata when still on disk, and
///   deletes external rows whose `relative_path` vanished from disk.
pub async fn sync_media_file_subtitles_tx(
    tx: &DatabaseTransaction,
    media_file_id: MediaFileId,
    probed: Option<&ProbedMediaInfo>,
    sidecars: Option<&[DiscoveredSidecarSubtitle]>,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<(), CoreError> {
    let fid = media_file_id.as_i64();
    let existing = media_subtitles::Entity::find()
        .filter(media_subtitles::Column::MediaFileId.eq(fid))
        .order_by_asc(media_subtitles::Column::Id)
        .all(tx)
        .await?;

    if let Some(info) = probed {
        let mut by_stream: BTreeMap<i32, media_subtitles::Model> = BTreeMap::new();
        for row in existing.iter().filter(|r| r.source == "embedded") {
            if let Some(idx) = row.stream_index {
                by_stream.insert(idx, row.clone());
            }
        }
        let mut seen_streams = BTreeSet::new();
        for stream in &info.subtitle_streams {
            seen_streams.insert(stream.stream_index);
            let lang = normalize_probed_sub_lang(stream.language.as_deref());
            if let Some(curr) = by_stream.get(&stream.stream_index) {
                if curr.language != lang
                    || curr.format != stream.format
                    || curr.forced != stream.is_forced
                    || curr.hearing_impaired != stream.is_hearing_impaired
                {
                    let mut am: media_subtitles::ActiveModel = curr.clone().into();
                    am.language = Set(lang);
                    am.format = Set(stream.format.clone());
                    am.forced = Set(stream.is_forced);
                    am.hearing_impaired = Set(stream.is_hearing_impaired);
                    am.update(tx).await?;
                }
            } else {
                media_subtitles::ActiveModel {
                    media_file_id: Set(fid),
                    source: Set("embedded".to_string()),
                    stream_index: Set(Some(stream.stream_index)),
                    relative_path: Set(None),
                    language: Set(lang),
                    format: Set(stream.format.clone()),
                    forced: Set(stream.is_forced),
                    hearing_impaired: Set(stream.is_hearing_impaired),
                    is_upgradeable: Set(false),
                    timing_synced: Set(false),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
            }
        }
        for (idx, row) in by_stream {
            if !seen_streams.contains(&idx) {
                media_subtitles::Entity::delete_by_id(row.id)
                    .exec(tx)
                    .await?;
            }
        }
    }

    if let Some(disk_list) = sidecars {
        let mut by_path: BTreeMap<String, media_subtitles::Model> = BTreeMap::new();
        for row in existing.iter().filter(|r| r.source != "embedded") {
            if let Some(ref rel) = row.relative_path {
                by_path.insert(rel.clone(), row.clone());
            }
        }
        let mut seen_paths = BTreeSet::new();
        for disc in disk_list {
            seen_paths.insert(disc.relative_path.clone());
            if let Some(curr) = by_path.get(&disc.relative_path) {
                // Only refresh parsed filename tags for generic `sidecar` rows; preserve
                // provider/manual/extracted provenance, scores, and sync flags intact.
                if curr.source == "sidecar"
                    && (curr.language != disc.language
                        || curr.format != disc.format
                        || curr.forced != disc.forced
                        || curr.hearing_impaired != disc.hearing_impaired)
                {
                    let mut am: media_subtitles::ActiveModel = curr.clone().into();
                    am.language = Set(disc.language.clone());
                    am.format = Set(disc.format.clone());
                    am.forced = Set(disc.forced);
                    am.hearing_impaired = Set(disc.hearing_impaired);
                    am.update(tx).await?;
                }
            } else {
                media_subtitles::ActiveModel {
                    media_file_id: Set(fid),
                    source: Set("sidecar".to_string()),
                    stream_index: Set(None),
                    relative_path: Set(Some(disc.relative_path.clone())),
                    language: Set(disc.language.clone()),
                    format: Set(disc.format.clone()),
                    forced: Set(disc.forced),
                    hearing_impaired: Set(disc.hearing_impaired),
                    is_upgradeable: Set(false),
                    timing_synced: Set(false),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
            }
        }
        for (rel, row) in by_path {
            if !seen_paths.contains(&rel) {
                media_subtitles::Entity::delete_by_id(row.id)
                    .exec(tx)
                    .await?;
            }
        }
    }

    Ok(())
}

/// Rewrites an external subtitle's target-relative path when its owning video file moves from
/// `old_video_rel` to `new_video_rel`, preserving `Subs/`/`Subtitles/` subdirs and compound tags.
pub fn rewrite_sidecar_rel_path_for_move(
    sub_rel: &str,
    old_video_rel: &str,
    new_video_rel: &str,
) -> Option<String> {
    let old_path = Path::new(old_video_rel);
    let new_path = Path::new(new_video_rel);
    let old_stem = old_path.file_stem()?.to_str()?;
    let new_stem = new_path.file_stem()?.to_str()?;
    let old_parent = old_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    let new_parent = new_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().replace('\\', "/"));

    let sub_path = Path::new(sub_rel);
    let sub_fname = sub_path.file_name()?.to_str()?;
    let tags = parse_sidecar_subtitle_tags(old_stem, sub_fname)?;
    let sub_parent_opt = sub_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().replace('\\', "/"));

    let preserved_subdir: Option<String> = match (old_parent.as_deref(), sub_parent_opt.as_deref())
    {
        (None, None) => None,
        (Some(op), Some(sp)) if op == sp => None,
        (None, Some(sp))
            if sp.eq_ignore_ascii_case("subs") || sp.eq_ignore_ascii_case("subtitles") =>
        {
            Some(sp.to_string())
        }
        (Some(op), Some(sp)) => {
            let prefix = format!("{op}/");
            let child = sp.strip_prefix(&prefix)?;
            if child.eq_ignore_ascii_case("subs") || child.eq_ignore_ascii_case("subtitles") {
                Some(child.to_string())
            } else {
                return None;
            }
        }
        _ => return None,
    };

    let new_fname = format!("{new_stem}{}", tags.suffix);
    let mut parts = Vec::with_capacity(3);
    if let Some(np) = new_parent {
        parts.push(np);
    }
    if let Some(sd) = preserved_subdir {
        parts.push(sd);
    }
    parts.push(new_fname);
    let rewritten = parts.join("/");
    if rewritten.chars().count() > 512 {
        return None;
    }
    Some(rewritten)
}

/// Core-to-Sidecar `FileLifecycleHook` that keeps `media_subtitles` synchronized across imports,
/// library scans, organize/rename moves, and target relocations strictly inside the caller's TX.
#[derive(Debug, Default)]
pub struct SubtitleFileLifecycleHook;

impl SubtitleFileLifecycleHook {
    pub fn new() -> Self {
        Self
    }

    async fn sync_embedded_from_file_row_tx(
        &self,
        tx: &DatabaseTransaction,
        media_file_id: MediaFileId,
    ) -> Result<(), CoreError> {
        let Some(file_row) = media_files::Entity::find_by_id(media_file_id.as_i64())
            .one(tx)
            .await?
        else {
            return Ok(());
        };
        let Some(ref raw_json) = file_row.media_info_json else {
            return Ok(());
        };
        let Ok(probed) = serde_json::from_str::<ProbedMediaInfo>(raw_json) else {
            return Ok(());
        };
        sync_media_file_subtitles_tx(
            tx,
            media_file_id,
            Some(&probed),
            None,
            Utc::now().fixed_offset(),
        )
        .await
    }
}

#[async_trait]
impl FileLifecycleHook for SubtitleFileLifecycleHook {
    async fn on_file_imported_tx(
        &self,
        tx: &DatabaseTransaction,
        _version_target_id: VersionTargetId,
        media_file_id: MediaFileId,
        _is_upgrade: bool,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        self.sync_embedded_from_file_row_tx(tx, media_file_id).await?;
        Ok(Vec::new())
    }

    async fn on_file_discovered_tx(
        &self,
        tx: &DatabaseTransaction,
        _version_target_id: VersionTargetId,
        media_file_id: MediaFileId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        self.sync_embedded_from_file_row_tx(tx, media_file_id).await?;
        Ok(Vec::new())
    }

    async fn on_file_relocated_tx(
        &self,
        tx: &DatabaseTransaction,
        media_file_id: MediaFileId,
        old_relative_path: &str,
        new_relative_path: &str,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let rows = media_subtitles::Entity::find()
            .filter(media_subtitles::Column::MediaFileId.eq(media_file_id.as_i64()))
            .filter(media_subtitles::Column::Source.ne("embedded"))
            .order_by_asc(media_subtitles::Column::Id)
            .all(tx)
            .await?;
        let mut path_owner: BTreeMap<String, i64> = rows
            .iter()
            .filter_map(|r| r.relative_path.clone().map(|p| (p, r.id)))
            .collect();
        for row in rows {
            let Some(ref old_sub_rel) = row.relative_path else {
                continue;
            };
            if let Some(new_sub_rel) =
                rewrite_sidecar_rel_path_for_move(old_sub_rel, old_relative_path, new_relative_path)
                && new_sub_rel != *old_sub_rel
            {
                let row_id = row.id;
                if let Some(stale_id) = path_owner.get(&new_sub_rel).copied()
                    && stale_id != row_id
                {
                    media_subtitles::Entity::delete_by_id(stale_id)
                        .exec(tx)
                        .await?;
                }
                path_owner.remove(old_sub_rel);
                path_owner.insert(new_sub_rel.clone(), row_id);
                let mut am: media_subtitles::ActiveModel = row.into();
                am.relative_path = Set(Some(new_sub_rel));
                am.update(tx).await?;
            }
        }
        Ok(Vec::new())
    }

    async fn before_file_deleted_tx(
        &self,
        _tx: &DatabaseTransaction,
        _media_file_id: MediaFileId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        // `media_subtitles` and `subtitle_blocklist` cascade on `media_files` deletion.
        Ok(Vec::new())
    }
}

/// Atomically writes a subtitle sidecar inside `root_path`, refusing symlink escapes.
///
/// When `overwrite` is `false`, uses [`rename_noreplace`] and returns [`CoreError::Conflict`]
/// if a file already exists at `dest_path`.
pub fn write_subtitle_atomic(
    root_path: &Path,
    dest_path: &Path,
    bytes: &[u8],
    overwrite: bool,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) -> Result<(), CoreError> {
    let safe_dest = ensure_within_root(root_path, dest_path)?;
    if let Ok(meta) = std::fs::symlink_metadata(&safe_dest)
        && meta.file_type().is_symlink()
    {
        return Err(CoreError::validation(
            format!(
                "Refusing to overwrite symlink subtitle '{}'",
                safe_dest.display()
            ),
            Some("subtitle_path"),
        ));
    }
    let Some(parent) = safe_dest.parent() else {
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Subtitle destination '{}' has no parent directory",
            safe_dest.display()
        )));
    };
    let tmp = parent.join(format!(".marquee-sub-{}", Uuid::new_v4().simple()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        apply_file_permissions(&tmp, perms);
        apply_group_ownership(&tmp, chown_group);
        if overwrite {
            std::fs::rename(&tmp, &safe_dest)?;
        } else {
            rename_noreplace(&tmp, &safe_dest)?;
        }
        let _ = sync_parent_dir(&safe_dest);
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            return Err(CoreError::Conflict(format!(
                "Subtitle sidecar already exists at '{}'",
                safe_dest.display()
            )));
        }
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Failed writing subtitle sidecar '{}': {err}",
            safe_dest.display()
        )));
    }
    Ok(())
}

/// Runs deterministic unflagged forced-track extraction strictly outside DB write transactions,
/// writes `<stem>.<lang>.forced.srt` without clobbering existing files, and records `'extracted'`
/// rows in `media_subtitles` and `subtitle_history`.
#[allow(clippy::too_many_arguments)]
pub async fn extract_unflagged_forced_subtitles_for_file(
    db: &DbPools,
    prober: &MediaInfoProber,
    root_path: &Path,
    target_dir: &Path,
    media_item_id: MediaItemId,
    media_file_id: MediaFileId,
    video_rel_path: &str,
    probed: &ProbedMediaInfo,
    perms: Option<(String, String)>,
    chown_group: Option<String>,
) -> Result<usize, CoreError> {
    if probed.subtitle_streams.is_empty() {
        return Ok(0);
    }
    let root_owned = root_path.to_path_buf();
    let target_owned = target_dir.to_path_buf();
    let video_rel_owned = video_rel_path.to_string();
    let video_abs = tokio::task::spawn_blocking(move || {
        ensure_within_root(&root_owned, &target_owned.join(&video_rel_owned))
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("forced extract path join failed: {e}")))??;

    let extracted = prober
        .extract_unflagged_forced_subtitles(&video_abs, &probed.subtitle_streams)
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "unflagged forced subtitle extraction failed: {e}"
            ))
        })?;
    if extracted.is_empty() {
        return Ok(0);
    }

    let mut committed: Vec<(String, String, i32)> = Vec::new();
    for (stream, srt_text) in extracted {
        let lang = normalize_probed_sub_lang(stream.language.as_deref());
        let root_w = root_path.to_path_buf();
        let target_w = target_dir.to_path_buf();
        let video_abs_w = video_abs.clone();
        let lang_w = lang.clone();
        let perms_w = perms.clone();
        let chown_w = chown_group.clone();
        let write_out = tokio::task::spawn_blocking(move || -> Result<Option<String>, CoreError> {
            let Some(parent) = video_abs_w.parent() else {
                return Ok(None);
            };
            let Some(stem) = video_abs_w.file_stem().and_then(|s| s.to_str()) else {
                return Ok(None);
            };
            let dest = parent.join(format!("{stem}.{lang_w}.forced.srt"));
            let perms_ref = perms_w.as_ref().map(|(d, f)| (d.as_str(), f.as_str()));
            match write_subtitle_atomic(
                &root_w,
                &dest,
                srt_text.as_bytes(),
                false,
                perms_ref,
                chown_w.as_deref(),
            ) {
                Ok(()) => {
                    let canon_target = ensure_within_root(&root_w, &target_w)?;
                    let canon_dest = ensure_within_root(&root_w, &dest)?;
                    let rel = canon_dest
                        .strip_prefix(&canon_target)
                        .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
                    Ok(Some(normalize_rel_path(rel)?))
                }
                Err(CoreError::Conflict(_)) => Ok(None),
                Err(err) => Err(err),
            }
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("forced extract write join failed: {e}")))??;

        if let Some(rel_path) = write_out {
            committed.push((rel_path, lang, stream.stream_index));
        }
    }

    if committed.is_empty() {
        return Ok(0);
    }

    let now = Utc::now().fixed_offset();
    let count = committed.len();
    db.write_tx_retry(|tx| {
        let committed = committed.clone();
        Box::pin(async move {
            for (rel_path, lang, stream_index) in committed {
                let model = media_subtitles::ActiveModel {
                    media_file_id: Set(media_file_id.as_i64()),
                    source: Set("extracted".to_string()),
                    stream_index: Set(None),
                    relative_path: Set(Some(rel_path.clone())),
                    language: Set(lang.clone()),
                    format: Set("srt".to_string()),
                    forced: Set(true),
                    hearing_impaired: Set(false),
                    is_upgradeable: Set(false),
                    timing_synced: Set(true),
                    discovered_at: Set(now),
                    ..Default::default()
                };
                media_subtitles::Entity::insert(model)
                    .on_conflict(
                        sea_orm::sea_query::OnConflict::columns([
                            media_subtitles::Column::MediaFileId,
                            media_subtitles::Column::RelativePath,
                        ])
                        .update_columns([
                            media_subtitles::Column::Source,
                            media_subtitles::Column::Language,
                            media_subtitles::Column::Format,
                            media_subtitles::Column::Forced,
                            media_subtitles::Column::HearingImpaired,
                            media_subtitles::Column::IsUpgradeable,
                            media_subtitles::Column::TimingSynced,
                            media_subtitles::Column::DiscoveredAt,
                        ])
                        .to_owned(),
                    )
                    .exec(tx)
                    .await?;
                subtitle_history::ActiveModel {
                    media_file_id: Set(Some(media_file_id.as_i64())),
                    media_item_id: Set(Some(media_item_id.as_i64())),
                    action: Set("extracted".to_string()),
                    language: Set(lang),
                    forced: Set(true),
                    hearing_impaired: Set(false),
                    details_json: Set(
                        serde_json::json!({
                            "relative_path": rel_path,
                            "source_stream_index": stream_index,
                        })
                        .to_string(),
                    ),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
            }
            Ok::<(), CoreError>(())
        })
    })
    .await?;

    Ok(count)
}

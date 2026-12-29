//! Extra/sidecar file discovery, sanitization, sibling guards, and transfer for imports.
//!
//! Owns `transfer_sidecars`, `sidecar_belongs_to_sibling_video`, and
//! `sanitize_and_cap_sidecar_name`. Does *not* own primary file transfer (`transfer::mod`)
//! or DB rollback/retirement (`transfer::rollback_and_retire`).
//! Invariants: skips symlinks and directories when staging sidecar backups, confines destinations
//! inside `root_path`, and preserves compound subtitle suffixes within 255 UTF-8 bytes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::parser::{is_anime_extra_filename, is_video_file, parse_release_name};
use uuid::Uuid;

use super::TransferredExtra;
use crate::media_fs::{
    TransferMode, TransferOutcome, atomic_transfer_file_with_group_fallback, ensure_within_root, is_case_only_same_file, is_ignored_video_extra_filename,
    is_probable_sample_filename, normalize_rel_path,
};

fn collect_sidecar_candidates(
    src_dir: &Path,
    source_path: &Path,
    src_stem: &str,
    prefix: &str,
    prefix_lower: &str,
    own_stem_lower: &str,
    allowed_exts: &HashSet<String>,
) -> Vec<(PathBuf, String)> {
    let Ok(entries) = std::fs::read_dir(src_dir) else {
        return Vec::new();
    };
    let mut dir_files = Vec::new();
    let mut sub_dirs = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_file() {
            dir_files.push(path);
        } else if ft.is_dir() {
            sub_dirs.push(path);
        }
    }

    let other_video_stems_lower: Vec<String> = dir_files
        .iter()
        .filter(|p| p.as_path() != source_path)
        .filter(|p| is_video_file(p))
        .filter_map(|p| p.file_stem().and_then(|s| s.to_str()))
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| s.len() > own_stem_lower.len() && s.starts_with(own_stem_lower))
        .collect();

    // Exclude `source_path` itself so this check gives the exact same result whether called
    // before or after `TransferMode::Move` has already removed `source_path` from `src_dir`.
    let no_other_videos_in_src_dir = dir_files
        .iter()
        .filter(|p| p.as_path() != source_path)
        .filter(|p| is_video_file(p))
        .filter(|p| {
            !p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                is_probable_sample_filename(n)
                    || is_ignored_video_extra_filename(n)
                    || is_anime_extra_filename(n)
            })
        })
        .count()
        == 0;
    let src_parsed = parse_release_name(src_stem);
    let src_has_ep = src_parsed.season.is_some() || src_parsed.episode.is_some();

    let mut candidates = Vec::new();
    for extra_src in &dir_files {
        if extra_src == source_path {
            continue;
        }
        let Some(name) = extra_src.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let name_lower = name.to_ascii_lowercase();
        if !name_lower.starts_with(prefix_lower) {
            continue;
        }
        if sidecar_belongs_to_sibling_video(&name_lower, own_stem_lower, &other_video_stems_lower) {
            continue;
        }
        let Some(ext) = extra_src.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !allowed_exts.contains(&ext.to_ascii_lowercase()) {
            continue;
        }
        candidates.push((extra_src.clone(), name[prefix.len()..].to_string()));
    }

    for sub_dir in sub_dirs {
        let Some(sub_name) = sub_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !matches!(sub_name.to_ascii_lowercase().as_str(), "subs" | "subtitles") {
            continue;
        }
        let Ok(sub_entries_iter) = std::fs::read_dir(&sub_dir) else {
            continue;
        };
        let sub_entries: Vec<(std::fs::FileType, PathBuf)> = sub_entries_iter
            .filter_map(Result::ok)
            .filter_map(|e| {
                let ft = e.file_type().ok()?;
                if ft.is_symlink() {
                    return None;
                }
                Some((ft, e.path()))
            })
            .collect();
        let sub_dir_has_subdirs = sub_entries.iter().any(|(ft, _)| ft.is_dir());

        for (ft, sub_path) in sub_entries {
            if ft.is_dir() {
                let Some(child_dir_name) = sub_path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !child_dir_name.eq_ignore_ascii_case(src_stem) {
                    continue;
                }
                let Ok(nested_entries) = std::fs::read_dir(&sub_path) else {
                    continue;
                };
                for nested in nested_entries.filter_map(Result::ok) {
                    let Ok(nft) = nested.file_type() else {
                        continue;
                    };
                    if nft.is_symlink() || !nft.is_file() {
                        continue;
                    }
                    let nested_path = nested.path();
                    let Some(name) = nested_path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    let Some(ext) = nested_path.extension().and_then(|e| e.to_str()) else {
                        continue;
                    };
                    if !allowed_exts.contains(&ext.to_ascii_lowercase()) {
                        continue;
                    }
                    let name_lower = name.to_ascii_lowercase();
                    let suffix = if name_lower.starts_with(prefix_lower) {
                        name[prefix.len()..].to_string()
                    } else {
                        name.to_string()
                    };
                    candidates.push((nested_path, suffix));
                }
            } else if ft.is_file() {
                let Some(name) = sub_path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Some(ext) = sub_path.extension().and_then(|e| e.to_str()) else {
                    continue;
                };
                if !allowed_exts.contains(&ext.to_ascii_lowercase()) {
                    continue;
                }
                let name_lower = name.to_ascii_lowercase();
                if name_lower.starts_with(prefix_lower) {
                    if !sidecar_belongs_to_sibling_video(
                        &name_lower,
                        own_stem_lower,
                        &other_video_stems_lower,
                    ) {
                        let suffix = name[prefix.len()..].to_string();
                        candidates.push((sub_path, suffix));
                    }
                } else if no_other_videos_in_src_dir && !sub_dir_has_subdirs {
                    let sub_parsed = parse_release_name(name);
                    let sub_has_ep = sub_parsed.season.is_some() || sub_parsed.episode.is_some();
                    if src_has_ep
                        && sub_has_ep
                        && (sub_parsed.season != src_parsed.season
                            || sub_parsed.episode != src_parsed.episode)
                    {
                        continue;
                    }
                    let suffix = name.to_string();
                    candidates.push((sub_path, suffix));
                }
            }
        }
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates
}

#[allow(clippy::too_many_arguments)]
pub(super) fn transfer_sidecars(
    root_path: &Path,
    source_path: &Path,
    actual_dest_abs: &Path,
    dest_dir_canon: &Path,
    target_dir_canon: &Path,
    outcome: TransferOutcome,
    mode: TransferMode,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
    cfg: &MediaManagementConfig,
    hygiene: &CompiledHygienePolicy,
) -> (Vec<String>, Vec<TransferredExtra>) {
    let mut extra_rel_paths = Vec::new();
    let mut extras = Vec::new();
    if !(cfg.import_extra_files
        && outcome != TransferOutcome::AlreadyInPlace
        && !cfg.extra_file_extensions.is_empty())
    {
        return (extra_rel_paths, extras);
    }
    let (Some(src_dir), Some(src_stem), Some(dest_stem)) = (
        source_path.parent(),
        source_path.file_stem().and_then(|s| s.to_str()),
        actual_dest_abs.file_stem().and_then(|s| s.to_str()),
    ) else {
        return (extra_rel_paths, extras);
    };

    let prefix = format!("{src_stem}.");
    let prefix_lower = prefix.to_ascii_lowercase();
    let allowed_exts: HashSet<String> = cfg
        .extra_file_extensions
        .iter()
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    let own_stem_lower = src_stem.to_ascii_lowercase();

    let candidates = collect_sidecar_candidates(
        src_dir,
        source_path,
        src_stem,
        &prefix,
        &prefix_lower,
        &own_stem_lower,
        &allowed_exts,
    );
    let mut used_sidecar_names: HashSet<String> = HashSet::new();

    for (extra_src, suffix) in candidates {
        let src_str_lossy = source_path.to_string_lossy();
        let extra_src_str = extra_src.to_string_lossy();
        if matches!(
            hygiene.inspect(&[src_str_lossy.as_ref(), extra_src_str.as_ref()]),
            HygieneVerdict::Blocked { .. }
        ) {
            continue;
        }

        let mut dest_extra_name = sanitize_and_cap_sidecar_name(dest_stem, &suffix);
        if !used_sidecar_names.insert(dest_extra_name.to_ascii_lowercase()) {
            for n in 2..=99 {
                let tagged = format!("{n}.{suffix}");
                let alt = sanitize_and_cap_sidecar_name(dest_stem, &tagged);
                if used_sidecar_names.insert(alt.to_ascii_lowercase()) {
                    dest_extra_name = alt;
                    break;
                }
            }
        }
        let Ok(_) = ensure_within_root(root_path, &dest_dir_canon.join(&dest_extra_name)) else {
            continue;
        };
        let dest_extra = dest_dir_canon.join(&dest_extra_name);

        let mut overwritten_backup = None;
        if let Ok(existing_meta) = std::fs::symlink_metadata(&dest_extra) {
            if existing_meta.file_type().is_symlink() || !existing_meta.file_type().is_file() {
                continue;
            }
            let same_sidecar = is_case_only_same_file(&extra_src, &dest_extra);
            if !same_sidecar {
                let bak =
                    dest_dir_canon.join(format!(".marquee-bak-{}", Uuid::new_v4().simple()));
                if crate::media_fs::rename_noreplace(&dest_extra, &bak).is_err() {
                    continue;
                }
                overwritten_backup = Some((bak, dest_extra.clone()));
            }
        }

        match atomic_transfer_file_with_group_fallback(
            &extra_src,
            &dest_extra,
            mode,
            perms,
            chown_group,
        ) {
            Ok((extra_outcome, actual_extra_dest)) => {
                if let Ok(rel) = actual_extra_dest.strip_prefix(target_dir_canon)
                    && let Ok(rel_norm) = normalize_rel_path(rel)
                {
                    extra_rel_paths.push(rel_norm);
                }
                extras.push(TransferredExtra {
                    src_abs: extra_src,
                    dest_abs: actual_extra_dest,
                    outcome: extra_outcome,
                    overwritten_backup,
                });
            }
            Err(_) => {
                if let Some((bak, orig)) = overwritten_backup
                    && bak.exists()
                {
                    if std::fs::symlink_metadata(&orig).is_ok() {
                        tracing::error!(
                            source_path = %bak.display(),
                            dest_path = %orig.display(),
                            "Skipped restoring sidecar backup because destination already exists (backup preserved)"
                        );
                    } else if let Err(rb_err) =
                        crate::media_fs::atomic_move_noreplace_with_group_fallback(
                            &bak, &orig, None, None,
                        )
                    {
                        tracing::error!(
                            source_path = %bak.display(),
                            dest_path = %orig.display(),
                            error = %rb_err,
                            "Failed restoring overwritten sidecar backup after sidecar transfer failure"
                        );
                    }
                }
            }
        }
    }

    (extra_rel_paths, extras)
}

/// Returns `true` when `sidecar_name_lower` belongs to a longer sibling video stem in the
/// same directory (e.g. `Dune.Part.Two.en.srt` must not be claimed by `Dune.mkv`).
pub(in crate::importer) fn sidecar_belongs_to_sibling_video(
    sidecar_name_lower: &str,
    own_stem_lower: &str,
    other_video_stems_lower: &[String],
) -> bool {
    other_video_stems_lower.iter().any(|other| {
        other.len() > own_stem_lower.len()
            && other.starts_with(own_stem_lower)
            && sidecar_name_lower.starts_with(other)
            && sidecar_name_lower[other.len()..].starts_with('.')
    })
}

/// Sanitizes and caps a sidecar filename (`{dest_stem}.{raw_suffix}`) to <= 255 UTF-8 bytes.
/// Trims `dest_stem` first so compound subtitle tag suffixes (`.en.forced.srt`, `.en.sdh.srt`,
/// `.zh-Hans.ass`) stay intact and never collide across languages.
pub(in crate::importer) fn sanitize_and_cap_sidecar_name(dest_stem: &str, raw_suffix: &str) -> String {
    let clean_suffix: String = raw_suffix
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '-'
            } else {
                c
            }
        })
        .collect();
    let full = format!("{dest_stem}.{clean_suffix}");
    if full.len() <= 255 {
        return full;
    }

    if clean_suffix.len() + 2 <= 255 {
        let stem_budget = 255 - clean_suffix.len() - 1;
        let trimmed_stem = trim_utf8_bytes(dest_stem, stem_budget).trim_end_matches(['.', '-', ' ']);
        if !trimmed_stem.is_empty() {
            return format!("{trimmed_stem}.{clean_suffix}");
        }
    }

    let ext_part = Path::new(&clean_suffix)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .map(|e| format!(".{e}"))
        .unwrap_or_else(|| ".sub".to_string());
    let capped_suffix = trim_utf8_bytes(&clean_suffix, 200usize.saturating_sub(ext_part.len()))
        .trim_end_matches(['.', '-', ' ']);
    let final_suffix = format!("{capped_suffix}{ext_part}");
    let stem_budget = 255usize.saturating_sub(final_suffix.len() + 1);
    let trimmed_stem = trim_utf8_bytes(dest_stem, stem_budget).trim_end_matches(['.', '-', ' ']);
    let safe_stem = if trimmed_stem.is_empty() {
        "media"
    } else {
        trimmed_stem
    };
    format!("{safe_stem}.{final_suffix}")
}

fn trim_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    let mut end = s.len().min(max_bytes);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_and_cap_sidecar_name_respects_255_utf8_byte_limit() {
        let stem = "Movie (2025)";
        let long_suffix = format!("{}.en.srt", "é".repeat(150));
        let capped = sanitize_and_cap_sidecar_name(stem, &long_suffix);
        assert!(capped.len() <= 255);
        assert!(capped.ends_with(".srt"));
        assert!(capped.starts_with("Movie (2025)."));

        let long_stem = "A".repeat(248);
        let forced = sanitize_and_cap_sidecar_name(&long_stem, "en.forced.srt");
        let sdh = sanitize_and_cap_sidecar_name(&long_stem, "en.sdh.srt");
        assert!(forced.len() <= 255 && forced.ends_with(".en.forced.srt"));
        assert!(sdh.len() <= 255 && sdh.ends_with(".en.sdh.srt"));
        assert_ne!(forced, sdh);

        assert!(sidecar_belongs_to_sibling_video(
            "dune.part.two.en.srt",
            "dune",
            &["dune.part.two".to_string()]
        ));
        assert!(!sidecar_belongs_to_sibling_video(
            "dune.en.srt",
            "dune",
            &["dune.part.two".to_string()]
        ));
    }

    #[test]
    fn transfer_sidecars_skips_existing_directory_at_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("downloads");
        let lib_root = tmp.path().join("lib");
        let target_dir = lib_root.join("Movie (2025)");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();

        let src_video = src_dir.join("Movie.mkv");
        let src_srt = src_dir.join("Movie.en.srt");
        let dest_video = target_dir.join("Movie (2025).mkv");
        let dir_collision = target_dir.join("Movie (2025).en.srt");
        std::fs::write(&src_video, b"video").unwrap();
        std::fs::write(&src_srt, b"subs").unwrap();
        std::fs::write(&dest_video, b"video").unwrap();
        std::fs::create_dir_all(&dir_collision).unwrap();

        let cfg = MediaManagementConfig {
            import_extra_files: true,
            extra_file_extensions: vec!["srt".to_string()],
            ..MediaManagementConfig::default()
        };
        let hygiene = CompiledHygienePolicy::compile(&marquee_domain::hygiene::HygienePolicy::default());
        let (rels, extras) = transfer_sidecars(
            &lib_root,
            &src_video,
            &dest_video,
            &target_dir,
            &target_dir,
            TransferOutcome::Copied,
            TransferMode::Copy,
            None,
            None,
            &cfg,
            &hygiene,
        );
        assert!(rels.is_empty());
        assert!(extras.is_empty());
        assert!(dir_collision.is_dir(), "existing directory must never be staged as sidecar backup");
    }

    #[test]
    fn transfer_sidecars_imports_from_subs_and_subtitles_dirs_safely() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("movie_dl");
        let subs_dir = src_dir.join("Subs");
        let subtitles_dir = src_dir.join("Subtitles");
        let lib_root = tmp.path().join("lib");
        let target_dir = lib_root.join("Movie (2025)");
        std::fs::create_dir_all(&subs_dir).unwrap();
        std::fs::create_dir_all(&subtitles_dir).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();

        let src_video = src_dir.join("Movie.2025.mkv");
        let dest_video = target_dir.join("Movie (2025).mkv");
        std::fs::write(&src_video, b"video").unwrap();
        std::fs::write(&dest_video, b"video").unwrap();
        std::fs::write(subs_dir.join("2_English.srt"), b"en").unwrap();
        std::fs::write(subtitles_dir.join("3_French.srt"), b"fr").unwrap();
        // Sample video must not disqualify single-video discovery.
        std::fs::write(src_dir.join("sample.mkv"), b"sample").unwrap();

        let cfg = MediaManagementConfig {
            import_extra_files: true,
            extra_file_extensions: vec!["srt".to_string()],
            ..MediaManagementConfig::default()
        };
        let hygiene = CompiledHygienePolicy::compile(&marquee_domain::hygiene::HygienePolicy::default());
        let (rels, extras) = transfer_sidecars(
            &lib_root,
            &src_video,
            &dest_video,
            &target_dir,
            &target_dir,
            TransferOutcome::Copied,
            TransferMode::Copy,
            None,
            None,
            &cfg,
            &hygiene,
        );
        assert_eq!(rels.len(), 2);
        assert_eq!(extras.len(), 2);
        assert!(target_dir.join("Movie (2025).2_English.srt").is_file());
        assert!(target_dir.join("Movie (2025).3_French.srt").is_file());
    }

    #[test]
    fn transfer_sidecars_multi_episode_dir_only_imports_matching_stem_subdir() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("season_dl");
        let subs_ep1 = src_dir.join("Subs").join("Ep1");
        let subs_ep2 = src_dir.join("Subs").join("Ep2");
        let lib_root = tmp.path().join("lib");
        let target_dir = lib_root.join("Show");
        std::fs::create_dir_all(&subs_ep1).unwrap();
        std::fs::create_dir_all(&subs_ep2).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();

        let ep1_src = src_dir.join("Ep1.mkv");
        let ep2_src = src_dir.join("Ep2.mkv");
        let dest_ep1 = target_dir.join("Show - S01E01.mkv");
        std::fs::write(&ep1_src, b"v1").unwrap();
        std::fs::write(&ep2_src, b"v2").unwrap();
        std::fs::write(&dest_ep1, b"v1").unwrap();
        std::fs::write(subs_ep1.join("2_English.srt"), b"ep1-en").unwrap();
        std::fs::write(subs_ep2.join("2_English.srt"), b"ep2-en").unwrap();
        std::fs::write(src_dir.join("Subs").join("unmatched.srt"), b"loose").unwrap();

        let cfg = MediaManagementConfig {
            import_extra_files: true,
            extra_file_extensions: vec!["srt".to_string()],
            ..MediaManagementConfig::default()
        };
        let hygiene = CompiledHygienePolicy::compile(&marquee_domain::hygiene::HygienePolicy::default());
        let (rels, _) = transfer_sidecars(
            &lib_root,
            &ep1_src,
            &dest_ep1,
            &target_dir,
            &target_dir,
            TransferOutcome::Copied,
            TransferMode::Copy,
            None,
            None,
            &cfg,
            &hygiene,
        );
        assert_eq!(rels, vec!["Show - S01E01.2_English.srt".to_string()]);
        assert!(target_dir.join("Show - S01E01.2_English.srt").is_file());
        assert!(!target_dir.join("Show - S01E01.unmatched.srt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn transfer_sidecars_ignores_symlinked_subs_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("dl");
        let outside = tmp.path().join("outside");
        let lib_root = tmp.path().join("lib");
        let target_dir = lib_root.join("Movie");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();

        std::fs::write(outside.join("2_English.srt"), b"secret").unwrap();
        std::os::unix::fs::symlink(&outside, src_dir.join("Subs")).unwrap();
        let src_video = src_dir.join("Movie.mkv");
        let dest_video = target_dir.join("Movie.mkv");
        std::fs::write(&src_video, b"v").unwrap();
        std::fs::write(&dest_video, b"v").unwrap();

        let cfg = MediaManagementConfig {
            import_extra_files: true,
            extra_file_extensions: vec!["srt".to_string()],
            ..MediaManagementConfig::default()
        };
        let hygiene = CompiledHygienePolicy::compile(&marquee_domain::hygiene::HygienePolicy::default());
        let (rels, extras) = transfer_sidecars(
            &lib_root,
            &src_video,
            &dest_video,
            &target_dir,
            &target_dir,
            TransferOutcome::Copied,
            TransferMode::Copy,
            None,
            None,
            &cfg,
            &hygiene,
        );
        assert!(rels.is_empty());
        assert!(extras.is_empty());
    }

    #[test]
    fn transfer_sidecars_move_mode_imports_single_movie_subs_and_protects_season_packs() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = MediaManagementConfig {
            import_extra_files: true,
            extra_file_extensions: vec!["srt".to_string()],
            ..MediaManagementConfig::default()
        };
        let hygiene = CompiledHygienePolicy::compile(&marquee_domain::hygiene::HygienePolicy::default());

        // 1. After Move already removed single movie video from `src_dir`, loose Subs/2_English.srt still imports.
        let movie_dl = tmp.path().join("usenet_movie");
        std::fs::create_dir_all(movie_dl.join("Subs")).unwrap();
        std::fs::write(movie_dl.join("Subs").join("2_English.srt"), b"en").unwrap();
        let lib_root = tmp.path().join("lib");
        let movie_target = lib_root.join("Movie (2025)");
        std::fs::create_dir_all(&movie_target).unwrap();
        let dest_movie = movie_target.join("Movie (2025).mkv");
        std::fs::write(&dest_movie, b"v").unwrap();
        let (movie_rels, _) = transfer_sidecars(
            &lib_root,
            &movie_dl.join("Movie.2025.mkv"), // already moved off disk
            &dest_movie,
            &movie_target,
            &movie_target,
            TransferOutcome::Moved,
            TransferMode::Move,
            None,
            None,
            &cfg,
            &hygiene,
        );
        assert_eq!(movie_rels, vec!["Movie (2025).2_English.srt".to_string()]);

        // 2. Final moved episode of a season pack with Subs/<ep>/ subdir must NOT sweep loose Subs/unmatched.srt.
        let pack_dl = tmp.path().join("pack_dl");
        std::fs::create_dir_all(pack_dl.join("Subs").join("Show.S01E01")).unwrap();
        std::fs::write(pack_dl.join("Subs").join("unmatched.srt"), b"loose").unwrap();
        std::fs::write(pack_dl.join("Subs").join("Show.S01E01.en.srt"), b"ep1").unwrap();
        let show_target = lib_root.join("Show");
        std::fs::create_dir_all(&show_target).unwrap();
        let dest_ep2 = show_target.join("Show - S01E02.mkv");
        std::fs::write(&dest_ep2, b"v2").unwrap();
        let (ep2_rels, _) = transfer_sidecars(
            &lib_root,
            &pack_dl.join("Show.S01E02.mkv"),
            &dest_ep2,
            &show_target,
            &show_target,
            TransferOutcome::Moved,
            TransferMode::Move,
            None,
            None,
            &cfg,
            &hygiene,
        );
        assert!(ep2_rels.is_empty(), "got unexpected sidecars: {ep2_rels:?}");
    }
}

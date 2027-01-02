//! Pure in-place stem-swap reconciliation helpers for `scanner::target_scan`.
//!
//! Owns filename parent/stem splitting, codec-tag normalization, and deterministic 2-pass matching
//! (`reconcile_stem_swaps`) so external transcoders (Tdarr/FileFlows/Unmanic) swapping
//! `.mp4`/`.avi` -> `.mkv` update the existing `media_files` row in place instead of pruning and
//! re-inserting. Does *not* perform DB queries or filesystem I/O.
//! Invariants: pairs only 1-to-1 unambiguous candidates inside the same target-relative parent
//! directory and rejects Pass 2 codec-tag renames when release provenance conflicts.

use std::collections::HashMap;
use std::path::Path;

use marquee_db::entities::media_files;
use marquee_domain::parser::{is_suspect_release_group, parse_release_name};

const STANDALONE_CODEC_TOKENS: &[&str] = &[
    "x264", "x265", "h264", "h265", "hevc", "avc", "av1", "vp9", "xvid", "divx", "mpeg2", "vc1",
    "10bit", "8bit", "12bit", "aac", "ac3", "eac3", "dd", "ddp", "dd5", "dd51", "ddp5", "ddp51",
    "dts", "dtshd", "truehd", "opus", "flac", "mp3", "mp2", "pcm", "lpcm", "ma",
];

pub(super) struct StemSwapDiscCandidate<'a> {
    pub(super) disc_idx: usize,
    pub(super) relative_path: &'a str,
    pub(super) file_name: &'a str,
    pub(super) episode_ids: &'a [i64],
}

pub(super) struct StemSwapExistingCandidate<'a> {
    pub(super) existing_idx: usize,
    pub(super) model: &'a media_files::Model,
    pub(super) episode_ids: &'a [i64],
}

/// Splits a normalized target-relative path into `(parent_dir, lowercase_file_stem)`.
///
/// Uses `/` separators regardless of host OS; top-level files return `""` as `parent_dir`.
pub(super) fn split_parent_and_stem(rel_path: &str) -> (String, String) {
    let normalized = rel_path.replace('\\', "/");
    let (parent, file_name) = match normalized.rsplit_once('/') {
        Some((p, f)) => (p.to_string(), f),
        None => (String::new(), normalized.as_str()),
    };
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name)
        .to_ascii_lowercase();
    (parent, stem)
}

/// Tokenizes a file stem and strips standalone/adjacent video and audio codec or bit-depth tags
/// so transcode renames like `Movie.x264.mp4` -> `Movie.x265.mkv` share a normalized key.
pub(super) fn normalize_stem_ignoring_codecs(stem: &str) -> String {
    let raw_tokens: Vec<String> = stem
        .split(['.', '_', '-', ' ', '[', ']', '(', ')', '{', '}'])
        .filter(|t| !t.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();

    let mut kept = Vec::with_capacity(raw_tokens.len());
    let mut i = 0;
    while i < raw_tokens.len() {
        let tok = raw_tokens[i].as_str();
        // Adjacent codec pairs: `h 264`, `h 265`, `vc 1`, `dts hd`, `dts x`, `dd/ddp 5 1`, `dd/ddp 2 0`.
        if tok == "h" && matches!(raw_tokens.get(i + 1).map(String::as_str), Some("264" | "265")) {
            i += 2;
            continue;
        }
        if tok == "vc" && matches!(raw_tokens.get(i + 1).map(String::as_str), Some("1")) {
            i += 2;
            continue;
        }
        if tok == "dts"
            && matches!(
                raw_tokens.get(i + 1).map(String::as_str),
                Some("hd" | "x")
            )
        {
            i += 2;
            continue;
        }
        if matches!(tok, "dd" | "ddp")
            && matches!(
                (
                    raw_tokens.get(i + 1).map(String::as_str),
                    raw_tokens.get(i + 2).map(String::as_str),
                ),
                (Some("5"), Some("1")) | (Some("2"), Some("0"))
            )
        {
            i += 3;
            continue;
        }
        if STANDALONE_CODEC_TOKENS.contains(&tok) {
            i += 1;
            continue;
        }
        kept.push(raw_tokens[i].as_str());
        i += 1;
    }

    kept.join(" ")
}

fn sorted_unique_ids(ids: &[i64]) -> Vec<i64> {
    let mut out = ids.to_vec();
    out.sort_unstable();
    out.dedup();
    out
}

fn has_provenance_conflict(disc_file_name: &str, existing: &media_files::Model) -> bool {
    let parsed = parse_release_name(disc_file_name);

    if let (Some(qs), Some(old_qs)) = (
        parsed.quality_source.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        existing.quality_source.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) && !qs.eq_ignore_ascii_case(old_qs)
    {
        return true;
    }

    let parsed_rg = parsed
        .release_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|rg| {
            !is_suspect_release_group(
                rg,
                parsed.video_codec.as_deref(),
                parsed.audio_codec.as_deref(),
                parsed.resolution.as_deref(),
            )
        });
    let existing_rg = existing
        .release_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|rg| {
            !is_suspect_release_group(
                rg,
                existing.video_codec.as_deref(),
                existing.audio_codec.as_deref(),
                existing.resolution.as_deref(),
            )
        });
    if let (Some(rg), Some(old_rg)) = (parsed_rg, existing_rg)
        && !rg.eq_ignore_ascii_case(old_rg)
    {
        return true;
    }

    if let (Some(ed), Some(old_ed)) = (
        parsed.edition.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        existing.edition.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) && !ed.eq_ignore_ascii_case(old_ed)
    {
        return true;
    }

    false
}

/// Matches newly discovered files against missing existing `media_files` rows so in-place
/// transcoder swaps update rows without losing IDs, provenance, or subtitle FKs.
///
/// Pass 1 pairs unambiguous exact `(parent_dir, stem_lower)` swaps.
/// Pass 2 pairs unambiguous codec-tag-normalized swaps on remaining items, requiring identical
/// sorted episode IDs for series/anime and rejecting any release-provenance conflict.
pub(super) fn reconcile_stem_swaps(
    unmatched_disc: &[StemSwapDiscCandidate<'_>],
    missing_existing: &[StemSwapExistingCandidate<'_>],
    is_movie: bool,
) -> HashMap<usize, usize> {
    let mut matched: HashMap<usize, usize> = HashMap::new();
    if unmatched_disc.is_empty() || missing_existing.is_empty() {
        return matched;
    }

    // Pass 1: exact (parent_dir, stem_lower) 1-to-1 match.
    let mut disc_exact: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (pos, d) in unmatched_disc.iter().enumerate() {
        let (parent, stem) = split_parent_and_stem(d.relative_path);
        if stem.is_empty() {
            continue;
        }
        disc_exact.entry((parent, stem)).or_default().push(pos);
    }
    let mut exist_exact: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (pos, e) in missing_existing.iter().enumerate() {
        let (parent, stem) = split_parent_and_stem(&e.model.relative_path);
        if stem.is_empty() {
            continue;
        }
        exist_exact.entry((parent, stem)).or_default().push(pos);
    }

    let mut used_disc = vec![false; unmatched_disc.len()];
    let mut used_exist = vec![false; missing_existing.len()];

    for (key, d_positions) in &disc_exact {
        if d_positions.len() != 1 {
            continue;
        }
        let Some(e_positions) = exist_exact.get(key) else {
            continue;
        };
        if e_positions.len() != 1 {
            continue;
        }
        let d_pos = d_positions[0];
        let e_pos = e_positions[0];
        let d = &unmatched_disc[d_pos];
        let e = &missing_existing[e_pos];
        if d.relative_path == e.model.relative_path {
            continue;
        }
        used_disc[d_pos] = true;
        used_exist[e_pos] = true;
        matched.insert(d.disc_idx, e.existing_idx);
    }

    // Pass 2: codec-tag-normalized 1-to-1 match on remaining unpaired items.
    type NormKey = (String, String, Vec<i64>);
    let mut disc_norm: HashMap<NormKey, Vec<usize>> = HashMap::new();
    for (pos, d) in unmatched_disc.iter().enumerate() {
        if used_disc[pos] {
            continue;
        }
        let ep_key = if is_movie {
            Vec::new()
        } else {
            let eps = sorted_unique_ids(d.episode_ids);
            if eps.is_empty() {
                continue;
            }
            eps
        };
        let (parent, stem) = split_parent_and_stem(d.relative_path);
        let norm = normalize_stem_ignoring_codecs(&stem);
        if norm.len() < 3 {
            continue;
        }
        disc_norm.entry((parent, norm, ep_key)).or_default().push(pos);
    }

    let mut exist_norm: HashMap<NormKey, Vec<usize>> = HashMap::new();
    for (pos, e) in missing_existing.iter().enumerate() {
        if used_exist[pos] {
            continue;
        }
        let ep_key = if is_movie {
            Vec::new()
        } else {
            let eps = sorted_unique_ids(e.episode_ids);
            if eps.is_empty() {
                continue;
            }
            eps
        };
        let (parent, stem) = split_parent_and_stem(&e.model.relative_path);
        let norm = normalize_stem_ignoring_codecs(&stem);
        if norm.len() < 3 {
            continue;
        }
        exist_norm
            .entry((parent, norm, ep_key))
            .or_default()
            .push(pos);
    }

    for (key, d_positions) in &disc_norm {
        if d_positions.len() != 1 {
            continue;
        }
        let Some(e_positions) = exist_norm.get(key) else {
            continue;
        };
        if e_positions.len() != 1 {
            continue;
        }
        let d_pos = d_positions[0];
        let e_pos = e_positions[0];
        let d = &unmatched_disc[d_pos];
        let e = &missing_existing[e_pos];
        if d.relative_path == e.model.relative_path {
            continue;
        }
        if has_provenance_conflict(d.file_name, e.model) {
            continue;
        }
        matched.insert(d.disc_idx, e.existing_idx);
    }

    matched
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    fn fake_file(
        id: i64,
        relative_path: &str,
        quality_source: Option<&str>,
        release_group: Option<&str>,
        edition: Option<&str>,
    ) -> media_files::Model {
        media_files::Model {
            id,
            version_target_id: 1,
            relative_path: relative_path.to_string(),
            size_bytes: 1_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("x264".to_string()),
            hdr_format: None,
            audio_codec: Some("AAC".to_string()),
            audio_channels: Some("2.0".to_string()),
            audio_languages: None,
            subtitle_languages: None,
            release_group: release_group.map(str::to_string),
            quality_source: quality_source.map(str::to_string),
            quality_tier: None,
            custom_format_score: None,
            edition: edition.map(str::to_string),
            original_filename: None,
            indexer_flags_json: None,
            revision: None,
            media_info_json: None,
            discovered_at: Utc::now().fixed_offset(),
        }
    }

    #[test]
    fn exact_stem_swap_and_case_extension_change() {
        let m1 = fake_file(1, "Movie (2024).mp4", Some("BluRay"), Some("GRP"), None);
        let m2 = fake_file(2, "Season 01/Show - S01E01.AVI", Some("WEB-DL"), Some("NTb"), None);

        let disc = [
            StemSwapDiscCandidate {
                disc_idx: 10,
                relative_path: "Movie (2024).mkv",
                file_name: "Movie (2024).mkv",
                episode_ids: &[],
            },
            StemSwapDiscCandidate {
                disc_idx: 11,
                relative_path: "Season 01/Show - S01E01.avi",
                file_name: "Show - S01E01.avi",
                episode_ids: &[100],
            },
        ];
        let exist = [
            StemSwapExistingCandidate {
                existing_idx: 0,
                model: &m1,
                episode_ids: &[],
            },
            StemSwapExistingCandidate {
                existing_idx: 1,
                model: &m2,
                episode_ids: &[100],
            },
        ];
        let pairs = reconcile_stem_swaps(&disc, &exist, true);
        assert_eq!(pairs.get(&10), Some(&0));
        assert_eq!(pairs.get(&11), Some(&1));
    }

    #[test]
    fn rejects_ambiguous_multi_match() {
        let m1 = fake_file(1, "Movie (2024).mp4", None, None, None);
        let disc = [
            StemSwapDiscCandidate {
                disc_idx: 0,
                relative_path: "Movie (2024).mkv",
                file_name: "Movie (2024).mkv",
                episode_ids: &[],
            },
            StemSwapDiscCandidate {
                disc_idx: 1,
                relative_path: "Movie (2024).webm",
                file_name: "Movie (2024).webm",
                episode_ids: &[],
            },
        ];
        let exist = [StemSwapExistingCandidate {
            existing_idx: 0,
            model: &m1,
            episode_ids: &[],
        }];
        assert!(reconcile_stem_swaps(&disc, &exist, true).is_empty());
    }

    #[test]
    fn rejects_different_parent_directory() {
        let m1 = fake_file(1, "Season 01/Ep01.mp4", None, None, None);
        let disc = [StemSwapDiscCandidate {
            disc_idx: 0,
            relative_path: "Season 02/Ep01.mkv",
            file_name: "Ep01.mkv",
            episode_ids: &[1],
        }];
        let exist = [StemSwapExistingCandidate {
            existing_idx: 0,
            model: &m1,
            episode_ids: &[1],
        }];
        assert!(reconcile_stem_swaps(&disc, &exist, false).is_empty());
    }

    #[test]
    fn pass2_codec_tag_rename_matches_x264_to_x265_and_h264_to_hevc() {
        let m1 = fake_file(
            1,
            "Movie.2024.1080p.BluRay.x264-GRP.mp4",
            Some("BluRay"),
            Some("GRP"),
            None,
        );
        let m2 = fake_file(
            2,
            "Show S01E01 [H264] [10bit] [AAC].mp4",
            None,
            None,
            None,
        );
        let m3 = fake_file(3, "Clip.H.264.DDP.5.1.mp4", None, None, None);

        let movie_pairs = reconcile_stem_swaps(
            &[StemSwapDiscCandidate {
                disc_idx: 0,
                relative_path: "Movie.2024.1080p.BluRay.x265-GRP.mkv",
                file_name: "Movie.2024.1080p.BluRay.x265-GRP.mkv",
                episode_ids: &[],
            }],
            &[StemSwapExistingCandidate {
                existing_idx: 0,
                model: &m1,
                episode_ids: &[],
            }],
            true,
        );
        assert_eq!(movie_pairs.get(&0), Some(&0));

        let series_pairs = reconcile_stem_swaps(
            &[StemSwapDiscCandidate {
                disc_idx: 5,
                relative_path: "Show S01E01 [HEVC] [8bit] [OPUS].mkv",
                file_name: "Show S01E01 [HEVC] [8bit] [OPUS].mkv",
                episode_ids: &[42],
            }],
            &[StemSwapExistingCandidate {
                existing_idx: 7,
                model: &m2,
                episode_ids: &[42],
            }],
            false,
        );
        assert_eq!(series_pairs.get(&5), Some(&7));

        let adjacent_pairs = reconcile_stem_swaps(
            &[StemSwapDiscCandidate {
                disc_idx: 1,
                relative_path: "Clip.H.265.OPUS.mkv",
                file_name: "Clip.H.265.OPUS.mkv",
                episode_ids: &[],
            }],
            &[StemSwapExistingCandidate {
                existing_idx: 2,
                model: &m3,
                episode_ids: &[],
            }],
            true,
        );
        assert_eq!(adjacent_pairs.get(&1), Some(&2));
    }

    #[test]
    fn pass2_rejects_provenance_conflict_and_episode_mismatch() {
        let m_old = fake_file(
            1,
            "Movie.2024.1080p.WEB-DL.x264-OLD.mp4",
            Some("WEB-DL"),
            Some("OLD"),
            None,
        );
        let conflict = reconcile_stem_swaps(
            &[StemSwapDiscCandidate {
                disc_idx: 0,
                relative_path: "Movie.2024.1080p.BluRay.x265-NEW.mkv",
                file_name: "Movie.2024.1080p.BluRay.x265-NEW.mkv",
                episode_ids: &[],
            }],
            &[StemSwapExistingCandidate {
                existing_idx: 0,
                model: &m_old,
                episode_ids: &[],
            }],
            true,
        );
        assert!(conflict.is_empty());

        let m_ep = fake_file(2, "Show.S01E01.x264.mp4", None, None, None);
        let ep_mismatch = reconcile_stem_swaps(
            &[StemSwapDiscCandidate {
                disc_idx: 0,
                relative_path: "Show.S01E01.x265.mkv",
                file_name: "Show.S01E01.x265.mkv",
                episode_ids: &[101],
            }],
            &[StemSwapExistingCandidate {
                existing_idx: 0,
                model: &m_ep,
                episode_ids: &[100],
            }],
            false,
        );
        assert!(ep_mismatch.is_empty());
    }
}

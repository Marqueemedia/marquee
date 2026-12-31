//! Pure deterministic detection of unflagged sparse forced subtitle streams.
//!
//! Owns [`UnflaggedForcedCandidate`], [`detect_unflagged_forced_subtitle_candidates`],
//! [`count_srt_cues`], and [`select_sparse_forced_by_cue_counts`]. Performs zero filesystem or
//! subprocess I/O (extraction runs in `mediainfo::prober`).
//! Invariants: never triggers when a language already has a flagged forced track; excludes
//! commentary/signs/songs/SDH titles; sparse density window is `1%..=15%` of the primary track.

use std::collections::BTreeMap;

use super::ProbedSubtitleStream;

const MIN_PRIMARY_FRAMES: u64 = 100;
const MIN_PRIMARY_BYTES: u64 = 4096;
const MIN_CANDIDATE_FRAMES: u64 = 1;
const MIN_CANDIDATE_BYTES: u64 = 32;
const SPARSE_RATIO_MIN: f64 = 0.01;
const SPARSE_RATIO_MAX: f64 = 0.15;

/// Candidate embedded text subtitle stream suspected to be an unflagged forced dialogue track.
#[derive(Debug, Clone, PartialEq)]
pub struct UnflaggedForcedCandidate {
    pub stream_index: i32,
    pub subtitle_index: i32,
    pub language: String,
    pub format: String,
    pub density_ratio: f64,
    /// `true` when MKV stream statistics tags were absent and bounded cue-count inspection is needed.
    pub needs_content_verify: bool,
}

fn is_excluded_forced_title(title: Option<&str>) -> bool {
    let Some(raw) = title else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    const EXCLUDED: &[&str] = &[
        "commentary",
        "signs",
        "songs",
        "lyrics",
        "trivia",
        "notes",
        "karaoke",
        "sdh",
        "hearing impaired",
        "closed caption",
    ];
    EXCLUDED.iter().any(|tok| lower.contains(tok))
}

fn stream_metric(stream: &ProbedSubtitleStream) -> Option<(u64, u64, u64)> {
    // Returns (value, min_primary, min_candidate), preferring frame counts over byte counts.
    if let Some(frames) = stream.mkv_frame_count {
        Some((frames, MIN_PRIMARY_FRAMES, MIN_CANDIDATE_FRAMES))
    } else {
        stream
            .mkv_byte_count
            .map(|bytes| (bytes, MIN_PRIMARY_BYTES, MIN_CANDIDATE_BYTES))
    }
}

/// Identifies same-language embedded text subtitle tracks whose cue/byte density indicates an
/// unflagged forced dialogue track, or marks ambiguous tagless groups with `needs_content_verify`.
pub fn detect_unflagged_forced_subtitle_candidates(
    streams: &[ProbedSubtitleStream],
) -> Vec<UnflaggedForcedCandidate> {
    let mut by_lang: BTreeMap<String, Vec<&ProbedSubtitleStream>> = BTreeMap::new();
    for s in streams {
        if !s.is_text {
            continue;
        }
        let Some(ref lang) = s.language else {
            continue;
        };
        let norm = lang.trim().to_ascii_lowercase();
        if norm.is_empty() {
            continue;
        }
        by_lang.entry(norm).or_default().push(s);
    }

    let mut out = Vec::new();
    for (lang, group) in by_lang {
        if group.len() < 2 || group.iter().any(|s| s.is_forced) {
            continue;
        }

        let eligible: Vec<&ProbedSubtitleStream> = group
            .into_iter()
            .filter(|s| !is_excluded_forced_title(s.title.as_deref()))
            .collect();
        if eligible.len() < 2 {
            continue;
        }

        // Prefer frame counts when every eligible stream has them, else byte counts if all have them.
        let use_frames = eligible.iter().all(|s| s.mkv_frame_count.is_some());
        let use_bytes = !use_frames && eligible.iter().all(|s| s.mkv_byte_count.is_some());

        if use_frames || use_bytes {
            let values: Vec<(&ProbedSubtitleStream, u64)> = eligible
                .iter()
                .filter_map(|&s| {
                    let v = if use_frames {
                        s.mkv_frame_count?
                    } else {
                        s.mkv_byte_count?
                    };
                    Some((s, v))
                })
                .collect();
            let (min_primary, min_cand) = if use_frames {
                (MIN_PRIMARY_FRAMES, MIN_CANDIDATE_FRAMES)
            } else {
                (MIN_PRIMARY_BYTES, MIN_CANDIDATE_BYTES)
            };
            let Some(&(primary, max_val)) = values.iter().max_by_key(|(_, v)| *v) else {
                continue;
            };
            if max_val < min_primary {
                continue;
            }
            for &(cand, val) in &values {
                if cand.stream_index == primary.stream_index || val < min_cand {
                    continue;
                }
                let ratio = (val as f64) / (max_val as f64);
                if (SPARSE_RATIO_MIN..=SPARSE_RATIO_MAX).contains(&ratio) {
                    out.push(UnflaggedForcedCandidate {
                        stream_index: cand.stream_index,
                        subtitle_index: cand.subtitle_index,
                        language: lang.clone(),
                        format: cand.format.clone(),
                        density_ratio: ratio,
                        needs_content_verify: false,
                    });
                }
            }
        } else if eligible.iter().all(|s| stream_metric(s).is_none())
            || eligible.iter().any(|s| stream_metric(s).is_none())
        {
            for cand in eligible {
                out.push(UnflaggedForcedCandidate {
                    stream_index: cand.stream_index,
                    subtitle_index: cand.subtitle_index,
                    language: lang.clone(),
                    format: cand.format.clone(),
                    density_ratio: 0.0,
                    needs_content_verify: true,
                });
            }
        }
    }
    out
}

/// Counts SRT timestamp cues by matching lines containing `-->`.
pub fn count_srt_cues(srt: &str) -> u64 {
    srt.lines().filter(|line| line.contains("-->")).count() as u64
}

/// Selects a single sparse forced candidate from extracted `(stream, srt_text)` pairs when MKV
/// stream statistics tags were absent. Returns `None` if no track sits in `1%..=15%` of max cues.
pub fn select_sparse_forced_by_cue_counts(
    candidates: &[(ProbedSubtitleStream, String)],
) -> Option<(ProbedSubtitleStream, String, f64)> {
    if candidates.len() < 2 {
        return None;
    }
    let counts: Vec<(usize, u64)> = candidates
        .iter()
        .enumerate()
        .map(|(idx, (_, srt))| (idx, count_srt_cues(srt)))
        .collect();
    let &(primary_idx, max_cues) = counts.iter().max_by_key(|(_, c)| *c)?;
    if max_cues < MIN_PRIMARY_FRAMES {
        return None;
    }
    let mut best: Option<(usize, f64)> = None;
    for (idx, cues) in counts {
        if idx == primary_idx || cues < MIN_CANDIDATE_FRAMES {
            continue;
        }
        let ratio = (cues as f64) / (max_cues as f64);
        if (SPARSE_RATIO_MIN..=SPARSE_RATIO_MAX).contains(&ratio)
            && best.is_none_or(|(_, best_ratio)| ratio < best_ratio)
        {
            best = Some((idx, ratio));
        }
    }
    let (winner_idx, ratio) = best?;
    let (stream, srt) = &candidates[winner_idx];
    Some((stream.clone(), srt.clone(), ratio))
}

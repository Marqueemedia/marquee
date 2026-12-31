//! Clean-room pure-Rust dynamic-programming subtitle timing aligner.
//!
//! Aligns target subtitle spans against either an already-synced reference subtitle track
//! (golden sub-to-sub mode) or audio speech-activity spans (`ffmpeg silencedetect`), resolving
//! constant offsets, `23.976 <-> 25 <-> 24` fps drift, and mid-episode commercial-break splits.
//! Zero external GPL crates and zero C FFI (`AGPL-3.0-or-later`).

use super::scrubber::{SubtitleCue, shift_ass_timestamps};

const GRID_BUCKET_MS: i64 = 100;
const COARSE_STEP_MS: i64 = 500;
const FINE_STEP_MS: i64 = 50;
const WINDOW_SIZE_CUES: usize = 25;

/// Candidate framerate conversion ratios evaluated when `try_fps_ratios` is enabled.
const FPS_RATIOS: &[f64] = &[
    1.0,
    23.976 / 25.0,
    25.0 / 23.976,
    23.976 / 24.0,
    24.0 / 23.976,
    24.0 / 25.0,
    25.0 / 24.0,
];

/// Time interval in milliseconds (`start_ms <= end_ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeSpan {
    pub start_ms: i64,
    pub end_ms: i64,
}

/// Tuning knobs for [`align_spans`].
#[derive(Debug, Clone, Copy)]
pub struct AlignOptions {
    /// Maximum absolute shift searched in milliseconds (e.g. `60_000` for ±60s).
    pub max_offset_ms: i64,
    /// DP penalty for switching offset between adjacent cue windows.
    pub split_penalty: f64,
    /// Whether to evaluate standard film/PAL framerate conversion ratios.
    pub try_fps_ratios: bool,
}

impl Default for AlignOptions {
    fn default() -> Self {
        Self {
            max_offset_ms: 60_000,
            split_penalty: 4.5,
            try_fps_ratios: true,
        }
    }
}

/// Piecewise constant offset covering target cues `cue_start_idx..cue_end_idx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlignmentSegment {
    pub cue_start_idx: usize,
    pub cue_end_idx: usize,
    pub offset_ms: i64,
}

/// Computed alignment mapping scaled target timestamps onto the reference timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignmentResult {
    pub fps_ratio: f64,
    pub global_offset_ms: i64,
    pub segments: Vec<AlignmentSegment>,
    /// Per-cue resolved offsets indexed by the *original* unsorted target cue order.
    pub cue_offsets_ms: Vec<i64>,
    pub split_count: usize,
    pub overlap_score: f64,
    pub confidence: f64,
}

impl AlignmentResult {
    /// Maps a target cue's `(start_ms, end_ms)` into the reference timeline.
    pub fn map_cue(&self, cue_idx: usize, start_ms: i64, end_ms: i64) -> (i64, i64) {
        let offset = self
            .cue_offsets_ms
            .get(cue_idx)
            .copied()
            .or_else(|| {
                self.segments
                    .iter()
                    .find(|s| cue_idx >= s.cue_start_idx && cue_idx < s.cue_end_idx)
                    .map(|s| s.offset_ms)
            })
            .unwrap_or(self.global_offset_ms);
        let dur = (end_ms - start_ms).max(0);
        let ns = ((start_ms as f64) * self.fps_ratio).round() as i64 + offset;
        let clamped_start = ns.max(0);
        let ndur = ((dur as f64) * self.fps_ratio).round() as i64;
        (clamped_start, clamped_start + ndur.max(0))
    }
}

fn scale_spans(spans: &[TimeSpan], ratio: f64) -> Vec<TimeSpan> {
    spans
        .iter()
        .map(|s| TimeSpan {
            start_ms: ((s.start_ms as f64) * ratio).round() as i64,
            end_ms: ((s.end_ms as f64) * ratio).round() as i64,
        })
        .collect()
}

/// Computes total overlapping duration in milliseconds between two sorted span slices in O(N + M).
fn overlap_ms_shifted(reference: &[TimeSpan], target: &[TimeSpan], offset_ms: i64) -> f64 {
    let mut i = 0usize;
    let mut j = 0usize;
    let mut total = 0i64;
    while i < reference.len() && j < target.len() {
        let r = reference[i];
        let ts = target[j].start_ms + offset_ms;
        let te = target[j].end_ms + offset_ms;
        let lo = r.start_ms.max(ts);
        let hi = r.end_ms.min(te);
        if hi > lo {
            total += hi - lo;
        }
        if r.end_ms < te {
            i += 1;
        } else {
            j += 1;
        }
    }
    total as f64
}

fn normalize_sorted_spans(raw: &[TimeSpan]) -> Vec<TimeSpan> {
    let mut v: Vec<TimeSpan> = raw.iter().copied().filter(|s| s.end_ms > s.start_ms).collect();
    v.sort_by_key(|s| (s.start_ms, s.end_ms));
    let mut merged: Vec<TimeSpan> = Vec::with_capacity(v.len());
    for s in v {
        if let Some(last) = merged.last_mut()
            && s.start_ms <= last.end_ms
        {
            last.end_ms = last.end_ms.max(s.end_ms);
            continue;
        }
        merged.push(s);
    }
    merged
}

fn best_offsets_for_slice(
    reference: &[TimeSpan],
    slice: &[TimeSpan],
    center_ms: i64,
    radius_ms: i64,
    step_ms: i64,
) -> Vec<(i64, f64)> {
    let mut best: Vec<(i64, f64)> = Vec::new();
    let start = center_ms - radius_ms;
    let end = center_ms + radius_ms;
    let mut off = start;
    while off <= end {
        let score = overlap_ms_shifted(reference, slice, off);
        best.push((off, score));
        off += step_ms;
    }
    best.sort_by(|a, b| b.1.total_cmp(&a.1));
    best.truncate(6);
    best
}

fn find_global_offset(reference: &[TimeSpan], scaled_target: &[TimeSpan], max_off: i64) -> (i64, f64, Vec<i64>) {
    // Coarse sweep at 500 ms across [-max_off, +max_off].
    let coarse_peaks = best_offsets_for_slice(reference, scaled_target, 0, max_off, COARSE_STEP_MS);
    let mut refined_candidates: Vec<(i64, f64)> = Vec::new();
    for (peak_off, _) in coarse_peaks.iter().take(4) {
        let fine = best_offsets_for_slice(
            reference,
            scaled_target,
            *peak_off,
            COARSE_STEP_MS,
            FINE_STEP_MS,
        );
        if let Some(top) = fine.first().copied() {
            refined_candidates.push(top);
        }
    }
    refined_candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    let (best_off, best_score) = refined_candidates.first().copied().unwrap_or((0, 0.0));
    let mut candidate_offs = Vec::new();
    for (o, _) in refined_candidates {
        if candidate_offs.iter().all(|&existing: &i64| (existing - o).abs() >= GRID_BUCKET_MS * 2) {
            candidate_offs.push(o);
        }
    }
    if candidate_offs.is_empty() {
        candidate_offs.push(0);
    }
    (best_off, best_score, candidate_offs)
}

fn solve_piecewise_dp(
    reference: &[TimeSpan],
    scaled_target: &[TimeSpan],
    global_off: i64,
    global_peaks: &[i64],
    opts: &AlignOptions,
) -> (Vec<AlignmentSegment>, f64) {
    let n = scaled_target.len();
    if n < WINDOW_SIZE_CUES * 2 {
        let score = overlap_ms_shifted(reference, scaled_target, global_off);
        return (
            vec![AlignmentSegment {
                cue_start_idx: 0,
                cue_end_idx: n,
                offset_ms: global_off,
            }],
            score,
        );
    }

    // Build contiguous cue windows of size WINDOW_SIZE_CUES.
    let mut windows: Vec<(usize, usize)> = Vec::new();
    let mut idx = 0usize;
    while idx < n {
        let end = (idx + WINDOW_SIZE_CUES).min(n);
        windows.push((idx, end));
        idx = end;
    }

    // Gather compact candidate offset palette (global peaks + per-window refined local peaks).
    let mut palette: Vec<i64> = global_peaks.to_vec();
    for &(ws, we) in &windows {
        let slice = &scaled_target[ws..we];
        let coarse = best_offsets_for_slice(reference, slice, global_off, opts.max_offset_ms.min(20_000), COARSE_STEP_MS);
        if let Some((peak, _)) = coarse.first() {
            let fine = best_offsets_for_slice(reference, slice, *peak, COARSE_STEP_MS, FINE_STEP_MS);
            if let Some((best_w, _)) = fine.first()
                && palette.iter().all(|&p| (p - *best_w).abs() >= GRID_BUCKET_MS * 2)
            {
                palette.push(*best_w);
            }
        }
    }
    let mut scored_palette: Vec<(i64, f64)> = palette
        .into_iter()
        .map(|off| (off, overlap_ms_shifted(reference, scaled_target, off)))
        .collect();
    scored_palette.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored_palette.truncate(24);
    let mut palette: Vec<i64> = scored_palette.into_iter().map(|(off, _)| off).collect();
    if !palette.contains(&global_off) {
        palette.push(global_off);
    }

    let w_len = windows.len();
    let p_len = palette.len();
    let target_total_ms: f64 = scaled_target
        .iter()
        .map(|s| (s.end_ms - s.start_ms).max(0) as f64)
        .sum::<f64>()
        .max(1.0);
    // Normalize DP split penalty relative to average window duration so behavior scales evenly.
    let avg_window_ms = target_total_ms / (w_len as f64);
    let penalty_ms = (opts.split_penalty / 100.0) * avg_window_ms;

    let mut dp = vec![vec![0.0f64; p_len]; w_len];
    let mut back = vec![vec![0usize; p_len]; w_len];

    for wi in 0..w_len {
        let (ws, we) = windows[wi];
        let slice = &scaled_target[ws..we];
        for pi in 0..p_len {
            let gain = overlap_ms_shifted(reference, slice, palette[pi]);
            if wi == 0 {
                dp[wi][pi] = gain;
            } else {
                let mut best_prev = f64::NEG_INFINITY;
                let mut best_k = 0usize;
                for (k, &prev_val) in dp[wi - 1].iter().enumerate().take(p_len) {
                    let cand = prev_val + gain - if k == pi { 0.0 } else { penalty_ms };
                    if cand > best_prev {
                        best_prev = cand;
                        best_k = k;
                    }
                }
                dp[wi][pi] = best_prev;
                back[wi][pi] = best_k;
            }
        }
    }

    let mut last_pi = 0usize;
    for pi in 1..p_len {
        if dp[w_len - 1][pi] > dp[w_len - 1][last_pi] {
            last_pi = pi;
        }
    }
    let mut chosen = vec![0i64; w_len];
    let mut cur = last_pi;
    for wi in (0..w_len).rev() {
        chosen[wi] = palette[cur];
        if wi > 0 {
            cur = back[wi][cur];
        }
    }
    let mut segs: Vec<AlignmentSegment> = Vec::new();
    let mut raw_overlap = 0.0f64;
    for (wi, &(ws, we)) in windows.iter().enumerate() {
        let off = chosen[wi];
        raw_overlap += overlap_ms_shifted(reference, &scaled_target[ws..we], off);
        if let Some(last) = segs.last_mut()
            && last.offset_ms == off
        {
            last.cue_end_idx = we;
        } else {
            segs.push(AlignmentSegment {
                cue_start_idx: ws,
                cue_end_idx: we,
                offset_ms: off,
            });
        }
    }
    (segs, raw_overlap)
}

/// Aligns `target_spans` against `reference_spans` using coarse-to-fine offset correlation,
/// optional framerate conversion ratios, and piecewise DP split detection.
pub fn align_spans(
    reference_spans: &[TimeSpan],
    target_spans: &[TimeSpan],
    opts: &AlignOptions,
) -> Option<AlignmentResult> {
    if reference_spans.is_empty() || target_spans.is_empty() {
        return None;
    }
    let ref_norm = normalize_sorted_spans(reference_spans);
    let tgt_total_ms: f64 = target_spans
        .iter()
        .map(|s| (s.end_ms - s.start_ms).max(0) as f64)
        .sum();
    if ref_norm.is_empty() || tgt_total_ms <= 0.0 {
        return None;
    }

    let ratios: &[f64] = if opts.try_fps_ratios {
        FPS_RATIOS
    } else {
        &[1.0]
    };

    let mut indexed: Vec<(usize, TimeSpan)> = target_spans.iter().copied().enumerate().collect();
    indexed.sort_by_key(|&(_, s)| (s.start_ms, s.end_ms));
    let sorted_target: Vec<TimeSpan> = indexed.iter().map(|&(_, s)| s).collect();

    let mut best_result: Option<AlignmentResult> = None;
    for &ratio in ratios {
        let scaled = scale_spans(&sorted_target, ratio);
        let (global_off, global_score, peaks) =
            find_global_offset(&ref_norm, &scaled, opts.max_offset_ms);
        let (dp_segments, dp_seg_score) =
            solve_piecewise_dp(&ref_norm, &scaled, global_off, &peaks, opts);
        let dp_split_count = dp_segments.len().saturating_sub(1);
        // Slightly prefer ratio == 1.0 and fewer splits when overlap scores tie.
        let ratio_tie_penalty = if (ratio - 1.0).abs() < 1e-6 {
            0.0
        } else {
            tgt_total_ms * 0.005
        };
        let dp_ranked_score =
            dp_seg_score - ratio_tie_penalty - (dp_split_count as f64) * tgt_total_ms * 0.005;
        let global_ranked_score = global_score - ratio_tie_penalty;

        let (segments, split_count, overlap_score, raw_score) =
            if global_ranked_score >= dp_ranked_score {
                (
                    vec![AlignmentSegment {
                        cue_start_idx: 0,
                        cue_end_idx: sorted_target.len(),
                        offset_ms: global_off,
                    }],
                    0,
                    global_ranked_score,
                    global_score,
                )
            } else {
                (dp_segments, dp_split_count, dp_ranked_score, dp_seg_score)
            };

        let mut cue_offsets_ms = vec![global_off; target_spans.len()];
        for seg in &segments {
            for sorted_pos in seg.cue_start_idx..seg.cue_end_idx.min(indexed.len()) {
                cue_offsets_ms[indexed[sorted_pos].0] = seg.offset_ms;
            }
        }

        let confidence = (raw_score / tgt_total_ms).clamp(0.0, 1.0);
        let candidate = AlignmentResult {
            fps_ratio: ratio,
            global_offset_ms: global_off,
            segments,
            cue_offsets_ms,
            split_count,
            overlap_score,
            confidence,
        };
        if best_result
            .as_ref()
            .is_none_or(|prev| candidate.overlap_score > prev.overlap_score)
        {
            best_result = Some(candidate);
        }
    }

    best_result
}

/// Applies `alignment` to parsed SRT/VTT cues, clamping `start_ms >= 0` and preserving durations
/// while preventing adjacent cues from overlapping.
pub fn apply_alignment_to_cues(cues: &[SubtitleCue], alignment: &AlignmentResult) -> Vec<SubtitleCue> {
    let mut out: Vec<SubtitleCue> = Vec::with_capacity(cues.len());
    for (idx, cue) in cues.iter().enumerate() {
        let (mut ns, mut ne) = alignment.map_cue(idx, cue.start_ms, cue.end_ms);
        if let Some(prev) = out.last()
            && ns < prev.end_ms
        {
            let dur = (ne - ns).max(0);
            ns = prev.end_ms;
            ne = ns + dur;
        }
        out.push(SubtitleCue {
            start_ms: ns,
            end_ms: ne.max(ns),
            text: cue.text.clone(),
        });
    }
    out
}

/// Applies `alignment` directly to an ASS/SSA script while preserving headers and styling tags.
pub fn apply_alignment_to_ass(ass: &str, alignment: &AlignmentResult) -> String {
    shift_ass_timestamps(ass, |idx, start_ms, end_ms| alignment.map_cue(idx, start_ms, end_ms))
}

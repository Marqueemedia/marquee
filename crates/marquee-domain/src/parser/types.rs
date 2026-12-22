//! Core parser output structs, video extension registry, and alphanumeric tokenization helpers.
//!
//! Owns `ParsedRelease`, `ReleaseRevision`, `strip_known_extension`, `make_sort_title`,
//! `VIDEO_EXTENSIONS`, and internal `TokenSpan` matching primitives. Does *not* own parsing
//! orchestration (`parser/mod.rs`) or quality-tier resolution (`quality/resolution.rs`).
//! Invariant: `ReleaseRevision::cmp_rank` ties `PROPER`/`REPACK` on `(real, version)` while keeping `Eq` exact.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub(super) const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "wmv", "ts", "m2ts", "webm", "flv", "mpg", "mpeg",
];

/// Sonarr/Radarr-compatible release revision (`PROPER`, `REPACK`, `REAL`, anime `v2`/`v3`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ReleaseRevision {
    /// `1` = initial release, `2` = PROPER/REPACK/RERIP/v2, `3` = REPACK2/v3, etc.
    pub version: u8,
    /// Number of `REAL` tags (`REAL.PROPER` -> `1`, `REAL.REAL` -> `2`).
    pub real: u8,
    pub is_repack: bool,
}

impl Default for ReleaseRevision {
    fn default() -> Self {
        Self {
            version: 1,
            real: 0,
            is_repack: false,
        }
    }
}

impl ReleaseRevision {
    pub fn is_proper(&self) -> bool {
        self.version > 1 || self.real > 0
    }

    pub fn label(&self) -> Option<&'static str> {
        if self.real > 0 {
            Some("REAL")
        } else if self.is_repack && self.version > 1 {
            Some("REPACK")
        } else if self.version > 1 {
            Some("PROPER")
        } else {
            None
        }
    }

    /// Compare upgrade rank (`(real, version)`) independently of `is_repack` so `PROPER` and
    /// `REPACK` tie in upgrade rank while keeping `PartialEq`/`Eq` exact on all fields.
    pub fn cmp_rank(&self, other: &Self) -> Ordering {
        (self.real, self.version).cmp(&(other.real, other.version))
    }

    pub fn outranks(&self, other: &Self) -> bool {
        self.cmp_rank(other) == Ordering::Greater
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ParsedRelease {
    pub title: String,
    pub year: Option<i32>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<i32>,
    pub absolute_episode: Option<i32>,
    /// Inclusive end episode for anime batch/range releases (e.g., `01-12` -> `Some(12)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absolute_episode_end: Option<i32>,
    /// Daily show air date (`YYYY-MM-DD`) when parsed from release title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub air_date: Option<String>,
    pub resolution: Option<String>,
    pub quality_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_modifier: Option<String>,
    pub video_codec: Option<String>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    pub edition: Option<String>,
    pub release_group: Option<String>,
    pub languages: Vec<String>,
    #[serde(default)]
    pub revision: ReleaseRevision,
    /// True when the release is an anime/season batch pack (e.g., `01-12`, `Batch`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_batch: bool,
    /// True when the release explicitly advertises Dual Audio (e.g., JP + EN).
    #[serde(default, skip_serializing_if = "is_false")]
    pub dual_audio: bool,
    /// Video bit depth when specified (e.g., `10` for `10bit` / `Hi10P`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u8>,
    /// True when the release is tagged `Uncensored` / `UNCEN`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub uncensored: bool,
    /// Trailing/bracketed 8-hex-digit CRC32 checksum common in fansub releases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crc32: Option<String>,
    /// True when the filename looks like an anime BD extra (`NCOP`, `NCED`, `PV`, `CM`, `Menu`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_extra: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Strip a leading path and trailing media/archive extension if present, without truncating
/// dotted scene release titles like `Movie.2024.2160p.BluRay.REMUX-FraMeSToR`.
pub fn strip_known_extension(raw_name: &str) -> &str {
    let trimmed = raw_name.trim();
    let basename = trimmed
        .rsplit_once(['/', '\\'])
        .map(|(_, tail)| tail)
        .unwrap_or(trimmed);
    if let Some((head, ext)) = basename.rsplit_once('.')
        && !head.is_empty()
        && (VIDEO_EXTENSIONS.iter().any(|v| v.eq_ignore_ascii_case(ext))
            || matches!(
                ext.to_ascii_lowercase().as_str(),
                "nzb"
                    | "torrent"
                    | "rar"
                    | "zip"
                    | "srt"
                    | "ass"
                    | "ssa"
                    | "sub"
                    | "idx"
                    | "vtt"
                    | "nfo"
            ))
    {
        return head.trim();
    }
    basename
}

pub fn make_sort_title(title: &str) -> String {
    let lower = title.trim().to_ascii_lowercase();
    for prefix in ["the ", "an ", "a "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return rest.trim().to_string();
        }
    }
    lower
}

#[derive(Clone, Copy)]
pub(super) struct TokenSpan<'a> {
    pub(super) text: &'a str,
    pub(super) start: usize,
}

pub(super) fn tokenize_alnum(s: &str) -> Vec<TokenSpan<'_>> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            out.push(TokenSpan {
                text: &s[start..i],
                start,
            });
        } else {
            i += 1;
        }
    }
    out
}

#[inline]
pub(super) fn tokens_has(tokens: &[TokenSpan<'_>], needle: &str) -> bool {
    tokens.iter().any(|t| t.text == needle)
}

#[inline]
pub(super) fn tokens_has_since(tokens: &[TokenSpan<'_>], min_start: usize, needle: &str) -> bool {
    tokens
        .iter()
        .any(|t| t.start >= min_start && t.text == needle)
}

#[inline]
pub(super) fn tokens_has_seq(tokens: &[TokenSpan<'_>], seq: &[&str]) -> bool {
    if seq.is_empty() || tokens.len() < seq.len() {
        return false;
    }
    tokens
        .windows(seq.len())
        .any(|w| w.iter().zip(seq.iter()).all(|(a, b)| a.text == *b))
}

#[inline]
pub(super) fn tokens_has_seq_since(
    tokens: &[TokenSpan<'_>],
    min_start: usize,
    seq: &[&str],
) -> bool {
    if seq.is_empty() || tokens.len() < seq.len() {
        return false;
    }
    tokens.windows(seq.len()).any(|w| {
        w[0].start >= min_start && w.iter().zip(seq.iter()).all(|(a, b)| a.text == *b)
    })
}

/// Match audio codec token with optional 1-digit (`DD5`, `DDP5`, `AAC2`) or 2-digit
/// (`DDP51`, `DD51`, `DDP20`, `AAC20`) channel suffix.
#[inline]
pub(super) fn tokens_has_chan_since(
    tokens: &[TokenSpan<'_>],
    min_start: usize,
    prefix: &str,
) -> bool {
    tokens.iter().any(|t| {
        if t.start < min_start {
            return false;
        }
        if t.text == prefix {
            return true;
        }
        if let Some(rest) = t.text.strip_prefix(prefix) {
            let b = rest.as_bytes();
            return (b.len() == 1 && matches!(b[0], b'1' | b'2' | b'5' | b'6' | b'7' | b'8'))
                || matches!(rest, "10" | "20" | "21" | "50" | "51" | "61" | "71");
        }
        false
    })
}

pub(super) fn has_bounded_pattern(upper: &str, pat: &str) -> bool {
    if pat.is_empty() {
        return false;
    }
    let bytes = upper.as_bytes();
    let step = pat.chars().next().map_or(1, char::len_utf8);
    let mut offset = 0usize;
    while let Some(rel) = upper[offset..].find(pat) {
        let start = offset + rel;
        let end = start + pat.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_digit();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_digit();
        if left_ok && right_ok {
            return true;
        }
        offset = start + step;
    }
    false
}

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
    /// Inclusive end season for multi-season packs (e.g., `S01-S05` -> `Some(5)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_end: Option<i32>,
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

/// Strip a leading filesystem path (when `raw_name` looks like a path) and trailing media/archive
/// extension if present, without truncating `/` inside release titles (`Fate/Zero`, `DV/HDR10`,
/// `EN/JP`, `Face/Off`) or uppercase Telesync `.TS` tags on bare release names.
pub fn strip_known_extension(raw_name: &str) -> &str {
    let trimmed = raw_name.trim();
    let (basename, is_path) = if is_likely_filepath(trimmed) {
        match trimmed.rsplit_once(['/', '\\']) {
            Some((_, tail)) => (tail, true),
            None => (trimmed, true),
        }
    } else {
        (trimmed, false)
    };
    if let Some((head, ext)) = basename.rsplit_once('.')
        && !head.is_empty()
        && is_strippable_extension(ext, is_path)
    {
        return head.trim();
    }
    basename
}

fn is_strippable_extension(ext: &str, is_path: bool) -> bool {
    // Uppercase `.TS` on a non-path release title is a Telesync source tag (e.g. `Movie.2024.1080p.TS`).
    if ext == "TS" && !is_path {
        return false;
    }
    VIDEO_EXTENSIONS.iter().any(|v| v.eq_ignore_ascii_case(ext))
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
        )
}

fn is_likely_filepath(s: &str) -> bool {
    if s.contains('\\')
        || s.starts_with('/')
        || s.starts_with("./")
        || s.starts_with("../")
        || s.starts_with("~/")
    {
        return true;
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        return true;
    }
    // Relative POSIX path (e.g. `Season 01/Show.S01E01.mkv`): require a known extension on the
    // final segment, balanced brackets/parens before the last `/`, and no fansub/tag slash pattern.
    let Some((dir_part, tail)) = s.rsplit_once('/') else {
        return false;
    };
    if dir_part.is_empty() || dir_part.starts_with('[') || tail.is_empty() {
        return false;
    }
    let has_ext = tail
        .rsplit_once('.')
        .is_some_and(|(h, e)| !h.is_empty() && is_strippable_extension(e, true));
    if !has_ext {
        return false;
    }
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    for b in dir_part.bytes() {
        match b {
            b'[' => bracket_depth += 1,
            b']' => {
                if bracket_depth == 0 {
                    return false;
                }
                bracket_depth -= 1;
            }
            b'(' => paren_depth += 1,
            b')' => {
                if paren_depth == 0 {
                    return false;
                }
                paren_depth -= 1;
            }
            _ => {}
        }
    }
    if bracket_depth != 0 || paren_depth != 0 {
        return false;
    }
    // Guard inline tags like `DV/HDR10`, `EN/JP`, `SUB/DUB` immediately preceding `/`.
    let prev_tok = dir_part
        .rsplit(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    !matches!(
        prev_tok.as_str(),
        "DV" | "HDR" | "HDR10" | "EN" | "ENG" | "JP" | "JPN" | "SUB" | "DUB" | "2160P" | "1080P"
            | "720P" | "WEB" | "BD"
    )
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

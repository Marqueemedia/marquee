//! Bounded `ffprobe` media inspection runner and stream/HDR/language parser facade.
//!
//! Owns `ProbeError`, `ProbedMediaInfo`, `ProbedAudioStream`, `ProbedSubtitleStream`, and
//! re-exports `MediaInfoProber`, `ffprobe_available`, `ffmpeg_available`, `parse_ffprobe_json`,
//! and unflagged forced-track helpers from `prober`, `parser`, and `forced_extract`.
//! Does *not* own filesystem scanning or DB persistence (`marquee-core::scanner` / `importer`).
//! Invariants: instance-owned `Semaphore` cap, `-protocol_whitelist file`, bounded stdout/timeout.

mod forced_extract;
mod parser;
mod prober;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub use self::forced_extract::{
    UnflaggedForcedCandidate, count_srt_cues, detect_unflagged_forced_subtitle_candidates,
    select_sparse_forced_by_cue_counts,
};
pub use self::parser::parse_ffprobe_json;
pub use self::prober::{MediaInfoProber, ffmpeg_available, ffprobe_available};

/// Structured failure cause from [`MediaInfoProber::probe_file_detailed`].
///
/// Callers must only treat [`ProbeError::CorruptOrUnplayable`] as corrupt/blocklistable media;
/// transient I/O, timeouts, signal kills, and missing binaries must never trigger automatic blocklisting.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    #[error("ffprobe binary not installed")]
    NotInstalled,
    #[error("path is not a regular file")]
    NotARegularFile,
    #[error("ffprobe timed out")]
    Timeout,
    #[error("ffprobe stdout exceeded 8 MiB limit")]
    OutputTooLarge,
    #[error("ffprobe I/O error: {0}")]
    Io(String),
    #[error("ffprobe rejected media as corrupt or unplayable: {reason}")]
    CorruptOrUnplayable {
        exit_code: Option<i32>,
        reason: String,
    },
}

/// Rich per-stream audio metadata extracted from `ffprobe` stream headers.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ProbedAudioStream {
    pub stream_index: i32,
    pub audio_index: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_commentary: bool,
    #[serde(default)]
    pub is_visual_impaired: bool,
    #[serde(default)]
    pub is_primary: bool,
}

/// Rich per-stream subtitle metadata extracted from `ffprobe` stream headers and MKV stats tags.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ProbedSubtitleStream {
    pub stream_index: i32,
    pub subtitle_index: i32,
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_forced: bool,
    #[serde(default)]
    pub is_hearing_impaired: bool,
    #[serde(default)]
    pub is_text: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mkv_frame_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mkv_byte_count: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ProbedMediaInfo {
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_bit_depth: Option<u8>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    pub runtime_secs: Option<u64>,
    #[serde(default)]
    pub audio_languages: Vec<String>,
    #[serde(default)]
    pub subtitle_languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_streams: Vec<ProbedAudioStream>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitle_streams: Vec<ProbedSubtitleStream>,
}

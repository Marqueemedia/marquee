//! Bounded `ffprobe` media inspection runner and stream/HDR/language parser facade.
//!
//! Owns `ProbeError`, `ProbedMediaInfo`, and re-exports `MediaInfoProber`, `ffprobe_available`,
//! and `parse_ffprobe_json` from `prober` and `parser`. Does *not* own filesystem scanning or
//! DB persistence (`marquee-core::scanner` / `importer`).
//! Invariants: instance-owned `Semaphore` cap, `-protocol_whitelist file`, 8 MiB stdout cap, 15s timeout.

mod parser;
mod prober;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub use self::parser::parse_ffprobe_json;
pub use self::prober::{MediaInfoProber, ffprobe_available};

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
}

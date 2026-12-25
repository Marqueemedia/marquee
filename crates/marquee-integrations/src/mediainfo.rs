//! Bounded `ffprobe` media inspection runner and stream/HDR/language parser.
//!
//! Owns `MediaInfoProber`, `ProbedMediaInfo`, `ffprobe_available`, and `parse_ffprobe_json`
//! for extracting resolution, codecs, bit depth, HDR, audio/subtitle languages, and runtime.
//! Does *not* own filesystem scanning or DB persistence (`marquee-core::scanner` / `importer`).
//! Invariants: instance-owned `Semaphore` concurrency cap, `-protocol_whitelist file`, 8 MiB stdout cap, and 15s timeout.

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Semaphore;
use utoipa::ToSchema;

const DEFAULT_MAX_CONCURRENT_FFPROBE: usize = 4;
const MAX_FFPROBE_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_FFPROBE_FRAME_STDOUT_BYTES: usize = 1024 * 1024;

/// Structured failure cause from [`MediaInfoProber::probe_file_detailed`].
///
/// Callers must only treat [`ProbeError::CorruptOrUnplayable`] as corrupt/blocklistable media;
/// transient I/O, timeouts, and missing binaries must never trigger automatic blocklisting.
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

/// Bounded concurrency runner for `ffprobe` inspection.
///
/// Replaces v1's static `OnceLock<Arc<Semaphore>>` with an explicit instance-owned handle.
#[derive(Debug, Clone)]
pub struct MediaInfoProber {
    semaphore: Arc<Semaphore>,
}

impl Default for MediaInfoProber {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_CONCURRENT_FFPROBE)
    }
}

fn build_ffprobe_args(canonical: &Path) -> Vec<OsString> {
    let mut input_arg = OsString::from("file:");
    #[cfg(windows)]
    {
        let raw = canonical.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            input_arg.push(stripped);
        } else {
            input_arg.push(canonical.as_os_str());
        }
    }
    #[cfg(not(windows))]
    {
        input_arg.push(canonical.as_os_str());
    }

    vec![
        OsString::from("-v"),
        OsString::from("quiet"),
        OsString::from("-protocol_whitelist"),
        OsString::from("file"),
        OsString::from("-print_format"),
        OsString::from("json"),
        OsString::from("-show_format"),
        OsString::from("-show_streams"),
        OsString::from("-i"),
        input_arg,
    ]
}

fn build_ffprobe_frame_hdr_args(canonical: &Path) -> Vec<OsString> {
    let mut input_arg = OsString::from("file:");
    #[cfg(windows)]
    {
        let raw = canonical.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            input_arg.push(stripped);
        } else {
            input_arg.push(canonical.as_os_str());
        }
    }
    #[cfg(not(windows))]
    {
        input_arg.push(canonical.as_os_str());
    }

    vec![
        OsString::from("-v"),
        OsString::from("quiet"),
        OsString::from("-protocol_whitelist"),
        OsString::from("file"),
        OsString::from("-print_format"),
        OsString::from("json"),
        OsString::from("-select_streams"),
        OsString::from("V:0"),
        OsString::from("-show_frames"),
        OsString::from("-read_intervals"),
        OsString::from("%+#1"),
        OsString::from("-show_entries"),
        OsString::from("frame=side_data_list"),
        OsString::from("-i"),
        input_arg,
    ]
}

/// Sends `SIGKILL` without blocking indefinitely so a child stuck in kernel `D` state
/// on a stale NFS/SMB mount can never permanently deadlock the `MediaInfoProber` semaphore.
async fn terminate_child_bounded(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

async fn run_ffprobe_bounded(
    canonical: &Path,
    args: &[OsString],
    timeout: Duration,
    max_bytes: usize,
) -> Result<(std::process::ExitStatus, Vec<u8>), ProbeError> {
    let mut cmd = Command::new("ffprobe");
    cmd.args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ProbeError::NotInstalled);
        }
        Err(err) => {
            tracing::warn!(path = %canonical.display(), error = %err, "ffprobe spawn failed");
            return Err(ProbeError::Io(err.to_string()));
        }
    };

    let Some(stdout) = child.stdout.take() else {
        terminate_child_bounded(&mut child).await;
        return Err(ProbeError::Io("ffprobe stdout pipe missing".to_string()));
    };

    let read_fut = async {
        let mut limited = stdout.take((max_bytes + 1) as u64);
        let mut buf = Vec::new();
        limited.read_to_end(&mut buf).await?;
        if buf.len() > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "__marquee_stdout_limit__",
            ));
        }
        let status = child.wait().await?;
        Ok((status, buf))
    };

    match tokio::time::timeout(timeout, read_fut).await {
        Ok(Ok(res)) => Ok(res),
        Ok(Err(err)) => {
            terminate_child_bounded(&mut child).await;
            if err.kind() == std::io::ErrorKind::InvalidData
                && err.to_string() == "__marquee_stdout_limit__"
            {
                tracing::warn!(path = %canonical.display(), max_bytes, "ffprobe stdout exceeded limit");
                Err(ProbeError::OutputTooLarge)
            } else {
                tracing::warn!(path = %canonical.display(), error = %err, "ffprobe read failed");
                Err(ProbeError::Io(err.to_string()))
            }
        }
        Err(_) => {
            tracing::warn!(path = %canonical.display(), timeout_secs = timeout.as_secs(), "ffprobe timed out");
            terminate_child_bounded(&mut child).await;
            Err(ProbeError::Timeout)
        }
    }
}

impl MediaInfoProber {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(max_concurrent.max(1))),
        }
    }

    pub fn with_semaphore(semaphore: Arc<Semaphore>) -> Self {
        Self { semaphore }
    }

    /// Check whether `ffprobe` binary is reachable on PATH.
    pub async fn is_available(&self) -> bool {
        ffprobe_available().await
    }

    /// Run `ffprobe` on a media file and extract real technical metadata.
    /// Convenience wrapper over [`Self::probe_file_detailed`] returning `Option`.
    pub async fn probe_file(&self, path: &Path) -> Option<ProbedMediaInfo> {
        self.probe_file_detailed(path).await.ok()
    }

    /// Run `ffprobe` on a media file with typed error reporting so callers can distinguish
    /// corrupt media from timeouts, missing binaries, and transient I/O errors.
    /// Restricts protocols strictly to `file` (no network SSRF via crafted playlists/atoms),
    /// detaches stdin/stderr, and caps stdout at 8 MiB.
    pub async fn probe_file_detailed(&self, path: &Path) -> Result<ProbedMediaInfo, ProbeError> {
        let canonical = tokio::fs::canonicalize(path)
            .await
            .map_err(|e| ProbeError::Io(e.to_string()))?;
        let meta = tokio::fs::metadata(&canonical)
            .await
            .map_err(|e| ProbeError::Io(e.to_string()))?;
        if !meta.is_file() {
            return Err(ProbeError::NotARegularFile);
        }

        let args = build_ffprobe_args(&canonical);
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| ProbeError::Io("ffprobe semaphore closed".to_string()))?;

        let (status, stdout_bytes) = run_ffprobe_bounded(
            &canonical,
            &args,
            Duration::from_secs(15),
            MAX_FFPROBE_STDOUT_BYTES,
        )
        .await?;

        if !status.success() {
            tracing::warn!(
                path = %canonical.display(),
                status = ?status.code(),
                "ffprobe exited with non-zero status"
            );
            return Err(ProbeError::CorruptOrUnplayable {
                exit_code: status.code(),
                reason: format!("ffprobe exited with status {:?}", status.code()),
            });
        }

        let mut info = parse_ffprobe_json(&stdout_bytes).ok_or_else(|| {
            tracing::debug!(path = %canonical.display(), "failed to parse ffprobe JSON output");
            ProbeError::CorruptOrUnplayable {
                exit_code: status.code(),
                reason: "invalid ffprobe JSON".to_string(),
            }
        })?;

        // HDR10+ (SMPTE ST 2094-40) lives in per-frame HEVC SEI side data, not stream headers.
        // Run a tiny bounded single-frame probe only for PQ HEVC streams that are not already HDR10+.
        if info.video_codec.as_deref() == Some("HEVC")
            && matches!(info.hdr_format.as_deref(), Some("HDR10" | "DV HDR10"))
        {
            let frame_args = build_ffprobe_frame_hdr_args(&canonical);
            if let Ok((fst, fbytes)) = run_ffprobe_bounded(
                &canonical,
                &frame_args,
                Duration::from_secs(5),
                MAX_FFPROBE_FRAME_STDOUT_BYTES,
            )
            .await
                && fst.success()
                && frame_json_has_hdr10_plus(&fbytes)
            {
                info.hdr_format = Some(if info.hdr_format.as_deref() == Some("DV HDR10") {
                    "DV HDR10+".to_string()
                } else {
                    "HDR10+".to_string()
                });
            }
        }

        Ok(info)
    }
}

/// Check if `ffprobe` is available on the system PATH.
pub async fn ffprobe_available() -> bool {
    let mut cmd = Command::new("ffprobe");
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let res = tokio::time::timeout(Duration::from_secs(3), cmd.status()).await;
    matches!(res, Ok(Ok(status)) if status.success())
}

#[derive(Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    #[serde(default)]
    format: Option<FfprobeFormat>,
}

#[derive(Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeDisposition {
    #[serde(default)]
    attached_pic: Option<i32>,
    #[serde(default)]
    default: Option<i32>,
    #[serde(default)]
    comment: Option<i32>,
    #[serde(default)]
    visual_impaired: Option<i32>,
    #[serde(default)]
    descriptions: Option<i32>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    profile: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    bits_per_raw_sample: Option<String>,
    pix_fmt: Option<String>,
    channels: Option<u32>,
    channel_layout: Option<String>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
    #[serde(default)]
    disposition: Option<FfprobeDisposition>,
    #[serde(default)]
    side_data_list: Vec<serde_json::Value>,
    #[serde(default)]
    tags: Option<serde_json::Map<String, serde_json::Value>>,
}

pub fn parse_ffprobe_json(bytes: &[u8]) -> Option<ProbedMediaInfo> {
    let parsed: FfprobeOutput = serde_json::from_slice(bytes).ok()?;
    let mut info = ProbedMediaInfo::default();

    if let Some(dur) = parsed
        .format
        .and_then(|f| f.duration)
        .and_then(|d| d.parse::<f64>().ok())
        && dur.is_finite()
        && dur > 0.0
    {
        info.runtime_secs = Some(dur.round() as u64);
    }

    let mut best_audio_score: Option<i32> = None;
    let mut primary_video_stream: Option<&FfprobeStream> = None;
    let mut secondary_video_streams: Vec<&FfprobeStream> = Vec::new();

    for stream in &parsed.streams {
        match stream.codec_type.as_deref() {
            Some("video") => {
                // Skip attached cover art streams (disposition.attached_pic or still-image codecs)
                if stream
                    .disposition
                    .as_ref()
                    .and_then(|d| d.attached_pic)
                    == Some(1)
                    || matches!(
                        stream.codec_name.as_deref(),
                        Some("mjpeg" | "png" | "webp" | "bmp" | "gif")
                    )
                {
                    continue;
                }
                if primary_video_stream.is_none() {
                    primary_video_stream = Some(stream);
                    info.resolution = classify_resolution(stream.width, stream.height);
                    info.video_codec = classify_video_codec(stream.codec_name.as_deref());
                    info.video_bit_depth = classify_video_bit_depth(stream);
                } else {
                    secondary_video_streams.push(stream);
                }
            }
            Some("audio") => {
                let codec = classify_audio_codec(
                    stream.codec_name.as_deref(),
                    stream.profile.as_deref(),
                );
                let channels =
                    classify_audio_channels(stream.channels, stream.channel_layout.as_deref());
                let score = score_audio_stream(stream, codec.as_deref());
                if best_audio_score.is_none_or(|best| score > best) {
                    best_audio_score = Some(score);
                    info.audio_codec = codec;
                    info.audio_channels = channels;
                }
                if let Some(lang) = get_stream_language(stream.tags.as_ref())
                    && !info.audio_languages.contains(&lang)
                {
                    info.audio_languages.push(lang);
                }
            }
            Some("subtitle") => {
                if let Some(lang) = get_stream_language(stream.tags.as_ref())
                    && !info.subtitle_languages.contains(&lang)
                {
                    info.subtitle_languages.push(lang);
                }
            }
            _ => {}
        }
    }

    if let Some(video) = primary_video_stream {
        info.hdr_format = classify_hdr(video, &secondary_video_streams);
    }

    Some(info)
}

fn get_tag_ci<'a>(
    tags: Option<&'a serde_json::Map<String, serde_json::Value>>,
    keys: &[&str],
) -> Option<&'a str> {
    let map = tags?;
    for wanted in keys {
        for (k, v) in map {
            if k.eq_ignore_ascii_case(wanted)
                && let Some(s) = v.as_str()
            {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
        }
    }
    None
}

fn get_stream_language(tags: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<String> {
    let raw = get_tag_ci(tags, &["language", "language-ietf"])?;
    let lang = raw.to_ascii_lowercase();
    if matches!(lang.as_str(), "und" | "unk" | "zxx" | "none" | "mis" | "mul") {
        None
    } else {
        Some(lang)
    }
}

fn side_data_has_hdr10_plus(side_data_list: &[serde_json::Value]) -> bool {
    let s = serde_json::to_string(side_data_list)
        .unwrap_or_default()
        .to_ascii_lowercase();
    s.contains("hdr10+") || s.contains("2094-40")
}

fn frame_json_has_hdr10_plus(bytes: &[u8]) -> bool {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    val.get("frames")
        .and_then(|f| f.as_array())
        .is_some_and(|frames| {
            frames.iter().any(|frame| {
                frame
                    .get("side_data_list")
                    .and_then(|sd| sd.as_array())
                    .is_some_and(|list| side_data_has_hdr10_plus(list))
            })
        })
}

fn classify_video_bit_depth(stream: &FfprobeStream) -> Option<u8> {
    if let Some(bits) = stream
        .bits_per_raw_sample
        .as_deref()
        .and_then(|s| s.trim().parse::<u8>().ok())
        && (8..=16).contains(&bits)
    {
        return Some(bits);
    }
    let pix = stream.pix_fmt.as_deref()?.to_ascii_lowercase();
    if pix.contains("16le") || pix.contains("16be") || pix.contains("p16") {
        Some(16)
    } else if pix.contains("12le") || pix.contains("12be") || pix.contains("p12") {
        Some(12)
    } else if pix.contains("10le") || pix.contains("10be") || pix.contains("p10") {
        Some(10)
    } else if !pix.is_empty() {
        Some(8)
    } else {
        None
    }
}

fn score_audio_stream(stream: &FfprobeStream, codec: Option<&str>) -> i32 {
    let mut score = 0i32;

    let disp = stream.disposition.as_ref();
    let is_comment_disp = disp.and_then(|d| d.comment) == Some(1)
        || disp.and_then(|d| d.visual_impaired) == Some(1)
        || disp.and_then(|d| d.descriptions) == Some(1);
    let title_lower = get_tag_ci(stream.tags.as_ref(), &["title"])
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_comment_title = title_lower.contains("commentary")
        || title_lower.contains("audio description")
        || title_lower.contains("descriptive");

    if is_comment_disp || is_comment_title {
        score -= 500;
    }

    if stream
        .disposition
        .as_ref()
        .and_then(|d| d.default)
        == Some(1)
        && !(is_comment_disp || is_comment_title)
    {
        score += 40;
    }

    score += match codec.unwrap_or("") {
        "TrueHD Atmos" => 100,
        "DTS-X" => 95,
        "TrueHD" | "DTS-HD MA" => 85,
        "DDP Atmos" => 80,
        "DTS-HD HRA" | "FLAC" | "PCM" => 70,
        "DDP" | "DTS" => 55,
        "AC3" => 40,
        "AAC" | "Opus" => 30,
        _ => 10,
    };

    score += (stream.channels.unwrap_or(0).min(12) as i32) * 5;
    score
}

fn classify_resolution(width: Option<u32>, height: Option<u32>) -> Option<String> {
    let w = width.unwrap_or(0);
    let h = height.unwrap_or(0);
    if w >= 3200 || h >= 1800 {
        Some("2160p".to_string())
    } else if w >= 1600 || h >= 900 {
        Some("1080p".to_string())
    } else if w >= 1100 || h >= 640 {
        Some("720p".to_string())
    } else if w > 0 || h > 0 {
        Some("480p".to_string())
    } else {
        None
    }
}

fn classify_video_codec(codec: Option<&str>) -> Option<String> {
    match codec?.to_ascii_lowercase().as_str() {
        "hevc" | "h265" => Some("HEVC".to_string()),
        "h264" | "avc" => Some("H.264".to_string()),
        "av1" => Some("AV1".to_string()),
        "vp9" => Some("VP9".to_string()),
        "mpeg2video" => Some("MPEG2".to_string()),
        "vc1" => Some("VC-1".to_string()),
        other => Some(other.to_ascii_uppercase()),
    }
}

fn extract_dovi_info(side_data_list: &[serde_json::Value]) -> (bool, Option<u64>, Option<u64>) {
    let mut has_dv = false;
    let mut profile = None;
    let mut compat_id = None;
    for item in side_data_list {
        let sd_type = item
            .get("side_data_type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if sd_type.contains("dovi") || sd_type.contains("dolby vision") {
            has_dv = true;
            if let Some(p) = item.get("dv_profile").and_then(|v| v.as_u64()) {
                profile = Some(p);
            }
            if let Some(c) = item
                .get("dv_bl_signal_compatibility_id")
                .and_then(|v| v.as_u64())
            {
                compat_id = Some(c);
            }
        }
    }
    if !has_dv {
        let side_data_str = serde_json::to_string(side_data_list)
            .unwrap_or_default()
            .to_ascii_lowercase();
        has_dv = side_data_str.contains("dovi") || side_data_str.contains("dolby vision");
    }
    (has_dv, profile, compat_id)
}

fn classify_hdr(stream: &FfprobeStream, secondary_video_streams: &[&FfprobeStream]) -> Option<String> {
    let (mut has_dv, mut dv_profile, mut dv_compat_id) = extract_dovi_info(&stream.side_data_list);
    // Support dual-layer DV Profile 7 where the enhancement layer sits on a second HEVC stream.
    if !has_dv {
        for sec in secondary_video_streams {
            if matches!(sec.codec_name.as_deref(), Some("hevc" | "h265")) {
                let (sec_dv, sec_prof, sec_compat) = extract_dovi_info(&sec.side_data_list);
                if sec_dv {
                    has_dv = true;
                    dv_profile = sec_prof;
                    dv_compat_id = sec_compat;
                    break;
                }
            }
        }
    }

    let has_hdr10_plus = side_data_has_hdr10_plus(&stream.side_data_list);
    let is_pq = matches!(stream.color_transfer.as_deref(), Some("smpte2084"));
    let is_hlg = matches!(stream.color_transfer.as_deref(), Some("arib-std-b67"));
    let is_bt2020 = matches!(stream.color_primaries.as_deref(), Some("bt2020"));

    if has_dv {
        // DV Profile 5 (or compat_id 0) has NO HDR10 base layer even when color_transfer is PQ.
        if dv_profile == Some(5) || dv_compat_id == Some(0) {
            Some("DV".to_string())
        } else if has_hdr10_plus {
            Some("DV HDR10+".to_string())
        } else if matches!(dv_compat_id, Some(1 | 6)) || is_pq {
            Some("DV HDR10".to_string())
        } else {
            Some("DV".to_string())
        }
    } else if has_hdr10_plus {
        Some("HDR10+".to_string())
    } else if is_pq && is_bt2020 {
        Some("HDR10".to_string())
    } else if is_hlg {
        Some("HLG".to_string())
    } else {
        None
    }
}

fn classify_audio_codec(codec: Option<&str>, profile: Option<&str>) -> Option<String> {
    let c = codec?.to_ascii_lowercase();
    let p = profile.unwrap_or("").to_ascii_lowercase();
    match c.as_str() {
        "truehd" => {
            if p.contains("atmos") {
                Some("TrueHD Atmos".to_string())
            } else {
                Some("TrueHD".to_string())
            }
        }
        "eac3" => {
            if p.contains("atmos") || p.contains("joc") {
                Some("DDP Atmos".to_string())
            } else {
                Some("DDP".to_string())
            }
        }
        "ac3" => Some("AC3".to_string()),
        "dts" => {
            if p.contains("dts:x") || p.contains("dtsx") {
                Some("DTS-X".to_string())
            } else if p.contains("ma") {
                Some("DTS-HD MA".to_string())
            } else if p.contains("hra") {
                Some("DTS-HD HRA".to_string())
            } else {
                Some("DTS".to_string())
            }
        }
        "flac" => Some("FLAC".to_string()),
        "aac" => Some("AAC".to_string()),
        "opus" => Some("Opus".to_string()),
        c_str if c_str.starts_with("pcm_") => Some("PCM".to_string()),
        other => Some(other.to_ascii_uppercase()),
    }
}

fn classify_audio_channels(channels: Option<u32>, layout: Option<&str>) -> Option<String> {
    if let Some(l) = layout {
        let lower = l.to_ascii_lowercase();
        if lower.contains("7.1") {
            return Some("7.1".to_string());
        } else if lower.contains("7.0") {
            return Some("7.0".to_string());
        } else if lower.contains("6.1") {
            return Some("6.1".to_string());
        } else if lower.contains("6.0") || lower.contains("hexagonal") {
            return Some("6.0".to_string());
        } else if lower.contains("5.1") {
            return Some("5.1".to_string());
        } else if lower.contains("5.0") {
            return Some("5.0".to_string());
        } else if lower.contains("4.1") {
            return Some("4.1".to_string());
        } else if lower.contains("4.0") || lower.contains("quad") {
            return Some("4.0".to_string());
        } else if lower.contains("3.1") {
            return Some("3.1".to_string());
        } else if lower.contains("3.0") {
            return Some("3.0".to_string());
        } else if lower.contains("2.1") {
            return Some("2.1".to_string());
        } else if lower.contains("octagonal") {
            return Some("8.0".to_string());
        } else if lower.contains("stereo") || lower.contains("2.0") {
            return Some("2.0".to_string());
        } else if lower.contains("mono") || lower.contains("1.0") {
            return Some("1.0".to_string());
        }
    }
    match channels? {
        0 => None,
        8 => Some("7.1".to_string()),
        7 => Some("6.1".to_string()),
        6 => Some("5.1".to_string()),
        3 => Some("2.1".to_string()),
        2 => Some("2.0".to_string()),
        1 => Some("1.0".to_string()),
        n => Some(format!("{n}.0")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffprobe_4k_dv_atmos_payload() {
        let json = r#"{
            "format": { "duration": "9960.4" },
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "width": 3840,
                    "height": 1600,
                    "color_transfer": "smpte2084",
                    "color_primaries": "bt2020",
                    "side_data_list": [{ "side_data_type": "DOVI configuration record" }]
                },
                {
                    "codec_type": "audio",
                    "codec_name": "truehd",
                    "profile": "Dolby TrueHD + Dolby Atmos",
                    "channels": 8,
                    "channel_layout": "7.1"
                },
                {
                    "codec_type": "subtitle",
                    "tags": { "language": "eng" }
                }
            ]
        }"#;

        let info = parse_ffprobe_json(json.as_bytes()).expect("should parse");
        assert_eq!(info.resolution.as_deref(), Some("2160p"));
        assert_eq!(info.video_codec.as_deref(), Some("HEVC"));
        assert_eq!(info.hdr_format.as_deref(), Some("DV HDR10"));
        assert_eq!(info.audio_codec.as_deref(), Some("TrueHD Atmos"));
        assert_eq!(info.audio_channels.as_deref(), Some("7.1"));
        assert_eq!(info.runtime_secs, Some(9960));
        assert_eq!(info.subtitle_languages, vec!["eng"]);
    }

    #[test]
    fn prefers_best_non_commentary_audio_track_and_extracts_bit_depth() {
        let json = r#"{
            "format": { "duration": "7200.0" },
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "width": 1920,
                    "height": 1080,
                    "pix_fmt": "yuv420p10le"
                },
                {
                    "codec_type": "audio",
                    "codec_name": "ac3",
                    "channels": 2,
                    "channel_layout": "stereo",
                    "disposition": { "comment": 1 },
                    "tags": { "language": "eng", "title": "Director Commentary" }
                },
                {
                    "codec_type": "audio",
                    "codec_name": "truehd",
                    "profile": "Dolby TrueHD + Dolby Atmos",
                    "channels": 8,
                    "channel_layout": "7.1",
                    "disposition": { "default": 1 },
                    "tags": { "language": "eng" }
                },
                {
                    "codec_type": "audio",
                    "codec_name": "eac3",
                    "channels": 6,
                    "channel_layout": "5.1",
                    "tags": { "language": "jpn" }
                }
            ]
        }"#;

        let info = parse_ffprobe_json(json.as_bytes()).expect("should parse");
        assert_eq!(info.video_bit_depth, Some(10));
        assert_eq!(info.audio_codec.as_deref(), Some("TrueHD Atmos"));
        assert_eq!(info.audio_channels.as_deref(), Some("7.1"));
        assert_eq!(info.audio_languages, vec!["eng", "jpn"]);
    }

    #[test]
    fn ffprobe_args_enforce_file_protocol_and_never_start_with_flag_dash() {
        for tricky in [
            "-help.mkv",
            "-version.mkv",
            "--show-license.mkv",
            "a;b.mkv",
            "$(id).mkv",
            "'quotes'.mkv",
            "concat:evil.mkv",
            "http://169.254.169.254/a.mkv",
        ] {
            let p = Path::new("/media/movies").join(tricky);
            let args = build_ffprobe_args(&p);
            let wl_idx = args
                .iter()
                .position(|a| a == "-protocol_whitelist")
                .expect("must pass -protocol_whitelist");
            assert_eq!(args[wl_idx + 1], "file");
            let input_arg = args.last().unwrap().to_string_lossy();
            assert!(
                input_arg.starts_with("file:"),
                "input arg must start with file: prefix, got {input_arg}"
            );
            assert!(
                !input_arg.starts_with('-'),
                "input arg must never start with '-': {input_arg}"
            );
        }
    }

    #[tokio::test]
    async fn probe_file_handles_tricky_filenames_and_non_files_safely() {
        let dir = tempfile::TempDir::new().unwrap();
        let prober = MediaInfoProber::new(2);

        for name in [
            "-help.mkv",
            "-version.mkv",
            "a;b.mkv",
            "$(id).mkv",
            "'quotes'.mkv",
            "concat:evil.mkv",
        ] {
            let file_path = dir.path().join(name);
            std::fs::write(&file_path, b"not a real video file").unwrap();
            // Must never panic, hang, execute shell metacharacters, or parse flags as valid media.
            assert!(
                prober.probe_file(&file_path).await.is_none(),
                "dummy file '{name}' should safely return None"
            );
        }

        // Directories and broken symlinks must be rejected before spawning ffprobe.
        assert!(prober.probe_file(dir.path()).await.is_none());
        #[cfg(unix)]
        {
            let broken_link = dir.path().join("broken.mkv");
            std::os::unix::fs::symlink(dir.path().join("does-not-exist.mkv"), &broken_link)
                .unwrap();
            assert!(prober.probe_file(&broken_link).await.is_none());
            assert!(matches!(
                prober.probe_file_detailed(&broken_link).await,
                Err(ProbeError::Io(_))
            ));
        }
        assert!(matches!(
            prober.probe_file_detailed(dir.path()).await,
            Err(ProbeError::NotARegularFile)
        ));
    }

    #[test]
    fn classifies_dv_profiles_hdr10_plus_dual_layer_tags_und_and_channel_layouts() {
        // DV Profile 5 with smpte2084 has NO HDR10 base layer -> strictly "DV".
        let dv5 = r#"{
            "streams": [{
                "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160,
                "color_transfer": "smpte2084", "color_primaries": "bt2020",
                "side_data_list": [{
                    "side_data_type": "DOVI configuration record",
                    "dv_profile": 5, "dv_bl_signal_compatibility_id": 0
                }]
            }]
        }"#;
        assert_eq!(parse_ffprobe_json(dv5.as_bytes()).unwrap().hdr_format.as_deref(), Some("DV"));

        // DV Profile 8.1 without explicit color_transfer still detects DV HDR10 via compat_id 1.
        let dv81 = r#"{
            "streams": [{
                "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160,
                "side_data_list": [{
                    "side_data_type": "DOVI configuration record",
                    "dv_profile": 8, "dv_bl_signal_compatibility_id": 1
                }]
            }]
        }"#;
        assert_eq!(parse_ffprobe_json(dv81.as_bytes()).unwrap().hdr_format.as_deref(), Some("DV HDR10"));

        // Dual-layer DV Profile 7 where DOVI resides on secondary HEVC stream.
        let dv7 = r#"{
            "streams": [
                { "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160, "color_transfer": "smpte2084", "color_primaries": "bt2020" },
                { "codec_type": "video", "codec_name": "hevc", "width": 1920, "height": 1080, "side_data_list": [{ "side_data_type": "DOVI configuration record", "dv_profile": 7, "dv_bl_signal_compatibility_id": 6 }] }
            ]
        }"#;
        assert_eq!(parse_ffprobe_json(dv7.as_bytes()).unwrap().hdr_format.as_deref(), Some("DV HDR10"));

        // HDR Vivid (CUVA) must NOT be misclassified as HDR10+.
        let vivid = r#"{
            "streams": [{
                "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160,
                "color_transfer": "smpte2084", "color_primaries": "bt2020",
                "side_data_list": [{ "side_data_type": "HDR Dynamic Metadata CUVA" }]
            }]
        }"#;
        assert_eq!(parse_ffprobe_json(vivid.as_bytes()).unwrap().hdr_format.as_deref(), Some("HDR10"));

        // Frame-level SMPTE2094-40 upgrades HDR10 -> HDR10+.
        let frame_hdr10p = r#"{"frames":[{"side_data_list":[{"side_data_type":"HDR Dynamic Metadata SMPTE2094-40 (HDR10+)"}]}]}"#;
        assert!(frame_json_has_hdr10_plus(frame_hdr10p.as_bytes()));

        // Uppercase MKV tags, "und" filtering, and commentary detection via TITLE.
        let mkv_tags = r#"{
            "streams": [
                { "codec_type": "audio", "codec_name": "ac3", "channels": 2, "channel_layout": "stereo", "tags": { "LANGUAGE": "und", "TITLE": "Director Commentary" } },
                { "codec_type": "audio", "codec_name": "flac", "channels": 3, "channel_layout": "3.0", "tags": { "LANGUAGE-IETF": "jpn" } },
                { "codec_type": "subtitle", "tags": { "LANGUAGE": "und" } },
                { "codec_type": "subtitle", "tags": { "LANGUAGE": "ENG" } }
            ]
        }"#;
        let info = parse_ffprobe_json(mkv_tags.as_bytes()).unwrap();
        assert_eq!(info.audio_codec.as_deref(), Some("FLAC"));
        assert_eq!(info.audio_channels.as_deref(), Some("3.0"));
        assert_eq!(info.audio_languages, vec!["jpn"]);
        assert_eq!(info.subtitle_languages, vec!["eng"]);

        // Layout names without LFE and rare X.1 layouts stay accurate.
        assert_eq!(classify_audio_channels(Some(6), Some("6.0")).as_deref(), Some("6.0"));
        assert_eq!(classify_audio_channels(Some(6), Some("hexagonal")).as_deref(), Some("6.0"));
        assert_eq!(classify_audio_channels(Some(7), Some("7.0")).as_deref(), Some("7.0"));
        assert_eq!(classify_audio_channels(Some(4), Some("3.1")).as_deref(), Some("3.1"));
        assert_eq!(classify_audio_channels(Some(5), Some("4.1")).as_deref(), Some("4.1"));
        assert_eq!(classify_audio_channels(Some(8), Some("octagonal")).as_deref(), Some("8.0"));
    }
}

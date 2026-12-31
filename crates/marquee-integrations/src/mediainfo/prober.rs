//! Bounded `ffprobe` subprocess execution, concurrency limiting, and exit classification.
//!
//! Owns `MediaInfoProber`, `ffprobe_available`, and arg/process helpers. Does *not* own JSON
//! stream parsing (`mediainfo::parser`).
//! Invariants: `-protocol_whitelist file`, detached stdin/stderr, bounded stdout/timeout,
//! `kill_on_drop(true)` + bounded 2s reap, and signal-killed exits classified as transient `Io`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

use super::forced_extract::{
    detect_unflagged_forced_subtitle_candidates, select_sparse_forced_by_cue_counts,
};
use super::parser::{frame_json_has_hdr10_plus, parse_ffprobe_json};
use super::{ProbeError, ProbedMediaInfo, ProbedSubtitleStream};

const DEFAULT_MAX_CONCURRENT_FFPROBE: usize = 4;
const MAX_FFPROBE_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_FFPROBE_FRAME_STDOUT_BYTES: usize = 1024 * 1024;
const MAX_FFMPEG_SRT_STDOUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_CONTENT_VERIFY_STREAMS_PER_LANG: usize = 4;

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

pub(super) fn format_ffprobe_file_arg(canonical: &Path) -> OsString {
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
    input_arg
}

pub(super) fn build_ffprobe_args(canonical: &Path) -> Vec<OsString> {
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
        format_ffprobe_file_arg(canonical),
    ]
}

fn build_ffprobe_frame_hdr_args(canonical: &Path) -> Vec<OsString> {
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
        format_ffprobe_file_arg(canonical),
    ]
}

/// Classifies a non-zero `ffprobe` exit status. Signal terminations (`code() == None`, e.g.,
/// OOM `SIGKILL` or graceful shutdown `SIGTERM`) are transient `Io` errors, never corrupt media.
pub(super) fn classify_ffprobe_exit_status(status: std::process::ExitStatus) -> ProbeError {
    match status.code() {
        Some(code) => ProbeError::CorruptOrUnplayable {
            exit_code: Some(code),
            reason: format!("ffprobe exited with status {code}"),
        },
        None => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                let sig = status.signal();
                ProbeError::Io(format!("ffprobe terminated by signal {sig:?}"))
            }
            #[cfg(not(unix))]
            {
                ProbeError::Io("ffprobe terminated abnormally without exit code".to_string())
            }
        }
    }
}

/// Sends `SIGKILL` without blocking indefinitely so a child stuck in kernel `D` state
/// on a stale NFS/SMB mount can never permanently deadlock the `MediaInfoProber` semaphore.
async fn terminate_child_bounded(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

async fn run_command_bounded(
    program: &str,
    canonical: &Path,
    args: &[OsString],
    timeout: Duration,
    max_bytes: usize,
) -> Result<(std::process::ExitStatus, Vec<u8>), ProbeError> {
    let mut cmd = Command::new(program);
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
            tracing::warn!(program, path = %canonical.display(), error = %err, "media subprocess spawn failed");
            return Err(ProbeError::Io(err.to_string()));
        }
    };

    let Some(stdout) = child.stdout.take() else {
        terminate_child_bounded(&mut child).await;
        return Err(ProbeError::Io(format!("{program} stdout pipe missing")));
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
                tracing::warn!(program, path = %canonical.display(), max_bytes, "media subprocess stdout exceeded limit");
                Err(ProbeError::OutputTooLarge)
            } else {
                tracing::warn!(program, path = %canonical.display(), error = %err, "media subprocess read failed");
                Err(ProbeError::Io(err.to_string()))
            }
        }
        Err(_) => {
            terminate_child_bounded(&mut child).await;
            tracing::warn!(program, path = %canonical.display(), timeout_secs = timeout.as_secs(), "media subprocess timed out");
            Err(ProbeError::Timeout)
        }
    }
}

async fn run_ffprobe_bounded(
    canonical: &Path,
    args: &[OsString],
    timeout: Duration,
    max_bytes: usize,
) -> Result<(std::process::ExitStatus, Vec<u8>), ProbeError> {
    run_command_bounded("ffprobe", canonical, args, timeout, max_bytes).await
}

pub(super) fn build_ffmpeg_extract_srt_args(canonical: &Path, subtitle_index: i32) -> Vec<OsString> {
    vec![
        OsString::from("-v"),
        OsString::from("quiet"),
        OsString::from("-nostdin"),
        OsString::from("-protocol_whitelist"),
        OsString::from("file"),
        OsString::from("-i"),
        format_ffprobe_file_arg(canonical),
        OsString::from("-map"),
        OsString::from(format!("0:s:{subtitle_index}")),
        OsString::from("-c:s"),
        OsString::from("srt"),
        OsString::from("-f"),
        OsString::from("srt"),
        OsString::from("pipe:1"),
    ]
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

    pub(crate) async fn acquire_permit(
        &self,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, ProbeError> {
        self.semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ProbeError::Io("ffprobe semaphore closed".to_string()))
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
            return Err(classify_ffprobe_exit_status(status));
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

    /// Extracts an embedded subtitle stream (`0:s:<subtitle_index>`) as bounded SRT text via
    /// `ffmpeg` with `-protocol_whitelist file`, 4 MiB stdout cap, and 15s timeout.
    pub async fn extract_embedded_subtitle_stream_srt(
        &self,
        path: &Path,
        subtitle_index: i32,
    ) -> Result<String, ProbeError> {
        if subtitle_index < 0 {
            return Err(ProbeError::Io("subtitle_index must be non-negative".to_string()));
        }
        let canonical = tokio::fs::canonicalize(path)
            .await
            .map_err(|e| ProbeError::Io(e.to_string()))?;
        let meta = tokio::fs::metadata(&canonical)
            .await
            .map_err(|e| ProbeError::Io(e.to_string()))?;
        if !meta.is_file() {
            return Err(ProbeError::NotARegularFile);
        }

        let args = build_ffmpeg_extract_srt_args(&canonical, subtitle_index);
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| ProbeError::Io("ffprobe semaphore closed".to_string()))?;

        let (status, stdout_bytes) = run_command_bounded(
            "ffmpeg",
            &canonical,
            &args,
            Duration::from_secs(15),
            MAX_FFMPEG_SRT_STDOUT_BYTES,
        )
        .await?;

        if !status.success() {
            return Err(classify_ffprobe_exit_status(status));
        }

        Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
    }

    /// Detects and extracts unflagged sparse forced subtitle tracks from `streams`.
    ///
    /// Confirmed MKV-density candidates extract directly; tagless multi-track language groups
    /// inspect up to 4 text streams via bounded `ffmpeg` cue-count comparison.
    pub async fn extract_unflagged_forced_subtitles(
        &self,
        path: &Path,
        streams: &[ProbedSubtitleStream],
    ) -> Result<Vec<(ProbedSubtitleStream, String)>, ProbeError> {
        let candidates = detect_unflagged_forced_subtitle_candidates(streams);
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let stream_by_index: BTreeMap<i32, &ProbedSubtitleStream> =
            streams.iter().map(|s| (s.stream_index, s)).collect();
        let mut extracted = Vec::new();
        let mut verify_groups: BTreeMap<String, Vec<ProbedSubtitleStream>> = BTreeMap::new();

        for cand in candidates {
            let Some(&stream) = stream_by_index.get(&cand.stream_index) else {
                continue;
            };
            if cand.needs_content_verify {
                let entry = verify_groups.entry(cand.language).or_default();
                if entry.len() < MAX_CONTENT_VERIFY_STREAMS_PER_LANG {
                    entry.push(stream.clone());
                }
            } else {
                let srt = self
                    .extract_embedded_subtitle_stream_srt(path, stream.subtitle_index)
                    .await?;
                if !srt.trim().is_empty() {
                    extracted.push((stream.clone(), srt));
                }
            }
        }

        for (_lang, group) in verify_groups {
            if group.len() < 2 {
                continue;
            }
            let mut pairs = Vec::with_capacity(group.len());
            for stream in group {
                match self
                    .extract_embedded_subtitle_stream_srt(path, stream.subtitle_index)
                    .await
                {
                    Ok(srt) => pairs.push((stream, srt)),
                    Err(ProbeError::NotInstalled) => return Err(ProbeError::NotInstalled),
                    Err(err) => {
                        tracing::debug!(
                            path = %path.display(),
                            subtitle_index = stream.subtitle_index,
                            error = %err,
                            "skipping subtitle stream during unflagged forced cue check"
                        );
                    }
                }
            }
            if let Some((winner, srt, _ratio)) = select_sparse_forced_by_cue_counts(&pairs) {
                extracted.push((winner, srt));
            }
        }

        Ok(extracted)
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

/// Check if `ffmpeg` is available on the system PATH.
pub async fn ffmpeg_available() -> bool {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let res = tokio::time::timeout(Duration::from_secs(3), cmd.status()).await;
    matches!(res, Ok(Ok(status)) if status.success())
}

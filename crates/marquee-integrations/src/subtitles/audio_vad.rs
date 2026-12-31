//! Bounded `ffmpeg silencedetect` audio speech-activity span extractor for subtitle alignment.
//!
//! Owns [`parse_silencedetect_to_speech_spans`] and [`extract_audio_speech_spans`].
//! Does *not* perform DP alignment (`marquee_domain::subtitles::align`) or C `webrtc-vad` FFI.
//! Invariants: `-protocol_whitelist file`, detached stdin/stdout, 4 MiB stderr cap, 30s timeout,
//! `kill_on_drop(true)`, and cooperative `CancellationToken` abort.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use marquee_domain::subtitles::TimeSpan;

use crate::mediainfo::{MediaInfoProber, ProbeError};

const MAX_SILENCEDETECT_STDERR_BYTES: usize = 4 * 1024 * 1024;
const SILENCEDETECT_TIMEOUT: Duration = Duration::from_secs(30);

fn parse_marker_secs(line: &str, marker: &str) -> Option<f64> {
    let idx = line.find(marker)?;
    let rest = line[idx + marker.len()..].trim_start();
    let num_token = rest
        .split(|c: char| c.is_whitespace() || c == '|')
        .next()?;
    let val = num_token.parse::<f64>().ok()?;
    (val.is_finite() && val >= 0.0).then_some(val)
}

/// Converts `ffmpeg -af silencedetect` stderr log lines into sorted non-overlapping speech
/// [`TimeSpan`] intervals in milliseconds.
pub fn parse_silencedetect_to_speech_spans(
    stderr: &str,
    total_duration_ms: Option<i64>,
) -> Vec<TimeSpan> {
    let mut silences: Vec<TimeSpan> = Vec::new();
    let mut open_silence_start_ms: Option<i64> = None;

    for line in stderr.lines() {
        if let Some(secs) = parse_marker_secs(line, "silence_start:") {
            open_silence_start_ms = Some((secs * 1000.0).round() as i64);
        } else if let Some(secs) = parse_marker_secs(line, "silence_end:") {
            let end_ms = (secs * 1000.0).round() as i64;
            let start_ms = open_silence_start_ms.take().unwrap_or(0);
            if end_ms > start_ms {
                silences.push(TimeSpan { start_ms, end_ms });
            }
        }
    }
    if let Some(start_ms) = open_silence_start_ms
        && let Some(total) = total_duration_ms
        && total > start_ms
    {
        silences.push(TimeSpan {
            start_ms,
            end_ms: total,
        });
    }

    let mut speech: Vec<TimeSpan> = Vec::new();
    let mut cursor_ms = 0i64;
    for s in silences {
        if s.start_ms > cursor_ms {
            speech.push(TimeSpan {
                start_ms: cursor_ms,
                end_ms: s.start_ms,
            });
        }
        cursor_ms = cursor_ms.max(s.end_ms);
    }
    if let Some(total) = total_duration_ms
        && total > cursor_ms
    {
        speech.push(TimeSpan {
            start_ms: cursor_ms,
            end_ms: total,
        });
    }
    speech
}

/// Runs bounded `ffmpeg -af silencedetect=noise=-35dB:d=0.35 -f null -` on `audio_index` and
/// returns detected speech-activity spans for timing alignment.
pub async fn extract_audio_speech_spans(
    prober: &MediaInfoProber,
    media_path: &Path,
    audio_index: i32,
    total_duration_ms: Option<i64>,
    cancel: &CancellationToken,
) -> Result<Vec<TimeSpan>, ProbeError> {
    if audio_index < 0 {
        return Err(ProbeError::Io("audio_index must be non-negative".to_string()));
    }
    let canonical = tokio::fs::canonicalize(media_path)
        .await
        .map_err(|e| ProbeError::Io(e.to_string()))?;
    let meta = tokio::fs::metadata(&canonical)
        .await
        .map_err(|e| ProbeError::Io(e.to_string()))?;
    if !meta.is_file() {
        return Err(ProbeError::NotARegularFile);
    }

    let _permit = prober.acquire_permit().await?;

    let mut input_arg = std::ffi::OsString::from("file:");
    input_arg.push(canonical.as_os_str());

    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "info", "-nostdin", "-protocol_whitelist", "file", "-i"])
        .arg(input_arg)
        .args([
            "-map",
            &format!("0:a:{audio_index}"),
            "-vn",
            "-sn",
            "-dn",
            "-af",
            "silencedetect=noise=-35dB:d=0.35",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ProbeError::NotInstalled);
        }
        Err(err) => return Err(ProbeError::Io(err.to_string())),
    };
    let Some(stderr) = child.stderr.take() else {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        return Err(ProbeError::Io("ffmpeg stderr pipe missing".to_string()));
    };

    let read_fut = async {
        let mut limited = stderr.take((MAX_SILENCEDETECT_STDERR_BYTES + 1) as u64);
        let mut buf = Vec::new();
        limited.read_to_end(&mut buf).await?;
        if buf.len() > MAX_SILENCEDETECT_STDERR_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "__marquee_stderr_limit__",
            ));
        }
        let status = child.wait().await?;
        Ok::<_, std::io::Error>((status, buf))
    };

    let res = tokio::select! {
        _ = cancel.cancelled() => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            return Err(ProbeError::Io("ffmpeg silencedetect cancelled".to_string()));
        }
        r = tokio::time::timeout(SILENCEDETECT_TIMEOUT, read_fut) => r,
    };

    let (status, bytes) = match res {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            if err.kind() == std::io::ErrorKind::InvalidData
                && err.to_string() == "__marquee_stderr_limit__"
            {
                return Err(ProbeError::OutputTooLarge);
            }
            return Err(ProbeError::Io(err.to_string()));
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            return Err(ProbeError::Timeout);
        }
    };
    if !status.success() {
        return Err(ProbeError::Io(format!(
            "ffmpeg silencedetect exited with {:?}",
            status.code()
        )));
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok(parse_silencedetect_to_speech_spans(&text, total_duration_ms))
}

//! Confined application log listing, tailing, level filtering, and redacted log downloads.
//!
//! Owns `LogFileView`, `LogTailView`, and `SystemService` log methods (`list_log_files`,
//! `tail_logs`, `read_log_file_redacted`). Does *not* own tracing subscriber setup (`marquee-server`)
//! or backup archive reading (`system::backups`).
//! Invariants: all file access is confined to `log_dir` via `cap-std` + `O_NOFOLLOW | O_NONBLOCK`,
//! skips compressed archives, executes on `spawn_blocking`, and scrubs secrets via `redact_secrets_in_text`.

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use marquee_integrations::http::redact_secrets_in_text;

use crate::error::CoreError;

use super::{
    SystemService, open_confined_dir, open_confined_regular_file, validate_safe_filename,
};

const MAX_LOG_LINES: usize = 2000;
const MAX_LOG_TAIL_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LOG_DOWNLOAD_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogFileView {
    pub filename: String,
    pub size_bytes: u64,
    pub modified_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogTailView {
    pub filename: Option<String>,
    pub lines: Vec<String>,
    pub total_matched: usize,
}

#[derive(Deserialize)]
struct JsonLogLevel<'a> {
    level: Option<&'a str>,
}

fn is_compressed_archive(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".gz")
        || lower.ends_with(".zst")
        || lower.ends_with(".xz")
        || lower.ends_with(".bz2")
        || lower.ends_with(".zip")
        || lower.ends_with(".tar")
}

/// Drops a partial leading line at the byte level before UTF-8 conversion so mid-character
/// seeks never produce a leading `\u{FFFD}` replacement character.
fn drop_partial_leading_line(buf: &[u8]) -> &[u8] {
    match buf.iter().position(|&b| b == b'\n') {
        Some(nl) => &buf[nl + 1..],
        None => buf,
    }
}

impl SystemService {
    pub async fn list_log_files(&self) -> Result<Vec<LogFileView>, CoreError> {
        let dir = self.log_dir.clone();
        tokio::task::spawn_blocking(move || {
            let cap_dir = match open_confined_dir(&dir, "Log") {
                Ok(d) => d,
                Err(CoreError::NotFound(_)) => return Ok::<Vec<LogFileView>, CoreError>(Vec::new()),
                Err(err) => return Err(err),
            };
            let mut out = Vec::new();
            for entry in cap_dir
                .entries()
                .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed reading log dir: {e}")))?
                .flatten()
            {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_file() || ft.is_symlink() {
                    continue;
                }
                let fname_os = entry.file_name();
                let Some(fname) = fname_os.to_str() else {
                    continue;
                };
                if fname.starts_with('.') || is_compressed_archive(fname) {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    let modified_at = meta
                        .modified()
                        .ok()
                        .map(|t| DateTime::<Utc>::from(t.into_std()))
                        .unwrap_or_else(Utc::now);
                    out.push(LogFileView {
                        filename: fname.to_string(),
                        size_bytes: meta.len(),
                        modified_at,
                    });
                }
            }
            out.sort_by(|a, b| {
                b.modified_at
                    .cmp(&a.modified_at)
                    .then_with(|| b.filename.cmp(&a.filename))
            });
            Ok(out)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("list_log_files join failed: {e}")))?
    }

    pub async fn tail_logs(
        &self,
        filename: Option<&str>,
        max_lines: usize,
        level_filter: Option<&str>,
    ) -> Result<LogTailView, CoreError> {
        let limit = max_lines.clamp(1, MAX_LOG_LINES);
        let chosen = match filename.map(str::trim).filter(|s| !s.is_empty()) {
            Some(f) => Some(validate_safe_filename(f)?),
            None => self.list_log_files().await?.into_iter().next().map(|f| f.filename),
        };
        let Some(fname) = chosen else {
            return Ok(LogTailView {
                filename: None,
                lines: Vec::new(),
                total_matched: 0,
            });
        };
        let dir = self.log_dir.clone();
        let level_upper = level_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_uppercase);
        let fname_clone = fname.clone();

        tokio::task::spawn_blocking(move || {
            let mut file = open_confined_regular_file(&dir, &fname_clone, "Log file")?;
            let file_len = file
                .metadata()
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed stating log '{fname_clone}': {e}"))
                })?
                .len();
            let truncated = file_len > MAX_LOG_TAIL_BYTES;
            if truncated {
                let start = file_len.saturating_sub(MAX_LOG_TAIL_BYTES);
                file.seek(SeekFrom::Start(start)).map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!(
                        "Failed seeking log '{fname_clone}': {e}"
                    ))
                })?;
            }
            let mut buf = Vec::new();
            file.take(MAX_LOG_TAIL_BYTES)
                .read_to_end(&mut buf)
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed reading log '{fname_clone}': {e}"))
                })?;
            let slice = if truncated {
                drop_partial_leading_line(&buf)
            } else {
                &buf
            };
            let raw = String::from_utf8_lossy(slice);
            let mut ring: VecDeque<&str> = VecDeque::with_capacity(limit);
            let mut total_matched = 0usize;
            for line in raw.lines() {
                if let Some(ref lvl) = level_upper
                    && !line_matches_log_level(line, lvl)
                {
                    continue;
                }
                total_matched += 1;
                if ring.len() == limit {
                    ring.pop_front();
                }
                ring.push_back(line);
            }
            let lines: Vec<String> = ring.into_iter().map(redact_secrets_in_text).collect();
            Ok(LogTailView {
                filename: Some(fname_clone),
                lines,
                total_matched,
            })
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("tail_logs join failed: {e}")))?
    }

    /// Reads a confined log file (tail-truncated to the last `MAX_LOG_DOWNLOAD_BYTES` if larger)
    /// and redacts embedded URL and auth-header secrets line-by-line before returning UTF-8 bytes.
    pub async fn read_log_file_redacted(&self, filename: &str) -> Result<Vec<u8>, CoreError> {
        let safe = validate_safe_filename(filename)?;
        let dir = self.log_dir.clone();
        tokio::task::spawn_blocking(move || {
            let mut f = open_confined_regular_file(&dir, &safe, "Log file")?;
            let meta = f.metadata().map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed stating log file '{safe}': {e}"))
            })?;
            let (raw, truncated) = read_tail_capped(&mut f, meta.len(), MAX_LOG_DOWNLOAD_BYTES)
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed reading log file '{safe}': {e}"))
                })?;
            let slice = if truncated {
                drop_partial_leading_line(&raw)
            } else {
                &raw
            };
            let mut out = Vec::with_capacity(slice.len() + 64);
            if truncated {
                let header = format!(
                    "# [Truncated: showing last {} MiB of {safe}]\n",
                    MAX_LOG_DOWNLOAD_BYTES / (1024 * 1024)
                );
                out.extend_from_slice(header.as_bytes());
            }
            for chunk in slice.split_inclusive(|&b| b == b'\n') {
                let (line_bytes, has_nl) = match chunk.strip_suffix(b"\n") {
                    Some(l) => (l, true),
                    None => (chunk, false),
                };
                let text = String::from_utf8_lossy(line_bytes);
                let redacted = redact_secrets_in_text(&text);
                out.extend_from_slice(redacted.as_bytes());
                if has_nl {
                    out.push(b'\n');
                }
            }
            Ok(out)
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("read_log_file_redacted join failed: {e}"))
        })?
    }
}

/// Reads at most the final `max_bytes` of `f`, handling files that grow concurrently during read
/// by sliding to the tail rather than keeping the head.
fn read_tail_capped(f: &mut std::fs::File, initial_len: u64, max_bytes: u64) -> std::io::Result<(Vec<u8>, bool)> {
    if initial_len > max_bytes {
        let start = initial_len.saturating_sub(max_bytes);
        f.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::with_capacity(max_bytes as usize);
        f.take(max_bytes).read_to_end(&mut buf)?;
        return Ok((buf, true));
    }

    let mut ring = VecDeque::with_capacity(initial_len.min(max_bytes) as usize);
    let mut chunk = [0u8; 32 * 1024];
    let mut truncated = false;
    loop {
        let n = f.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let max_len = max_bytes as usize;
        if n >= max_len {
            ring.clear();
            ring.extend(&chunk[n - max_len..n]);
            truncated = true;
        } else {
            let overflow = (ring.len() + n).saturating_sub(max_len);
            if overflow > 0 {
                ring.drain(..overflow);
                truncated = true;
            }
            ring.extend(&chunk[..n]);
        }
    }
    Ok((ring.into_iter().collect(), truncated))
}

/// Matches a log line against an uppercase level filter (`TRACE`, `DEBUG`, `INFO`, `WARN`, `ERROR`).
/// Supports plain `tracing-subscriber` lines (`2026-...Z  WARN target: ...`),
/// JSON lines (`{"level":"WARN",...}`), and simple prefixed lines (`[WARN] ...` / `WARN ...`).
fn line_matches_log_level(line: &str, level_upper: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('{') {
        if let Ok(parsed) = serde_json::from_str::<JsonLogLevel<'_>>(trimmed)
            && let Some(lvl) = parsed.level
        {
            return lvl.eq_ignore_ascii_case(level_upper);
        }
        return false;
    }
    let mut parts = trimmed.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    let looks_like_timestamp = first.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && (first.contains('-') || first.contains(':'));
    if looks_like_timestamp {
        return parts
            .next()
            .map(|tok| tok.trim_matches(|c| matches!(c, '[' | ']' | ':')))
            .is_some_and(|tok| tok.eq_ignore_ascii_case(level_upper));
    }
    first
        .trim_matches(|c| matches!(c, '[' | ']' | ':'))
        .eq_ignore_ascii_case(level_upper)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_matches_log_level_handles_plain_and_json_without_substring_false_positives() {
        let info_with_error_word =
            "2026-12-11T21:55:34.365Z  INFO marquee_server::router: path=/api/v1/logs/tail error_count=0";
        let error_line =
            "2026-12-11T21:55:34.365Z ERROR marquee_server::error: internal server error";
        let info_mediainfo =
            "2026-12-11T21:55:34.365Z  WARN marquee_core::system: MediaInfoCheck warning";
        let json_warn = r#"{"timestamp":"2026-12-11T21:55:34Z","level":"WARN","fields":{"message":"error retrying"}}"#;
        let prefixed = "[TRACE] verbose diagnostic";

        assert!(line_matches_log_level(info_with_error_word, "INFO"));
        assert!(!line_matches_log_level(info_with_error_word, "ERROR"));
        assert!(line_matches_log_level(error_line, "ERROR"));
        assert!(!line_matches_log_level(info_mediainfo, "INFO"));
        assert!(line_matches_log_level(info_mediainfo, "WARN"));
        assert!(line_matches_log_level(json_warn, "WARN"));
        assert!(!line_matches_log_level(json_warn, "ERROR"));
        assert!(line_matches_log_level(prefixed, "TRACE"));
    }

    #[test]
    fn drop_partial_leading_line_avoids_mid_utf8_replacement_char() {
        let raw = [0x80, 0x81, b'x', b'\n', b'o', b'k'];
        let sliced = drop_partial_leading_line(&raw);
        assert_eq!(String::from_utf8_lossy(sliced), "ok");
    }

    #[test]
    fn read_tail_capped_keeps_final_bytes_when_file_grows() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"head-line\nmiddle-line\ntail-line\n").unwrap();
        let mut f = std::fs::File::open(tmp.path()).unwrap();
        let (raw, truncated) = read_tail_capped(&mut f, 0, 16).unwrap();
        assert!(truncated);
        assert_eq!(raw, b"-line\ntail-line\n");
    }

    #[test]
    fn validate_safe_filename_blocks_traversal_and_hidden_files() {
        assert_eq!(validate_safe_filename("marquee.log").unwrap(), "marquee.log");
        assert!(validate_safe_filename("../secret.key").is_err());
        assert!(validate_safe_filename(".hidden").is_err());
        assert!(validate_safe_filename("a/b.log").is_err());
        assert!(validate_safe_filename("bad\nname.log").is_err());
    }
}

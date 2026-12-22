//! Confined application log listing, tailing, level filtering, and redacted log downloads.
//!
//! Owns `LogFileView`, `LogTailView`, and `SystemService` log methods (`list_log_files`,
//! `tail_logs`, `read_log_file_redacted`). Does *not* own tracing subscriber setup (`marquee-server`)
//! or backup archive reading (`system::backups`).
//! Invariants: all file access is confined to `log_dir` (rejecting symlinks/traversal), bounded in
//! size, executed on `spawn_blocking`, and scrubbed via `redact_secrets_in_text`.

use std::io::{Read, Seek, SeekFrom};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use marquee_integrations::http::redact_secrets_in_text;

use crate::error::CoreError;

use super::{
    SystemService, open_confined_regular_file, validate_safe_filename,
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

impl SystemService {
    pub async fn list_log_files(&self) -> Result<Vec<LogFileView>, CoreError> {
        let dir = self.log_dir.clone();
        tokio::task::spawn_blocking(move || {
            if !dir.exists() {
                return Ok::<Vec<LogFileView>, CoreError>(Vec::new());
            }
            let mut out = Vec::new();
            for entry in std::fs::read_dir(&dir)
                .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed reading log dir: {e}")))?
                .flatten()
            {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_file() || ft.is_symlink() {
                    continue;
                }
                let path = entry.path();
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if fname.starts_with('.') {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    let modified_at = meta
                        .modified()
                        .ok()
                        .map(DateTime::<Utc>::from)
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
            use std::io::{Read, Seek, SeekFrom};

            let mut file = open_confined_regular_file(&dir, &fname_clone, "Log file")?;
            let file_len = file
                .metadata()
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed stating log '{fname_clone}': {e}"))
                })?
                .len();
            let truncated = file_len > MAX_LOG_TAIL_BYTES;
            if truncated {
                file.seek(SeekFrom::End(-(MAX_LOG_TAIL_BYTES as i64)))
                    .map_err(|e| {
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
            let raw = String::from_utf8_lossy(&buf);
            // If we seeked mid-line into a large file, drop the first partial line.
            let content = if truncated {
                raw.split_once('\n').map(|(_, rest)| rest).unwrap_or(&raw)
            } else {
                &raw
            };
            let matched: Vec<String> = content
                .lines()
                .filter(|line| {
                    if let Some(ref lvl) = level_upper {
                        line_matches_log_level(line, lvl)
                    } else {
                        true
                    }
                })
                .map(redact_secrets_in_text)
                .collect();
            let total_matched = matched.len();
            let start = total_matched.saturating_sub(limit);
            Ok(LogTailView {
                filename: Some(fname_clone),
                lines: matched[start..].to_vec(),
                total_matched,
            })
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("tail_logs join failed: {e}")))?
    }

    /// Reads a confined log file (tail-truncated to the last `MAX_LOG_DOWNLOAD_BYTES` if larger)
    /// and redacts embedded URL and auth-header secrets before returning plain-text bytes.
    pub async fn read_log_file_redacted(&self, filename: &str) -> Result<Vec<u8>, CoreError> {
        let safe = validate_safe_filename(filename)?;
        let dir = self.log_dir.clone();
        tokio::task::spawn_blocking(move || {
            let mut f = open_confined_regular_file(&dir, &safe, "Log file")?;
            let meta = f.metadata().map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed stating log file '{safe}': {e}"))
            })?;
            let (raw, truncated) = if meta.len() > MAX_LOG_DOWNLOAD_BYTES {
                let start = meta.len().saturating_sub(MAX_LOG_DOWNLOAD_BYTES);
                f.seek(SeekFrom::Start(start)).map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed seeking log file '{safe}': {e}"))
                })?;
                let mut buf = Vec::with_capacity(MAX_LOG_DOWNLOAD_BYTES as usize);
                f.take(MAX_LOG_DOWNLOAD_BYTES)
                    .read_to_end(&mut buf)
                    .map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed reading tail of log file '{safe}': {e}"
                        ))
                    })?;
                if let Some(nl) = buf.iter().position(|&b| b == b'\n') {
                    buf.drain(..=nl);
                }
                (buf, true)
            } else {
                let mut buf = Vec::with_capacity(meta.len().min(MAX_LOG_DOWNLOAD_BYTES) as usize);
                f.take(MAX_LOG_DOWNLOAD_BYTES.saturating_add(1))
                    .read_to_end(&mut buf)
                    .map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed reading log file '{safe}': {e}"
                        ))
                    })?;
                let was_truncated = buf.len() as u64 > MAX_LOG_DOWNLOAD_BYTES;
                if was_truncated {
                    buf.truncate(MAX_LOG_DOWNLOAD_BYTES as usize);
                }
                (buf, was_truncated)
            };
            let text = String::from_utf8_lossy(&raw);
            let mut out = String::with_capacity(text.len() + 64);
            if truncated {
                out.push_str(&format!(
                    "# [Truncated: showing last {} MiB of {safe}]\n",
                    MAX_LOG_DOWNLOAD_BYTES / (1024 * 1024)
                ));
            }
            for (idx, line) in text.lines().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                out.push_str(&redact_secrets_in_text(line));
            }
            if text.ends_with('\n') {
                out.push('\n');
            }
            Ok(out.into_bytes())
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("read_log_file_redacted join failed: {e}"))
        })?
    }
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
        if let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && let Some(lvl) = val.get("level").and_then(Value::as_str)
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
    fn validate_safe_filename_blocks_traversal_and_hidden_files() {
        assert_eq!(validate_safe_filename("marquee.log").unwrap(), "marquee.log");
        assert!(validate_safe_filename("../secret.key").is_err());
        assert!(validate_safe_filename(".hidden").is_err());
        assert!(validate_safe_filename("a/b.log").is_err());
        assert!(validate_safe_filename("bad\nname.log").is_err());
    }
}

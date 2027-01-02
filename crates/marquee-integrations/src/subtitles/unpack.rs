//! Bounded pure-Rust subtitle payload unpacker (`.zip` via `zip`, `.xz` via `lzma-rust2`).
//!
//! Enforces strict compressed/uncompressed byte ceilings and entry-count limits to prevent
//! zip-bombs. Rejects `.rar` and `.7z` cleanly with [`SubtitleProviderError::UnsupportedArchive`].
//! Does *not* perform filesystem I/O or call native C libraries.

use std::io::{Cursor, Read};

use marquee_domain::enums::SubtitleFormat;
use marquee_domain::parser::parse_release_name;

use super::{SubtitleProviderError, infer_subtitle_format_from_name};

/// Maximum accepted compressed payload size (10 MiB).
pub const MAX_COMPRESSED_BYTES: usize = 10 * 1024 * 1024;
/// Maximum accepted uncompressed subtitle size (16 MiB).
pub const MAX_UNCOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
/// Maximum LZMA2 dictionary memory limit for `.xz` streams (32 MiB, passed as KiB to `lzma-rust2`).
pub const MAX_XZ_DICT_MEMORY_KIB: u32 = 32 * 1024;
/// Maximum number of entries inspected inside a `.zip` archive.
pub const MAX_ARCHIVE_ENTRIES: usize = 64;

fn read_bounded(mut reader: impl Read, label: &str) -> Result<Vec<u8>, SubtitleProviderError> {
    let mut buf = Vec::new();
    let limit = (MAX_UNCOMPRESSED_BYTES as u64) + 1;
    reader
        .by_ref()
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| {
            let msg = e.to_string();
            let lower = msg.to_ascii_lowercase();
            if e.kind() == std::io::ErrorKind::OutOfMemory
                || lower.contains("memory limit")
                || lower.contains("mem limit")
                || lower.contains("dictionary") && lower.contains("limit")
            {
                SubtitleProviderError::ArchiveTooLarge(format!(
                    "{label} stream exceeded memory limit ({MAX_XZ_DICT_MEMORY_KIB} KiB): {msg}"
                ))
            } else {
                SubtitleProviderError::Upstream(format!("Failed decompressing {label}: {msg}"))
            }
        })?;
    if buf.len() > MAX_UNCOMPRESSED_BYTES {
        return Err(SubtitleProviderError::ArchiveTooLarge(format!(
            "{label} uncompressed payload exceeds {MAX_UNCOMPRESSED_BYTES} bytes"
        )));
    }
    Ok(buf)
}

fn infer_format_from_bytes(bytes: &[u8]) -> SubtitleFormat {
    let sample = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]);
    if sample.contains("[Script Info]") || sample.contains("Dialogue:") {
        SubtitleFormat::Ass
    } else if sample.trim_start_matches('\u{feff}').starts_with("WEBVTT") {
        SubtitleFormat::Vtt
    } else {
        SubtitleFormat::Srt
    }
}

/// Unpacks a raw downloaded subtitle payload (plain text, `.zip`, or `.xz`), enforcing strict
/// memory bounds and selecting the best matching episode file when a season-pack `.zip` contains
/// multiple subtitles.
pub fn extract_subtitle_payload(
    bytes: &[u8],
    filename_hint: Option<&str>,
    target_season: Option<u32>,
    target_episode: Option<u32>,
) -> Result<(Vec<u8>, SubtitleFormat, Option<String>), SubtitleProviderError> {
    if bytes.len() > MAX_COMPRESSED_BYTES {
        return Err(SubtitleProviderError::ArchiveTooLarge(format!(
            "Compressed payload ({} bytes) exceeds {MAX_COMPRESSED_BYTES} bytes",
            bytes.len()
        )));
    }
    // Reject RAR and 7z signatures cleanly (zero native C extraction dependencies).
    if bytes.starts_with(b"Rar!\x1a\x07") {
        return Err(SubtitleProviderError::UnsupportedArchive(
            "RAR archives are not supported".to_string(),
        ));
    }
    if bytes.starts_with(b"7z\xbc\xaf\x27\x1c") {
        return Err(SubtitleProviderError::UnsupportedArchive(
            "7z archives are not supported".to_string(),
        ));
    }
    if bytes.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0x00]) {
        let mut reader =
            lzma_rust2::XzReader::new_mem_limit(Cursor::new(bytes), false, MAX_XZ_DICT_MEMORY_KIB);
        let unpacked = read_bounded(&mut reader, "xz")?;
        let cleaned_name = filename_hint.map(|n| n.trim_end_matches(".xz").to_string());
        let format = cleaned_name
            .as_deref()
            .and_then(infer_subtitle_format_from_name)
            .unwrap_or_else(|| infer_format_from_bytes(&unpacked));
        return Ok((unpacked, format, cleaned_name));
    }
    if bytes.starts_with(b"PK\x03\x04") {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
            .map_err(|e| SubtitleProviderError::Upstream(format!("Invalid ZIP archive: {e}")))?;
        if archive.len() > MAX_ARCHIVE_ENTRIES {
            return Err(SubtitleProviderError::ArchiveTooLarge(format!(
                "ZIP archive has {} entries (max {MAX_ARCHIVE_ENTRIES})",
                archive.len()
            )));
        }

        let mut candidates: Vec<(usize, String, SubtitleFormat, i32)> = Vec::new();
        for idx in 0..archive.len() {
            let entry = archive
                .by_index(idx)
                .map_err(|e| SubtitleProviderError::Upstream(format!("ZIP entry error: {e}")))?;
            if entry.is_dir() {
                continue;
            }
            let raw_name = entry
                .name()
                .map_err(|e| SubtitleProviderError::Upstream(format!("ZIP entry name error: {e}")))?
                .into_owned();
            if raw_name.contains("__MACOSX") || raw_name.starts_with('.') {
                continue;
            }
            let Some(fmt) = infer_subtitle_format_from_name(&raw_name) else {
                continue;
            };
            if entry.size() > MAX_UNCOMPRESSED_BYTES as u64 {
                return Err(SubtitleProviderError::ArchiveTooLarge(format!(
                    "ZIP entry '{raw_name}' declares {} uncompressed bytes (max {MAX_UNCOMPRESSED_BYTES})",
                    entry.size()
                )));
            }
            let mut rank = match fmt {
                SubtitleFormat::Srt => 20,
                SubtitleFormat::Ass => 18,
                SubtitleFormat::Vtt => 10,
                _ => 5,
            };
            if let Some(te) = target_episode {
                let parsed = parse_release_name(&raw_name);
                let cs = parsed.season.and_then(|v| u32::try_from(v).ok());
                let ce = parsed.episode.and_then(|v| u32::try_from(v).ok());
                if let (Some(ts), Some(s)) = (target_season, cs) {
                    if s == ts && ce == Some(te) {
                        rank += 100;
                    } else if s != ts || ce.is_some_and(|e| e != te) {
                        rank -= 50;
                    }
                } else if ce == Some(te) {
                    rank += 80;
                } else if ce.is_some() {
                    rank -= 50;
                }
            }
            candidates.push((idx, raw_name, fmt, rank));
        }
        candidates.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.1.cmp(&b.1)));
        let Some((best_idx, best_name, best_fmt, best_rank)) = candidates.into_iter().next() else {
            return Err(SubtitleProviderError::Upstream(
                "ZIP archive contained no supported subtitle files".to_string(),
            ));
        };
        if target_episode.is_some() && best_rank < 0 {
            return Err(SubtitleProviderError::Upstream(
                "ZIP season pack did not contain the requested episode".to_string(),
            ));
        }
        let mut entry = archive
            .by_index(best_idx)
            .map_err(|e| SubtitleProviderError::Upstream(format!("ZIP read error: {e}")))?;
        let unpacked = read_bounded(&mut entry, &best_name)?;
        let base_name = best_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&best_name)
            .to_string();
        return Ok((unpacked, best_fmt, Some(base_name)));
    }

    let format = filename_hint
        .and_then(infer_subtitle_format_from_name)
        .unwrap_or_else(|| infer_format_from_bytes(bytes));
    Ok((bytes.to_vec(), format, filename_hint.map(str::to_string)))
}

/// Runs [`extract_subtitle_payload`] on Tokio's blocking thread pool so archive decompression
/// never stalls async runtime workers.
pub async fn extract_subtitle_payload_async(
    bytes: Vec<u8>,
    filename_hint: Option<String>,
    target_season: Option<u32>,
    target_episode: Option<u32>,
) -> Result<(Vec<u8>, SubtitleFormat, Option<String>), SubtitleProviderError> {
    tokio::task::spawn_blocking(move || {
        extract_subtitle_payload(&bytes, filename_hint.as_deref(), target_season, target_episode)
    })
    .await
    .map_err(|e| SubtitleProviderError::Upstream(format!("Subtitle unpack worker failed: {e}")))?
}

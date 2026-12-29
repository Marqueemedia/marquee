//! Cross-platform filename/folder segment sanitization and UTF-8 byte-length truncation.
//!
//! Owns `sanitize_segment`, `truncate_filename_bytes`, colon replacement modes, Windows reserved
//! device-name neutralization, and extension cleaning. Does *not* own template token expansion
//! (`template.rs`) or filesystem I/O (`marquee-core::importer`).
//! Invariants: always strips path separators/NUL/BiDi/control chars, caps segments at 220 bytes, and cuts on UTF-8 boundaries.

use std::sync::LazyLock;

use regex::Regex;

use super::config::{ColonReplacement, MediaManagementConfig, NamingContext};

pub(super) static RE_MULTI_SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s{2,}").unwrap());

pub(super) fn sanitize_extension(extension: &str) -> String {
    extension
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(16)
        .collect()
}

pub(super) fn is_unsafe_unicode_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
        )
}

/// Sanitize a single directory or filename segment for safe cross-platform SMB/Windows/Linux use.
pub fn sanitize_segment(raw: &str, config: &MediaManagementConfig) -> String {
    let mut s = raw.trim().to_string();

    // Always strip path separators & NUL to guarantee single path segment safety.
    s = s.replace(['/', '\\', '\0'], " ");

    if config.replace_illegal_characters {
        s = replace_colons(&s, config);
        // Remove Windows/SMB illegal chars: < > " | ? * and control / BiDi / invisible format chars.
        s = s
            .chars()
            .filter(|&c| !matches!(c, '<' | '>' | '"' | '|' | '?' | '*') && !is_unsafe_unicode_char(c))
            .collect();
    } else {
        s = s.chars().filter(|&c| !is_unsafe_unicode_char(c)).collect();
    }

    s = RE_MULTI_SPACE.replace_all(&s, " ").into_owned();
    // Strip leading dots/spaces (avoids creating hidden dotfiles/dotdirs on Unix/SMB)
    // and trailing dots/spaces (forbidden on Windows/SMB).
    s = s
        .trim()
        .trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' '])
        .to_string();

    // Cap segment byte length to <= 220 bytes on a UTF-8 char boundary so extensions,
    // disambiguation suffixes, sidecar extensions, and recycle prefixes stay <= 255 bytes.
    const MAX_SEGMENT_BYTES: usize = 220;
    if s.len() > MAX_SEGMENT_BYTES {
        let mut end = MAX_SEGMENT_BYTES;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s = s.trim_end_matches(['.', ' ']).to_string();
    }

    neutralize_windows_reserved_name(s)
}

/// Extracts a trailing compound subtitle/sidecar suffix (e.g. `en.forced.srt`, `zh-Hans.ass`)
/// or standard single extension (`mkv`) when splitting a filename for byte-cap truncation.
fn split_filename_stem_and_suffix(filename: &str, max_bytes: usize) -> Option<(&str, &str)> {
    const COMPOUND_SIDE_EXTS: &[&str] = &["srt", "ass", "ssa", "sub", "idx", "vtt", "sup"];
    let (mut stem, mut suffix) = filename.rsplit_once('.')?;
    if stem.is_empty()
        || suffix.is_empty()
        || suffix.len() > 16
        || suffix.contains(['/', '\\', ' '])
    {
        return None;
    }
    if COMPOUND_SIDE_EXTS.contains(&suffix.to_ascii_lowercase().as_str()) {
        for _ in 0..2 {
            let Some((prev_stem, tag)) = stem.rsplit_once('.') else {
                break;
            };
            if prev_stem.is_empty() || !is_subtitle_tag_segment(tag) {
                break;
            }
            let cand_suffix_len = filename.len() - prev_stem.len() - 1;
            if cand_suffix_len + 1 >= max_bytes {
                break;
            }
            stem = prev_stem;
            suffix = &filename[prev_stem.len() + 1..];
        }
    }
    (suffix.len() + 1 < max_bytes).then_some((stem, suffix))
}

fn is_subtitle_tag_segment(seg: &str) -> bool {
    if !(2..=10).contains(&seg.len()) {
        return false;
    }
    let lower = seg.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "forced" | "sdh" | "hi" | "cc" | "default" | "signs" | "commentary" | "eng" | "spa" | "fra" | "fre" | "deu" | "ger" | "jpn" | "ita" | "por" | "rus" | "kor" | "zho" | "chi" | "ara" | "hin" | "dut" | "nld" | "pol" | "swe" | "nor" | "dan" | "fin" | "tur" | "heb" | "gre" | "ell" | "ces" | "cze" | "hun" | "ron" | "rum" | "tha" | "vie" | "ind" | "ukr"
    ) {
        return true;
    }
    // ISO 639-1 / BCP-47 tags like `en`, `es`, `pt-BR`, `zh-Hans`, `zh-Hant`.
    let parts: Vec<&str> = lower.split('-').collect();
    match parts.as_slice() {
        [lang] => lang.len() == 2 && lang.bytes().all(|b| b.is_ascii_lowercase()),
        [lang, region] => {
            (2..=3).contains(&lang.len())
                && lang.bytes().all(|b| b.is_ascii_lowercase())
                && (2..=4).contains(&region.len())
                && region.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        _ => false,
    }
}

/// Truncates a single filename segment so its UTF-8 byte length is at most `max_bytes`,
/// preserving its trailing `.ext` (or compound subtitle suffix like `.en.forced.srt`) when
/// possible and always cutting on a valid UTF-8 character boundary. Used as an `ENAMETOOLONG`
/// fallback for filesystems with tight per-component byte caps (such as eCryptfs's 143-byte limit).
pub fn truncate_filename_bytes(filename: &str, max_bytes: usize) -> String {
    if max_bytes == 0 || filename.is_empty() {
        return String::new();
    }
    if filename.len() <= max_bytes {
        if is_windows_reserved_name(filename) && filename.len() < max_bytes {
            return neutralize_windows_reserved_name(filename.to_string());
        }
        if !is_windows_reserved_name(filename) {
            return filename.to_string();
        }
    }

    if let Some((stem, ext)) = split_filename_stem_and_suffix(filename, max_bytes) {
        let dot_ext_len = ext.len() + 1;
        let mut stem_budget = max_bytes - dot_ext_len;
        let make_candidate = |budget: usize| -> String {
            let mut end = stem.len().min(budget);
            while end > 0 && !stem.is_char_boundary(end) {
                end -= 1;
            }
            let trimmed_stem = stem[..end].trim_end_matches([' ', '.']);
            let safe_stem = if trimmed_stem.is_empty() {
                let fb = "file";
                &fb[..fb.len().min(budget)]
            } else {
                trimmed_stem
            };
            format!("{safe_stem}.{ext}")
        };
        let mut candidate = make_candidate(stem_budget);
        if is_windows_reserved_name(&candidate) {
            if candidate.len() < max_bytes {
                candidate = neutralize_windows_reserved_name(candidate);
            } else if stem_budget > 1 {
                stem_budget -= 1;
                candidate = neutralize_windows_reserved_name(make_candidate(stem_budget));
            }
        }
        return candidate;
    }

    let mut end = filename.len().min(max_bytes);
    while end > 0 && !filename.is_char_boundary(end) {
        end -= 1;
    }
    let trimmed = filename[..end].trim_end_matches([' ', '.']);
    let mut out = if trimmed.is_empty() {
        let fb = "file";
        fb[..fb.len().min(max_bytes)].to_string()
    } else {
        trimmed.to_string()
    };
    if is_windows_reserved_name(&out) {
        if out.len() < max_bytes {
            out = neutralize_windows_reserved_name(out);
        } else if out.len() > 1 {
            let mut shrink = out.len() - 1;
            while shrink > 0 && !out.is_char_boundary(shrink) {
                shrink -= 1;
            }
            out.truncate(shrink);
            out = neutralize_windows_reserved_name(out);
        }
    }
    out
}

fn neutralize_windows_reserved_name(s: String) -> String {
    if is_windows_reserved_name(&s) {
        if let Some(dot_idx) = s.find('.') {
            format!("{}_{}", &s[..dot_idx], &s[dot_idx..])
        } else {
            format!("{s}_")
        }
    } else {
        s
    }
}

/// Sanitize a potentially multi-level relative folder template (e.g.
/// `D/Dune (2024)` or `Franchise/Movie (2024)`) while blocking traversal (`..`),
/// leading/trailing slashes, empty segments, and illegal path characters.
pub fn sanitize_folder_path(raw: &str, config: &MediaManagementConfig) -> String {
    raw.split(['/', '\\'])
        .filter_map(|seg| {
            let trimmed = seg.trim();
            if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
                return None;
            }
            let clean = sanitize_segment(trimmed, config);
            (!clean.is_empty()).then_some(clean)
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn replace_colons(input: &str, config: &MediaManagementConfig) -> String {
    if !input.contains(':') {
        return input.to_string();
    }
    match config.colon_replacement {
        ColonReplacement::Delete => input.replace(':', ""),
        ColonReplacement::Dash => input.replace(':', "-"),
        ColonReplacement::SpaceDash => input.replace(": ", " -").replace(':', " -"),
        ColonReplacement::SpaceDashSpace => input.replace(": ", " - ").replace(':', " - "),
        ColonReplacement::Smart => {
            // TRaSH / Sonarr / Radarr "Smart Replace":
            // "Title: Subtitle" -> "Title - Subtitle"
            // "12:30" or "S:T" -> "12-30"
            input.replace(": ", " - ").replace(':', "-")
        }
        ColonReplacement::Custom => {
            let repl: String = config
                .custom_colon_replacement
                .chars()
                .filter(|&c| {
                    !is_unsafe_unicode_char(c)
                        && !matches!(c, ':' | '/' | '\\' | '\0' | '<' | '>' | '"' | '|' | '?' | '*')
                })
                .take(16)
                .collect();
            input.replace(':', &repl)
        }
    }
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "COM\u{00B9}"
            | "COM\u{00B2}"
            | "COM\u{00B3}"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "LPT\u{00B9}"
            | "LPT\u{00B2}"
            | "LPT\u{00B3}"
    )
}

pub(super) fn fallback_title_year(
    title: &str,
    year: Option<i32>,
    config: &MediaManagementConfig,
) -> String {
    let raw = match year {
        Some(y) => format!("{title} ({y})"),
        None => title.to_string(),
    };
    let clean = sanitize_segment(&raw, config);
    if clean.is_empty() {
        "Untitled".to_string()
    } else {
        clean
    }
}

pub(super) fn fallback_episode_name(
    ctx: &NamingContext,
    config: &MediaManagementConfig,
) -> String {
    let raw = match (ctx.season, ctx.episode) {
        (Some(s), Some(e)) => format!("{} - S{:02}E{:02}", ctx.title, s.max(0), e.max(0)),
        _ => ctx.title.clone(),
    };
    let clean = sanitize_segment(&raw, config);
    if clean.is_empty() {
        "Episode".to_string()
    } else {
        clean
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_filename_bytes_preserves_extension_and_utf8_boundaries() {
        // Under limit: returned untouched.
        assert_eq!(truncate_filename_bytes("Short.mkv", 140), "Short.mkv");

        // Long ASCII filename truncated to eCryptfs-safe 140 bytes keeping `.mkv`.
        let long_ascii = format!("{}.mkv", "A".repeat(200));
        let truncated = truncate_filename_bytes(&long_ascii, 140);
        assert_eq!(truncated.len(), 140);
        assert!(truncated.ends_with(".mkv"));
        assert_eq!(&truncated[..136], "A".repeat(136));

        // Multibyte CJK UTF-8 (3 bytes per char): never splits a char, keeps `.mkv`.
        let long_cjk = format!("{}.mkv", "進撃の巨人".repeat(20));
        let cjk_trunc = truncate_filename_bytes(&long_cjk, 140);
        assert!(cjk_trunc.len() <= 140);
        assert!(cjk_trunc.ends_with(".mkv"));
        assert!(cjk_trunc.len() >= 137);

        // No extension: truncates cleanly on char boundary.
        let no_ext = "é".repeat(100);
        let no_ext_trunc = truncate_filename_bytes(&no_ext, 15);
        assert!(no_ext_trunc.len() <= 15);
        assert_eq!(no_ext_trunc.len(), 14); // 7 * 2 bytes

        // Edge cases: max_bytes == 0 and empty input.
        assert_eq!(truncate_filename_bytes("Movie.mkv", 0), "");
        assert_eq!(truncate_filename_bytes("", 140), "");

        // Trims trailing spaces/dots before extension.
        let spaced = format!("{}   ...   .mkv", "B".repeat(130));
        let spaced_trunc = truncate_filename_bytes(&spaced, 140);
        assert!(spaced_trunc.len() <= 140);
        assert!(spaced_trunc.ends_with(".mkv"));
        assert!(!spaced_trunc.ends_with(" .mkv"));
        assert!(!spaced_trunc.ends_with("..mkv"));

        // Compound subtitle suffixes stay intact so `.en.forced.srt` and `.en.sdh.srt` do not collide.
        let sub_forced = format!("{}.en.forced.srt", "S".repeat(150));
        let sub_sdh = format!("{}.en.sdh.srt", "S".repeat(150));
        let trunc_forced = truncate_filename_bytes(&sub_forced, 140);
        let trunc_sdh = truncate_filename_bytes(&sub_sdh, 140);
        assert!(trunc_forced.len() <= 140 && trunc_forced.ends_with(".en.forced.srt"));
        assert!(trunc_sdh.len() <= 140 && trunc_sdh.ends_with(".en.sdh.srt"));
        assert_ne!(trunc_forced, trunc_sdh);

        // Windows reserved name at exact max_bytes still neutralizes without exceeding max_bytes.
        let con_trunc = truncate_filename_bytes("CON.mkv", 7);
        assert!(con_trunc.len() <= 7);
        assert!(!is_windows_reserved_name(&con_trunc));

        // All-dots stem falls back to safe non-empty name instead of `.mkv` or `....mkv`.
        assert_eq!(truncate_filename_bytes("........mkv", 7), "fil.mkv");
    }

    #[test]
    fn custom_colon_replacement_strips_colons_and_bidi_chars() {
        let mut cfg = MediaManagementConfig::preset_trash();
        cfg.colon_replacement = ColonReplacement::Custom;
        cfg.custom_colon_replacement = ":\u{202E}-".to_string();
        assert_eq!(sanitize_segment("Title: Sub", &cfg), "Title- Sub");
    }
}

//! Charset normalization, SRT/VTT/ASS cue parsing & serialization, ad/XSS scrubbing, and
//! optional SDH-to-normal cue cleaning.
//!
//! Does *not* perform filesystem I/O or timing alignment (`subtitles::align`).
//! Invariant: ASS `[Script Info]`, `[V4+ Styles]`, and inline `{...}` override tags are preserved
//! verbatim during timestamp shifting and validation.

use std::sync::LazyLock;

use chardetng::EncodingDetector;
use regex::Regex;

use crate::enums::SubtitleFormat;

use super::align::TimeSpan;

/// Single parsed SRT/VTT dialogue cue with millisecond timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleCue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

const UTF8_BOM: &str = "\u{feff}";

const AD_SUBSTRINGS: &[&str] = &[
    "support us and become vip member",
    "advertise your product or brand here",
    "subtitles by opensubtitles",
    "opensubtitles.org",
    "opensubtitles.com",
    "subscene.com",
    "addic7ed.com",
    "yifysubtitles",
    "subdl.com",
    "subsource.net",
    "sync and corrections by",
];

static RE_DANGEROUS_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<\s*(script|iframe|object|embed)\b[^>]*>.*?<\s*/\s*(script|iframe|object|embed)\s*>|<\s*(script|iframe|object|embed)\b[^>]*/?\s*>")
        .expect("dangerous html regex")
});
static RE_SDH_BRACKETS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[[^\]]{1,80}\]|\([^)]{1,80}\)").expect("sdh bracket regex"));
static RE_MUSIC_SPAN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[♪♫]+[^♪♫]*[♪♫]+|[♪♫]+").expect("music span regex"));
static RE_SPEAKER_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(?:\s*-\s*)?[A-Z][A-Z0-9 .'\-]{1,24}:\s*").expect("speaker regex"));

/// Decodes raw subtitle bytes (UTF-8, UTF-16LE/BE BOM, Windows-1252, Shift_JIS, GB18030, etc.)
/// into normalized LF-delimited UTF-8 without a leading BOM.
pub fn decode_subtitle_to_utf8(raw_bytes: &[u8]) -> String {
    let text = if let Some(rest) = raw_bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(rest).into_owned()
    } else if raw_bytes.starts_with(&[0xFF, 0xFE]) {
        let (decoded, _, _) = encoding_rs::UTF_16LE.decode(raw_bytes);
        decoded.into_owned()
    } else if raw_bytes.starts_with(&[0xFE, 0xFF]) {
        let (decoded, _, _) = encoding_rs::UTF_16BE.decode(raw_bytes);
        decoded.into_owned()
    } else if let Ok(utf8) = std::str::from_utf8(raw_bytes) {
        utf8.to_string()
    } else {
        let mut detector = EncodingDetector::new();
        detector.feed(raw_bytes, true);
        let encoding = detector.guess(None, true);
        let (decoded, _, _) = encoding.decode(raw_bytes);
        decoded.into_owned()
    };
    text.trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn parse_hms_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.split_whitespace().next()?;
    let (hms, frac_str) = if let Some((a, b)) = trimmed.split_once(',') {
        (a, Some(b))
    } else if let Some((a, b)) = trimmed.split_once('.') {
        (a, Some(b))
    } else {
        (trimmed, None)
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let (h, m, s) = match parts.as_slice() {
        [h, m, s] => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?, s.parse::<i64>().ok()?),
        [m, s] => (0, m.parse::<i64>().ok()?, s.parse::<i64>().ok()?),
        _ => return None,
    };
    if h < 0 || m < 0 || s < 0 {
        return None;
    }
    let ms = match frac_str {
        Some(f) => {
            if !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            match f.len() {
                0 => 0,
                1 => f.parse::<i64>().ok()?.checked_mul(100)?,
                2 => f.parse::<i64>().ok()?.checked_mul(10)?,
                _ => f[..3].parse::<i64>().ok()?,
            }
        }
        None => 0,
    };
    let total_secs = h
        .checked_mul(3600)?
        .checked_add(m.checked_mul(60)?)?
        .checked_add(s)?;
    total_secs.checked_mul(1000)?.checked_add(ms)
}

fn format_hms_ms(ms: i64, comma: bool) -> String {
    let clamped = ms.max(0);
    let hours = clamped / 3_600_000;
    let mins = (clamped % 3_600_000) / 60_000;
    let secs = (clamped % 60_000) / 1000;
    let millis = clamped % 1000;
    let sep = if comma { ',' } else { '.' };
    format!("{hours:02}:{mins:02}:{secs:02}{sep}{millis:03}")
}

fn format_ass_time(ms: i64) -> String {
    let clamped = ms.max(0);
    let hours = clamped / 3_600_000;
    let mins = (clamped % 3_600_000) / 60_000;
    let secs = (clamped % 60_000) / 1000;
    let centis = (clamped % 1000) / 10;
    format!("{hours}:{mins:02}:{secs:02}.{centis:02}")
}

fn parse_cue_blocks(input: &str, skip_vtt_header: bool) -> Vec<SubtitleCue> {
    let normalized = input
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in normalized.lines() {
        if line.trim().is_empty() {
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
        } else {
            current.push(line.trim_end());
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }

    let mut cues = Vec::new();
    for lines in blocks {
        if lines.is_empty() {
            continue;
        }
        if skip_vtt_header
            && (lines[0].starts_with("WEBVTT")
                || lines[0].starts_with("NOTE")
                || lines[0].starts_with("STYLE"))
        {
            continue;
        }
        let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let Some((start_s, end_s)) = lines[arrow_idx].split_once("-->") else {
            continue;
        };
        let (Some(start_ms), Some(end_ms)) = (parse_hms_ms(start_s), parse_hms_ms(end_s)) else {
            continue;
        };
        let text = lines[arrow_idx + 1..].join("\n");
        if !text.trim().is_empty() && end_ms >= start_ms {
            cues.push(SubtitleCue {
                start_ms,
                end_ms,
                text,
            });
        }
    }
    cues
}

/// Parses SubRip (`.srt`) text into ordered [`SubtitleCue`] entries.
pub fn parse_srt(input: &str) -> Vec<SubtitleCue> {
    parse_cue_blocks(input, false)
}

/// Parses WebVTT (`.vtt`) text into ordered [`SubtitleCue`] entries.
pub fn parse_vtt(input: &str) -> Vec<SubtitleCue> {
    parse_cue_blocks(input, true)
}

/// Serializes cues into valid UTF-8 SRT (optionally prefixed with UTF-8 BOM).
pub fn serialize_srt(cues: &[SubtitleCue], utf8_bom: bool) -> String {
    let mut out = String::new();
    if utf8_bom {
        out.push_str(UTF8_BOM);
    }
    for (i, cue) in cues.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n",
            i + 1,
            format_hms_ms(cue.start_ms, true),
            format_hms_ms(cue.end_ms, true),
            cue.text.trim()
        ));
    }
    out
}

/// Serializes cues into valid UTF-8 WebVTT (optionally prefixed with UTF-8 BOM).
pub fn serialize_vtt(cues: &[SubtitleCue], utf8_bom: bool) -> String {
    let mut out = String::new();
    if utf8_bom {
        out.push_str(UTF8_BOM);
    }
    out.push_str("WEBVTT\n");
    for cue in cues {
        out.push_str(&format!(
            "\n{} --> {}\n{}\n",
            format_hms_ms(cue.start_ms, false),
            format_hms_ms(cue.end_ms, false),
            cue.text.trim()
        ));
    }
    out
}

/// Extracts `Dialogue:` start/end spans from an ASS/SSA script for timing alignment.
pub fn parse_ass_dialogue_spans(input: &str) -> Vec<TimeSpan> {
    let mut spans = Vec::new();
    for line in input.lines() {
        let Some(rest) = line.strip_prefix("Dialogue:") else {
            continue;
        };
        let fields: Vec<&str> = rest.splitn(4, ',').collect();
        if fields.len() >= 3
            && let (Some(start_ms), Some(end_ms)) = (parse_hms_ms(fields[1]), parse_hms_ms(fields[2]))
            && end_ms >= start_ms
        {
            spans.push(TimeSpan { start_ms, end_ms });
        }
    }
    spans
}

/// Rewrites `Dialogue:` timestamps in an ASS/SSA script using `mapper(dialogue_idx, start_ms, end_ms)`
/// while preserving all script headers, styles, comments, and override tags verbatim.
pub fn shift_ass_timestamps(input: &str, mut mapper: impl FnMut(usize, i64, i64) -> (i64, i64)) -> String {
    let mut out = Vec::new();
    let mut dialogue_idx = 0usize;
    for line in input.lines() {
        if let Some(rest) = line.strip_prefix("Dialogue:") {
            let fields: Vec<&str> = rest.splitn(4, ',').collect();
            if fields.len() == 4
                && let (Some(start_ms), Some(end_ms)) =
                    (parse_hms_ms(fields[1]), parse_hms_ms(fields[2]))
            {
                let (ns, ne) = mapper(dialogue_idx, start_ms, end_ms);
                dialogue_idx += 1;
                out.push(format!(
                    "Dialogue:{},{},{},{}",
                    fields[0],
                    format_ass_time(ns),
                    format_ass_time(ne.max(ns)),
                    fields[3]
                ));
                continue;
            }
        }
        out.push(line.to_string());
    }
    let mut joined = out.join("\n");
    if input.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

/// Checks whether decoded subtitle text contains valid structure for `format`.
pub fn validate_subtitle_text(format: SubtitleFormat, text: &str) -> bool {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return false;
    }
    match format {
        SubtitleFormat::Ass => {
            trimmed.contains("[Script Info]") || trimmed.contains("Dialogue:")
        }
        SubtitleFormat::Vtt => !parse_vtt(trimmed).is_empty(),
        SubtitleFormat::Srt => !parse_srt(trimmed).is_empty(),
        _ => true,
    }
}

fn strip_controls_and_xss(text: &str) -> String {
    let no_scripts = RE_DANGEROUS_BLOCK.replace_all(text, "");
    no_scripts
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect()
}

fn is_ad_cue(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    AD_SUBSTRINGS.iter().any(|needle| lower.contains(needle))
}

fn strip_sdh_annotations(text: &str) -> String {
    let s = RE_MUSIC_SPAN.replace_all(text, "");
    let s = RE_SDH_BRACKETS.replace_all(&s, "");
    let s = RE_SPEAKER_LABEL.replace_all(&s, "");
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "-" && *l != "–")
        .collect::<Vec<_>>()
        .join("\n")
}

/// Sanitizes subtitle content (removing dangerous HTML blocks, control chars, scene ad cues,
/// and optionally SDH sound-effect annotations) and normalizes encoding/BOM output.
pub fn sanitize_subtitle_text(
    format: SubtitleFormat,
    text: &str,
    strip_sdh: bool,
    utf8_bom: bool,
) -> String {
    let clean = strip_controls_and_xss(text)
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    match format {
        SubtitleFormat::Ass => {
            let filtered: Vec<&str> = clean
                .lines()
                .filter(|line| !(line.starts_with("Dialogue:") && is_ad_cue(line)))
                .collect();
            let mut out = String::new();
            if utf8_bom {
                out.push_str(UTF8_BOM);
            }
            out.push_str(&filtered.join("\n"));
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out
        }
        SubtitleFormat::Vtt | SubtitleFormat::Srt => {
            let raw_cues = if format == SubtitleFormat::Vtt {
                parse_vtt(&clean)
            } else {
                parse_srt(&clean)
            };
            let cleaned: Vec<SubtitleCue> = raw_cues
                .into_iter()
                .filter(|c| !is_ad_cue(&c.text))
                .filter_map(|mut c| {
                    if strip_sdh {
                        c.text = strip_sdh_annotations(&c.text);
                    }
                    (!c.text.trim().is_empty()).then_some(c)
                })
                .collect();
            if format == SubtitleFormat::Vtt {
                serialize_vtt(&cleaned, utf8_bom)
            } else {
                serialize_srt(&cleaned, utf8_bom)
            }
        }
        _ => clean,
    }
}

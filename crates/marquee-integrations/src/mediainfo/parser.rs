//! Pure `ffprobe` JSON wire models and stream/HDR/audio/subtitle/language classifiers.
//!
//! Owns `parse_ffprobe_json`, `frame_json_has_hdr10_plus`, and stream classification helpers.
//! Performs zero filesystem or subprocess I/O (see `mediainfo::prober`).
//! Invariant: clamps extreme finite durations to one year to avoid bogus `u64::MAX` metadata.

use serde::Deserialize;

use super::{ProbedAudioStream, ProbedMediaInfo, ProbedSubtitleStream};

const MAX_RUNTIME_SECS: f64 = 86_400.0 * 365.0;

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
    #[serde(default)]
    forced: Option<i32>,
    #[serde(default)]
    hearing_impaired: Option<i32>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    #[serde(default)]
    index: Option<i32>,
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

/// Parses raw JSON stdout from `ffprobe -show_format -show_streams` into [`ProbedMediaInfo`].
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
        info.runtime_secs = Some(dur.min(MAX_RUNTIME_SECS).round() as u64);
    }

    let mut best_audio_score: Option<i32> = None;
    let mut best_audio_vec_idx: Option<usize> = None;
    let mut primary_video_stream: Option<&FfprobeStream> = None;
    let mut secondary_video_streams: Vec<&FfprobeStream> = Vec::new();
    let mut audio_idx: i32 = 0;
    let mut sub_idx: i32 = 0;

    for (pos, stream) in parsed.streams.iter().enumerate() {
        let stream_index = stream.index.unwrap_or(pos as i32);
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
                let lang = get_stream_language(stream.tags.as_ref());
                let title = get_tag_ci(stream.tags.as_ref(), &["title"]).map(str::to_string);
                let disp = stream.disposition.as_ref();
                let is_default = disp.and_then(|d| d.default) == Some(1);
                let is_visual_impaired = disp.and_then(|d| d.visual_impaired) == Some(1)
                    || disp.and_then(|d| d.descriptions) == Some(1)
                    || title.as_deref().is_some_and(|t| {
                        let lower = t.to_ascii_lowercase();
                        lower.contains("audio description") || lower.contains("descriptive")
                    });
                let is_commentary = disp.and_then(|d| d.comment) == Some(1)
                    || title
                        .as_deref()
                        .is_some_and(|t| t.to_ascii_lowercase().contains("commentary"));

                let score = score_audio_stream(stream, codec.as_deref());
                let vec_idx = info.audio_streams.len();
                if best_audio_score.is_none_or(|best| score > best) {
                    best_audio_score = Some(score);
                    best_audio_vec_idx = Some(vec_idx);
                    info.audio_codec = codec.clone();
                    info.audio_channels = channels.clone();
                }
                if let Some(ref l) = lang
                    && !info.audio_languages.contains(l)
                {
                    info.audio_languages.push(l.clone());
                }
                info.audio_streams.push(ProbedAudioStream {
                    stream_index,
                    audio_index: audio_idx,
                    codec,
                    channels,
                    language: lang,
                    title,
                    is_default,
                    is_commentary,
                    is_visual_impaired,
                    is_primary: false,
                });
                audio_idx += 1;
            }
            Some("subtitle") => {
                let lang = get_stream_language(stream.tags.as_ref());
                let title = get_tag_ci(stream.tags.as_ref(), &["title"]).map(str::to_string);
                let disp = stream.disposition.as_ref();
                let format = classify_subtitle_format(stream.codec_name.as_deref());
                let is_text = matches!(format, "srt" | "ass" | "vtt");
                let is_default = disp.and_then(|d| d.default) == Some(1);
                let is_forced = classify_subtitle_forced(disp, title.as_deref());
                let is_hearing_impaired =
                    classify_subtitle_hearing_impaired(disp, title.as_deref());
                let mkv_frame_count = parse_mkv_stat_u64(stream.tags.as_ref(), "number_of_frames");
                let mkv_byte_count = parse_mkv_stat_u64(stream.tags.as_ref(), "number_of_bytes");

                if let Some(ref l) = lang
                    && !info.subtitle_languages.contains(l)
                {
                    info.subtitle_languages.push(l.clone());
                }
                info.subtitle_streams.push(ProbedSubtitleStream {
                    stream_index,
                    subtitle_index: sub_idx,
                    format: format.to_string(),
                    raw_codec: stream.codec_name.clone(),
                    language: lang,
                    title,
                    is_default,
                    is_forced,
                    is_hearing_impaired,
                    is_text,
                    mkv_frame_count,
                    mkv_byte_count,
                });
                sub_idx += 1;
            }
            _ => {}
        }
    }

    if let Some(idx) = best_audio_vec_idx
        && let Some(primary) = info.audio_streams.get_mut(idx)
    {
        primary.is_primary = true;
    }

    if let Some(video) = primary_video_stream {
        info.hdr_format = classify_hdr(video, &secondary_video_streams);
    }

    Some(info)
}

fn classify_subtitle_format(codec: Option<&str>) -> &'static str {
    match codec.unwrap_or("").to_ascii_lowercase().as_str() {
        "subrip" | "srt" | "mov_text" | "tx3g" => "srt",
        "ass" | "ssa" => "ass",
        "webvtt" => "vtt",
        "hdmv_pgs_subtitle" => "pgs",
        "dvd_subtitle" => "vobsub",
        "eia_608" | "eia_708" => "cc",
        _ => "other",
    }
}

fn has_whole_word_ci(haystack: &str, needle: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok.eq_ignore_ascii_case(needle))
}

fn classify_subtitle_forced(disp: Option<&FfprobeDisposition>, title: Option<&str>) -> bool {
    if disp.and_then(|d| d.forced) == Some(1) {
        return true;
    }
    let Some(t) = title else {
        return false;
    };
    let lower = t.to_ascii_lowercase();
    if lower.contains("commentary") || lower.contains("sdh") || lower.contains("hearing impaired") {
        return false;
    }
    lower.contains("forced")
        || lower.contains("foreign parts")
        || lower.contains("non-english")
        || lower.contains("non english")
}

fn classify_subtitle_hearing_impaired(
    disp: Option<&FfprobeDisposition>,
    title: Option<&str>,
) -> bool {
    if disp.and_then(|d| d.hearing_impaired) == Some(1) {
        return true;
    }
    let Some(t) = title else {
        return false;
    };
    let lower = t.to_ascii_lowercase();
    lower.contains("sdh")
        || lower.contains("hearing impaired")
        || lower.contains("closed caption")
        || has_whole_word_ci(t, "cc")
}

fn parse_mkv_stat_u64(
    tags: Option<&serde_json::Map<String, serde_json::Value>>,
    base_key_lower: &str,
) -> Option<u64> {
    let map = tags?;
    let prefix = format!("{base_key_lower}-");
    let mut suffixed_match: Option<u64> = None;
    for (k, v) in map {
        let kl = k.to_ascii_lowercase();
        let is_exact = kl == base_key_lower;
        let is_suffixed = kl.starts_with(&prefix);
        if !is_exact && !is_suffixed {
            continue;
        }
        let parsed = v
            .as_str()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .or_else(|| v.as_u64());
        if let Some(num) = parsed {
            if is_exact {
                return Some(num);
            }
            if suffixed_match.is_none() {
                suffixed_match = Some(num);
            }
        }
    }
    suffixed_match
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

pub(super) fn frame_json_has_hdr10_plus(bytes: &[u8]) -> bool {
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

pub(super) fn classify_audio_channels(channels: Option<u32>, layout: Option<&str>) -> Option<String> {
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

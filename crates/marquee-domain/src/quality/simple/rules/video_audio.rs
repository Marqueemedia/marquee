//! Simple Lifecycle Mode video codec, HDR/SDR, AV1, audio hierarchy, and junk evaluation.
//!
//! Owns Smart Codec (`<=1080p` H.264, `2160p` HEVC, anime 10-bit HEVC exemption), 4-way HDR/SDR,
//! decoupled `block_av1`, 4-way audio scoring with stereo guards, and post-title junk/3D blocking.
//! Does *not* own language/group/source scoring (`language_groups.rs`) or anime/SeaDex (`anime.rs`).

use crate::parser::ParsedRelease;
use crate::quality::scorer::MatchedFormat;

use super::super::SimpleProfileConfig;
use super::post_title_metadata_region;

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_video_hdr_audio_junk(
    raw_title: &str,
    upper: &str,
    parsed: &ParsedRelease,
    cfg: &SimpleProfileConfig,
    is_anime_content: bool,
    score: &mut i32,
    matched: &mut Vec<MatchedFormat>,
    rejections: &mut Vec<String>,
) {
    let codec = parsed
        .video_codec
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_h264 = codec.contains("264") || codec.contains("avc");
    let is_h265 = codec.contains("265") || codec.contains("hevc");
    let is_av1 = codec.contains("av1")
        || upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == "AV1");
    let is_other_non_h264 = !codec.is_empty() && !is_h264;
    let is_4k = parsed
        .resolution
        .as_deref()
        .is_some_and(|r| matches!(r.trim().to_ascii_lowercase().as_str(), "2160p" | "4k" | "uhd"));

    // 1. Video codec preference (including TRaSH "Golden Rule" Smart Codec)
    match cfg.codec.trim().to_ascii_lowercase().as_str() {
        "smart" => {
            if is_4k && is_h265 {
                *score += 150;
                matched.push(MatchedFormat {
                    id: "simple:smart_4k_hevc".to_string(),
                    name: "Smart Codec (4K HEVC)".to_string(),
                    score: 150,
                });
            } else if !is_4k && is_anime_content && is_h265 {
                if parsed.bit_depth == Some(10) {
                    *score += 100;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit_hevc".to_string(),
                        name: "Anime 10-bit HEVC".to_string(),
                        score: 100,
                    });
                }
            } else if !is_4k && is_h264 {
                *score += 150;
                matched.push(MatchedFormat {
                    id: "simple:smart_hd_h264".to_string(),
                    name: "Smart Codec (H.264 ≤1080p)".to_string(),
                    score: 150,
                });
            } else if !is_4k && !is_anime_content && is_h265 {
                *score -= 100;
                matched.push(MatchedFormat {
                    id: "simple:smart_hd_hevc_penalty".to_string(),
                    name: "HD HEVC (Non-Golden Rule)".to_string(),
                    score: -100,
                });
            }
        }
        "h264_only" => {
            if is_h265 || is_av1 || is_other_non_h264 {
                rejections.push(format!(
                    "Blocked: H.264 only (release uses {})",
                    parsed.video_codec.as_deref().unwrap_or("non-H.264")
                ));
            } else if is_h264 {
                *score += 150;
                matched.push(MatchedFormat {
                    id: "simple:h264".to_string(),
                    name: "H.264".to_string(),
                    score: 150,
                });
            }
        }
        "h264" => {
            if is_h264 {
                *score += 150;
                matched.push(MatchedFormat {
                    id: "simple:h264".to_string(),
                    name: "Prefer H.264".to_string(),
                    score: 150,
                });
            }
        }
        "h265" if is_h265 => {
            *score += 150;
            matched.push(MatchedFormat {
                id: "simple:h265".to_string(),
                name: "Prefer H.265 / HEVC".to_string(),
                score: 150,
            });
        }
        _ => {}
    }

    // 2. Decoupled AV1 compatibility guard
    if cfg.block_av1 && is_av1 {
        rejections.push("Blocked: AV1 codec (compatibility protection)".to_string());
    }

    // 3. 4-Way HDR & Screen Compatibility
    let hdr_low = parsed
        .hdr_format
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let has_hdr = !hdr_low.is_empty();
    let has_dv = hdr_low.contains("dolby") || hdr_low == "dv" || hdr_low.split_whitespace().any(|t| t == "dv");
    let has_hdr10_plus = hdr_low.contains("hdr10+") || hdr_low.contains("hdr10plus");
    let has_hdr10 = hdr_low.contains("hdr10");
    let is_dv_only = has_dv && !has_hdr10;

    match cfg.hdr_mode.trim().to_ascii_lowercase().as_str() {
        "sdr_only" => {
            if has_hdr {
                rejections.push(format!(
                    "Blocked: SDR only (release uses {})",
                    parsed.hdr_format.as_deref().unwrap_or("HDR")
                ));
            }
        }
        "prefer_dv_hdr10_fallback" => {
            if is_dv_only {
                rejections.push(
                    "Blocked: Dolby Vision without HDR10 fallback (compatibility protection)"
                        .to_string(),
                );
            } else if has_dv && has_hdr10 {
                *score += 250;
                matched.push(MatchedFormat {
                    id: "simple:hdr_dv_fallback".to_string(),
                    name: "DV + HDR10 Hybrid".to_string(),
                    score: 250,
                });
            } else if has_hdr10_plus {
                *score += 220;
                matched.push(MatchedFormat {
                    id: "simple:hdr10_plus".to_string(),
                    name: "HDR10+".to_string(),
                    score: 220,
                });
            } else if has_hdr {
                *score += 180;
                matched.push(MatchedFormat {
                    id: "simple:hdr".to_string(),
                    name: parsed.hdr_format.as_deref().unwrap_or("HDR").to_string(),
                    score: 180,
                });
            }
        }
        "prefer_any_hdr" => {
            if has_dv {
                *score += 250;
                matched.push(MatchedFormat {
                    id: "simple:hdr_dv".to_string(),
                    name: parsed.hdr_format.as_deref().unwrap_or("DV").to_string(),
                    score: 250,
                });
            } else if has_hdr10_plus {
                *score += 220;
                matched.push(MatchedFormat {
                    id: "simple:hdr10_plus".to_string(),
                    name: "HDR10+".to_string(),
                    score: 220,
                });
            } else if has_hdr {
                *score += 180;
                matched.push(MatchedFormat {
                    id: "simple:hdr".to_string(),
                    name: parsed.hdr_format.as_deref().unwrap_or("HDR").to_string(),
                    score: 180,
                });
            }
        }
        _ => {}
    }

    // 4. 4-Way Audio Setup (matching both `DTS:X` and `DTS-X`, guarding stereo DDP 2.0)
    let channels = parsed.audio_channels.as_deref().unwrap_or("");
    let is_stereo_or_mono = matches!(channels, "2.0" | "1.0" | "2.1");
    let has_surround_channels = matches!(
        channels,
        "5.0" | "5.1" | "5.1.2" | "5.1.4" | "6.0" | "6.1" | "7.0" | "7.1" | "7.1.2" | "7.1.4" | "8.0"
    );
    let audio = parsed.audio_codec.as_deref().unwrap_or("");
    let a_low = audio.to_ascii_lowercase();
    let is_atmos = a_low.contains("atmos");
    let is_truehd = a_low.contains("truehd");
    let is_dts_x = a_low.contains("dts:x") || a_low.contains("dts-x");
    let is_dts_hd = a_low.contains("dts-hd");
    let is_pcm = a_low.contains("pcm") || a_low.contains("lpcm");
    let is_ddp_or_eac3 = a_low.contains("ddp") || a_low.contains("eac3");
    let is_multichannel_codec = is_ddp_or_eac3 || a_low == "dts" || a_low == "ac3";
    let is_lossless_object = (is_truehd && is_atmos) || is_dts_x;
    let is_lossless_bed = is_truehd || is_dts_hd || is_pcm;
    let is_ddp_atmos = is_ddp_or_eac3 && is_atmos;
    let is_surround = is_lossless_object
        || is_lossless_bed
        || is_atmos
        || (has_surround_channels && (is_multichannel_codec || !a_low.is_empty()))
        || (!is_stereo_or_mono && is_ddp_or_eac3);

    match cfg.audio_mode.trim().to_ascii_lowercase().as_str() {
        "home_theater_lossless" => {
            if is_lossless_object {
                *score += 250;
                matched.push(MatchedFormat {
                    id: "simple:surround".to_string(),
                    name: if is_dts_x { "DTS:X" } else { "TrueHD Atmos" }.to_string(),
                    score: 250,
                });
            } else if is_lossless_bed {
                *score += 200;
                matched.push(MatchedFormat {
                    id: "simple:surround".to_string(),
                    name: audio.to_string(),
                    score: 200,
                });
            } else if is_ddp_atmos || is_atmos {
                *score += 150;
                matched.push(MatchedFormat {
                    id: "simple:surround".to_string(),
                    name: "DD+ Atmos".to_string(),
                    score: 150,
                });
            } else if is_surround {
                *score += 100;
                matched.push(MatchedFormat {
                    id: "simple:surround".to_string(),
                    name: format!("Surround {channels}").trim().to_string(),
                    score: 100,
                });
            }
        }
        "streaming_surround" => {
            if is_ddp_atmos || is_lossless_object || is_atmos {
                *score += 180;
                let label = if !audio.is_empty() && !channels.is_empty() {
                    format!("{audio} {channels}")
                } else if !audio.is_empty() {
                    audio.to_string()
                } else {
                    "Atmos".to_string()
                };
                matched.push(MatchedFormat {
                    id: "simple:surround".to_string(),
                    name: label,
                    score: 180,
                });
            } else if is_surround {
                *score += 140;
                let label = if !audio.is_empty() && !channels.is_empty() {
                    format!("{audio} {channels}")
                } else if !audio.is_empty() {
                    audio.to_string()
                } else {
                    format!("Surround {channels}")
                };
                matched.push(MatchedFormat {
                    id: "simple:surround".to_string(),
                    name: label,
                    score: 140,
                });
            }
        }
        "stereo_safe" => {
            if is_truehd || is_dts_hd || is_dts_x {
                *score -= 300;
                matched.push(MatchedFormat {
                    id: "simple:avoid_lossless_audio".to_string(),
                    name: "Avoid Lossless Transcode".to_string(),
                    score: -300,
                });
            } else if a_low.contains("aac") || a_low.contains("ac3") || is_ddp_or_eac3 {
                *score += 100;
                matched.push(MatchedFormat {
                    id: "simple:direct_play_audio".to_string(),
                    name: "Direct-Play Safe Audio".to_string(),
                    score: 100,
                });
            }
        }
        _ => {}
    }

    // 5. Junk / hardcoded subs / 3D / raw disc images
    if cfg.block_junk {
        let has_unambiguous_junk_compound = upper
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|tok| {
                matches!(
                    tok,
                    "KORSUB"
                        | "HARDSUB"
                        | "HARDSUBS"
                        | "HSBS"
                        | "H-SBS"
                        | "HALF-SBS"
                        | "HALF-OU"
                        | "3D-SBS"
                        | "3D-OU"
                        | "BR-DISK"
                        | "BRDISK"
                        | "BDMV"
                        | "BD25"
                        | "BD-25"
                        | "BD50"
                        | "BD-50"
                        | "BD66"
                        | "BD100"
                        | "DVD-R"
                        | "DVDR"
                        | "DVD5"
                        | "DVD9"
                        | "BD-ISO"
                )
            });
        let has_unambiguous_junk_split = upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| {
                matches!(
                    tok,
                    "KORSUB"
                        | "HARDSUB"
                        | "HARDSUBS"
                        | "HSBS"
                        | "BRDISK"
                        | "BDMV"
                        | "BD25"
                        | "BD50"
                        | "BD66"
                        | "BD100"
                        | "DVDR"
                        | "DVD5"
                        | "DVD9"
                )
            });
        let meta_upper = post_title_metadata_region(raw_title).to_ascii_uppercase();
        let has_meta_ambiguous_junk = meta_upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| matches!(tok, "3D" | "HC" | "ISO" | "HOU" | "SAMPLE"));
        let has_iso_ext = upper.ends_with(".ISO");
        if has_unambiguous_junk_compound
            || has_unambiguous_junk_split
            || has_meta_ambiguous_junk
            || has_iso_ext
            || parsed
                .quality_modifier
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("BRDISK"))
        {
            rejections.push(
                "Blocked: Hardcoded subtitles, 3D, or raw disc image (BR-DISK/ISO)".to_string(),
            );
        }
    }
}

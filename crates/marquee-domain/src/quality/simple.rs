use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::parser::ParsedRelease;

use super::QualityTierConfig;
use super::SeaDexMatch;
use super::TierSizeLimit;
use super::scorer::{MatchedFormat, normalize_language_code_or_name};

const SIMPLE_CATALOG_JSON: &str = include_str!("../../data/simple_catalog.json");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleStageDef {
    pub id: String,
    pub label: String,
    pub short_label: String,
    pub hint: String,
    pub canonical: String,
    pub tiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleStarterPreset {
    pub id: String,
    pub label: String,
    pub desc: String,
    pub start_stage: String,
    pub target_stage: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleQuickFillTemplate {
    pub name: String,
    pub media: String,
    pub preset: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleAnimePresetDef {
    pub id: String,
    pub name: String,
    pub description: String,
    pub recommended_cutoff: String,
    pub start_stage: String,
    pub target_stage: String,
    pub config: SimpleProfileConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct SimpleSizeStrategyDef {
    pub key: String,
    pub name: String,
    pub badge: String,
    pub tagline: String,
    pub tiers: Vec<TierSizeLimit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct SimpleCatalog {
    pub version: u32,
    pub movie_stages: Vec<SimpleStageDef>,
    pub tv_stages: Vec<SimpleStageDef>,
    pub movie_presets: Vec<SimpleStarterPreset>,
    pub tv_presets: Vec<SimpleStarterPreset>,
    pub quick_fill_templates: Vec<SimpleQuickFillTemplate>,
    pub anime_presets: Vec<SimpleAnimePresetDef>,
    pub size_strategies: Vec<SimpleSizeStrategyDef>,
}

static EMBEDDED_SIMPLE_CATALOG: LazyLock<SimpleCatalog> = LazyLock::new(|| {
    serde_json::from_str(SIMPLE_CATALOG_JSON)
        .expect("embedded crates/marquee-domain/data/simple_catalog.json must be valid JSON")
});

/// Read-only embedded Simple Lifecycle Mode catalog (single source of truth for Rust & UI).
pub fn simple_catalog() -> &'static SimpleCatalog {
    &EMBEDDED_SIMPLE_CATALOG
}

/// Canonical Quality Group assignment for Simple Lifecycle Mode profiles.
///
/// Multi-tier Simple stages (such as `1080p WEB`, `4K WEB`, `720p HD` / `WEB 720p`, `SD / HDTV`,
/// and `Disc`) share an equal effective rank so every allowed tier inside a Simple target stage
/// satisfies that stage's cutoff instead of staying permanently "cutoff unmet".
///
/// Notes:
/// - For `movie` profiles, `Remux-2160p` and `Bluray-2160p` remain ungrouped because Movie
///   Simple Profiles expose `4K Blu-ray` and `4K Remux` as distinct upgrade stages.
/// - For `movie` profiles, `HDTV-720p` remains ungrouped so `"720p HD"` stays contiguous
///   (`Bluray-720p`, `WEBDL-720p`, `WEBRip-720p`) and never outranks `HDTV-1080p`.
pub fn simple_stage_group_for_tier(media_type: &str, tier_name: &str) -> Option<&'static str> {
    let is_tv = matches!(
        media_type.trim().to_ascii_lowercase().as_str(),
        "series" | "tv" | "anime"
    );

    match tier_name.trim().to_ascii_lowercase().as_str() {
        "remux-2160p" | "bluray-2160p" if is_tv => Some("Bluray 2160p"),
        "webdl-2160p" | "webrip-2160p" => Some("WEB 2160p"),
        "remux-1080p" | "bluray-1080p" => Some("Bluray 1080p"),
        "webdl-1080p" | "webrip-1080p" => Some("WEB 1080p"),
        "bluray-720p" | "webdl-720p" | "webrip-720p" => {
            Some(if is_tv { "WEB 720p" } else { "720p HD" })
        }
        "hdtv-720p" | "sd" if is_tv => Some("SD / HDTV"),
        _ => None,
    }
}

/// Apply canonical Simple Lifecycle Mode stage groups to a list of quality tiers and
/// ensure sibling tiers within any enabled Simple stage are all marked `allowed`.
pub fn apply_simple_stage_groups(media_type: &str, qualities: &mut [QualityTierConfig]) {
    for tier in qualities.iter_mut() {
        tier.group = simple_stage_group_for_tier(media_type, &tier.name).map(str::to_string);
    }

    let allowed_groups: Vec<String> = qualities
        .iter()
        .filter(|t| t.allowed)
        .filter_map(|t| t.group.as_deref())
        .map(str::to_ascii_lowercase)
        .collect();

    if !allowed_groups.is_empty() {
        for tier in qualities.iter_mut() {
            if let Some(ref g) = tier.group
                && allowed_groups.iter().any(|ag| ag == &g.to_ascii_lowercase())
            {
                tier.allowed = true;
            }
        }
    }
}

/// Curated offline fallback seed used only before the first live community feed sync.
pub const FALLBACK_BAD_GROUPS: &[&str] = &[
    "YTS", "YIFY", "MeGusta", "PSA", "GalaxyRG", "Pahe", "BONE", "SYNCOPY", "aXXo", "BrRip",
    "EVO", "FGT", "ION10", "LAMA", "NAHOM", "RARBG", "STUTTERSHIT", "Tigole", "VXT", "x0r",
];

const TRUSTED_ANIME_WEB_GROUPS: &[&str] = &[
    "SubsPlease", "Erai-raws", "ASW", "EMBER", "VARYG", "Judas", "DKB", "Tsundere-Raws",
];

/// Plain-English profile preferences used when a QualityProfile runs in Simple Lifecycle Mode
/// (bypassing external TRaSH/Profilarr Custom Format score math).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleProfileConfig {
    /// When `true`, Simple Lifecycle Mode drives scoring and ignores external CF scores.
    /// When `false`, the full TRaSH Guides / Profilarr Custom Format scoring engine runs.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// `any` | `h264` | `h265` | `h264_only`
    #[serde(default = "default_codec")]
    pub codec: String,
    /// `english_prefer` | `english_only` | `original` | `any`
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_true")]
    pub prefer_hdr: bool,
    /// Block AV1 and Dolby Vision without HDR10 fallback (prevents playback/tint issues).
    #[serde(default = "default_true")]
    pub avoid_incompatible: bool,
    #[serde(default)]
    pub prefer_surround: bool,
    #[serde(default = "default_true")]
    pub block_junk: bool,
    #[serde(default = "default_true")]
    pub block_known_bad_groups: bool,
    #[serde(default)]
    pub avoid_groups: Vec<String>,
    #[serde(default)]
    pub prefer_groups: Vec<String>,
    /// Optional curated anime preset: `"subbed_fast"` | `"dual_audio"` | `"archival_bd"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anime_preset: Option<String>,
    /// Boost SeaDex-verified Best (+3000) / Alt (+1500) releases when AniList ID is linked.
    #[serde(default)]
    pub prefer_seadex: bool,
}

fn default_true() -> bool {
    true
}

fn default_codec() -> String {
    "any".to_string()
}

fn default_language() -> String {
    "english_prefer".to_string()
}

impl Default for SimpleProfileConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            codec: default_codec(),
            language: default_language(),
            prefer_hdr: true,
            avoid_incompatible: true,
            prefer_surround: false,
            block_junk: true,
            block_known_bad_groups: true,
            avoid_groups: Vec::new(),
            prefer_groups: Vec::new(),
            anime_preset: None,
            prefer_seadex: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AnimeSimplePreset {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub recommended_cutoff: &'static str,
    pub config: SimpleProfileConfig,
}

impl SimpleProfileConfig {
    /// Curated zero-config Simple Lifecycle Mode preset for anime libraries.
    pub fn for_anime_preset(preset: &str) -> Option<Self> {
        match preset.trim().to_ascii_lowercase().as_str() {
            "subbed_fast" => Some(Self {
                enabled: true,
                codec: "any".to_string(),
                language: "any".to_string(),
                prefer_hdr: false,
                avoid_incompatible: true,
                prefer_surround: false,
                block_junk: true,
                block_known_bad_groups: true,
                avoid_groups: Vec::new(),
                prefer_groups: TRUSTED_ANIME_WEB_GROUPS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                anime_preset: Some("subbed_fast".to_string()),
                prefer_seadex: false,
            }),
            "dual_audio" => Some(Self {
                enabled: true,
                codec: "any".to_string(),
                language: "any".to_string(),
                prefer_hdr: false,
                avoid_incompatible: true,
                prefer_surround: false,
                block_junk: true,
                block_known_bad_groups: true,
                avoid_groups: Vec::new(),
                prefer_groups: TRUSTED_ANIME_WEB_GROUPS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                anime_preset: Some("dual_audio".to_string()),
                prefer_seadex: true,
            }),
            "archival_bd" => Some(Self {
                enabled: true,
                codec: "any".to_string(),
                language: "any".to_string(),
                prefer_hdr: false,
                avoid_incompatible: true,
                prefer_surround: false,
                block_junk: true,
                block_known_bad_groups: true,
                avoid_groups: Vec::new(),
                prefer_groups: Vec::new(),
                anime_preset: Some("archival_bd".to_string()),
                prefer_seadex: true,
            }),
            _ => None,
        }
    }

    /// Default mode for a profile when no explicit `SimpleProfileConfig` has been saved yet:
    /// enables Simple Lifecycle Mode for `simple` and fresh `custom` profiles, while preserving
    /// Custom Format scoring for synced (`profilarr`/`trash`), seeded (`builtin`), or CF-scored profiles.
    pub fn for_profile(source: &str, has_format_scores: bool) -> Self {
        let use_simple = source.eq_ignore_ascii_case("simple")
            || (source.eq_ignore_ascii_case("custom") && !has_format_scores);
        Self {
            enabled: use_simple,
            ..Self::default()
        }
    }
}

pub fn anime_simple_presets() -> Vec<AnimeSimplePreset> {
    vec![
        AnimeSimplePreset {
            id: "subbed_fast",
            name: "Anime — Subbed Fast (Weekly)",
            description: "Grabs trusted weekly simulcast groups (SubsPlease, Erai-raws, EMBER, Judas) immediately on air and blocks raw/low-quality uploads.",
            recommended_cutoff: "WEBDL-1080p",
            config: SimpleProfileConfig::for_anime_preset("subbed_fast").unwrap(),
        },
        AnimeSimplePreset {
            id: "dual_audio",
            name: "Anime — Subbed → Dual Audio Upgrade",
            description: "Grabs weekly subbed releases on air day, then automatically upgrades when a Dual Audio or Blu-ray release drops (+2000 Dual Audio boost).",
            recommended_cutoff: "Bluray-1080p",
            config: SimpleProfileConfig::for_anime_preset("dual_audio").unwrap(),
        },
        AnimeSimplePreset {
            id: "archival_bd",
            name: "Anime — Archival / SeaDex Best",
            description: "Prioritizes SeaDex-verified Best Blu-ray releases (+3000), 10-bit encodes, FLAC audio, and Uncensored cuts.",
            recommended_cutoff: "Bluray-1080p",
            config: SimpleProfileConfig::for_anime_preset("archival_bd").unwrap(),
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct BadGroupsFeed {
    /// `trash` | `dictionarry` | `both` | `custom`
    #[serde(default = "default_feed_source")]
    pub source: String,
    #[serde(default)]
    pub custom_url: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub last_synced_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

fn default_feed_source() -> String {
    "trash".to_string()
}

impl Default for BadGroupsFeed {
    fn default() -> Self {
        Self {
            source: default_feed_source(),
            custom_url: None,
            groups: FALLBACK_BAD_GROUPS.iter().map(|s| (*s).to_string()).collect(),
            last_synced_at: None,
            last_error: None,
        }
    }
}

fn is_metadata_boundary_token(tok_upper: &str, token_index: usize) -> bool {
    if matches!(
        tok_upper,
        "2160P"
            | "1080P"
            | "1080I"
            | "720P"
            | "576P"
            | "480P"
            | "4K"
            | "UHD"
            | "BLURAY"
            | "BDRIP"
            | "BRRIP"
            | "WEBDL"
            | "WEBRIP"
            | "HDTV"
            | "DVDRIP"
            | "DVD"
            | "REMUX"
            | "HDCAM"
            | "CAM"
            | "HDTS"
            | "TELESYNC"
            | "DVDSCR"
            | "SCREENER"
            | "WORKPRINT"
            | "X264"
            | "X265"
            | "H264"
            | "H265"
            | "HEVC"
            | "AVC"
            | "AV1"
            | "XVID"
            | "DIVX"
            | "AMZN"
            | "NF"
            | "ATVP"
            | "DSNP"
            | "HMAX"
    ) {
        return true;
    }

    // Year token (e.g. 1999, 2010, 2024) after at least one title token
    if token_index > 0
        && tok_upper.len() == 4
        && tok_upper.bytes().all(|b| b.is_ascii_digit())
        && let Ok(yr) = tok_upper.parse::<u16>()
        && (1900..=2099).contains(&yr)
    {
        return true;
    }

    // Season/Episode markers: S01E01, S01, E01, 1x01
    let bytes = tok_upper.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'S'
        && bytes[1].is_ascii_digit()
        && bytes[2..]
            .iter()
            .all(|b| b.is_ascii_digit() || *b == b'E')
    {
        return true;
    }
    if token_index > 0
        && let Some((left, right)) = tok_upper.split_once('X')
        && !left.is_empty()
        && left.len() <= 2
        && right.len() >= 2
        && right.len() <= 3
        && left.bytes().all(|b| b.is_ascii_digit())
        && right.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }

    false
}

/// Return the slice of `raw_title` starting at the first release metadata marker (year after title,
/// resolution, season/episode marker, source, or codec) so ambiguous tokens like `3D`, `HC`,
/// `ISO`, `HOU`, `SAMPLE`, or `RAW` in movie/anime titles do not cause false-positive rejections.
pub(crate) fn post_title_metadata_region(raw_title: &str) -> &str {
    let bytes = raw_title.as_bytes();
    let mut i = 0usize;
    let mut token_index = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && !bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let tok = &raw_title[start..i];
        let tok_upper = tok.to_ascii_uppercase();
        if is_metadata_boundary_token(&tok_upper, token_index) {
            return &raw_title[start..];
        }
        token_index += 1;
    }
    ""
}

fn strip_whitelisted_raw_groups(raw_title: &str) -> String {
    let mut out = String::with_capacity(raw_title.len());
    let bytes = raw_title.as_bytes();
    let lower = raw_title.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut i = 0usize;
    const PATTERNS: &[&[u8]] = &[
        b"erai-raws",
        b"erai.raws",
        b"erai_raws",
        b"erai raws",
        b"tsundere-raws",
        b"tsundere.raws",
        b"tsundere_raws",
        b"tsundere raws",
    ];
    while i < bytes.len() {
        let mut matched_len = 0usize;
        for pat in PATTERNS {
            if lower_bytes[i..].starts_with(pat) {
                let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                let end = i + pat.len();
                let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
                if before_ok && after_ok {
                    matched_len = pat.len();
                    break;
                }
            }
        }
        if matched_len > 0 {
            i += matched_len;
        } else {
            let ch = raw_title[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn slice_has_anime_raw_token(upper_slice: &str) -> bool {
    let has_token = upper_slice
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "RAW" | "RAWS" | "NOSUB"));
    has_token
        || upper_slice.contains("NO SUB")
        || upper_slice.contains("NO-SUB")
        || upper_slice.contains("NO_SUB")
}

fn has_bracketed_anime_raw_tag(cleaned: &str) -> bool {
    let mut i = 0usize;
    let bytes = cleaned.as_bytes();
    while i < bytes.len() {
        let close = match bytes[i] {
            b'[' => b']',
            b'(' => b')',
            _ => {
                i += 1;
                continue;
            }
        };
        if let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == close) {
            let inner = &cleaned[i + 1..i + 1 + rel_end];
            if slice_has_anime_raw_token(&inner.to_ascii_uppercase()) {
                return true;
            }
            i = i + 2 + rel_end;
        } else {
            i += 1;
        }
    }
    false
}

/// Evaluate plain-English Simple Lifecycle Mode rules against a parsed release.
pub fn evaluate_simple_rules(
    raw_title: &str,
    parsed: &ParsedRelease,
    cfg: &SimpleProfileConfig,
    community_bad_groups: &[String],
    original_language: Option<&str>,
    seadex_match: Option<&SeaDexMatch>,
) -> (i32, Vec<MatchedFormat>, Vec<String>) {
    let mut score = 0i32;
    let mut matched = Vec::new();
    let mut rejections = Vec::new();
    let upper = raw_title.to_ascii_uppercase();

    // 1. Video codec preference
    let codec = parsed
        .video_codec
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_h264 = codec.contains("264") || codec.contains("avc");
    let is_h265 = codec.contains("265") || codec.contains("hevc");
    let is_av1 = codec.contains("av1") || upper.contains(".AV1.") || upper.contains(" AV1 ");
    let is_other_non_h264 = !codec.is_empty() && !is_h264;

    match cfg.codec.to_ascii_lowercase().as_str() {
        "h264_only" => {
            if is_h265 || is_av1 || is_other_non_h264 {
                rejections.push(format!(
                    "Blocked: H.264 only (release uses {})",
                    parsed.video_codec.as_deref().unwrap_or("non-H.264")
                ));
            } else if is_h264 {
                score += 150;
                matched.push(MatchedFormat {
                    id: "simple:h264".to_string(),
                    name: "H.264".to_string(),
                    score: 150,
                });
            }
        }
        "h264" => {
            if is_h264 {
                score += 150;
                matched.push(MatchedFormat {
                    id: "simple:h264".to_string(),
                    name: "Prefer H.264".to_string(),
                    score: 150,
                });
            }
        }
        "h265" if is_h265 => {
            score += 150;
            matched.push(MatchedFormat {
                id: "simple:h265".to_string(),
                name: "Prefer H.265 / HEVC".to_string(),
                score: 150,
            });
        }
        _ => {}
    }

    // 2. Playback compatibility (AV1 & DV-only without HDR10 fallback)
    if cfg.avoid_incompatible {
        if is_av1 {
            rejections.push("Blocked: AV1 codec (compatibility protection)".to_string());
        }
        let hdr = parsed.hdr_format.as_deref().unwrap_or("").to_ascii_lowercase();
        let is_dv_only = (hdr.contains("dolby") || hdr == "dv") && !hdr.contains("hdr10");
        if is_dv_only {
            rejections.push(
                "Blocked: Dolby Vision without HDR10 fallback (compatibility protection)"
                    .to_string(),
            );
        }
    }

    // 3. HDR preference
    if cfg.prefer_hdr
        && let Some(hdr) = parsed.hdr_format.as_deref()
        && !hdr.trim().is_empty()
    {
        score += 200;
        matched.push(MatchedFormat {
            id: "simple:hdr".to_string(),
            name: hdr.to_string(),
            score: 200,
        });
    }

    // 4. Surround / Atmos preference (includes DTS:X and 5.1+/7.1 tracks; never rewards 2.0/1.0 stereo/mono)
    if cfg.prefer_surround {
        let channels = parsed.audio_channels.as_deref().unwrap_or("");
        let is_stereo_or_mono = matches!(channels, "2.0" | "1.0" | "2.1");
        let has_surround_channels = matches!(channels, "5.1" | "6.1" | "7.1" | "7.1.4" | "5.0");
        let audio = parsed.audio_codec.as_deref().unwrap_or("");
        let a_low = audio.to_ascii_lowercase();
        let is_object_or_hd_surround = a_low.contains("atmos")
            || a_low.contains("truehd")
            || a_low.contains("dts-hd")
            || a_low.contains("dts:x");
        let is_multichannel_codec =
            a_low.contains("ddp") || a_low.contains("eac3") || a_low == "dts" || a_low == "ac3";

        if is_object_or_hd_surround
            || (has_surround_channels && (is_multichannel_codec || !a_low.is_empty()))
            || (!is_stereo_or_mono && (a_low.contains("ddp") || a_low.contains("eac3")))
        {
            score += 150;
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
                score: 150,
            });
        }
    }

    // 5. Junk / hardcoded subs / 3D / raw disc images:
    //    - Unambiguous tokens (KORSUB, HARDSUB, HSBS, 3D-SBS, BR-DISK, BDMV, BD25/50/66/100,
    //      DVD5/9, BD-ISO) match anywhere in the release title.
    //    - Ambiguous tokens (3D, HC, ISO, HOU, SAMPLE) are restricted to the post-title metadata
    //      region so titles like "Step.Up.3D.2010.1080p.BluRay" or "Dredd.3D.2012.1080p" are
    //      never false-positived while "Avatar.2009.1080p.3D.HSBS" and "Movie.2024.1080p.HC"
    //      are reliably blocked.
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

    // 6. Language preference
    let is_dual_token = |l: &str| {
        matches!(
            l.to_ascii_lowercase().as_str(),
            "english" | "multi" | "dual" | "dual-audio" | "dual audio"
        )
    };
    let has_english = parsed.dual_audio || parsed.languages.iter().any(|l| is_dual_token(l));
    let has_foreign = parsed.languages.iter().any(|l| !is_dual_token(l));
    let has_dual_or_multi =
        parsed.dual_audio || parsed.languages.iter().any(|l| l.eq_ignore_ascii_case("Multi"));

    match cfg.language.to_ascii_lowercase().as_str() {
        "english_only" => {
            if has_foreign && !has_english {
                rejections.push(format!(
                    "Blocked: Non-English release ({})",
                    parsed.languages.join(", ")
                ));
            }
        }
        "english_prefer" => {
            if has_english || !has_foreign {
                score += 100;
                matched.push(MatchedFormat {
                    id: "simple:english_prefer".to_string(),
                    name: "Prefer English".to_string(),
                    score: 100,
                });
            }
        }
        "original" => {
            if has_dual_or_multi {
                score += 150;
                matched.push(MatchedFormat {
                    id: "simple:dual".to_string(),
                    name: "Dual / Multi Audio".to_string(),
                    score: 150,
                });
            } else if let Some(orig) = original_language.and_then(normalize_language_code_or_name)
                && parsed
                    .languages
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case(orig))
            {
                score += 150;
                matched.push(MatchedFormat {
                    id: "simple:original_lang".to_string(),
                    name: format!("Original Language ({orig})"),
                    score: 150,
                });
            }
        }
        _ => {}
    }

    // 7. Release Groups (Preferred overrides community bad-group block;
    // community bad-group blocklist applies to retail tiers SD-4K only so opt-in
    // CAM / Workprint / Telesync / Screener releases are not silently blocked).
    let is_pre_retail = parsed.quality_source.as_deref().is_some_and(|s| {
        s.eq_ignore_ascii_case("CAM") || s.eq_ignore_ascii_case("Telesync")
    });
    if let Some(group) = parsed
        .release_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let is_preferred = cfg
            .prefer_groups
            .iter()
            .any(|g| g.trim().eq_ignore_ascii_case(group));
        let is_explicit_avoid = cfg
            .avoid_groups
            .iter()
            .any(|g| g.trim().eq_ignore_ascii_case(group));
        let is_community_bad = !is_pre_retail
            && cfg.block_known_bad_groups
            && community_bad_groups
                .iter()
                .any(|g| g.trim().eq_ignore_ascii_case(group));

        if is_explicit_avoid {
            rejections.push(format!("Blocked release group: {group}"));
        } else if is_preferred {
            score += 300;
            matched.push(MatchedFormat {
                id: format!("simple:group:{group}"),
                name: format!("Favorite Group ({group})"),
                score: 300,
            });
        } else if is_community_bad {
            rejections.push(format!("Blocked low-quality release group ({group})"));
        }
    }

    // 7b. Prefer untouched WEB-DL over re-encoded WEBRip when both share a WEB quality group.
    if parsed
        .quality_source
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("WEB-DL"))
    {
        score += 50;
        matched.push(MatchedFormat {
            id: "simple:webdl".to_string(),
            name: "WEB-DL".to_string(),
            score: 50,
        });
    }

    // 8. Anime Simple Lifecycle Presets & Native SeaDex Scoring
    let effective_dual_audio = parsed.dual_audio || seadex_match.is_some_and(|s| s.dual_audio);
    let is_dual_audio_preset = cfg
        .anime_preset
        .as_deref()
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("dual_audio"));

    if let Some(preset) = cfg
        .anime_preset
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // Strip whitelisted `Erai-raws` / `Tsundere-Raws` group occurrences anywhere in the title
        // (leading `[Erai-raws]`, trailing `[Erai-raws]`, or `-Erai-raws`), then check bracketed/
        // parenthesized tags (`[RAW]`, `(RAW)`, `[RAWS]`, `[NOSUB]`, `[NO SUB]`) and the
        // post-title metadata region so anime titles containing "Raw" (e.g. "Raw Hero") stay safe
        // while `[Erai-raws] Show - 01 [RAW]` and `[Leopard-Raws]` are still blocked.
        let cleaned = strip_whitelisted_raw_groups(raw_title);
        let meta_upper = post_title_metadata_region(&cleaned).to_ascii_uppercase();
        let is_raw_only =
            has_bracketed_anime_raw_tag(&cleaned) || slice_has_anime_raw_token(&meta_upper);
        if is_raw_only {
            rejections.push("Blocked: Raw anime release without subtitles".to_string());
        }

        match preset.to_ascii_lowercase().as_str() {
            "subbed_fast" => {
                if parsed.bit_depth == Some(10) {
                    score += 100;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit".to_string(),
                        name: "10-bit".to_string(),
                        score: 100,
                    });
                }
            }
            "dual_audio" => {
                if effective_dual_audio {
                    score += 2000;
                    matched.push(MatchedFormat {
                        id: "simple:anime_dual_audio".to_string(),
                        name: "Anime Dual Audio".to_string(),
                        score: 2000,
                    });
                }
                if parsed.uncensored {
                    score += 150;
                    matched.push(MatchedFormat {
                        id: "simple:anime_uncensored".to_string(),
                        name: "Uncensored".to_string(),
                        score: 150,
                    });
                }
                if parsed.bit_depth == Some(10) {
                    score += 100;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit".to_string(),
                        name: "10-bit".to_string(),
                        score: 100,
                    });
                }
            }
            "archival_bd" => {
                if parsed.bit_depth == Some(10) {
                    score += 250;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit".to_string(),
                        name: "10-bit".to_string(),
                        score: 250,
                    });
                }
                if parsed.uncensored {
                    score += 200;
                    matched.push(MatchedFormat {
                        id: "simple:anime_uncensored".to_string(),
                        name: "Uncensored".to_string(),
                        score: 200,
                    });
                }
                if effective_dual_audio {
                    score += 200;
                    matched.push(MatchedFormat {
                        id: "simple:anime_dual_audio".to_string(),
                        name: "Anime Dual Audio".to_string(),
                        score: 200,
                    });
                }
                if parsed
                    .audio_codec
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case("FLAC"))
                {
                    score += 150;
                    matched.push(MatchedFormat {
                        id: "simple:anime_flac".to_string(),
                        name: "FLAC Audio".to_string(),
                        score: 150,
                    });
                }
            }
            _ => {}
        }
    }

    let boost_seadex = cfg.prefer_seadex;
    // In `dual_audio` preset, only grant SeaDex bonuses to Dual Audio releases so a subbed-only
    // SeaDex Best release never outranks or prematurely cuts off a true Dual Audio upgrade.
    let allow_seadex_boost = boost_seadex && (!is_dual_audio_preset || effective_dual_audio);
    if allow_seadex_boost && let Some(sd) = seadex_match {
        if sd.is_best {
            score += 3000;
            matched.push(MatchedFormat {
                id: "simple:seadex_best".to_string(),
                name: "SeaDex Best".to_string(),
                score: 3000,
            });
        } else {
            score += 1500;
            matched.push(MatchedFormat {
                id: "simple:seadex_alt".to_string(),
                name: "SeaDex Alt".to_string(),
                score: 1500,
            });
        }
    }

    (score, matched, rejections)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_release_name;
    use crate::quality::default_all_tiers;

    #[test]
    fn movie_stage_groups_accept_plural_movies_and_keep_hdtv_1080p_above_720p() {
        assert_eq!(
            simple_stage_group_for_tier("movies", "WEBDL-720p"),
            Some("720p HD")
        );
        assert_eq!(simple_stage_group_for_tier("movie", "HDTV-720p"), None);
        assert_eq!(simple_stage_group_for_tier("series", "HDTV-720p"), Some("SD / HDTV"));

        let mut tiers = default_all_tiers(true);
        apply_simple_stage_groups("movie", &mut tiers);
        let r_1080 = crate::quality::effective_quality_rank(&tiers, "HDTV-1080p").unwrap();
        let r_720 = crate::quality::effective_quality_rank(&tiers, "HDTV-720p").unwrap();
        assert!(
            r_1080 < r_720,
            "HDTV-1080p ({r_1080}) must outrank HDTV-720p ({r_720}) in Movie Simple Profiles"
        );
    }

    #[test]
    fn surround_junk_and_anime_raw_rules_evaluate_accurately() {
        let cfg = SimpleProfileConfig {
            prefer_surround: true,
            ..SimpleProfileConfig::default()
        };

        let dts_x = parse_release_name("Movie.2024.2160p.BluRay.DTS:X.7.1.x265-GRP");
        let (_, m_dtsx, _) = evaluate_simple_rules(
            "Movie.2024.2160p.BluRay.DTS:X.7.1.x265-GRP",
            &dts_x,
            &cfg,
            &[],
            None,
            None,
        );
        assert!(m_dtsx.iter().any(|m| m.id == "simple:surround"));

        let ddp20 = parse_release_name("Movie.2024.1080p.WEB-DL.DDP2.0.x264-GRP");
        let (_, m_ddp20, _) = evaluate_simple_rules(
            "Movie.2024.1080p.WEB-DL.DDP2.0.x264-GRP",
            &ddp20,
            &cfg,
            &[],
            None,
            None,
        );
        assert!(
            !m_ddp20.iter().any(|m| m.id == "simple:surround"),
            "DDP 2.0 stereo must not receive surround bonus"
        );

        let junk = parse_release_name("Movie.2024.1080p.WEB-DL.3D-SBS.HARDSUB-GRP");
        let (_, _, rej) = evaluate_simple_rules(
            "Movie.2024.1080p.WEB-DL.3D-SBS.HARDSUB-GRP",
            &junk,
            &cfg,
            &[],
            None,
            None,
        );
        assert!(!rej.is_empty());

        // Anime raw check allows [Erai.raws] normal subbed episode, but blocks [Erai-raws] ... [RAW]
        let anime_cfg = SimpleProfileConfig::for_anime_preset("subbed_fast").unwrap();
        let erai_dot = parse_release_name("[Erai.raws] Frieren - 01 [1080p].mkv");
        let (_, _, rej_dot) = evaluate_simple_rules(
            "[Erai.raws] Frieren - 01 [1080p].mkv",
            &erai_dot,
            &anime_cfg,
            &[],
            None,
            None,
        );
        assert!(rej_dot.is_empty(), "[Erai.raws] must not be blocked as raw");

        let erai_raw = parse_release_name("[Erai-raws] Frieren - 01 [1080p][RAW].mkv");
        let (_, _, rej_raw) = evaluate_simple_rules(
            "[Erai-raws] Frieren - 01 [1080p][RAW].mkv",
            &erai_raw,
            &anime_cfg,
            &[],
            None,
            None,
        );
        assert!(!rej_raw.is_empty(), "[Erai-raws] ... [RAW] must be blocked");
    }

    #[test]
    fn anime_dual_audio_preset_honors_seadex_dual_audio_and_blocks_subbed_only_hijack() {
        let dual_cfg = SimpleProfileConfig::for_anime_preset("dual_audio").unwrap();

        let subbed_best = SeaDexMatch {
            is_best: true,
            dual_audio: false,
            release_group: Some("SCY".to_string()),
            matched_by: "group".to_string(),
            notes: None,
        };
        let p_sub = parse_release_name("[SCY] Frieren - 01 [1080p BluRay].mkv");
        let (sub_score, _, _) = evaluate_simple_rules(
            "[SCY] Frieren - 01 [1080p BluRay].mkv",
            &p_sub,
            &dual_cfg,
            &[],
            None,
            Some(&subbed_best),
        );

        let dual_best = SeaDexMatch {
            is_best: true,
            dual_audio: true,
            release_group: Some("Judas".to_string()),
            matched_by: "group".to_string(),
            notes: None,
        };
        let p_dual = parse_release_name("[Judas] Frieren - 01 [1080p BluRay].mkv");
        let (dual_score, _, _) = evaluate_simple_rules(
            "[Judas] Frieren - 01 [1080p BluRay].mkv",
            &p_dual,
            &dual_cfg,
            &[],
            None,
            Some(&dual_best),
        );

        assert!(
            sub_score < 2000,
            "subbed-only SeaDex Best must not outscore Dual Audio ({sub_score})"
        );
        assert!(
            dual_score >= 5000,
            "SeaDex dual_audio=true must award both Dual Audio and SeaDex Best ({dual_score})"
        );
    }

    #[test]
    fn archival_bd_honors_unchecked_prefer_seadex() {
        let mut archival_cfg = SimpleProfileConfig::for_anime_preset("archival_bd").unwrap();
        archival_cfg.prefer_seadex = false;

        let seadex_best = SeaDexMatch {
            is_best: true,
            dual_audio: false,
            release_group: Some("SCY".to_string()),
            matched_by: "group".to_string(),
            notes: None,
        };
        let parsed = parse_release_name("[SCY] Frieren - 01 [1080p BluRay 10bit FLAC].mkv");
        let (score, matched, rejections) = evaluate_simple_rules(
            "[SCY] Frieren - 01 [1080p BluRay 10bit FLAC].mkv",
            &parsed,
            &archival_cfg,
            &[],
            None,
            Some(&seadex_best),
        );
        assert!(rejections.is_empty());
        assert!(
            !matched.iter().any(|m| m.id.starts_with("simple:seadex_")),
            "archival_bd with prefer_seadex=false must not award SeaDex bonus"
        );
        assert!(score < 1000, "unexpected SeaDex boost: {score}");
    }

    #[test]
    fn block_junk_allows_title_3d_and_blocks_post_title_metadata_junk() {
        let cfg = SimpleProfileConfig::default();

        for safe in [
            "Step.Up.3D.2010.1080p.BluRay.x264-GRP",
            "Dredd.3D.2012.1080p.BluRay.x264-GRP",
            "HC.2024.1080p.WEB-DL.x264-GRP",
            "The.ISO.2024.1080p.BluRay.x264-GRP",
        ] {
            let parsed = parse_release_name(safe);
            let (_, _, rej) = evaluate_simple_rules(safe, &parsed, &cfg, &[], None, None);
            assert!(rej.is_empty(), "title '{safe}' must not be blocked: {rej:?}");
        }

        for blocked in [
            "Avatar.2009.1080p.3D.HSBS.BluRay.x264-GRP",
            "Avatar.2009.1080p.3D.BluRay.x264-GRP",
            "Movie.2024.1080p.HC.WEBRip.x264-GRP",
            "Movie.2024.1080p.HOU.BluRay.x264-GRP",
            "Movie.2024.1080p.BluRay.ISO-GRP",
            "Movie.2024.1080p.BluRay.SAMPLE-GRP",
        ] {
            let parsed = parse_release_name(blocked);
            let (_, _, rej) = evaluate_simple_rules(blocked, &parsed, &cfg, &[], None, None);
            assert!(!rej.is_empty(), "junk release '{blocked}' must be blocked");
        }
    }

    #[test]
    fn anime_raw_allows_trailing_erai_and_tsundere_and_title_raw_while_blocking_true_raws() {
        let anime_cfg = SimpleProfileConfig::for_anime_preset("subbed_fast").unwrap();

        for safe in [
            "[Erai-raws] Frieren - 01 [1080p].mkv",
            "Frieren - 01 [1080p][Erai-raws].mkv",
            "Frieren.S01E01.1080p.WEB-DL.AAC2.0.H.264-Erai-raws.mkv",
            "Frieren - 01 [1080p][Tsundere-Raws].mkv",
            "Frieren.S01E01.1080p.WEB-DL-Tsundere-Raws.mkv",
            "[SubsPlease] Raw Hero - 01 (1080p) [12345678].mkv",
        ] {
            let parsed = parse_release_name(safe);
            let (_, _, rej) = evaluate_simple_rules(safe, &parsed, &anime_cfg, &[], None, None);
            assert!(rej.is_empty(), "anime release '{safe}' must not be blocked: {rej:?}");
        }

        for blocked in [
            "[Erai-raws] Frieren - 01 [1080p][RAW].mkv",
            "[Erai-raws] Frieren - 01 (1080p) (RAW).mkv",
            "[Leopard-Raws] Frieren - 01 (MX 1280x720 x264 AAC).mp4",
            "Frieren.S01E01.1080p.WEB-DL.NOSUB-GRP.mkv",
            "[Group] Frieren - 01 [1080p][NO SUB].mkv",
            "Frieren.S01E01.1080p.WEB-DL.RAW-GRP.mkv",
        ] {
            let parsed = parse_release_name(blocked);
            let (_, _, rej) = evaluate_simple_rules(blocked, &parsed, &anime_cfg, &[], None, None);
            assert!(!rej.is_empty(), "raw anime release '{blocked}' must be blocked");
        }
    }

    #[test]
    fn embedded_simple_catalog_parses_and_fixes_movie_720p_drift() {
        let cat = simple_catalog();
        assert_eq!(cat.version, 1);
        let m720 = cat.movie_stages.iter().find(|s| s.id == "720p").unwrap();
        assert!(
            !m720.tiers.iter().any(|t| t.eq_ignore_ascii_case("HDTV-720p")),
            "Movie 720p HD stage must not contain HDTV-720p"
        );
        assert_eq!(cat.anime_presets.len(), 3);
        assert_eq!(cat.size_strategies.len(), 4);
        for strat in &cat.size_strategies {
            assert_eq!(strat.tiers.len(), 16, "size strategy '{}' must include all 16 tiers", strat.key);
        }
    }
}

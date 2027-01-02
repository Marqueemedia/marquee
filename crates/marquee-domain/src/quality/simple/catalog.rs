//! Embedded Simple Lifecycle Mode catalog definitions, anime presets, and offline bad-group seed.
//!
//! Owns `SimpleCatalog` and its JSON-backed loader (`simple_catalog()`), `anime_simple_presets()`,
//! `FALLBACK_BAD_GROUPS`, and `COMPACT_SAFE_ENCODER_GROUPS`. Does *not* own rule scoring (`rules/`)
//! or live feed fetching (`marquee-integrations::quality_sync`). Invariant: `data/simple_catalog.json`
//! is the single source of truth for Rust and UI stage groups, presets, and size curves.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{AnimeSimplePreset, SimpleProfileConfig};
use crate::quality::TierSizeLimit;

const SIMPLE_CATALOG_JSON: &str = include_str!("../../../data/simple_catalog.json");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleStageDef {
    pub id: String,
    pub label: String,
    pub short_label: String,
    pub hint: String,
    pub canonical: String,
    pub tiers: Vec<String>,
    /// Optional subset of `tiers` enabled by default when toggling this stage on (keeps
    /// `Remux-1080p` / TV `Remux-2160p` unchecked unless the user opts into Lossless Remuxes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_allowed_tiers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleStarterPreset {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_label: Option<String>,
    pub desc: String,
    pub start_stage: String,
    pub target_stage: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleQuickFillTemplate {
    pub name: String,
    pub media: String,
    pub preset: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleAnimePresetDef {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_label: Option<String>,
    pub description: String,
    pub recommended_cutoff: String,
    pub start_stage: String,
    pub target_stage: String,
    pub config: SimpleProfileConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct ScopedSizeTiers {
    pub movie: Vec<TierSizeLimit>,
    pub tv_weekly: Vec<TierSizeLimit>,
    pub tv_daily: Vec<TierSizeLimit>,
    pub anime: Vec<TierSizeLimit>,
}

impl ScopedSizeTiers {
    pub fn for_scope(&self, scope: &str) -> &[TierSizeLimit] {
        match scope.trim().to_ascii_lowercase().as_str() {
            "tv_daily" | "daily" => &self.tv_daily,
            "tv_weekly" | "tv" | "series" => &self.tv_weekly,
            "anime" | "anime_series" | "anime_movie" => &self.anime,
            _ => &self.movie,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct SimpleSizeStrategyDef {
    pub key: String,
    pub name: String,
    pub badge: String,
    pub tagline: String,
    pub tiers: Vec<TierSizeLimit>,
    pub tiers_by_scope: ScopedSizeTiers,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct SimpleCatalog {
    pub version: u32,
    pub movie_stages: Vec<SimpleStageDef>,
    pub tv_stages: Vec<SimpleStageDef>,
    pub daily_tv_stages: Vec<SimpleStageDef>,
    pub movie_presets: Vec<SimpleStarterPreset>,
    pub tv_presets: Vec<SimpleStarterPreset>,
    pub quick_fill_templates: Vec<SimpleQuickFillTemplate>,
    pub anime_presets: Vec<SimpleAnimePresetDef>,
    pub compact_safe_groups: Vec<String>,
    pub supported_languages: Vec<String>,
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

/// Curated offline fallback seed used only before the first live community feed sync.
pub const FALLBACK_BAD_GROUPS: &[&str] = &[
    "YTS", "YIFY", "MeGusta", "PSA", "GalaxyRG", "Pahe", "BONE", "SYNCOPY", "aXXo", "BrRip",
    "EVO", "FGT", "ION10", "LAMA", "NAHOM", "RARBG", "STUTTERSHIT", "Tigole", "VXT", "x0r",
];

/// Reputable compact-x265 and fast-TV release groups automatically exempted from the community
/// bad-groups list when a profile uses `compact`, `h265`, or `tv_daily` (unless explicitly listed
/// in `avoid_groups`).
pub const COMPACT_SAFE_ENCODER_GROUPS: &[&str] = &[
    "Tigole", "QxR", "PSA", "MeGusta", "GalaxyRG", "GalaxyTV", "mSD", "SYNCOPY", "RARBG", "VXT",
    "ION10", "RMTeam", "Pahe",
];

pub fn anime_simple_presets() -> Vec<AnimeSimplePreset> {
    simple_catalog()
        .anime_presets
        .iter()
        .map(|preset| AnimeSimplePreset {
            id: preset.id.as_str(),
            name: preset.name.as_str(),
            default_label: preset.default_label.as_deref(),
            description: preset.description.as_str(),
            recommended_cutoff: preset.recommended_cutoff.as_str(),
            config: preset.config.clone(),
        })
        .collect()
}

/// Derives a concise default version label from a quality profile name by stripping common
/// media-type prefixes/suffixes, removing control characters, and clamping to 64 characters.
pub fn derive_default_label_from_profile_name(name: &str) -> Option<String> {
    const PREFIXES: &[&str] = &[
        "movies — ",
        "movies - ",
        "tv — ",
        "tv - ",
        "anime — ",
        "anime - ",
    ];
    const SUFFIXES: &[&str] = &[
        " — movies",
        " - movies",
        " (movies)",
        " — tv",
        " - tv",
        " (tv)",
        " — anime",
        " - anime",
        " (anime)",
    ];

    let mut cleaned: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let lower = cleaned.to_ascii_lowercase();
    for prefix in PREFIXES {
        if lower.starts_with(prefix) {
            let cut = prefix.len();
            if cleaned.is_char_boundary(cut) {
                cleaned = cleaned[cut..].trim().to_string();
            }
            break;
        }
    }
    let lower = cleaned.to_ascii_lowercase();
    for suffix in SUFFIXES {
        if lower.ends_with(suffix) {
            let keep = lower.len() - suffix.len();
            if cleaned.is_char_boundary(keep) {
                cleaned = cleaned[..keep].trim().to_string();
            }
            break;
        }
    }
    let clamped: String = cleaned.chars().take(64).collect::<String>().trim().to_string();
    (!clamped.is_empty()).then_some(clamped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starter_catalog_presets_all_carry_curated_default_labels() {
        let cat = simple_catalog();
        for preset in cat.movie_presets.iter().chain(cat.tv_presets.iter()) {
            let lbl = preset
                .default_label
                .as_deref()
                .expect("starter preset must have default_label");
            assert!(!lbl.trim().is_empty(), "preset {} has empty default_label", preset.id);
            assert!(lbl.chars().count() <= 64);
        }
        for tpl in &cat.quick_fill_templates {
            assert!(
                tpl.default_label
                    .as_deref()
                    .is_some_and(|l| !l.trim().is_empty()),
                "template {} missing default_label",
                tpl.name
            );
        }
        for ap in &cat.anime_presets {
            assert!(
                ap.default_label
                    .as_deref()
                    .is_some_and(|l| !l.trim().is_empty()),
                "anime preset {} missing default_label",
                ap.id
            );
        }
    }

    #[test]
    fn derive_default_label_strips_media_prefixes_and_suffixes() {
        assert_eq!(
            derive_default_label_from_profile_name("Movies — 4K HDR").as_deref(),
            Some("4K HDR")
        );
        assert_eq!(
            derive_default_label_from_profile_name("TV - Weekly 1080p").as_deref(),
            Some("Weekly 1080p")
        );
        assert_eq!(
            derive_default_label_from_profile_name("Kids & Family — Movies").as_deref(),
            Some("Kids & Family")
        );
        assert_eq!(
            derive_default_label_from_profile_name("Watch ASAP (Movies)").as_deref(),
            Some("Watch ASAP")
        );
        assert_eq!(derive_default_label_from_profile_name("   \n\t  "), None);
        let long = format!("Movies — {}", "A".repeat(80));
        let derived = derive_default_label_from_profile_name(&long).unwrap();
        assert_eq!(derived.chars().count(), 64);

        // Non-ASCII characters whose Unicode lowercase changes UTF-8 byte length must not truncate.
        assert_eq!(
            derive_default_label_from_profile_name("GROẞE KLASSIKER — Movies").as_deref(),
            Some("GROẞE KLASSIKER")
        );
        assert_eq!(
            derive_default_label_from_profile_name("İİİİ — Movies").as_deref(),
            Some("İİİİ")
        );
        assert_eq!(
            derive_default_label_from_profile_name("İİ — Movies").as_deref(),
            Some("İİ")
        );
    }
}

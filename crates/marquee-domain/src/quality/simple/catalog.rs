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
            description: preset.description.as_str(),
            recommended_cutoff: preset.recommended_cutoff.as_str(),
            config: preset.config.clone(),
        })
        .collect()
}

//! Interactive release scoring and draft quality profile simulation HTTP routes (`/quality/evaluate`, `/quality/simulate`).
//!
//! Validates bounded release titles, indexer flags, and draft profile inputs, delegating evaluation
//! and simulation runs to `marquee-core::quality` without mutating persisted state.
//! Invariants: requires `AuthUser` with `library.view`.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_domain::quality::{
    ProfileOutcomeSummary, QualityProfile, QualityTierConfig, ReleaseEvaluation, ScoreContext,
    SimpleProfileConfig, SimulatedReleaseVerdict,
};
use marquee_domain::{CustomFormatId, ProfileMode, QualityProfileId, VirtualMediaType};

use super::{
    MAX_FORMAT_SCORES, MAX_INDEXER_FLAGS, MAX_QUALITIES, MAX_RELEASE_TITLE_LEN, default_true,
    validate_vec_bound,
};
use crate::error::ApiError;
use crate::middleware::{RequireLibraryView, ServerState};

#[derive(Debug, Deserialize, ToSchema)]
pub struct EvaluateReleaseBody {
    pub quality_profile_id: QualityProfileId,
    pub release_title: String,
    pub size_bytes: Option<u64>,
    pub runtime_mins: Option<i32>,
    pub indexer_flags: Option<Vec<String>>,
    #[serde(default)]
    pub original_language: Option<String>,
}

fn default_any_language() -> String {
    "any".to_string()
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DraftProfileBody {
    pub name: String,
    pub media_type: VirtualMediaType,
    #[serde(default = "default_any_language")]
    pub language: String,
    #[serde(default)]
    pub mode: Option<ProfileMode>,
    #[serde(default = "default_true")]
    pub upgrade_allowed: bool,
    pub cutoff_quality: String,
    #[serde(default)]
    pub min_format_score: i32,
    #[serde(default)]
    pub cutoff_format_score: i32,
    #[serde(default)]
    pub min_upgrade_increment: i32,
    #[serde(default)]
    pub qualities: Vec<QualityTierConfig>,
    #[serde(default)]
    pub format_scores: BTreeMap<CustomFormatId, i32>,
    #[serde(default)]
    pub simple_config: Option<SimpleProfileConfig>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SimulateProfileBody {
    pub draft_profile: DraftProfileBody,
    pub custom_release_title: Option<String>,
    pub custom_size_gb: Option<f64>,
    pub runtime_mins: Option<i32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SimulationResponse {
    pub summary: ProfileOutcomeSummary,
    pub best_pick: Option<SimulatedReleaseVerdict>,
    pub releases: Vec<SimulatedReleaseVerdict>,
    pub effective_cutoff_format_score: i32,
}

#[utoipa::path(
    post,
    path = "/quality/evaluate",
    tag = "Quality",
    request_body = EvaluateReleaseBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Release evaluation score and matched formats", body = ReleaseEvaluation))
)]
async fn evaluate_release(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Json(body): Json<EvaluateReleaseBody>,
) -> Result<Json<ReleaseEvaluation>, ApiError> {
    principal.require_permission("library.view")?;
    if body.release_title.trim().is_empty()
        || body.release_title.chars().count() > MAX_RELEASE_TITLE_LEN
    {
        return Err(ApiError::validation(
            "release_title",
            format!(
                "release_title must be non-empty and at most {MAX_RELEASE_TITLE_LEN} characters"
            ),
        ));
    }
    let flags = body.indexer_flags.unwrap_or_default();
    validate_vec_bound("indexer_flags", flags.len(), MAX_INDEXER_FLAGS)?;
    let ctx = ScoreContext {
        size_bytes: body.size_bytes,
        runtime_mins: body.runtime_mins,
        indexer_flags: &flags,
        original_language: body.original_language.as_deref(),
        ..Default::default()
    };
    let eval = state
        .runtime
        .quality
        .score_release_for_profile(body.quality_profile_id, &body.release_title, &ctx)
        .await?;
    Ok(Json(eval))
}

#[utoipa::path(
    post,
    path = "/quality/simulate",
    tag = "Quality",
    request_body = SimulateProfileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Live draft quality profile simulation", body = SimulationResponse))
)]
async fn simulate_profile(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Json(body): Json<SimulateProfileBody>,
) -> Result<Json<SimulationResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let dp = body.draft_profile;
    validate_vec_bound("draft_profile.qualities", dp.qualities.len(), MAX_QUALITIES)?;
    validate_vec_bound(
        "draft_profile.format_scores",
        dp.format_scores.len(),
        MAX_FORMAT_SCORES,
    )?;
    if let Some(ref title) = body.custom_release_title
        && title.chars().count() > MAX_RELEASE_TITLE_LEN
    {
        return Err(ApiError::validation(
            "custom_release_title",
            format!("custom_release_title must be at most {MAX_RELEASE_TITLE_LEN} characters"),
        ));
    }
    if let Some(size_gb) = body.custom_size_gb
        && (!size_gb.is_finite() || size_gb < 0.0)
    {
        return Err(ApiError::validation(
            "custom_size_gb",
            "custom_size_gb must be a finite non-negative number",
        ));
    }
    let is_simple = dp.mode == Some(ProfileMode::Simple)
        || dp.simple_config.as_ref().is_some_and(|c| c.enabled);
    let simple_config = if is_simple {
        let mut cfg = dp.simple_config.unwrap_or_default();
        cfg.enabled = true;
        Some(cfg)
    } else {
        dp.simple_config.map(|mut c| {
            c.enabled = false;
            c
        })
    };
    let domain_profile = QualityProfile {
        id: QualityProfileId::new(0),
        name: dp.name,
        media_type: dp.media_type.as_str().to_string(),
        language: dp.language,
        upgrade_allowed: dp.upgrade_allowed,
        cutoff_quality: dp.cutoff_quality,
        min_format_score: dp.min_format_score,
        cutoff_format_score: dp.cutoff_format_score,
        min_upgrade_increment: dp.min_upgrade_increment.max(1),
        qualities: dp.qualities,
        format_scores: dp.format_scores,
        source: if is_simple {
            "simple".to_string()
        } else {
            "custom".to_string()
        },
        external_id: None,
        simple_config,
    };
    let effective_cutoff_format_score = domain_profile.effective_cutoff_format_score();
    let sim = state
        .runtime
        .quality
        .simulate_draft_profile(
            &domain_profile,
            body.custom_release_title.as_deref(),
            body.custom_size_gb,
            body.runtime_mins,
        )
        .await?;
    Ok(Json(SimulationResponse {
        summary: sim.summary,
        best_pick: sim.best_pick,
        releases: sim.releases,
        effective_cutoff_format_score,
    }))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(evaluate_release))
        .routes(routes!(simulate_profile))
}

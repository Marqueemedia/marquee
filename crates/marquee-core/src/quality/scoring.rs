//! Release scoring orchestration, community bad-groups feed storage, and draft profile simulation.
//!
//! Owns `score_releases_with_ruleset`, `score_release_for_profile`, `get_bad_groups_feed`,
//! `save_bad_groups_feed`, `active_bad_groups`, and `simulate_draft_profile`. Does *not* own pure
//! scoring algorithms (`marquee_domain::quality`) or profile CRUD (`quality::profiles`).
//! Invariants: candidate batches `>= 16` offload regex evaluation to `spawn_blocking`; bad-groups
//! penalties respect `AutomationSettings.bad_groups_enabled` and fall back to built-in seeds.

use std::sync::Arc;

use marquee_domain::QualityProfileId;
use marquee_domain::quality::{
    BadGroupsFeed, CompiledRuleset, CustomFormat, FALLBACK_BAD_GROUPS, QualityProfile,
    ReleaseEvaluation, ScoreContext, SeaDexMatch, SimulationResponse as DomainSimulationResponse,
    score_release_with_context, simulate_profile_with_scenario,
};

use super::{BAD_GROUPS_SCHEMA_VERSION, CONFIG_KEY_BAD_GROUPS_FEED, QualityService};
use crate::error::CoreError;

/// Minimum candidate batch size at which bulk release regex scoring is offloaded to
/// `tokio::task::spawn_blocking` so large indexer result sets never block async worker threads.
pub(crate) const BULK_SCORE_BLOCKING_THRESHOLD: usize = 16;

/// Owned candidate input for bulk release scoring across async/blocking boundaries.
#[derive(Debug, Clone, Default)]
pub(crate) struct BulkScoreCandidate {
    pub raw_title: String,
    pub size_bytes: Option<u64>,
    pub runtime_mins: Option<i32>,
    pub indexer_flags: Vec<String>,
    pub original_language: Option<String>,
    pub release_year: Option<i32>,
    pub seadex_match: Option<SeaDexMatch>,
    pub seadex_best_bonus: Option<i32>,
    pub seadex_preferred_bonus: Option<i32>,
    pub is_anime_content: bool,
    pub is_daily_series: bool,
    pub languages_explicit: bool,
}

fn evaluate_candidates_sync(
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
    community_bad_groups: &[String],
    candidates: &[BulkScoreCandidate],
) -> Vec<ReleaseEvaluation> {
    candidates
        .iter()
        .map(|cand| {
            let ctx = ScoreContext {
                size_bytes: cand.size_bytes,
                runtime_mins: cand.runtime_mins,
                indexer_flags: &cand.indexer_flags,
                original_language: cand.original_language.as_deref(),
                release_year: cand.release_year,
                community_bad_groups,
                seadex_match: cand.seadex_match.as_ref(),
                seadex_best_bonus: cand.seadex_best_bonus,
                seadex_preferred_bonus: cand.seadex_preferred_bonus,
                skip_unscored_cfs: true,
                quality_tier_override: None,
                is_anime_content: cand.is_anime_content,
                is_daily_series: cand.is_daily_series,
                languages_explicit: cand.languages_explicit,
            };
            score_release_with_context(&cand.raw_title, profile, ruleset, &ctx)
        })
        .collect()
}

impl QualityService {
    /// Score a batch of candidate releases against a pre-loaded profile and compiled ruleset.
    /// Offloads regex evaluation to `tokio::task::spawn_blocking` when `candidates.len() >= 16`.
    pub(crate) async fn score_releases_with_ruleset(
        profile: QualityProfile,
        ruleset: Arc<CompiledRuleset>,
        community_bad_groups: Vec<String>,
        candidates: Vec<BulkScoreCandidate>,
    ) -> Result<Vec<ReleaseEvaluation>, CoreError> {
        if candidates.len() >= BULK_SCORE_BLOCKING_THRESHOLD {
            tokio::task::spawn_blocking(move || {
                evaluate_candidates_sync(&profile, &ruleset, &community_bad_groups, &candidates)
            })
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Bulk scoring task panicked: {e}")))
        } else {
            Ok(evaluate_candidates_sync(
                &profile,
                &ruleset,
                &community_bad_groups,
                &candidates,
            ))
        }
    }

    /// Score a batch of candidate releases against a stored quality profile, offloading batches of
    /// `>= 16` candidates to `tokio::task::spawn_blocking`.
    #[allow(dead_code)] // Ready for bulk search/RSS callers
    pub(crate) async fn score_releases_for_profile(
        &self,
        profile_id: QualityProfileId,
        candidates: Vec<BulkScoreCandidate>,
    ) -> Result<Vec<ReleaseEvaluation>, CoreError> {
        let profile = self.get_effective_domain_profile(profile_id).await?;
        let ruleset = self.compiled_ruleset().await?;
        let bad_groups = self.active_bad_groups().await;
        Self::score_releases_with_ruleset(profile, ruleset, bad_groups, candidates).await
    }

    pub async fn active_seadex_bonuses(&self) -> (Option<i32>, Option<i32>) {
        let Some(ref store) = self.config_store else {
            return (None, None);
        };
        match store
            .get_json::<crate::settings::AutomationSettings>(
                crate::settings::CONFIG_KEY_AUTOMATION,
            )
            .await
        {
            Ok(Some((_, auto))) => (
                Some(auto.seadex_best_bonus),
                Some(auto.seadex_preferred_bonus),
            ),
            _ => (None, None),
        }
    }

    pub async fn score_release_for_profile(
        &self,
        profile_id: QualityProfileId,
        raw_title: &str,
        ctx: &ScoreContext<'_>,
    ) -> Result<ReleaseEvaluation, CoreError> {
        let profile = self.get_effective_domain_profile(profile_id).await?;
        let ruleset = self.compiled_ruleset().await?;
        let (cfg_best, cfg_pref) =
            if ctx.seadex_match.is_some()
                && (ctx.seadex_best_bonus.is_none() || ctx.seadex_preferred_bonus.is_none())
            {
                self.active_seadex_bonuses().await
            } else {
                (None, None)
            };
        let loaded_bad_groups = if ctx.community_bad_groups.is_empty() {
            self.active_bad_groups().await
        } else {
            ctx.community_bad_groups.to_vec()
        };
        let raw_title_owned = raw_title.to_string();
        let size_bytes = ctx.size_bytes;
        let runtime_mins = ctx.runtime_mins;
        let indexer_flags = ctx.indexer_flags.to_vec();
        let original_language = ctx.original_language.map(str::to_string);
        let release_year = ctx.release_year;
        let seadex_match = ctx.seadex_match.cloned();
        let seadex_best_bonus = ctx.seadex_best_bonus.or(cfg_best);
        let seadex_preferred_bonus = ctx.seadex_preferred_bonus.or(cfg_pref);
        let skip_unscored_cfs = ctx.skip_unscored_cfs;
        let quality_tier_override = ctx.quality_tier_override.map(str::to_string);
        let is_anime_content = ctx.is_anime_content;
        let is_daily_series = ctx.is_daily_series;
        let languages_explicit = ctx.languages_explicit;

        tokio::task::spawn_blocking(move || {
            let effective_ctx = ScoreContext {
                size_bytes,
                runtime_mins,
                indexer_flags: &indexer_flags,
                original_language: original_language.as_deref(),
                release_year,
                community_bad_groups: &loaded_bad_groups,
                seadex_match: seadex_match.as_ref(),
                seadex_best_bonus,
                seadex_preferred_bonus,
                skip_unscored_cfs,
                quality_tier_override: quality_tier_override.as_deref(),
                is_anime_content,
                is_daily_series,
                languages_explicit,
            };
            score_release_with_context(&raw_title_owned, &profile, &ruleset, &effective_ctx)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Release scoring task panicked: {e}")))
    }

    /// Load the persisted Community Bad Release Groups feed (falling back to the built-in seed).
    pub async fn get_bad_groups_feed(&self) -> Result<BadGroupsFeed, CoreError> {
        let Some(ref store) = self.config_store else {
            return Ok(BadGroupsFeed::default());
        };
        let feed = store
            .get_json::<BadGroupsFeed>(CONFIG_KEY_BAD_GROUPS_FEED)
            .await?
            .map(|(_, f)| f)
            .unwrap_or_default();
        if feed.groups.is_empty() {
            Ok(BadGroupsFeed {
                groups: FALLBACK_BAD_GROUPS.iter().map(|s| (*s).to_string()).collect(),
                ..feed
            })
        } else {
            Ok(feed)
        }
    }

    /// Persist the Community Bad Release Groups feed.
    pub async fn save_bad_groups_feed(&self, feed: &BadGroupsFeed) -> Result<(), CoreError> {
        let Some(ref store) = self.config_store else {
            return Ok(());
        };
        store
            .set_json(CONFIG_KEY_BAD_GROUPS_FEED, feed, BAD_GROUPS_SCHEMA_VERSION)
            .await
    }

    /// Returns the active community bad release group names for live release scoring.
    ///
    /// Respects `AutomationSettings.bad_groups_enabled` (defaulting to `true` when unset);
    /// when disabled, returns an empty list so Simple Lifecycle Mode does not penalize
    /// community bad groups.
    pub async fn active_bad_groups(&self) -> Vec<String> {
        if let Some(ref store) = self.config_store {
            match store
                .get_json::<crate::settings::AutomationSettings>(
                    crate::settings::CONFIG_KEY_AUTOMATION,
                )
                .await
            {
                Ok(Some((_, auto))) if !auto.bad_groups_enabled => return Vec::new(),
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "Failed loading settings.automation for bad_groups_enabled; defaulting to enabled"
                    );
                }
            }
        }
        match self.get_bad_groups_feed().await {
            Ok(feed) if !feed.groups.is_empty() => feed.groups,
            _ => FALLBACK_BAD_GROUPS.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    /// Evaluate an unsaved draft `QualityProfile` against curated sample releases plus an optional
    /// custom release title so the Quality UI can display live scoring feedback and plain-English
    /// outcome summaries before saving.
    pub async fn simulate_draft_profile(
        &self,
        draft: &QualityProfile,
        custom_release_title: Option<&str>,
        custom_size_gb: Option<f64>,
        runtime_mins: Option<i32>,
        scenario: Option<&str>,
    ) -> Result<DomainSimulationResponse, CoreError> {
        // Reuse the already-cached `CompiledRuleset` instead of calling `list_custom_formats()`
        // and recompiling all regexes on every simulation call.
        let ruleset = self.compiled_ruleset().await?;
        let formats: Vec<CustomFormat> = ruleset
            .custom_formats
            .iter()
            .map(|cf| cf.format.clone())
            .collect();
        let global_limits = self
            .global_size_limits_for_media_type(&draft.media_type)
            .await?;
        let bad_groups = self.active_bad_groups().await;
        let (seadex_best_bonus, seadex_preferred_bonus) = self.active_seadex_bonuses().await;
        // Pass `0` when caller omits runtime so `simulate_profile_with_scenario` applies the
        // media-type default (24m anime / 45m series / 120m movie) without hijacking explicit 120m.
        let runtime = runtime_mins.map(|m| m.clamp(1, 10_000)).unwrap_or(0);
        let safe_size_gb = custom_size_gb
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.min(100_000.0));

        let mut draft_owned = draft.clone();
        if let Some(ref mut cfg) = draft_owned.simple_config {
            super::validation::validate_and_normalize_simple_config(cfg)?;
        }
        let custom_title_owned = custom_release_title.map(str::to_string);
        let scenario_owned = scenario.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            simulate_profile_with_scenario(
                &draft_owned,
                &formats,
                &ruleset,
                &global_limits,
                custom_title_owned.as_deref(),
                safe_size_gb,
                runtime,
                &bad_groups,
                scenario_owned.as_deref(),
                seadex_best_bonus,
                seadex_preferred_bonus,
            )
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Profile simulation task panicked: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use marquee_domain::quality::{SimpleProfileConfig, default_all_tiers};
    use marquee_domain::{ProfileMode, VirtualMediaType};

    use super::*;
    use crate::config_store::ConfigStore;
    use crate::crypto::SecretKey;
    use crate::quality::SaveQualityProfileInput;
    use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

    #[tokio::test]
    async fn score_release_for_profile_hydrates_active_bad_groups_and_respects_toggle() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let store = ConfigStore::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let quality = QualityService::new(db).with_config_store(store.clone());

        let prof = quality
            .create_profile(SaveQualityProfileInput {
                default_label: None,
                name: "Simple Eval Parity".to_string(),
                media_type: VirtualMediaType::Movie,
                language: "any".to_string(),
                mode: ProfileMode::Simple,
                upgrade_allowed: true,
                cutoff_quality: "WEBDL-1080p".to_string(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_increment: 1,
                qualities: default_all_tiers(true),
                format_scores: BTreeMap::new(),
                simple_config: Some(SimpleProfileConfig::default()),
            })
            .await
            .unwrap();

        let eval_blocked = quality
            .score_release_for_profile(
                prof.id,
                "Dune.Part.Two.2024.1080p.WEB-DL.x264-YTS",
                &ScoreContext::default(),
            )
            .await
            .unwrap();
        assert!(
            !eval_blocked.accepted,
            "evaluate must hydrate active_bad_groups and reject YTS when enabled"
        );

        // Disable bad_groups_enabled globally -> YTS should now be accepted
        let auto = AutomationSettings {
            bad_groups_enabled: false,
            ..AutomationSettings::default()
        };
        store
            .set_json(CONFIG_KEY_AUTOMATION, &auto, 1)
            .await
            .unwrap();

        let eval_allowed = quality
            .score_release_for_profile(
                prof.id,
                "Dune.Part.Two.2024.1080p.WEB-DL.x264-YTS",
                &ScoreContext::default(),
            )
            .await
            .unwrap();
        assert!(
            eval_allowed.accepted,
            "evaluate must honor bad_groups_enabled=false: {:?}",
            eval_allowed.rejection_reasons
        );
    }

    #[tokio::test]
    async fn score_releases_for_profile_handles_inline_and_spawn_blocking_batches() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let store = ConfigStore::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let quality = QualityService::new(db).with_config_store(store);

        let prof = quality
            .create_profile(SaveQualityProfileInput {
                default_label: None,
                name: "Bulk Scoring".to_string(),
                media_type: VirtualMediaType::Movie,
                language: "any".to_string(),
                mode: ProfileMode::Simple,
                upgrade_allowed: true,
                cutoff_quality: "WEBDL-1080p".to_string(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_increment: 1,
                qualities: default_all_tiers(true),
                format_scores: BTreeMap::new(),
                simple_config: Some(SimpleProfileConfig::default()),
            })
            .await
            .unwrap();

        // Below threshold (< 16) runs inline.
        let small: Vec<BulkScoreCandidate> = (0..4)
            .map(|i| BulkScoreCandidate {
                raw_title: format!("Movie.{i}.2025.1080p.WEB-DL.x264-NTb"),
                ..Default::default()
            })
            .collect();
        let small_out = quality
            .score_releases_for_profile(prof.id, small)
            .await
            .unwrap();
        assert_eq!(small_out.len(), 4);
        assert!(small_out.iter().all(|e| e.accepted));

        // At/above threshold (>= 16) offloads to spawn_blocking and preserves order/verdicts.
        let large: Vec<BulkScoreCandidate> = (0..32)
            .map(|i| BulkScoreCandidate {
                raw_title: if i % 2 == 0 {
                    format!("Movie.{i}.2025.1080p.WEB-DL.x264-NTb")
                } else {
                    format!("Movie.{i}.2025.1080p.WEB-DL.x264-YTS")
                },
                ..Default::default()
            })
            .collect();
        let large_out = quality
            .score_releases_for_profile(prof.id, large)
            .await
            .unwrap();
        assert_eq!(large_out.len(), 32);
        for (idx, eval) in large_out.iter().enumerate() {
            if idx % 2 == 0 {
                assert!(eval.accepted, "even candidate {idx} should be accepted");
            } else {
                assert!(!eval.accepted, "odd YTS candidate {idx} should be rejected");
            }
        }
    }

    #[tokio::test]
    async fn simulate_draft_profile_uses_media_type_specific_global_size_limits() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let store = ConfigStore::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let quality = QualityService::new(db).with_config_store(store);

        let defs = quality.list_quality_definitions().await.unwrap();
        let movie_web = defs
            .iter()
            .find(|d| d.media_type == "movie" && d.quality_name == "WEBDL-1080p")
            .unwrap()
            .clone();
        let series_web = defs
            .iter()
            .find(|d| d.media_type == "series" && d.quality_name == "WEBDL-1080p")
            .unwrap()
            .clone();

        quality
            .update_quality_definition(
                movie_web.id,
                crate::quality::UpdateQualityDefinitionInput {
                    title: None,
                    min_mb_per_min: 100.0,
                    max_mb_per_min: Some(200.0),
                    preferred_mb_per_min: None,
                },
            )
            .await
            .unwrap();
        quality
            .update_quality_definition(
                series_web.id,
                crate::quality::UpdateQualityDefinitionInput {
                    title: None,
                    min_mb_per_min: 1.0,
                    max_mb_per_min: Some(80.0),
                    preferred_mb_per_min: None,
                },
            )
            .await
            .unwrap();

        let series_draft = QualityProfile {
            id: QualityProfileId::new(99),
            name: "Series Test".to_string(),
            media_type: "series".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let mut movie_draft = series_draft.clone();
        movie_draft.media_type = "movie".to_string();

        // 2.0 GB / 60 min ~= 34.1 MB/min: accepted by series (1..=80), rejected by movie (100..=200).
        let sim_series = quality
            .simulate_draft_profile(
                &series_draft,
                Some("Show.S01E01.1080p.WEB-DL.x264-NTb"),
                Some(2.0),
                Some(60),
                None,
            )
            .await
            .unwrap();
        let series_verdict = sim_series
            .releases
            .iter()
            .find(|r| r.raw_title == "Show.S01E01.1080p.WEB-DL.x264-NTb")
            .expect("custom series release present");
        assert!(series_verdict.accepted);

        let sim_movie = quality
            .simulate_draft_profile(
                &movie_draft,
                Some("Movie.2025.1080p.WEB-DL.x264-NTb"),
                Some(2.0),
                Some(60),
                None,
            )
            .await
            .unwrap();
        let movie_verdict = sim_movie
            .releases
            .iter()
            .find(|r| r.raw_title == "Movie.2025.1080p.WEB-DL.x264-NTb")
            .expect("custom movie release present");
        assert!(!movie_verdict.accepted);
    }
}

use marquee_domain::QualityProfileId;
use marquee_domain::quality::{
    BadGroupsFeed, CustomFormat, FALLBACK_BAD_GROUPS, QualityProfile, ReleaseEvaluation,
    ScoreContext, SimulationResponse as DomainSimulationResponse, score_release_with_context,
    simulate_profile_with_ruleset,
};

use super::{BAD_GROUPS_SCHEMA_VERSION, CONFIG_KEY_BAD_GROUPS_FEED, QualityService};
use crate::error::CoreError;

impl QualityService {
    pub async fn score_release_for_profile(
        &self,
        profile_id: QualityProfileId,
        raw_title: &str,
        ctx: &ScoreContext<'_>,
    ) -> Result<ReleaseEvaluation, CoreError> {
        let profile = self.get_effective_domain_profile(profile_id).await?;
        let ruleset = self.compiled_ruleset().await?;
        let loaded_bad_groups;
        let effective_ctx = if ctx.community_bad_groups.is_empty() {
            loaded_bad_groups = self.active_bad_groups().await;
            ScoreContext {
                community_bad_groups: &loaded_bad_groups,
                ..ctx.clone()
            }
        } else {
            ctx.clone()
        };
        Ok(score_release_with_context(
            raw_title,
            &profile,
            &ruleset,
            &effective_ctx,
        ))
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
    ) -> Result<DomainSimulationResponse, CoreError> {
        let cf_views = self.list_custom_formats().await?;
        let formats: Vec<CustomFormat> = cf_views
            .into_iter()
            .map(|cf| CustomFormat {
                id: cf.id,
                name: cf.name,
                description: cf.description,
                category: cf.category,
                include_when_renaming: cf.include_when_renaming,
                conditions: cf.conditions,
                source: cf.source,
                external_id: cf.external_id,
            })
            .collect();
        let ruleset = self.compiled_ruleset().await?;
        let global_limits = self.global_size_limits().await?;
        let bad_groups = self.active_bad_groups().await;
        let default_runtime = match draft.media_type.to_ascii_lowercase().as_str() {
            "anime" => 24,
            "series" | "tv" => 45,
            _ => 120,
        };
        let runtime = runtime_mins.unwrap_or(default_runtime).clamp(1, 10_000);
        let safe_size_gb = custom_size_gb
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.min(100_000.0));

        Ok(simulate_profile_with_ruleset(
            draft,
            &formats,
            &ruleset,
            &global_limits,
            custom_release_title,
            safe_size_gb,
            runtime,
            &bad_groups,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use marquee_db::DbPools;
    use marquee_domain::quality::{SimpleProfileConfig, default_all_tiers};
    use marquee_domain::{ProfileMode, VirtualMediaType};

    use super::*;
    use crate::config_store::ConfigStore;
    use crate::crypto::SecretKey;
    use crate::quality::SaveQualityProfileInput;
    use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

    #[tokio::test]
    async fn score_release_for_profile_hydrates_active_bad_groups_and_respects_toggle() {
        let db = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
        let store = ConfigStore::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let quality = QualityService::new(db).with_config_store(store.clone());

        let prof = quality
            .create_profile(SaveQualityProfileInput {
                name: "Simple Eval Parity".to_string(),
                media_type: VirtualMediaType::Movie,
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
}

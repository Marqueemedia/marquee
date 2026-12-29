//! Community bad release groups feed updates, multi-URL ETag caching, and cutoff recomputation.
//!
//! Owns `update_bad_groups_feed`, `refresh_bad_groups_feed`, and `validate_bad_groups_custom_url`.
//! Does *not* own HTTP fetching/parsing (`marquee_integrations::quality_sync::bad_groups`).
//! Invariants: refuses to overwrite `feed.groups` on partial multi-source failures (`res.partial`),
//! persists per-URL ETags for `304 Not Modified`, and enqueues cutoff recomputation for Simple
//! Mode profiles with `block_known_bad_groups = true` whenever `feed.groups` changes.

use chrono::Utc;
use marquee_db::entities::quality_profiles;
use marquee_domain::quality::{BadGroupsFeed, SimpleProfileConfig};
use marquee_domain::{ProfileMode, QualityProfileId};
use marquee_integrations::http::{redact_urls_in_text, reject_cloud_metadata_url};
use marquee_integrations::quality_sync::{
    BadGroupsFeedOverrides, fetch_bad_groups_feed_with_resilience,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

use crate::error::CoreError;
use crate::quality::QualityService;

impl QualityService {
    /// Update the community bad release groups feed source/custom URL and optionally fetch fresh
    /// entries from upstream (using instance-owned HTTP resilience and SSRF validation).
    pub async fn update_bad_groups_feed(
        &self,
        source: &str,
        custom_url: Option<&str>,
        refresh: bool,
    ) -> Result<BadGroupsFeed, CoreError> {
        let source = source.trim().to_ascii_lowercase();
        if !matches!(source.as_str(), "trash" | "dictionarry" | "both" | "custom") {
            return Err(CoreError::validation(
                "source must be 'trash', 'dictionarry', 'both', or 'custom'",
                Some("source"),
            ));
        }
        let validated_custom_url = if source == "custom" {
            Some(validate_bad_groups_custom_url(custom_url)?)
        } else {
            None
        };

        let mut feed = self.get_bad_groups_feed().await?;
        let source_changed = feed.source != source || feed.custom_url != validated_custom_url;
        feed.source = source;
        feed.custom_url = validated_custom_url;
        if source_changed {
            feed.url_etags.clear();
        }
        let previous_groups = feed.groups.clone();

        if refresh {
            let (http_factory, http_resilience) = self.require_http()?;
            let overrides = BadGroupsFeedOverrides {
                url_etags: (!feed.url_etags.is_empty()).then_some(&feed.url_etags),
                ..Default::default()
            };
            match fetch_bad_groups_feed_with_resilience(
                http_factory,
                http_resilience,
                &feed.source,
                feed.custom_url.as_deref(),
                overrides,
            )
            .await
            {
                Ok(res) => apply_bad_groups_result(&mut feed, res),
                Err(err) => {
                    feed.last_error = Some(redact_urls_in_text(&err.to_string()));
                }
            }
        }
        self.save_bad_groups_feed(&feed).await?;
        if feed.groups != previous_groups {
            self.enqueue_recompute_for_bad_groups_profiles().await;
        }
        Ok(feed)
    }

    /// Re-fetch the configured community bad release groups feed from upstream while guarding
    /// against concurrent source/URL configuration updates.
    pub async fn refresh_bad_groups_feed(&self) -> Result<BadGroupsFeed, CoreError> {
        let (http_factory, http_resilience) = self.require_http()?;
        let initial = self.get_bad_groups_feed().await?;
        let overrides = BadGroupsFeedOverrides {
            url_etags: (!initial.url_etags.is_empty()).then_some(&initial.url_etags),
            ..Default::default()
        };
        let fetch_res = fetch_bad_groups_feed_with_resilience(
            http_factory,
            http_resilience,
            &initial.source,
            initial.custom_url.as_deref(),
            overrides,
        )
        .await;

        // Re-read current config so a concurrent update cannot be clobbered.
        let mut feed = self.get_bad_groups_feed().await?;
        if feed.source != initial.source || feed.custom_url != initial.custom_url {
            return Ok(feed);
        }
        let previous_groups = feed.groups.clone();
        match fetch_res {
            Ok(res) => apply_bad_groups_result(&mut feed, res),
            Err(err) => {
                feed.last_error = Some(redact_urls_in_text(&err.to_string()));
            }
        }
        self.save_bad_groups_feed(&feed).await?;
        if feed.groups != previous_groups {
            self.enqueue_recompute_for_bad_groups_profiles().await;
        }
        Ok(feed)
    }

    async fn enqueue_recompute_for_bad_groups_profiles(&self) {
        let rows = match quality_profiles::Entity::find()
            .filter(quality_profiles::Column::Mode.eq(ProfileMode::Simple.as_str()))
            .order_by_asc(quality_profiles::Column::Id)
            .all(self.db.read().conn())
            .await
        {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(error = %err, "Failed listing Simple profiles after bad-groups feed update");
                return;
            }
        };
        for row in rows {
            let block_enabled = row
                .simple_config_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<SimpleProfileConfig>(s).ok())
                .is_none_or(|c| c.block_known_bad_groups);
            if block_enabled
                && let Err(err) = self
                    .enqueue_profile_cutoff_recompute(QualityProfileId::new(row.id))
                    .await
            {
                tracing::warn!(
                    profile_id = row.id,
                    error = %err,
                    "Failed enqueuing cutoff recompute after bad-groups feed update"
                );
            }
        }
    }
}

fn apply_bad_groups_result(
    feed: &mut BadGroupsFeed,
    res: marquee_integrations::quality_sync::BadGroupsFetchResult,
) {
    feed.last_synced_at = Some(Utc::now().to_rfc3339());
    if res.not_modified {
        if !res.url_etags.is_empty() {
            feed.url_etags = res.url_etags;
        }
        feed.last_error = None;
        return;
    }
    if !res.partial && !res.groups.is_empty() {
        feed.groups = res.groups;
        feed.url_etags = res.url_etags;
    } else if res.partial {
        tracing::warn!(
            source = %feed.source,
            warnings = ?res.warnings,
            "Skipping bad-groups feed replacement due to partial upstream response"
        );
    }
    feed.last_error = if res.warnings.is_empty() {
        None
    } else {
        Some(redact_urls_in_text(&res.warnings.join("; ")))
    };
}

fn validate_bad_groups_custom_url(raw: Option<&str>) -> Result<String, CoreError> {
    let trimmed = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::validation(
                "custom_url is required when source is 'custom'",
                Some("custom_url"),
            )
        })?;
    if trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "custom_url must be at most 512 characters and contain no control characters",
            Some("custom_url"),
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        CoreError::validation(
            "custom_url must be a valid http:// or https:// URL",
            Some("custom_url"),
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(CoreError::validation(
            "custom_url must use http:// or https:// without embedded credentials",
            Some("custom_url"),
        ));
    }
    reject_cloud_metadata_url(trimmed)
        .map_err(|e| CoreError::validation(e.to_string(), Some("custom_url")))?;
    Ok(trimmed.to_string())
}

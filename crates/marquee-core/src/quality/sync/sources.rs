//! Profile sync source CRUD, encrypted GitHub PAT config, and sync URL/branch validators.
//!
//! Owns `CONFIG_KEY_QUALITY_GITHUB_TOKEN`, `get_quality_github_token`/`set_quality_github_token`,
//! `list_sync_sources`/`create_sync_source`/`update_sync_source`/`delete_sync_source`,
//! `validate_catalog_target`, and `validate_sync_source_input`. Does *not* own bundle apply
//! (`sync::mod`), catalog browse/import (`sync::catalog`), or job execution (`sync::job`).
//! Invariant: GitHub tokens are stored exclusively via `ConfigStore::set_secret` (ChaCha20-Poly1305).

use std::collections::BTreeSet;

use chrono::Utc;
use marquee_db::entities::profile_sync_sources;
use marquee_domain::ProfileSyncSourceId;
use marquee_integrations::http::validate_base_url;
use marquee_integrations::quality_sync::CatalogKind;
use sea_orm::{ActiveModelTrait, EntityTrait, QueryOrder, Set};
use secrecy::{ExposeSecret, SecretString};

use super::apply::{model_to_sync_source_view, serialize_selected_profiles};
use crate::error::CoreError;
use crate::quality::QualityService;
use crate::quality::types::{ProfileSyncSourceView, SaveProfileSyncSourceInput};

pub const CONFIG_KEY_QUALITY_GITHUB_TOKEN: &str = "settings.quality.github_token";
const QUALITY_GITHUB_TOKEN_SCHEMA_VERSION: i32 = 1;

pub(crate) struct ValidatedCatalogTarget {
    pub kind: String,
    pub repo_url: String,
    pub branch: String,
    pub media_type: String,
}

pub(crate) fn validate_catalog_target(
    kind: &str,
    repo_url: &str,
    branch: &str,
    media_type: &str,
) -> Result<ValidatedCatalogTarget, CoreError> {
    let kind = CatalogKind::parse(kind)
        .map_err(|e| CoreError::validation(e.to_string(), Some("kind")))?;

    let trimmed_url = repo_url.trim();
    if trimmed_url.is_empty() || trimmed_url.len() > 512 {
        return Err(CoreError::validation(
            "repo_url must be between 1 and 512 characters",
            Some("repo_url"),
        ));
    }
    let normalized_url = validate_base_url(trimmed_url, trimmed_url)
        .map_err(|e| CoreError::validation(e.to_string(), Some("repo_url")))?;
    if let Ok(parsed) = url::Url::parse(&normalized_url)
        && (!parsed.username().is_empty() || parsed.password().is_some())
    {
        return Err(CoreError::validation(
            "repo_url must not contain embedded credentials",
            Some("repo_url"),
        ));
    }
    if normalized_url.len() > 512 {
        return Err(CoreError::validation(
            "Normalized repo_url exceeds 512 characters",
            Some("repo_url"),
        ));
    }

    let branch = branch.trim().to_string();
    if branch.is_empty() || branch.len() > 64 {
        return Err(CoreError::validation(
            "branch must be between 1 and 64 characters",
            Some("branch"),
        ));
    }
    if branch.contains('\\')
        || branch.contains('?')
        || branch.contains('#')
        || branch.contains("..")
        || branch.chars().any(|c| c.is_whitespace() || c.is_control())
        || branch
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(CoreError::validation(
            "branch contains invalid reference characters",
            Some("branch"),
        ));
    }

    let media = match media_type.trim().to_ascii_lowercase().as_str() {
        "movie" | "movies" => "movie",
        "series" | "tv" => "series",
        "anime" => "anime",
        _ => {
            return Err(CoreError::validation(
                "media_type must be 'movie', 'series', or 'anime'",
                Some("media_type"),
            ));
        }
    };

    Ok(ValidatedCatalogTarget {
        kind: kind.as_str().to_string(),
        repo_url: normalized_url,
        branch,
        media_type: media.to_string(),
    })
}

pub(crate) fn validate_sync_source_input(
    mut input: SaveProfileSyncSourceInput,
) -> Result<SaveProfileSyncSourceInput, CoreError> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.len() > 128 {
        return Err(CoreError::validation(
            "Sync source name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    let target = validate_catalog_target(
        &input.kind,
        &input.repo_url,
        &input.branch,
        &input.media_type,
    )?;
    input.kind = target.kind;
    input.repo_url = target.repo_url;
    input.branch = target.branch;
    input.media_type = target.media_type;

    let policy = input.sync_policy.trim().to_ascii_lowercase();
    input.sync_policy = if policy.is_empty() {
        "overwrite".to_string()
    } else if matches!(
        policy.as_str(),
        "overwrite" | "custom_formats_only" | "preserve_local_scores"
    ) {
        policy
    } else {
        return Err(CoreError::validation(
            "sync_policy must be 'overwrite', 'custom_formats_only', or 'preserve_local_scores'",
            Some("sync_policy"),
        ));
    };

    let mut seen_sel = BTreeSet::new();
    let mut clean_selected = Vec::new();
    for entry in input.selected_profiles {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > 256 {
            return Err(CoreError::validation(
                "selected_profiles entries must not exceed 256 characters",
                Some("selected_profiles"),
            ));
        }
        if seen_sel.insert(trimmed.to_ascii_lowercase()) {
            clean_selected.push(trimmed.to_string());
        }
        if clean_selected.len() > 200 {
            return Err(CoreError::validation(
                "selected_profiles must contain at most 200 entries",
                Some("selected_profiles"),
            ));
        }
    }
    input.selected_profiles = clean_selected;

    Ok(input)
}

impl QualityService {
    /// Retrieve the optional encrypted GitHub Personal Access Token used for TRaSH/Profilarr syncs.
    pub async fn get_quality_github_token(&self) -> Result<Option<SecretString>, CoreError> {
        let Some(ref store) = self.config_store else {
            return Ok(None);
        };
        store.get_secret(CONFIG_KEY_QUALITY_GITHUB_TOKEN).await
    }

    /// Return whether an encrypted GitHub token is currently configured (never exposes plaintext).
    pub async fn has_quality_github_token(&self) -> Result<bool, CoreError> {
        Ok(self.get_quality_github_token().await?.is_some())
    }

    /// Save (encrypted via ChaCha20-Poly1305) or clear the GitHub Personal Access Token.
    pub async fn set_quality_github_token(
        &self,
        token: Option<&SecretString>,
    ) -> Result<bool, CoreError> {
        let Some(ref store) = self.config_store else {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "ConfigStore is not configured on QualityService"
            )));
        };
        match token
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty())
        {
            Some(clean) => {
                if clean.len() > 512 || clean.chars().any(char::is_control) {
                    return Err(CoreError::validation(
                        "github_token must be at most 512 characters and contain no control characters",
                        Some("github_token"),
                    ));
                }
                let secret = SecretString::from(clean.to_string());
                store
                    .set_secret(
                        CONFIG_KEY_QUALITY_GITHUB_TOKEN,
                        &secret,
                        QUALITY_GITHUB_TOKEN_SCHEMA_VERSION,
                    )
                    .await?;
                Ok(true)
            }
            None => {
                store.delete(CONFIG_KEY_QUALITY_GITHUB_TOKEN).await?;
                Ok(false)
            }
        }
    }

    pub async fn get_sync_source(
        &self,
        id: ProfileSyncSourceId,
    ) -> Result<ProfileSyncSourceView, CoreError> {
        let row = profile_sync_sources::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Profile sync source {} not found", id.as_i64()))
            })?;
        Ok(model_to_sync_source_view(row))
    }

    pub async fn list_sync_sources(&self) -> Result<Vec<ProfileSyncSourceView>, CoreError> {
        let rows = profile_sync_sources::Entity::find()
            .order_by_asc(profile_sync_sources::Column::Name)
            .order_by_asc(profile_sync_sources::Column::Id)
            .all(self.db.read().conn())
            .await?;
        Ok(rows.into_iter().map(model_to_sync_source_view).collect())
    }

    pub async fn create_sync_source(
        &self,
        input: SaveProfileSyncSourceInput,
    ) -> Result<ProfileSyncSourceView, CoreError> {
        let clean = validate_sync_source_input(input)?;
        let selected_json = serialize_selected_profiles(&clean.selected_profiles)?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                let selected_json = selected_json.clone();
                Box::pin(async move {
                    profile_sync_sources::ActiveModel {
                        name: Set(clean.name),
                        kind: Set(clean.kind),
                        repo_url: Set(clean.repo_url),
                        branch: Set(clean.branch),
                        media_type: Set(clean.media_type),
                        enabled: Set(clean.enabled),
                        selected_profiles_json: Set(selected_json),
                        last_etag: Set(None),
                        sync_policy: Set(clean.sync_policy),
                        last_synced_at: Set(None),
                        last_status: Set(None),
                        last_error: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(CoreError::from)
                })
            })
            .await?;

        Ok(model_to_sync_source_view(saved))
    }

    pub async fn update_sync_source(
        &self,
        id: ProfileSyncSourceId,
        input: SaveProfileSyncSourceInput,
    ) -> Result<ProfileSyncSourceView, CoreError> {
        let clean = validate_sync_source_input(input)?;
        let selected_json = serialize_selected_profiles(&clean.selected_profiles)?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                let selected_json = selected_json.clone();
                Box::pin(async move {
                    let Some(existing) = profile_sync_sources::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Profile sync source {} not found",
                            id.as_i64()
                        )));
                    };
                    let invalidates_etag = existing.kind != clean.kind
                        || existing.repo_url != clean.repo_url
                        || existing.branch != clean.branch
                        || existing.media_type != clean.media_type
                        || existing.selected_profiles_json != selected_json
                        || existing.sync_policy != clean.sync_policy;
                    let mut active: profile_sync_sources::ActiveModel = existing.into();
                    active.name = Set(clean.name);
                    active.kind = Set(clean.kind);
                    active.repo_url = Set(clean.repo_url);
                    active.branch = Set(clean.branch);
                    active.media_type = Set(clean.media_type);
                    active.enabled = Set(clean.enabled);
                    active.selected_profiles_json = Set(selected_json);
                    active.sync_policy = Set(clean.sync_policy);
                    if invalidates_etag {
                        active.last_etag = Set(None);
                    }
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(CoreError::from)
                })
            })
            .await?;

        Ok(model_to_sync_source_view(saved))
    }

    pub async fn delete_sync_source(&self, id: ProfileSyncSourceId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = profile_sync_sources::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Profile sync source {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }
}

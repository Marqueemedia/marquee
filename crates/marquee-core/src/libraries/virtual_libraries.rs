//! Virtual library CRUD operations owned by [`LibraryService`].
//!
//! Owns validation and write transactions for `virtual_libraries` rows so
//! [`crate::read_models::ReadModelService`] stays strictly read-only (`ReadDb` only).
//! Browse-time rule evaluation lives in `crate::read_models::browse`.

use std::str::FromStr;

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::virtual_libraries;
use marquee_domain::{VirtualLibraryId, VirtualMediaType};
use sea_orm::{ActiveModelTrait, EntityTrait, QueryOrder, Set};

use super::LibraryService;
use crate::error::{CoreError, is_unique_violation};
use crate::read_models::{SaveVirtualLibraryInput, VirtualLibraryRules, VirtualLibraryView};

const MAX_VL_NAME_CHARS: usize = 128;
const MAX_VL_LIST: usize = 200;
const MAX_VL_ELEMENT_CHARS: usize = 64;
const MAX_VL_SEARCH_CHARS: usize = 256;

fn validate_str_list(items: &[String], field: &str) -> Result<(), CoreError> {
    if items.len() > MAX_VL_LIST {
        return Err(CoreError::validation(
            format!("{field} cannot contain more than {MAX_VL_LIST} entries"),
            Some(field),
        ));
    }
    for item in items {
        if item.chars().any(char::is_control) {
            return Err(CoreError::validation(
                format!("{field} entries must not contain control characters"),
                Some(field),
            ));
        }
        if item.trim().chars().count() > MAX_VL_ELEMENT_CHARS {
            return Err(CoreError::validation(
                format!("{field} entries must be {MAX_VL_ELEMENT_CHARS} characters or fewer"),
                Some(field),
            ));
        }
    }
    Ok(())
}

fn validate_vl_input(input: &SaveVirtualLibraryInput) -> Result<(String, String), CoreError> {
    if input.name.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Virtual library name cannot contain control characters",
            Some("name"),
        ));
    }
    let name = input.name.trim().to_string();
    let char_count = name.chars().count();
    if char_count == 0 || char_count > MAX_VL_NAME_CHARS {
        return Err(CoreError::validation(
            "Virtual library name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    if input.rules.library_ids.len() > MAX_VL_LIST
        || input.rules.tag_ids.len() > MAX_VL_LIST
        || input.rules.genre_ids.len() > MAX_VL_LIST
        || input.rules.quality_profile_ids.len() > MAX_VL_LIST
    {
        return Err(CoreError::validation(
            format!("Virtual library filter lists cannot contain more than {MAX_VL_LIST} entries"),
            Some("rules"),
        ));
    }
    validate_str_list(&input.rules.resolutions, "rules.resolutions")?;
    validate_str_list(&input.rules.hdr_formats, "rules.hdr_formats")?;
    validate_str_list(&input.rules.content_ratings, "rules.content_ratings")?;
    if let Some(ref status) = input.rules.status
        && (status.chars().any(char::is_control)
            || status.trim().chars().count() > MAX_VL_ELEMENT_CHARS)
    {
        return Err(CoreError::validation(
            format!("rules.status must be {MAX_VL_ELEMENT_CHARS} characters or fewer without control characters"),
            Some("rules.status"),
        ));
    }
    if let Some(ref search) = input.rules.search
        && (search.chars().any(char::is_control)
            || search.trim().chars().count() > MAX_VL_SEARCH_CHARS)
    {
        return Err(CoreError::validation(
            format!("rules.search must be {MAX_VL_SEARCH_CHARS} characters or fewer without control characters"),
            Some("rules.search"),
        ));
    }
    if let (Some(ymin), Some(ymax)) = (input.rules.year_min, input.rules.year_max)
        && ymin > ymax
    {
        return Err(CoreError::validation(
            "year_min cannot be greater than year_max",
            Some("rules.year_min"),
        ));
    }
    let rules_json = serde_json::to_string(&input.rules).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed serializing virtual library rules: {e}"
        ))
    })?;
    Ok((name, rules_json))
}

fn map_vl_write_err(e: sea_orm::DbErr) -> CoreError {
    if is_unique_violation(&e) {
        CoreError::Conflict("A virtual library with this name already exists".into())
    } else {
        CoreError::from(e)
    }
}

pub(crate) fn vl_to_view(row: virtual_libraries::Model) -> VirtualLibraryView {
    let media_type = VirtualMediaType::from_str(&row.media_type).unwrap_or(VirtualMediaType::Any);
    let rules: VirtualLibraryRules = match serde_json::from_str(&row.rules_json) {
        Ok(parsed) => parsed,
        Err(err) => {
            tracing::warn!(
                virtual_library_id = row.id,
                error = %err,
                "Failed to parse virtual_libraries.rules_json; defaulting to empty rules"
            );
            VirtualLibraryRules::default()
        }
    };
    VirtualLibraryView {
        id: VirtualLibraryId::new(row.id),
        name: row.name,
        media_type,
        rules,
        enabled: row.enabled,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    }
}

impl LibraryService {
    /// Lists all virtual libraries ordered alphabetically by name (read-only).
    pub async fn list_virtual_libraries(&self) -> Result<Vec<VirtualLibraryView>, CoreError> {
        let rows = virtual_libraries::Entity::find()
            .order_by_asc(virtual_libraries::Column::Name)
            .all(self.db.read().conn())
            .await?;
        Ok(rows.into_iter().map(vl_to_view).collect())
    }

    /// Loads a single virtual library by ID (read-only).
    pub async fn get_virtual_library(
        &self,
        id: VirtualLibraryId,
    ) -> Result<VirtualLibraryView, CoreError> {
        let row = virtual_libraries::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Virtual library {id} not found")))?;
        Ok(vl_to_view(row))
    }

    /// Validates and creates a new virtual library inside a write transaction.
    pub async fn create_virtual_library(
        &self,
        input: SaveVirtualLibraryInput,
    ) -> Result<VirtualLibraryView, CoreError> {
        let (name, rules_json) = validate_vl_input(&input)?;
        let now = Utc::now().fixed_offset();
        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let rules_json = rules_json.clone();
                Box::pin(async move {
                    let row = virtual_libraries::ActiveModel {
                        name: Set(name),
                        media_type: Set(input.media_type.as_str().to_string()),
                        rules_json: Set(rules_json),
                        enabled: Set(input.enabled),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(map_vl_write_err)?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;
        Ok(vl_to_view(saved))
    }

    /// Validates and updates an existing virtual library inside a write transaction.
    pub async fn update_virtual_library(
        &self,
        id: VirtualLibraryId,
        input: SaveVirtualLibraryInput,
    ) -> Result<VirtualLibraryView, CoreError> {
        let (name, rules_json) = validate_vl_input(&input)?;
        let now = Utc::now().fixed_offset();
        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let rules_json = rules_json.clone();
                Box::pin(async move {
                    let existing = virtual_libraries::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Virtual library {id} not found"))
                        })?;
                    let mut am: virtual_libraries::ActiveModel = existing.into();
                    am.name = Set(name);
                    am.media_type = Set(input.media_type.as_str().to_string());
                    am.rules_json = Set(rules_json);
                    am.enabled = Set(input.enabled);
                    am.updated_at = Set(now);
                    let row = am.update(tx).await.map_err(map_vl_write_err)?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;
        Ok(vl_to_view(saved))
    }

    /// Deletes a virtual library by ID, returning `NotFound` if no row existed.
    pub async fn delete_virtual_library(&self, id: VirtualLibraryId) -> Result<(), CoreError> {
        let deleted = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = virtual_libraries::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        if deleted == 0 {
            return Err(CoreError::NotFound(format!(
                "Virtual library {id} not found"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_vl_input_checks_chars_control_and_year_bounds() {
        let ok = SaveVirtualLibraryInput {
            name: "進".repeat(100),
            media_type: VirtualMediaType::Anime,
            rules: VirtualLibraryRules {
                year_min: Some(2000),
                year_max: Some(2025),
                ..Default::default()
            },
            enabled: true,
        };
        assert!(validate_vl_input(&ok).is_ok());

        let bad_ctrl = SaveVirtualLibraryInput {
            name: "Bad\nName".to_string(),
            media_type: VirtualMediaType::Any,
            rules: VirtualLibraryRules::default(),
            enabled: true,
        };
        assert!(validate_vl_input(&bad_ctrl).is_err());

        let bad_years = SaveVirtualLibraryInput {
            name: "Bad Years".to_string(),
            media_type: VirtualMediaType::Any,
            rules: VirtualLibraryRules {
                year_min: Some(2025),
                year_max: Some(2020),
                ..Default::default()
            },
            enabled: true,
        };
        assert!(validate_vl_input(&bad_years).is_err());
    }
}

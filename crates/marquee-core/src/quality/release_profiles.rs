//! Release profile CRUD (required/ignored terms, indexer/tag scoping) and domain mapping.
//!
//! Owns `list_release_profiles`, `get_release_profile`, `create_release_profile`,
//! `update_release_profile`, and `delete_release_profile` over `release_profiles` and
//! `release_profile_tags`. Does *not* own tag deletion guards (`tags`) or rule matching (`marquee_domain`).
//! Invariants: mutations verify referenced tags/indexers inside `write_tx` and invalidate the
//! compiled ruleset cache after commit.

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::{release_profile_tags, release_profiles};
use marquee_domain::quality::{CompiledRuleset, ReleaseProfileRule};
use marquee_domain::{IndexerId, ReleaseProfileId, RuleMediaScope, TagId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};

use super::types::{ReleaseProfileView, SaveReleaseProfileInput};
use super::validation::{validate_release_profile_input, verify_tags_exist};
use super::QualityService;
use crate::error::{CoreError, is_foreign_key_violation};

impl QualityService {
    pub async fn list_release_profiles(&self) -> Result<Vec<ReleaseProfileView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = release_profiles::Entity::find()
            .order_by_asc(release_profiles::Column::Name)
            .order_by_asc(release_profiles::Column::Id)
            .all(conn)
            .await?;
        hydrate_release_profiles(conn, rows).await
    }

    pub async fn get_release_profile(
        &self,
        id: ReleaseProfileId,
    ) -> Result<ReleaseProfileView, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = release_profiles::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Release profile {} not found",
                id.as_i64()
            )));
        };
        let mut views = hydrate_release_profiles(conn, vec![row]).await?;
        Ok(views.remove(0))
    }

    pub async fn create_release_profile(
        &self,
        input: SaveReleaseProfileInput,
    ) -> Result<ReleaseProfileView, CoreError> {
        let clean = validate_release_profile_input(input)?;
        let req_json =
            serde_json::to_string(&clean.required).map_err(|e| CoreError::Internal(e.into()))?;
        let ign_json =
            serde_json::to_string(&clean.ignored).map_err(|e| CoreError::Internal(e.into()))?;
        let now = Utc::now().fixed_offset();

        let id = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                let req_json = req_json.clone();
                let ign_json = ign_json.clone();
                Box::pin(async move {
                    verify_tags_exist(tx, &clean.tag_ids).await?;
                    let saved = release_profiles::ActiveModel {
                        name: Set(clean.name),
                        enabled: Set(clean.enabled),
                        media_type: Set(clean.media_type.as_str().to_string()),
                        required_json: Set(req_json),
                        ignored_json: Set(ign_json),
                        indexer_id: Set(clean.indexer_id.map(IndexerId::as_i64)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_foreign_key_violation(&e) {
                            CoreError::validation(
                                "Referenced indexer does not exist",
                                Some("indexer_id"),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    for tid in clean.tag_ids {
                        release_profile_tags::ActiveModel {
                            release_profile_id: Set(saved.id),
                            tag_id: Set(tid.as_i64()),
                        }
                        .insert(tx)
                        .await?;
                    }
                    Ok::<_, CoreError>(ReleaseProfileId::new(saved.id))
                })
            })
            .await?;

        self.invalidate_ruleset();
        self.get_release_profile(id).await
    }

    pub async fn update_release_profile(
        &self,
        id: ReleaseProfileId,
        input: SaveReleaseProfileInput,
    ) -> Result<ReleaseProfileView, CoreError> {
        let clean = validate_release_profile_input(input)?;
        let req_json =
            serde_json::to_string(&clean.required).map_err(|e| CoreError::Internal(e.into()))?;
        let ign_json =
            serde_json::to_string(&clean.ignored).map_err(|e| CoreError::Internal(e.into()))?;
        let now = Utc::now().fixed_offset();

        self.db
            .write_tx_retry(|tx| {
                let clean = clean.clone();
                let req_json = req_json.clone();
                let ign_json = ign_json.clone();
                Box::pin(async move {
                    let Some(existing) = release_profiles::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Release profile {} not found",
                            id.as_i64()
                        )));
                    };
                    verify_tags_exist(tx, &clean.tag_ids).await?;

                    let mut active: release_profiles::ActiveModel = existing.into();
                    active.name = Set(clean.name);
                    active.enabled = Set(clean.enabled);
                    active.media_type = Set(clean.media_type.as_str().to_string());
                    active.required_json = Set(req_json);
                    active.ignored_json = Set(ign_json);
                    active.indexer_id = Set(clean.indexer_id.map(IndexerId::as_i64));
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(|e| {
                        if is_foreign_key_violation(&e) {
                            CoreError::validation(
                                "Referenced indexer does not exist",
                                Some("indexer_id"),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    {
                        use sea_orm::{QuerySelect, sea_query::OnConflict};
                        let existing_tags: std::collections::BTreeSet<i64> =
                            release_profile_tags::Entity::find()
                                .select_only()
                                .column(release_profile_tags::Column::TagId)
                                .filter(
                                    release_profile_tags::Column::ReleaseProfileId.eq(id.as_i64()),
                                )
                                .into_tuple::<i64>()
                                .all(tx)
                                .await?
                                .into_iter()
                                .collect();
                        let desired_tags: std::collections::BTreeSet<i64> =
                            clean.tag_ids.into_iter().map(|t| t.as_i64()).collect();
                        let removed: Vec<i64> =
                            existing_tags.difference(&desired_tags).copied().collect();
                        for chunk in removed.chunks(400) {
                            release_profile_tags::Entity::delete_many()
                                .filter(
                                    release_profile_tags::Column::ReleaseProfileId.eq(id.as_i64()),
                                )
                                .filter(release_profile_tags::Column::TagId.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?;
                        }
                        let added: Vec<release_profile_tags::ActiveModel> = desired_tags
                            .difference(&existing_tags)
                            .copied()
                            .map(|tid| release_profile_tags::ActiveModel {
                                release_profile_id: Set(id.as_i64()),
                                tag_id: Set(tid),
                            })
                            .collect();
                        for chunk in added.chunks(400) {
                            match release_profile_tags::Entity::insert_many(chunk.to_vec())
                                .on_conflict(
                                    OnConflict::columns([
                                        release_profile_tags::Column::ReleaseProfileId,
                                        release_profile_tags::Column::TagId,
                                    ])
                                    .do_nothing()
                                    .to_owned(),
                                )
                                .exec(tx)
                                .await
                            {
                                Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                                Err(e) => return Err(e.into()),
                            }
                        }
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.invalidate_ruleset();
        self.get_release_profile(id).await
    }

    pub async fn delete_release_profile(&self, id: ReleaseProfileId) -> Result<(), CoreError> {
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let res = release_profiles::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Release profile {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;
        self.invalidate_ruleset();
        Ok(())
    }
}

pub(super) fn parse_string_vec_json(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}


pub(super) fn model_to_domain_release_profile(
    m: release_profiles::Model,
    tag_ids: Vec<TagId>,
) -> ReleaseProfileRule {
    ReleaseProfileRule {
        id: ReleaseProfileId::new(m.id),
        name: m.name,
        enabled: m.enabled,
        required: parse_string_vec_json(&m.required_json),
        ignored: parse_string_vec_json(&m.ignored_json),
        indexer_id: m.indexer_id.map(IndexerId::new),
        media_type: m
            .media_type
            .parse::<RuleMediaScope>()
            .unwrap_or(RuleMediaScope::Any),
        tag_ids,
    }
}


pub(super) async fn hydrate_release_profiles(
    conn: &DatabaseConnection,
    rows: Vec<release_profiles::Model>,
) -> Result<Vec<ReleaseProfileView>, CoreError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let mut tag_rows = Vec::new();
    for chunk in ids.chunks(500) {
        tag_rows.extend(
            release_profile_tags::Entity::find()
                .filter(release_profile_tags::Column::ReleaseProfileId.is_in(chunk.to_vec()))
                .all(conn)
                .await?,
        );
    }
    let mut tag_map: HashMap<i64, Vec<TagId>> = HashMap::new();
    for tr in tag_rows {
        tag_map
            .entry(tr.release_profile_id)
            .or_default()
            .push(TagId::new(tr.tag_id));
    }

    let items: Vec<(ReleaseProfileRule, chrono::DateTime<Utc>, chrono::DateTime<Utc>)> = rows
        .into_iter()
        .map(|row| {
            let mut tag_ids = tag_map.remove(&row.id).unwrap_or_default();
            tag_ids.sort_by_key(|t| t.as_i64());
            let created_at = row.created_at.with_timezone(&Utc);
            let updated_at = row.updated_at.with_timezone(&Utc);
            let domain_rule = model_to_domain_release_profile(row, tag_ids);
            (domain_rule, created_at, updated_at)
        })
        .collect();

    let build_views =
        move |items: Vec<(ReleaseProfileRule, chrono::DateTime<Utc>, chrono::DateTime<Utc>)>| {
            let mut out = Vec::with_capacity(items.len());
            for (domain_rule, created_at, updated_at) in items {
                let compiled =
                    CompiledRuleset::from_release_profiles(std::slice::from_ref(&domain_rule));
                out.push(ReleaseProfileView {
                    id: domain_rule.id,
                    name: domain_rule.name,
                    enabled: domain_rule.enabled,
                    required: domain_rule.required,
                    ignored: domain_rule.ignored,
                    indexer_id: domain_rule.indexer_id,
                    media_type: domain_rule.media_type,
                    tag_ids: domain_rule.tag_ids,
                    compile_warnings: compiled.warnings,
                    created_at,
                    updated_at,
                });
            }
            out
        };

    if items.len() >= 16 {
        tokio::task::spawn_blocking(move || build_views(items))
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Release profile compile panicked: {e}")))
    } else {
        Ok(build_views(items))
    }
}


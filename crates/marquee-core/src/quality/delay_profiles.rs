//! Delay profile CRUD and tag-association hydration for acquisition grab scheduling.
//!
//! Owns `list_delay_profiles`, `get_delay_profile`, `create_delay_profile`, `update_delay_profile`,
//! and `delete_delay_profile` over `delay_profiles` and `delay_profile_tags`. Does *not* own delay
//! evaluation or delayed-grab execution (`acquisition`).
//! Invariants: writes verify tag existence in `write_tx` and enforce exactly one default delay
//! profile (preventing unsetting or deleting the active default).

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::{delay_profile_tags, delay_profiles};
use marquee_domain::{DelayProfileId, RuleMediaScope, TagId};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, QueryOrder, Set,
};

use super::types::{DelayProfileView, PreferredProtocol, SaveDelayProfileInput};
use super::validation::{validate_delay_profile_input, verify_tags_exist};
use super::QualityService;
use crate::error::{CoreError, is_unique_violation};

impl QualityService {
    pub async fn list_delay_profiles(&self) -> Result<Vec<DelayProfileView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = delay_profiles::Entity::find()
            .order_by_asc(delay_profiles::Column::Priority)
            .order_by_asc(delay_profiles::Column::Id)
            .all(conn)
            .await?;
        hydrate_delay_profiles(conn, rows).await
    }

    pub async fn get_delay_profile(
        &self,
        id: DelayProfileId,
    ) -> Result<DelayProfileView, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = delay_profiles::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Delay profile {} not found",
                id.as_i64()
            )));
        };
        let mut views = hydrate_delay_profiles(conn, vec![row]).await?;
        Ok(views.remove(0))
    }

    pub async fn create_delay_profile(
        &self,
        input: SaveDelayProfileInput,
    ) -> Result<DelayProfileView, CoreError> {
        let clean = validate_delay_profile_input(input)?;
        let now = Utc::now().fixed_offset();

        let id = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                Box::pin(async move {
                    verify_tags_exist(tx, &clean.tag_ids).await?;
                    if clean.is_default {
                        let lock_key = format!("delay_profile_default:{}", clean.media_type.as_str());
                        marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;
                        clear_default_delay_profile(tx, clean.media_type, None).await?;
                    }
                    let saved = delay_profiles::ActiveModel {
                        name: Set(clean.name.clone()),
                        priority: Set(clean.priority),
                        enabled: Set(clean.enabled),
                        is_default: Set(clean.is_default),
                        enable_usenet: Set(clean.enable_usenet),
                        enable_torrent: Set(clean.enable_torrent),
                        media_type: Set(clean.media_type.as_str().to_string()),
                        preferred_protocol: Set(clean.preferred_protocol.as_str().to_string()),
                        usenet_delay_mins: Set(clean.usenet_delay_mins),
                        torrent_delay_mins: Set(clean.torrent_delay_mins),
                        fallback_protocol_delay_mins: Set(clean.fallback_protocol_delay_mins),
                        min_usenet_age_mins: Set(clean.min_usenet_age_mins),
                        bypass_if_highest_quality: Set(clean.bypass_if_highest_quality),
                        bypass_if_above_cf_score: Set(clean.bypass_if_above_cf_score),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!(
                                "A default delay profile already exists for media type '{}'",
                                clean.media_type.as_str()
                            ))
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    for tid in clean.tag_ids {
                        delay_profile_tags::ActiveModel {
                            delay_profile_id: Set(saved.id),
                            tag_id: Set(tid.as_i64()),
                        }
                        .insert(tx)
                        .await?;
                    }
                    Ok::<_, CoreError>(DelayProfileId::new(saved.id))
                })
            })
            .await?;

        self.get_delay_profile(id).await
    }

    pub async fn update_delay_profile(
        &self,
        id: DelayProfileId,
        input: SaveDelayProfileInput,
    ) -> Result<DelayProfileView, CoreError> {
        let clean = validate_delay_profile_input(input)?;
        let now = Utc::now().fixed_offset();

        self.db
            .write_tx_retry(|tx| {
                let clean = clean.clone();
                Box::pin(async move {
                    let Some(existing) = delay_profiles::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Delay profile {} not found",
                            id.as_i64()
                        )));
                    };
                    if existing.is_default && existing.media_type == "any" && (!clean.is_default || clean.media_type != RuleMediaScope::Any) {
                        return Err(CoreError::validation(
                            "Cannot unset is_default or change media_type on the global 'any' default delay profile; promote another 'any' profile instead",
                            Some("is_default"),
                        ));
                    }
                    verify_tags_exist(tx, &clean.tag_ids).await?;
                    let media_type_changed = existing.media_type != clean.media_type.as_str();
                    if clean.is_default && (!existing.is_default || media_type_changed) {
                        let lock_key = format!("delay_profile_default:{}", clean.media_type.as_str());
                        marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;
                        clear_default_delay_profile(tx, clean.media_type, Some(id.as_i64())).await?;
                    }

                    let mut active: delay_profiles::ActiveModel = existing.into();
                    active.name = Set(clean.name.clone());
                    active.priority = Set(clean.priority);
                    active.enabled = Set(clean.enabled);
                    active.is_default = Set(clean.is_default);
                    active.enable_usenet = Set(clean.enable_usenet);
                    active.enable_torrent = Set(clean.enable_torrent);
                    active.media_type = Set(clean.media_type.as_str().to_string());
                    active.preferred_protocol = Set(clean.preferred_protocol.as_str().to_string());
                    active.usenet_delay_mins = Set(clean.usenet_delay_mins);
                    active.torrent_delay_mins = Set(clean.torrent_delay_mins);
                    active.fallback_protocol_delay_mins = Set(clean.fallback_protocol_delay_mins);
                    active.min_usenet_age_mins = Set(clean.min_usenet_age_mins);
                    active.bypass_if_highest_quality = Set(clean.bypass_if_highest_quality);
                    active.bypass_if_above_cf_score = Set(clean.bypass_if_above_cf_score);
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!(
                                "Delay profile '{}' already exists",
                                clean.name
                            ))
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    {
                        use sea_orm::{QuerySelect, sea_query::OnConflict};
                        let existing_tags: std::collections::BTreeSet<i64> =
                            delay_profile_tags::Entity::find()
                                .select_only()
                                .column(delay_profile_tags::Column::TagId)
                                .filter(
                                    delay_profile_tags::Column::DelayProfileId.eq(id.as_i64()),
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
                            delay_profile_tags::Entity::delete_many()
                                .filter(
                                    delay_profile_tags::Column::DelayProfileId.eq(id.as_i64()),
                                )
                                .filter(delay_profile_tags::Column::TagId.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?;
                        }
                        let added: Vec<delay_profile_tags::ActiveModel> = desired_tags
                            .difference(&existing_tags)
                            .copied()
                            .map(|tid| delay_profile_tags::ActiveModel {
                                delay_profile_id: Set(id.as_i64()),
                                tag_id: Set(tid),
                            })
                            .collect();
                        for chunk in added.chunks(400) {
                            match delay_profile_tags::Entity::insert_many(chunk.to_vec())
                                .on_conflict(
                                    OnConflict::columns([
                                        delay_profile_tags::Column::DelayProfileId,
                                        delay_profile_tags::Column::TagId,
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

        self.get_delay_profile(id).await
    }

    pub async fn delete_delay_profile(&self, id: DelayProfileId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(existing) = delay_profiles::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Delay profile {} not found",
                            id.as_i64()
                        )));
                    };
                    if existing.is_default && existing.media_type == "any" {
                        return Err(CoreError::validation(
                            "Cannot delete the global 'any' default delay profile",
                            Some("is_default"),
                        ));
                    }
                    delay_profiles::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }
}

pub(super) async fn hydrate_delay_profiles(
    conn: &DatabaseConnection,
    rows: Vec<delay_profiles::Model>,
) -> Result<Vec<DelayProfileView>, CoreError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let mut tag_rows = Vec::new();
    for chunk in ids.chunks(500) {
        tag_rows.extend(
            delay_profile_tags::Entity::find()
                .filter(delay_profile_tags::Column::DelayProfileId.is_in(chunk.to_vec()))
                .all(conn)
                .await?,
        );
    }
    let mut tag_map: HashMap<i64, Vec<TagId>> = HashMap::new();
    for tr in tag_rows {
        tag_map
            .entry(tr.delay_profile_id)
            .or_default()
            .push(TagId::new(tr.tag_id));
    }

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut tag_ids = tag_map.remove(&row.id).unwrap_or_default();
        tag_ids.sort_by_key(|t| t.as_i64());
        let preferred_protocol = row
            .preferred_protocol
            .parse::<PreferredProtocol>()
            .unwrap_or(PreferredProtocol::Usenet);
        let media_type = row
            .media_type
            .parse::<RuleMediaScope>()
            .unwrap_or(RuleMediaScope::Any);
        out.push(DelayProfileView {
            id: DelayProfileId::new(row.id),
            name: row.name,
            priority: row.priority,
            enabled: row.enabled,
            is_default: row.is_default,
            enable_usenet: row.enable_usenet,
            enable_torrent: row.enable_torrent,
            media_type,
            preferred_protocol,
            usenet_delay_mins: row.usenet_delay_mins,
            torrent_delay_mins: row.torrent_delay_mins,
            fallback_protocol_delay_mins: row.fallback_protocol_delay_mins,
            min_usenet_age_mins: row.min_usenet_age_mins,
            bypass_if_highest_quality: row.bypass_if_highest_quality,
            bypass_if_above_cf_score: row.bypass_if_above_cf_score,
            tag_ids,
            created_at: row.created_at.with_timezone(&Utc),
            updated_at: row.updated_at.with_timezone(&Utc),
        });
    }
    Ok(out)
}


pub(super) async fn clear_default_delay_profile(
    tx: &DatabaseTransaction,
    media_type: RuleMediaScope,
    except_id: Option<i64>,
) -> Result<(), CoreError> {
    let mut query = delay_profiles::Entity::update_many()
        .col_expr(delay_profiles::Column::IsDefault, Expr::value(false))
        .filter(delay_profiles::Column::IsDefault.eq(true))
        .filter(delay_profiles::Column::MediaType.eq(media_type.as_str()));
    if let Some(eid) = except_id {
        query = query.filter(delay_profiles::Column::Id.ne(eid));
    }
    query.exec(tx).await?;
    Ok(())
}

// Re-export TransactionTrait usage check cleanly if needed; suppress unused if not directly called.

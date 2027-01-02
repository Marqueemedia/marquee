//! Strictly read-only (`ReadDb`) routing rule evaluation and bulk reconciliation preview.
//!
//! Owns `RoutingService::evaluate_for_context` and `RoutingService::preview_reconcile`, resolving
//! target placement, sibling collisions, and suggested folders/labels. Does *not* own rule CRUD
//! (`routing::rules`) or applying target relocations (`routing::jobs`, `targets::relocation`).
//! Invariants: zero DB writes; batch target hydration chunks `IN` queries by `ROUTING_BATCH_CHUNK_SIZE`.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use marquee_db::entities::{
    libraries, media_item_genres, media_items, root_folders, version_target_tags, version_targets,
};
use marquee_domain::{
    CompiledRoutingRuleset, GenreId, LibraryId, MediaItemId, MediaType, QualityProfileId,
    RootFolderId, RoutingEvalContext, RoutingMode, RoutingRuleId, RoutingRuleSpec, RoutingStage,
    SiblingTargetInfo, TagId, VersionTargetId, assess_target_collision, evaluate_routing_rules,
    profile_strict_resolutions, resolve_proposed_label, sanitize_folder_segment,
};
use sea_orm::sea_query::{Expr, ExprTrait, Query};
use sea_orm::{ColumnTrait, Condition, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder};

use super::types::{
    EvaluateRoutingInput, EvaluateRoutingOutput, ReconcileItemPreview, ReconcilePreviewFilter,
    RoutingRuleView,
};
use super::{ROUTING_BATCH_CHUNK_SIZE, RoutingService};
use crate::error::CoreError;
use crate::targets::{LexicalRootKind, remap_folder_path_for_dest_root, split_lexical_path};

fn clamp_label_chars(raw: String) -> String {
    raw.chars().take(64).collect::<String>().trim().to_string()
}

impl RoutingService {
    /// Pure read-only evaluation (`ReadDb`) used by Add modal, Version modal, Live Simulator,
    /// `ImportService`, `TargetService::update_target`, and `marquee-arr-v3`.
    pub async fn evaluate_for_context(
        &self,
        input: EvaluateRoutingInput,
    ) -> Result<EvaluateRoutingOutput, CoreError> {
        let settings = self.get_settings().await?;
        let rules = self.list_rules().await?;
        let specs: Vec<RoutingRuleSpec> = rules.iter().map(RoutingRuleView::to_spec).collect();

        let (profile_strict_res, profile_default_label) = match input.quality_profile_id {
            Some(pid) => match self.quality.get_profile(pid).await {
                Ok(view) => {
                    let prof = crate::quality::profile_view_to_domain(&view);
                    let default_label = view
                        .default_label
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    (profile_strict_resolutions(&prof), default_label)
                }
                Err(CoreError::NotFound(_)) => (Vec::new(), None),
                Err(err) => return Err(err),
            },
            None => (Vec::new(), None),
        };

        let conn = self.db.read().conn();
        let mut genre_ids = input.genre_ids;
        let mut content_rating = input.content_rating;
        let mut original_language = input.original_language;
        let mut default_folder_from_item: Option<String> = None;

        if let Some(mid) = input.media_item_id {
            if let Some(item) = media_items::Entity::find_by_id(mid.as_i64())
                .one(conn)
                .await?
            {
                if item.media_type != input.media_type.as_str() {
                    return Err(CoreError::validation(
                        format!(
                            "media_item_id {} has media_type '{}', which does not match requested '{}'",
                            mid.as_i64(),
                            item.media_type,
                            input.media_type.as_str()
                        ),
                        Some("media_item_id"),
                    ));
                }
                if content_rating.is_none() {
                    content_rating = item.content_rating.clone();
                }
                if original_language.is_none() {
                    original_language = item.original_language.clone();
                }
                let safe_title = sanitize_folder_segment(&item.title);
                default_folder_from_item = Some(match item.year {
                    Some(y) => format!("{safe_title} ({y})"),
                    None => safe_title,
                });
            }
            if genre_ids.is_empty() {
                let g_rows = media_item_genres::Entity::find()
                    .filter(media_item_genres::Column::MediaItemId.eq(mid.as_i64()))
                    .all(conn)
                    .await?;
                genre_ids = g_rows.into_iter().map(|g| GenreId::new(g.genre_id)).collect();
            }
        }

        let eval_ctx = RoutingEvalContext {
            stage: input.stage,
            media_type: input.media_type,
            tag_ids: &input.tag_ids,
            genre_ids: &genre_ids,
            quality_profile_id: input.quality_profile_id,
            profile_strict_resolutions: &profile_strict_res,
            has_file: input.has_file,
            file_resolution: input.file_resolution.as_deref(),
            file_hdr_format: input.file_hdr_format.as_deref(),
            content_rating: content_rating.as_deref(),
            original_language: original_language.as_deref(),
            edition: input.edition.as_deref(),
        };

        let evaluation = evaluate_routing_rules(&specs, &eval_ctx);

        let matched_rule = evaluation
            .matched_rule_id
            .and_then(|rid| rules.iter().find(|r| r.id == rid));
        let target_library_name = matched_rule.map(|r| r.target_library_name.clone());
        let target_root_folder_path = matched_rule.map(|r| r.target_root_folder_path.clone());

        let resolved_label = evaluation
            .default_label
            .clone()
            .or_else(|| profile_default_label.clone())
            .or_else(|| {
                if settings.default_label_from_library {
                    target_library_name.clone()
                } else {
                    None
                }
            })
            .map(clamp_label_chars)
            .filter(|s| !s.is_empty());

        let (existing_siblings, collision) =
            if let (Some(mid), Some(dest_lib_id), Some(dest_rf_id)) = (
                input.media_item_id,
                evaluation.target_library_id,
                evaluation.target_root_folder_id,
            ) {
                let siblings: Vec<SiblingTargetInfo> = load_library_siblings(conn, mid, dest_lib_id)
                    .await?
                    .into_iter()
                    .filter(|s| input.moving_target_id.is_none_or(|id| s.version_target_id != id))
                    .collect();
                let raw_folder_path = input
                    .proposed_folder_path
                    .as_deref()
                    .or(default_folder_from_item.as_deref())
                    .unwrap_or("");
                let dest_root_str = target_root_folder_path.as_deref().unwrap_or("");
                let is_lexical_abs = split_lexical_path(raw_folder_path)
                    .is_ok_and(|(kind, _)| kind != LexicalRootKind::Relative);
                let folder_path = if !dest_root_str.is_empty() && is_lexical_abs {
                    let loaded_src_root = if let Some(tid) = input.moving_target_id {
                        match version_targets::Entity::find_by_id(tid.as_i64())
                            .one(conn)
                            .await?
                        {
                            Some(t) => root_folders::Entity::find_by_id(t.root_folder_id)
                                .one(conn)
                                .await?
                                .map(|rf| rf.path),
                            None => None,
                        }
                    } else {
                        None
                    };
                    let fallback_parent = std::path::Path::new(raw_folder_path)
                        .parent()
                        .and_then(|p| p.to_str())
                        .unwrap_or(dest_root_str);
                    let src_root = loaded_src_root.as_deref().unwrap_or(fallback_parent);
                    remap_folder_path_for_dest_root(raw_folder_path, src_root, dest_root_str)
                } else {
                    raw_folder_path.to_string()
                };
                let label = resolve_proposed_label(
                    evaluation
                        .default_label
                        .as_deref()
                        .or(profile_default_label.as_deref()),
                    target_library_name.as_deref().filter(|_| settings.default_label_from_library),
                    input.proposed_label.as_deref(),
                    true,
                );
                let assessment = assess_target_collision(
                    &siblings,
                    input.moving_target_id,
                    dest_rf_id,
                    target_root_folder_path.as_deref(),
                    &folder_path,
                    &label,
                    input.edition.as_deref(),
                    settings.folder_layout,
                );
                (siblings, Some(assessment))
            } else {
                (Vec::new(), None)
            };

        Ok(EvaluateRoutingOutput {
            evaluation,
            target_library_name,
            target_root_folder_path,
            resolved_label,
            folder_layout: settings.folder_layout,
            existing_siblings,
            collision,
        })
    }

    /// Read-only dry-run diff (`ReadDb`) of all `routing_mode = 'auto'` targets whose matched
    /// rule recommends a different `(library_id, root_folder_id)` than their current placement.
    pub async fn preview_reconcile(
        &self,
        filter: ReconcilePreviewFilter,
    ) -> Result<Vec<ReconcileItemPreview>, CoreError> {
        let conn = self.db.read().conn();
        if let Some(lid) = filter.library_id
            && libraries::Entity::find_by_id(lid.as_i64())
                .one(conn)
                .await?
                .is_none()
        {
            return Err(CoreError::NotFound(format!("Library {} not found", lid.as_i64())));
        }
        let settings = self.get_settings().await?;
        let rules = self.list_rules().await?;
        if rules.iter().all(|r| !r.enabled) {
            return Ok(Vec::new());
        }
        let specs: Vec<RoutingRuleSpec> = rules.iter().map(RoutingRuleView::to_spec).collect();
        let compiled_rules = CompiledRoutingRuleset::compile(specs);
        let rules_by_id: HashMap<RoutingRuleId, &RoutingRuleView> =
            rules.iter().map(|r| (r.id, r)).collect();

        let mut cond = Condition::all();
        if !filter.include_pinned {
            cond = cond.add(version_targets::Column::RoutingMode.eq("auto"));
        }
        if let Some(lid) = filter.library_id {
            cond = cond.add(version_targets::Column::LibraryId.eq(lid.as_i64()));
        }
        if let Some(filter_mt) = filter.media_type {
            let mut mt_sub = Query::select();
            mt_sub
                .column(media_items::Column::Id)
                .from(media_items::Entity)
                .and_where(Expr::col(media_items::Column::MediaType).eq(filter_mt.as_str()));
            cond = cond.add(version_targets::Column::MediaItemId.in_subquery(mt_sub));
        }

        let targets = version_targets::Entity::find()
            .filter(cond)
            .order_by_asc(version_targets::Column::Id)
            .all(conn)
            .await?;
        if targets.is_empty() {
            return Ok(Vec::new());
        }

        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let mut items: HashMap<i64, media_items::Model> = HashMap::with_capacity(item_ids.len());
        let mut genres_by_item: HashMap<i64, Vec<GenreId>> = HashMap::new();
        let mut all_siblings_by_item_lib: HashMap<(i64, i64), Vec<SiblingTargetInfo>> =
            HashMap::new();
        for chunk in item_ids.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            for m in media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                items.insert(m.id, m);
            }
            for row in media_item_genres::Entity::find()
                .filter(media_item_genres::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                genres_by_item
                    .entry(row.media_item_id)
                    .or_default()
                    .push(GenreId::new(row.genre_id));
            }
            for row in version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
                .order_by_asc(version_targets::Column::Id)
                .all(conn)
                .await?
            {
                all_siblings_by_item_lib
                    .entry((row.media_item_id, row.library_id))
                    .or_default()
                    .push(SiblingTargetInfo {
                        version_target_id: VersionTargetId::new(row.id),
                        root_folder_id: RootFolderId::new(row.root_folder_id),
                        folder_path: row.folder_path,
                        label: row.label,
                        edition: row.edition,
                    });
            }
        }

        let libs_map: HashMap<i64, String> = libraries::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|l| (l.id, l.name))
            .collect();
        let rfs_map: HashMap<i64, String> = root_folders::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|rf| (rf.id, rf.path))
            .collect();

        let target_ids: Vec<i64> = targets.iter().map(|t| t.id).collect();
        let mut tags_by_target: HashMap<i64, Vec<TagId>> = HashMap::new();
        for chunk in target_ids.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            for row in version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                tags_by_target
                    .entry(row.version_target_id)
                    .or_default()
                    .push(TagId::new(row.tag_id));
            }
        }

        // Cache profile strict resolutions for referenced quality profiles.
        let mut prof_res_cache: HashMap<i64, Vec<String>> = HashMap::new();
        for pid in targets
            .iter()
            .filter_map(|t| t.quality_profile_id)
            .collect::<BTreeSet<_>>()
        {
            match self
                .quality
                .get_domain_profile(QualityProfileId::new(pid))
                .await
            {
                Ok(prof) => {
                    prof_res_cache.insert(pid, profile_strict_resolutions(&prof));
                }
                Err(CoreError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }

        let mut previews = Vec::new();
        for target in targets {
            let Some(item) = items.get(&target.media_item_id) else {
                continue;
            };
            let Ok(media_type) = MediaType::from_str(&item.media_type) else {
                continue;
            };
            if let Some(filter_mt) = filter.media_type
                && filter_mt != media_type
            {
                continue;
            }

            let tag_ids = tags_by_target
                .get(&target.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let genre_ids = genres_by_item
                .get(&target.media_item_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let prof_res = target
                .quality_profile_id
                .and_then(|pid| prof_res_cache.get(&pid))
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let eval_ctx = RoutingEvalContext {
                stage: RoutingStage::Reconcile,
                media_type,
                tag_ids,
                genre_ids,
                quality_profile_id: target.quality_profile_id.map(QualityProfileId::new),
                profile_strict_resolutions: prof_res,
                has_file: target.file_count > 0,
                file_resolution: target.best_resolution.as_deref(),
                file_hdr_format: target.best_hdr.as_deref(),
                content_rating: item.content_rating.as_deref(),
                original_language: item.original_language.as_deref(),
                edition: target.edition.as_deref(),
            };

            let eval = compiled_rules.evaluate(&eval_ctx);
            let (Some(rule_id), Some(dest_lib_id), Some(dest_rf_id)) = (
                eval.matched_rule_id,
                eval.target_library_id,
                eval.target_root_folder_id,
            ) else {
                continue;
            };

            // Only include targets whose destination differs from current placement.
            if dest_lib_id.as_i64() == target.library_id
                && dest_rf_id.as_i64() == target.root_folder_id
            {
                continue;
            }

            let Some(rule_view) = rules_by_id.get(&rule_id) else {
                continue;
            };

            let existing_siblings: Vec<SiblingTargetInfo> = all_siblings_by_item_lib
                .get(&(target.media_item_id, dest_lib_id.as_i64()))
                .into_iter()
                .flatten()
                .filter(|s| s.version_target_id.as_i64() != target.id)
                .cloned()
                .collect();

            let proposed_label = resolve_proposed_label(
                eval.default_label.as_deref(),
                settings
                    .default_label_from_library
                    .then_some(rule_view.target_library_name.as_str()),
                Some(target.label.as_str()),
                true,
            );

            let current_root_path = rfs_map
                .get(&target.root_folder_id)
                .map(String::as_str)
                .unwrap_or("");
            let remapped_folder_path = remap_folder_path_for_dest_root(
                &target.folder_path,
                current_root_path,
                &rule_view.target_root_folder_path,
            );

            let collision = assess_target_collision(
                &existing_siblings,
                Some(VersionTargetId::new(target.id)),
                dest_rf_id,
                Some(rule_view.target_root_folder_path.as_str()),
                &remapped_folder_path,
                &proposed_label,
                target.edition.as_deref(),
                settings.folder_layout,
            );

            let suggested_label = collision.suggested_label.clone().or_else(|| {
                if proposed_label != target.label {
                    Some(proposed_label.clone())
                } else {
                    None
                }
            });
            let suggested_folder_path = collision.suggested_folder_path.clone().or_else(|| {
                if remapped_folder_path != target.folder_path {
                    Some(remapped_folder_path.clone())
                } else {
                    None
                }
            });

            // Project this planned move into the batch sibling map (removing the old entry and
            // replacing any existing entry for `target.id` instead of duplicating it).
            if let Some(old_list) =
                all_siblings_by_item_lib.get_mut(&(target.media_item_id, target.library_id))
            {
                old_list.retain(|s| s.version_target_id.as_i64() != target.id);
            }
            let dest_list = all_siblings_by_item_lib
                .entry((target.media_item_id, dest_lib_id.as_i64()))
                .or_default();
            dest_list.retain(|s| s.version_target_id.as_i64() != target.id);
            dest_list.push(SiblingTargetInfo {
                version_target_id: VersionTargetId::new(target.id),
                root_folder_id: dest_rf_id,
                folder_path: suggested_folder_path
                    .clone()
                    .unwrap_or(remapped_folder_path),
                label: suggested_label.clone().unwrap_or(proposed_label),
                edition: target.edition.clone(),
            });

            let routing_mode = target
                .routing_mode
                .parse::<RoutingMode>()
                .unwrap_or(RoutingMode::Auto);
            previews.push(ReconcileItemPreview {
                version_target_id: VersionTargetId::new(target.id),
                media_item_id: MediaItemId::new(target.media_item_id),
                title: item.title.clone(),
                year: item.year,
                media_type,
                routing_mode,
                current_library_id: LibraryId::new(target.library_id),
                current_library_name: libs_map
                    .get(&target.library_id)
                    .cloned()
                    .unwrap_or_default(),
                current_root_folder_id: RootFolderId::new(target.root_folder_id),
                current_root_folder_path: rfs_map
                    .get(&target.root_folder_id)
                    .cloned()
                    .unwrap_or_default(),
                current_folder_path: target.folder_path,
                current_label: target.label,
                matched_rule_id: rule_id,
                matched_rule_name: rule_view.name.clone(),
                dest_library_id: dest_lib_id,
                dest_library_name: rule_view.target_library_name.clone(),
                dest_root_folder_id: dest_rf_id,
                dest_root_folder_path: rule_view.target_root_folder_path.clone(),
                suggested_label,
                suggested_folder_path,
                file_count: target.file_count,
                total_size_bytes: target.total_size_bytes,
                best_resolution: target.best_resolution,
                best_hdr: target.best_hdr,
                collision,
                existing_siblings,
            });
        }

        Ok(previews)
    }

    pub async fn load_library_siblings(
        &self,
        media_item_id: MediaItemId,
        library_id: LibraryId,
    ) -> Result<Vec<SiblingTargetInfo>, CoreError> {
        load_library_siblings(self.db.read().conn(), media_item_id, library_id).await
    }
}

async fn load_library_siblings<C: ConnectionTrait>(
    conn: &C,
    media_item_id: MediaItemId,
    library_id: LibraryId,
) -> Result<Vec<SiblingTargetInfo>, CoreError> {
    let rows = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
        .filter(version_targets::Column::LibraryId.eq(library_id.as_i64()))
        .order_by_asc(version_targets::Column::Id)
        .all(conn)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| SiblingTargetInfo {
            version_target_id: VersionTargetId::new(r.id),
            root_folder_id: RootFolderId::new(r.root_folder_id),
            folder_path: r.folder_path,
            label: r.label,
            edition: r.edition,
        })
        .collect())
}

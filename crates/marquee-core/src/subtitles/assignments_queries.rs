//! 3-level subtitle profile inheritance, bulk target assignment, and read-only inventory,
//! wanted, history, and blocklist queries on `SubtitleService`.
//!
//! Owns precedence resolution (`version_target` -> `media_item` -> `library`, honoring explicit
//! `disabled`), 4-case ID-array validation for bulk assignments, `ReadDb`-only wanted evaluation
//! (`only_when_audio_mismatch`, `ignore_embedded_pgs`, `skip_hardcoded_subs`, upgrade window), and history/blocklist reads.
//! Does *not* own provider/profile CRUD (`providers_profiles.rs`) or search/sync (`engine.rs`).
//! Invariants: all `list_*` / `get_*` reads use `ReadDb`; `bulk_set_target_assignments` locks
//! `version_targets` in ascending ID order inside `write_tx_retry`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::str::FromStr;

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use marquee_db::PgLockExt;
use marquee_db::entities::{
    episodes, libraries, media_file_episodes, media_files, media_items, media_subtitles,
    subtitle_blocklist, subtitle_history, subtitle_profile_assignments, subtitle_profiles,
    version_targets,
};
use marquee_domain::enums::{
    HearingImpairedPolicy, SubtitleAssignmentScope, SubtitleFormat, SubtitleHistoryAction,
    SubtitleProviderType, SubtitleSource,
};
use marquee_domain::subtitles::{
    SubtitleProfileItemRule, canonicalize_subtitle_language, has_hardcoded_subtitle_tag,
    is_subtitle_upgradeable, should_skip_slot_for_audio, subtitle_languages_match,
};
use marquee_domain::{LibraryId, MediaFileId, MediaItemId, VersionTargetId};
use marquee_integrations::mediainfo::ProbedMediaInfo;

use crate::error::CoreError;

use super::SubtitleService;
use super::types::{
    BulkSetSubtitleAssignmentInput, BulkSetSubtitleAssignmentResult,
    EffectiveSubtitleProfileView, MediaFileSubtitlesView, MediaSubtitleView,
    MissingSubtitleSlotView, SetSubtitleAssignmentInput, SubtitleAssignmentView,
    SubtitleBlocklistView, SubtitleHistoryView, SubtitleProfileView, SubtitleWantedItemView,
    SubtitleWantedPage, SubtitleWantedQuery,
};

const MAX_BULK_ASSIGN_TARGETS: usize = 500;

type AssignmentMaps = (
    HashMap<i64, subtitle_profile_assignments::Model>,
    HashMap<i64, subtitle_profile_assignments::Model>,
    HashMap<i64, subtitle_profile_assignments::Model>,
);

impl SubtitleService {
    pub(super) fn resolve_effective_from_maps(
        library_id: i64,
        media_item_id: i64,
        version_target_id: i64,
        target_assigns: &HashMap<i64, subtitle_profile_assignments::Model>,
        item_assigns: &HashMap<i64, subtitle_profile_assignments::Model>,
        library_assigns: &HashMap<i64, subtitle_profile_assignments::Model>,
        profiles_by_id: &HashMap<i64, SubtitleProfileView>,
    ) -> EffectiveSubtitleProfileView {
        let picked = target_assigns
            .get(&version_target_id)
            .map(|a| (SubtitleAssignmentScope::VersionTarget, a))
            .or_else(|| {
                item_assigns
                    .get(&media_item_id)
                    .map(|a| (SubtitleAssignmentScope::MediaItem, a))
            })
            .or_else(|| {
                library_assigns
                    .get(&library_id)
                    .map(|a| (SubtitleAssignmentScope::Library, a))
            });
        let Some((scope, assign)) = picked else {
            return EffectiveSubtitleProfileView {
                source_scope: None,
                disabled: false,
                profile: None,
            };
        };
        if assign.disabled {
            return EffectiveSubtitleProfileView {
                source_scope: Some(scope),
                disabled: true,
                profile: None,
            };
        }
        EffectiveSubtitleProfileView {
            source_scope: Some(scope),
            disabled: false,
            profile: assign
                .subtitle_profile_id
                .and_then(|pid| profiles_by_id.get(&pid).cloned()),
        }
    }

    pub(super) async fn load_assignment_maps_conn(
        conn: &DatabaseConnection,
    ) -> Result<AssignmentMaps, CoreError> {
        let all = subtitle_profile_assignments::Entity::find().all(conn).await?;
        let mut by_target = HashMap::new();
        let mut by_item = HashMap::new();
        let mut by_lib = HashMap::new();
        for a in all {
            match a.scope_type.as_str() {
                "version_target" => {
                    if let Some(id) = a.version_target_id {
                        by_target.insert(id, a);
                    }
                }
                "media_item" => {
                    if let Some(id) = a.media_item_id {
                        by_item.insert(id, a);
                    }
                }
                "library" => {
                    if let Some(id) = a.library_id {
                        by_lib.insert(id, a);
                    }
                }
                _ => {}
            }
        }
        Ok((by_target, by_item, by_lib))
    }

    pub(super) async fn resolve_effective_profile_conn(
        conn: &DatabaseConnection,
        library_id: i64,
        media_item_id: i64,
        version_target_id: i64,
    ) -> Result<EffectiveSubtitleProfileView, CoreError> {
        let profiles = Self::load_profiles_conn(conn).await?;
        let profiles_by_id: HashMap<i64, SubtitleProfileView> =
            profiles.into_iter().map(|p| (p.id, p)).collect();
        let (by_target, by_item, by_lib) = Self::load_assignment_maps_conn(conn).await?;
        Ok(Self::resolve_effective_from_maps(
            library_id,
            media_item_id,
            version_target_id,
            &by_target,
            &by_item,
            &by_lib,
            &profiles_by_id,
        ))
    }

    pub async fn list_assignments(
        &self,
        library_id: Option<LibraryId>,
        media_item_id: Option<MediaItemId>,
        version_target_id: Option<VersionTargetId>,
    ) -> Result<Vec<SubtitleAssignmentView>, CoreError> {
        let conn = self.db.read().conn();
        let mut q = subtitle_profile_assignments::Entity::find()
            .order_by_asc(subtitle_profile_assignments::Column::Id);
        if let Some(lid) = library_id {
            q = q.filter(subtitle_profile_assignments::Column::LibraryId.eq(lid.as_i64()));
        }
        if let Some(mid) = media_item_id {
            q = q.filter(subtitle_profile_assignments::Column::MediaItemId.eq(mid.as_i64()));
        }
        if let Some(tid) = version_target_id {
            q = q.filter(subtitle_profile_assignments::Column::VersionTargetId.eq(tid.as_i64()));
        }
        let rows = q.all(conn).await?;
        Ok(rows
            .into_iter()
            .map(|r| SubtitleAssignmentView {
                id: r.id,
                scope: SubtitleAssignmentScope::from_str(&r.scope_type)
                    .unwrap_or(SubtitleAssignmentScope::Library),
                library_id: r.library_id.map(LibraryId::new),
                media_item_id: r.media_item_id.map(MediaItemId::new),
                version_target_id: r.version_target_id.map(VersionTargetId::new),
                subtitle_profile_id: r.subtitle_profile_id,
                disabled: r.disabled,
                updated_at: r.updated_at.with_timezone(&Utc),
            })
            .collect())
    }

    fn validate_assignment_input(input: &SetSubtitleAssignmentInput) -> Result<(), CoreError> {
        if input.clear {
            return Ok(());
        }
        if input.disabled && input.subtitle_profile_id.is_some() {
            return Err(CoreError::validation(
                "Cannot specify subtitle_profile_id when disabled is true",
                Some("subtitle_profile_id"),
            ));
        }
        if !input.disabled && input.subtitle_profile_id.is_none() {
            return Err(CoreError::validation(
                "Specify subtitle_profile_id, disabled=true, or clear=true",
                Some("subtitle_profile_id"),
            ));
        }
        Ok(())
    }

    async fn upsert_assignment(
        &self,
        scope: SubtitleAssignmentScope,
        entity_id: i64,
        input: SetSubtitleAssignmentInput,
    ) -> Result<Option<SubtitleAssignmentView>, CoreError> {
        Self::validate_assignment_input(&input)?;
        let now = Utc::now().fixed_offset();
        let saved = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    match scope {
                        SubtitleAssignmentScope::Library => {
                            if libraries::Entity::find_by_id(entity_id)
                                .lock_exclusive_pg(tx)
                                .one(tx)
                                .await?
                                .is_none()
                            {
                                return Err(CoreError::NotFound(format!(
                                    "Library {entity_id} not found"
                                )));
                            }
                        }
                        SubtitleAssignmentScope::MediaItem => {
                            if media_items::Entity::find_by_id(entity_id)
                                .lock_exclusive_pg(tx)
                                .one(tx)
                                .await?
                                .is_none()
                            {
                                return Err(CoreError::NotFound(format!(
                                    "Media item {entity_id} not found"
                                )));
                            }
                        }
                        SubtitleAssignmentScope::VersionTarget => {
                            if version_targets::Entity::find_by_id(entity_id)
                                .lock_exclusive_pg(tx)
                                .one(tx)
                                .await?
                                .is_none()
                            {
                                return Err(CoreError::NotFound(format!(
                                    "Version target {entity_id} not found"
                                )));
                            }
                        }
                    }

                    if !input.clear
                        && let Some(pid) = input.subtitle_profile_id
                        && subtitle_profiles::Entity::find_by_id(pid)
                            .one(tx)
                            .await?
                            .is_none()
                    {
                        return Err(CoreError::NotFound(format!(
                            "Subtitle profile {pid} not found"
                        )));
                    }

                    let col = match scope {
                        SubtitleAssignmentScope::Library => {
                            subtitle_profile_assignments::Column::LibraryId
                        }
                        SubtitleAssignmentScope::MediaItem => {
                            subtitle_profile_assignments::Column::MediaItemId
                        }
                        SubtitleAssignmentScope::VersionTarget => {
                            subtitle_profile_assignments::Column::VersionTargetId
                        }
                    };
                    let existing = subtitle_profile_assignments::Entity::find()
                        .filter(subtitle_profile_assignments::Column::ScopeType.eq(scope.as_str()))
                        .filter(col.eq(entity_id))
                        .one(tx)
                        .await?;

                    if input.clear {
                        if let Some(row) = existing {
                            subtitle_profile_assignments::Entity::delete_by_id(row.id)
                                .exec(tx)
                                .await?;
                        }
                        return Ok::<_, CoreError>(None);
                    }

                    let model = if let Some(row) = existing {
                        let mut am: subtitle_profile_assignments::ActiveModel = row.into();
                        am.subtitle_profile_id = Set(input.subtitle_profile_id);
                        am.disabled = Set(input.disabled);
                        am.updated_at = Set(now);
                        am.update(tx).await?
                    } else {
                        subtitle_profile_assignments::ActiveModel {
                            scope_type: Set(scope.as_str().to_string()),
                            library_id: Set((scope == SubtitleAssignmentScope::Library)
                                .then_some(entity_id)),
                            media_item_id: Set((scope == SubtitleAssignmentScope::MediaItem)
                                .then_some(entity_id)),
                            version_target_id: Set(
                                (scope == SubtitleAssignmentScope::VersionTarget)
                                    .then_some(entity_id),
                            ),
                            subtitle_profile_id: Set(input.subtitle_profile_id),
                            disabled: Set(input.disabled),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?
                    };
                    Ok(Some(SubtitleAssignmentView {
                        id: model.id,
                        scope,
                        library_id: model.library_id.map(LibraryId::new),
                        media_item_id: model.media_item_id.map(MediaItemId::new),
                        version_target_id: model.version_target_id.map(VersionTargetId::new),
                        subtitle_profile_id: model.subtitle_profile_id,
                        disabled: model.disabled,
                        updated_at: model.updated_at.with_timezone(&Utc),
                    }))
                })
            })
            .await?;

        Ok(saved)
    }

    pub async fn set_library_assignment(
        &self,
        library_id: LibraryId,
        input: SetSubtitleAssignmentInput,
    ) -> Result<Option<SubtitleAssignmentView>, CoreError> {
        self.upsert_assignment(SubtitleAssignmentScope::Library, library_id.as_i64(), input)
            .await
    }

    pub async fn set_media_item_assignment(
        &self,
        media_item_id: MediaItemId,
        input: SetSubtitleAssignmentInput,
    ) -> Result<Option<SubtitleAssignmentView>, CoreError> {
        self.upsert_assignment(
            SubtitleAssignmentScope::MediaItem,
            media_item_id.as_i64(),
            input,
        )
        .await
    }

    pub async fn set_target_assignment(
        &self,
        version_target_id: VersionTargetId,
        input: SetSubtitleAssignmentInput,
    ) -> Result<Option<SubtitleAssignmentView>, CoreError> {
        self.upsert_assignment(
            SubtitleAssignmentScope::VersionTarget,
            version_target_id.as_i64(),
            input,
        )
        .await
    }

    /// Bulk-updates `version_target`-level subtitle profile assignments with strict 4-case
    /// ID-array validation (`[]`, duplicate IDs, non-existent IDs, valid batch).
    pub async fn bulk_set_target_assignments(
        &self,
        input: BulkSetSubtitleAssignmentInput,
    ) -> Result<BulkSetSubtitleAssignmentResult, CoreError> {
        if input.target_ids.is_empty() {
            return Err(CoreError::validation(
                "target_ids must not be empty",
                Some("target_ids"),
            ));
        }
        if input.target_ids.len() > MAX_BULK_ASSIGN_TARGETS {
            return Err(CoreError::validation(
                format!("target_ids must contain at most {MAX_BULK_ASSIGN_TARGETS} targets"),
                Some("target_ids"),
            ));
        }
        let mut unique = BTreeSet::new();
        for tid in &input.target_ids {
            if !unique.insert(tid.as_i64()) {
                return Err(CoreError::validation(
                    format!("Duplicate version target ID {} in target_ids", tid.as_i64()),
                    Some("target_ids"),
                ));
            }
        }
        let single_input = SetSubtitleAssignmentInput {
            subtitle_profile_id: input.subtitle_profile_id,
            disabled: input.disabled,
            clear: input.clear,
        };
        Self::validate_assignment_input(&single_input)?;

        let sorted_ids: Vec<i64> = unique.into_iter().collect();
        let now = Utc::now().fixed_offset();
        let updated_count = self
            .db
            .write_tx_retry(|tx| {
                let sorted_ids = sorted_ids.clone();
                Box::pin(async move {
                    let found = version_targets::Entity::find()
                        .filter(version_targets::Column::Id.is_in(sorted_ids.clone()))
                        .order_by_asc(version_targets::Column::Id)
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?;
                    if found.len() != sorted_ids.len() {
                        return Err(CoreError::NotFound(
                            "One or more version_target_ids do not exist".to_string(),
                        ));
                    }
                    if !input.clear
                        && let Some(pid) = input.subtitle_profile_id
                        && subtitle_profiles::Entity::find_by_id(pid)
                            .one(tx)
                            .await?
                            .is_none()
                    {
                        return Err(CoreError::NotFound(format!(
                            "Subtitle profile {pid} not found"
                        )));
                    }

                    let existing = subtitle_profile_assignments::Entity::find()
                        .filter(subtitle_profile_assignments::Column::ScopeType.eq("version_target"))
                        .filter(
                            subtitle_profile_assignments::Column::VersionTargetId
                                .is_in(sorted_ids.clone()),
                        )
                        .all(tx)
                        .await?;
                    let mut existing_by_tid: HashMap<i64, subtitle_profile_assignments::Model> =
                        existing
                            .into_iter()
                            .filter_map(|r| r.version_target_id.map(|id| (id, r)))
                            .collect();

                    for tid in &sorted_ids {
                        if input.clear {
                            if let Some(row) = existing_by_tid.remove(tid) {
                                subtitle_profile_assignments::Entity::delete_by_id(row.id)
                                    .exec(tx)
                                    .await?;
                            }
                        } else if let Some(row) = existing_by_tid.remove(tid) {
                            let mut am: subtitle_profile_assignments::ActiveModel = row.into();
                            am.subtitle_profile_id = Set(input.subtitle_profile_id);
                            am.disabled = Set(input.disabled);
                            am.updated_at = Set(now);
                            am.update(tx).await?;
                        } else {
                            subtitle_profile_assignments::ActiveModel {
                                scope_type: Set("version_target".to_string()),
                                library_id: Set(None),
                                media_item_id: Set(None),
                                version_target_id: Set(Some(*tid)),
                                subtitle_profile_id: Set(input.subtitle_profile_id),
                                disabled: Set(input.disabled),
                                updated_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                        }
                    }
                    Ok::<_, CoreError>(sorted_ids.len())
                })
            })
            .await?;

        Ok(BulkSetSubtitleAssignmentResult { updated_count })
    }

    pub(super) fn map_media_subtitle_view(row: media_subtitles::Model) -> MediaSubtitleView {
        MediaSubtitleView {
            id: row.id,
            media_file_id: MediaFileId::new(row.media_file_id),
            source: SubtitleSource::from_str(&row.source).unwrap_or(SubtitleSource::Sidecar),
            stream_index: row.stream_index,
            relative_path: row.relative_path,
            language: row.language,
            format: SubtitleFormat::from_str(&row.format).unwrap_or(SubtitleFormat::Other),
            forced: row.forced,
            hearing_impaired: row.hearing_impaired,
            provider_type: row
                .provider_type
                .as_deref()
                .and_then(|p| SubtitleProviderType::from_str(p).ok()),
            provider_sub_id: row.provider_sub_id,
            match_score: row.match_score,
            is_upgradeable: row.is_upgradeable,
            timing_synced: row.timing_synced,
            discovered_at: row.discovered_at.with_timezone(&Utc),
        }
    }

    pub async fn get_file_subtitles(
        &self,
        media_file_id: MediaFileId,
    ) -> Result<MediaFileSubtitlesView, CoreError> {
        let conn = self.db.read().conn();
        let file = media_files::Entity::find_by_id(media_file_id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media file {} not found", media_file_id.as_i64()))
            })?;
        let target = version_targets::Entity::find_by_id(file.version_target_id)
            .one(conn)
            .await?
            .ok_or_else(|| CoreError::NotFound("Owning version target not found".to_string()))?;
        let effective_profile = Self::resolve_effective_profile_conn(
            conn,
            target.library_id,
            target.media_item_id,
            target.id,
        )
        .await?;
        let subs = media_subtitles::Entity::find()
            .filter(media_subtitles::Column::MediaFileId.eq(file.id))
            .order_by_asc(media_subtitles::Column::Source)
            .order_by_asc(media_subtitles::Column::Language)
            .order_by_asc(media_subtitles::Column::Id)
            .all(conn)
            .await?;

        Ok(MediaFileSubtitlesView {
            media_file_id: MediaFileId::new(file.id),
            media_item_id: MediaItemId::new(target.media_item_id),
            version_target_id: VersionTargetId::new(target.id),
            relative_path: file.relative_path,
            audio_languages: file.audio_languages,
            effective_profile,
            subtitles: subs.into_iter().map(Self::map_media_subtitle_view).collect(),
        })
    }

    pub async fn get_media_subtitles(
        &self,
        media_item_id: MediaItemId,
    ) -> Result<Vec<MediaFileSubtitlesView>, CoreError> {
        let conn = self.db.read().conn();
        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
            .order_by_asc(version_targets::Column::Id)
            .all(conn)
            .await?;
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let target_ids: Vec<i64> = targets.iter().map(|t| t.id).collect();
        let target_by_id: HashMap<i64, version_targets::Model> =
            targets.into_iter().map(|t| (t.id, t)).collect();
        let files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.is_in(target_ids))
            .order_by_asc(media_files::Column::Id)
            .all(conn)
            .await?;
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let file_ids: Vec<i64> = files.iter().map(|f| f.id).collect();
        let subs = media_subtitles::Entity::find()
            .filter(media_subtitles::Column::MediaFileId.is_in(file_ids))
            .order_by_asc(media_subtitles::Column::Id)
            .all(conn)
            .await?;
        let mut subs_by_file: HashMap<i64, Vec<MediaSubtitleView>> = HashMap::new();
        for s in subs {
            subs_by_file
                .entry(s.media_file_id)
                .or_default()
                .push(Self::map_media_subtitle_view(s));
        }
        let profiles_by_id: HashMap<i64, SubtitleProfileView> = Self::load_profiles_conn(conn)
            .await?
            .into_iter()
            .map(|p| (p.id, p))
            .collect();
        let (by_target, by_item, by_lib) = Self::load_assignment_maps_conn(conn).await?;

        let mut out = Vec::with_capacity(files.len());
        for f in files {
            let Some(t) = target_by_id.get(&f.version_target_id) else {
                continue;
            };
            let effective_profile = Self::resolve_effective_from_maps(
                t.library_id,
                t.media_item_id,
                t.id,
                &by_target,
                &by_item,
                &by_lib,
                &profiles_by_id,
            );
            out.push(MediaFileSubtitlesView {
                media_file_id: MediaFileId::new(f.id),
                media_item_id: MediaItemId::new(t.media_item_id),
                version_target_id: VersionTargetId::new(t.id),
                relative_path: f.relative_path,
                audio_languages: f.audio_languages,
                effective_profile,
                subtitles: subs_by_file.remove(&f.id).unwrap_or_default(),
            });
        }
        Ok(out)
    }

    pub(super) fn extract_primary_audio_language(file: &media_files::Model) -> Option<String> {
        if let Some(ref raw_info) = file.media_info_json
            && let Ok(probed) = serde_json::from_str::<ProbedMediaInfo>(raw_info)
            && let Some(primary) = probed
                .audio_streams
                .iter()
                .find(|a| a.is_primary)
                .or_else(|| probed.audio_streams.first())
            && let Some(ref lang) = primary.language
            && let Some(canon) = canonicalize_subtitle_language(lang)
        {
            return Some(canon);
        }
        file.audio_languages
            .as_deref()
            .and_then(|csv| csv.split([',', ';', '/']).next())
            .and_then(canonicalize_subtitle_language)
    }

    /// Returns `true` when either `original_filename` (survives rename) or the leaf of
    /// `relative_path` carries a hardcoded/burned-in subtitle tag.
    pub(super) fn file_has_hardcoded_subtitles(file: &media_files::Model) -> bool {
        file.original_filename
            .as_deref()
            .is_some_and(has_hardcoded_subtitle_tag)
            || has_hardcoded_subtitle_tag(&file.relative_path)
    }

    pub(super) fn evaluate_missing_slots(
        file: &media_files::Model,
        profile: &SubtitleProfileView,
        existing_subs: &[media_subtitles::Model],
        now: chrono::DateTime<Utc>,
    ) -> Vec<MissingSubtitleSlotView> {
        if profile.skip_hardcoded_subs && Self::file_has_hardcoded_subtitles(file) {
            return Vec::new();
        }
        let primary_audio = Self::extract_primary_audio_language(file);
        let file_age_days = (now - file.discovered_at.with_timezone(&Utc)).num_days().max(0);
        let within_upgrade_window =
            profile.upgrade_window_days == 0 || file_age_days <= i64::from(profile.upgrade_window_days);

        let mut missing = Vec::new();
        for item in &profile.items {
            let rule = SubtitleProfileItemRule {
                language: item.language.clone(),
                forced: item.forced,
                hearing_impaired: item.hearing_impaired,
                only_when_audio_mismatch: item.only_when_audio_mismatch,
                min_score: item.min_score,
            };
            if should_skip_slot_for_audio(&rule, primary_audio.as_deref()) {
                continue;
            }
            let matching: Vec<&media_subtitles::Model> = existing_subs
                .iter()
                .filter(|s| {
                    if profile.ignore_embedded_pgs
                        && s.source == "embedded"
                        && matches!(s.format.as_str(), "pgs" | "vobsub" | "cc")
                    {
                        return false;
                    }
                    if s.forced != item.forced {
                        return false;
                    }
                    if !subtitle_languages_match(&item.language, &s.language) {
                        return false;
                    }
                    match item.hearing_impaired {
                        HearingImpairedPolicy::Only => s.hearing_impaired,
                        HearingImpairedPolicy::Exclude => !s.hearing_impaired,
                        HearingImpairedPolicy::Prefer | HearingImpairedPolicy::Any => true,
                    }
                })
                .collect();

            if matching.is_empty() {
                missing.push(MissingSubtitleSlotView {
                    language: item.language.clone(),
                    forced: item.forced,
                    hearing_impaired: item.hearing_impaired,
                    min_score: item.min_score,
                    is_upgrade: false,
                });
                continue;
            }

            if within_upgrade_window {
                let any_final = matching.iter().any(|s| {
                    if matches!(s.source.as_str(), "manual" | "extracted" | "embedded" | "sidecar")
                    {
                        return true;
                    }
                    !s.is_upgradeable
                        || !is_subtitle_upgradeable(
                            s.match_score,
                            s.match_score == Some(120),
                            profile.upgrade_until_score,
                        )
                });
                if !any_final {
                    missing.push(MissingSubtitleSlotView {
                        language: item.language.clone(),
                        forced: item.forced,
                        hearing_impaired: item.hearing_impaired,
                        min_score: item.min_score,
                        is_upgrade: true,
                    });
                }
            }
        }
        missing
    }

    pub async fn list_wanted_missing(
        &self,
        query: SubtitleWantedQuery,
    ) -> Result<SubtitleWantedPage, CoreError> {
        let conn = self.db.read().conn();
        let page = query.page.max(1);
        let page_size = query.page_size.clamp(1, 100);
        let filter_lang = query
            .language
            .as_deref()
            .and_then(|s| {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then_some(trimmed)
            })
            .map(|raw| {
                canonicalize_subtitle_language(raw).ok_or_else(|| {
                    CoreError::validation(
                        format!("Invalid subtitle language filter '{raw}'"),
                        Some("language"),
                    )
                })
            })
            .transpose()?;

        let profiles_by_id: HashMap<i64, SubtitleProfileView> = Self::load_profiles_conn(conn)
            .await?
            .into_iter()
            .map(|p| (p.id, p))
            .collect();
        let (by_target, by_item, by_lib) = Self::load_assignment_maps_conn(conn).await?;
        if profiles_by_id.is_empty()
            || (by_target.is_empty() && by_item.is_empty() && by_lib.is_empty())
        {
            return Ok(SubtitleWantedPage {
                items: Vec::new(),
                total: 0,
                page,
                page_size,
            });
        }

        let mut target_q = version_targets::Entity::find().order_by_asc(version_targets::Column::Id);
        if let Some(lid) = query.library_id {
            target_q = target_q.filter(version_targets::Column::LibraryId.eq(lid.as_i64()));
        }
        let targets = target_q.all(conn).await?;
        let item_ids: BTreeSet<i64> = targets.iter().map(|t| t.media_item_id).collect();
        let items_map: HashMap<i64, media_items::Model> = if item_ids.is_empty() {
            HashMap::new()
        } else {
            media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(item_ids.into_iter().collect::<Vec<_>>()))
                .all(conn)
                .await?
                .into_iter()
                .map(|m| (m.id, m))
                .collect()
        };

        let mut active_targets: HashMap<i64, (version_targets::Model, SubtitleProfileView, media_items::Model)> =
            HashMap::new();
        for t in targets {
            let Some(item) = items_map.get(&t.media_item_id) else {
                continue;
            };
            if let Some(ref mt) = query.media_type {
                let mt_clean = mt.trim().to_ascii_lowercase();
                if !mt_clean.is_empty() && mt_clean != "all" && item.media_type != mt_clean {
                    continue;
                }
            }
            let eff = Self::resolve_effective_from_maps(
                t.library_id,
                t.media_item_id,
                t.id,
                &by_target,
                &by_item,
                &by_lib,
                &profiles_by_id,
            );
            if eff.disabled {
                continue;
            }
            if let Some(profile) = eff.profile {
                active_targets.insert(t.id, (t, profile, item.clone()));
            }
        }
        if active_targets.is_empty() {
            return Ok(SubtitleWantedPage {
                items: Vec::new(),
                total: 0,
                page,
                page_size,
            });
        }

        let target_ids: Vec<i64> = active_targets.keys().copied().collect();
        let files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.is_in(target_ids))
            .order_by_asc(media_files::Column::Id)
            .all(conn)
            .await?;
        if files.is_empty() {
            return Ok(SubtitleWantedPage {
                items: Vec::new(),
                total: 0,
                page,
                page_size,
            });
        }

        let file_ids: Vec<i64> = files.iter().map(|f| f.id).collect();
        let all_subs = media_subtitles::Entity::find()
            .filter(media_subtitles::Column::MediaFileId.is_in(file_ids.clone()))
            .all(conn)
            .await?;
        let mut subs_by_file: BTreeMap<i64, Vec<media_subtitles::Model>> = BTreeMap::new();
        for s in all_subs {
            subs_by_file.entry(s.media_file_id).or_default().push(s);
        }

        let ep_links = media_file_episodes::Entity::find()
            .filter(media_file_episodes::Column::MediaFileId.is_in(file_ids))
            .order_by_asc(media_file_episodes::Column::EpisodeId)
            .all(conn)
            .await?;
        let ep_ids: BTreeSet<i64> = ep_links.iter().map(|l| l.episode_id).collect();
        let ep_map: HashMap<i64, episodes::Model> = if ep_ids.is_empty() {
            HashMap::new()
        } else {
            episodes::Entity::find()
                .filter(episodes::Column::Id.is_in(ep_ids.into_iter().collect::<Vec<_>>()))
                .all(conn)
                .await?
                .into_iter()
                .map(|e| (e.id, e))
                .collect()
        };
        let mut first_ep_by_file: HashMap<i64, &episodes::Model> = HashMap::new();
        for l in &ep_links {
            if let Some(ep) = ep_map.get(&l.episode_id) {
                first_ep_by_file.entry(l.media_file_id).or_insert(ep);
            }
        }

        let now = Utc::now();
        let mut wanted = Vec::new();
        for f in files {
            let Some((t, profile, item)) = active_targets.get(&f.version_target_id) else {
                continue;
            };
            let existing = subs_by_file.get(&f.id).map(Vec::as_slice).unwrap_or(&[]);
            let mut missing_slots = Self::evaluate_missing_slots(&f, profile, existing, now);
            if let Some(ref fl) = filter_lang {
                missing_slots.retain(|s| subtitle_languages_match(fl, &s.language));
            }
            if missing_slots.is_empty() {
                continue;
            }
            let ep = first_ep_by_file.get(&f.id).copied();
            wanted.push(SubtitleWantedItemView {
                media_file_id: MediaFileId::new(f.id),
                media_item_id: MediaItemId::new(item.id),
                version_target_id: VersionTargetId::new(t.id),
                library_id: LibraryId::new(t.library_id),
                title: item.title.clone(),
                media_type: item.media_type.clone(),
                relative_path: f.relative_path,
                season_number: ep.map(|e| e.season_number),
                episode_number: ep.map(|e| e.episode_number),
                missing_slots,
            });
        }

        let total = wanted.len() as u64;
        let offset = ((page - 1).saturating_mul(page_size)) as usize;
        let paged = wanted
            .into_iter()
            .skip(offset)
            .take(page_size as usize)
            .collect();

        Ok(SubtitleWantedPage {
            items: paged,
            total,
            page,
            page_size,
        })
    }

    pub async fn list_history(
        &self,
        media_item_id: Option<MediaItemId>,
        media_file_id: Option<MediaFileId>,
        limit: u64,
    ) -> Result<Vec<SubtitleHistoryView>, CoreError> {
        let conn = self.db.read().conn();
        let mut q = subtitle_history::Entity::find()
            .order_by_desc(subtitle_history::Column::CreatedAt)
            .order_by_desc(subtitle_history::Column::Id)
            .limit(limit.clamp(1, 200));
        if let Some(mid) = media_item_id {
            q = q.filter(subtitle_history::Column::MediaItemId.eq(mid.as_i64()));
        }
        if let Some(fid) = media_file_id {
            q = q.filter(subtitle_history::Column::MediaFileId.eq(fid.as_i64()));
        }
        let rows = q.all(conn).await?;
        Ok(rows
            .into_iter()
            .map(|r| SubtitleHistoryView {
                id: r.id,
                media_file_id: r.media_file_id.map(MediaFileId::new),
                media_item_id: r.media_item_id.map(MediaItemId::new),
                action: SubtitleHistoryAction::from_str(&r.action)
                    .unwrap_or(SubtitleHistoryAction::Downloaded),
                language: r.language,
                forced: r.forced,
                hearing_impaired: r.hearing_impaired,
                provider_type: r
                    .provider_type
                    .as_deref()
                    .and_then(|p| SubtitleProviderType::from_str(p).ok()),
                provider_sub_id: r.provider_sub_id,
                release_name: r.release_name,
                match_score: r.match_score,
                details_json: r.details_json,
                created_at: r.created_at.with_timezone(&Utc),
            })
            .collect())
    }

    pub async fn list_blocklist(
        &self,
        media_file_id: Option<MediaFileId>,
        limit: u64,
    ) -> Result<Vec<SubtitleBlocklistView>, CoreError> {
        let conn = self.db.read().conn();
        let mut q = subtitle_blocklist::Entity::find()
            .order_by_desc(subtitle_blocklist::Column::CreatedAt)
            .order_by_desc(subtitle_blocklist::Column::Id)
            .limit(limit.clamp(1, 200));
        if let Some(fid) = media_file_id {
            q = q.filter(subtitle_blocklist::Column::MediaFileId.eq(fid.as_i64()));
        }
        let rows = q.all(conn).await?;
        Ok(rows
            .into_iter()
            .map(|r| SubtitleBlocklistView {
                id: r.id,
                media_file_id: MediaFileId::new(r.media_file_id),
                provider_type: SubtitleProviderType::from_str(&r.provider_type)
                    .unwrap_or(SubtitleProviderType::OpenSubtitles),
                provider_sub_id: r.provider_sub_id,
                language: r.language,
                reason: r.reason,
                created_at: r.created_at.with_timezone(&Utc),
            })
            .collect())
    }

    pub async fn remove_blocklist_entry(&self, id: i64) -> Result<(), CoreError> {
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let res = subtitle_blocklist::Entity::delete_by_id(id)
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Subtitle blocklist entry {id} not found"
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }
}

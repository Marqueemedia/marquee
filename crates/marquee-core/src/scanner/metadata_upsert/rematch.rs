//! Auto-rematch logic for previously unmatched existing targets during library scans.
//!
//! Owns `ScannerService::maybe_rematch_existing_target`. Does *not* own new candidate discovery
//! upserts (`metadata_upsert::movie`, `metadata_upsert::series`).
//! Invariants: checks `CancellationToken` and `excluded_tmdb_ids` (including TVDB-linked TMDB IDs)
//! before rematching an existing media item.

use std::collections::HashSet;

use marquee_db::entities::version_targets;
use marquee_domain::parser::parse_release_name;
use marquee_domain::{MediaItemId, MediaType};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::metadata::{TmdbClient, TvdbClient};
use tokio_util::sync::CancellationToken;

use super::super::ScannerService;
use super::super::discovery::{extract_embedded_tmdb_id, extract_embedded_tvdb_id};
use super::super::tmdb_match::{search_tmdb_id, search_tvdb_id};
use super::super::types::LibraryScanReport;

impl ScannerService {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::scanner) async fn maybe_rematch_existing_target(
        &self,
        target: &version_targets::Model,
        media_type: MediaType,
        tmdb_client: Option<&TmdbClient>,
        tvdb_client: Option<&TvdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
        excluded_tvdb_ids: &HashSet<i32>,
        matched_items: &HashSet<i64>,
        attempted_rematch_items: &mut HashSet<i64>,
        cancel: &CancellationToken,
        report: &mut LibraryScanReport,
    ) {
        if cancel.is_cancelled()
            || matched_items.contains(&target.media_item_id)
            || !attempted_rematch_items.insert(target.media_item_id)
        {
            return;
        }
        let leaf_name = target
            .folder_path
            .rsplit('/')
            .next()
            .unwrap_or(&target.folder_path);
        let parent_name = target
            .folder_path
            .rsplit_once('/')
            .map(|(dir, _)| dir.rsplit('/').next().unwrap_or(dir));
        let parsed = parse_release_name(leaf_name);
        let parent_parsed = parent_name.map(parse_release_name);
        let title_hint = if !parsed.title.trim().is_empty() {
            parsed.title.as_str()
        } else if let Some(pt) = parent_parsed
            .as_ref()
            .map(|p| p.title.trim())
            .filter(|t| !t.is_empty())
        {
            pt
        } else {
            leaf_name
        };
        let year_hint = parsed
            .year
            .or_else(|| parent_parsed.as_ref().and_then(|p| p.year));
        let embedded_tvdb = extract_embedded_tvdb_id(leaf_name)
            .or_else(|| parent_name.and_then(extract_embedded_tvdb_id));
        let embedded_tmdb = extract_embedded_tmdb_id(leaf_name)
            .or_else(|| parent_name.and_then(extract_embedded_tmdb_id));

        let skip_fuzzy_tvdb = embedded_tvdb.is_none() && embedded_tmdb.is_some();
        if !skip_fuzzy_tvdb
            && media_type != MediaType::Movie
            && let Some(tvdb) = tvdb_client
        {
            match search_tvdb_id(tvdb, title_hint, year_hint, embedded_tvdb, cancel).await {
                Ok(Some(tvdb_id)) => {
                    if cancel.is_cancelled() {
                        return;
                    }
                    if excluded_tvdb_ids.contains(&tvdb_id) {
                        tracing::info!(
                            media_item_id = target.media_item_id,
                            tvdb_id,
                            folder = %target.folder_path,
                            "skipping TVDB auto-rematch because TVDB ID is excluded"
                        );
                        return;
                    }
                    // Verify linked TMDB ID against import_exclusions before rematching via TVDB.
                    if let Ok(Some(ext)) = tvdb.series_extended(tvdb_id).await
                        && let Some(tid) = ext.tmdb_id
                        && excluded_tmdb_ids.contains(&tid)
                    {
                        tracing::info!(
                            media_item_id = target.media_item_id,
                            tvdb_id,
                            tmdb_id = tid,
                            folder = %target.folder_path,
                            "skipping TVDB auto-rematch because linked TMDB ID is excluded"
                        );
                        return;
                    }
                    match self
                        .catalog
                        .rematch_media_item_by_external_id_without_rescan(
                            MediaItemId::new(target.media_item_id),
                            None,
                            Some(tvdb_id),
                            true,
                            Some(&self.quality),
                            &self.settings,
                        )
                        .await
                    {
                        Ok(updated) => {
                            report.tmdb_matched += 1;
                            tracing::info!(
                                media_item_id = %updated.id,
                                original_media_item_id = target.media_item_id,
                                merged = updated.id.as_i64() != target.media_item_id,
                                tvdb_id,
                                folder = %target.folder_path,
                                "auto-matched previously unmatched series via TVDB"
                            );
                            return;
                        }
                        Err(err) => {
                            tracing::debug!(
                                media_item_id = target.media_item_id,
                                tvdb_id,
                                error = %redact_secrets_in_text(&err.to_string()),
                                "skipping TVDB auto-rematch for existing item"
                            );
                        }
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        media_item_id = target.media_item_id,
                        title = %title_hint,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "TVDB search failed during existing-target rematch"
                    );
                }
            }
        }

        if cancel.is_cancelled() {
            return;
        }
        let Some(client) = tmdb_client else {
            return;
        };
        let matched_tid = match search_tmdb_id(
            client,
            media_type,
            title_hint,
            year_hint,
            embedded_tmdb,
            cancel,
        )
        .await
        {
            Ok(tid) => tid,
            Err(err) => {
                tracing::warn!(
                    media_item_id = target.media_item_id,
                    title = %title_hint,
                    error = %redact_secrets_in_text(&err.to_string()),
                    "TMDB search failed during existing-target rematch"
                );
                None
            }
        };

        if let Some(tid) = matched_tid
            && !excluded_tmdb_ids.contains(&tid)
            && !cancel.is_cancelled()
        {
            match self
                .catalog
                .rematch_media_item_with_settings(
                    MediaItemId::new(target.media_item_id),
                    client,
                    tid,
                    true,
                    Some(&self.quality),
                    Some(&self.settings),
                )
                .await
            {
                Ok(updated) => {
                    report.tmdb_matched += 1;
                    tracing::info!(
                        media_item_id = %updated.id,
                        original_media_item_id = target.media_item_id,
                        merged = updated.id.as_i64() != target.media_item_id,
                        tmdb_id = tid,
                        folder = %target.folder_path,
                        "auto-matched previously unmatched item via TMDB"
                    );
                }
                Err(err) => {
                    tracing::debug!(
                        media_item_id = target.media_item_id,
                        tmdb_id = tid,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "skipping auto-rematch for existing item"
                    );
                }
            }
        }
    }
}

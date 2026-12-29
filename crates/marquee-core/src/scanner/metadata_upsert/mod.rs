//! TMDB/TVDB metadata matching, catalog upsert, and existing-target rematch facade for scans.
//!
//! Owns `match_and_upsert_discovered_item` and `load_matched_item_ids`, delegating movie upserts
//! to `metadata_upsert::movie`, series/TVDB upserts to `metadata_upsert::series`, and existing
//! target rematches to `metadata_upsert::rematch`. Does *not* own target indexing
//! (`scanner::scan_indexing`) or pure title scoring (`scanner::tmdb_match`).
//! Invariants: propagates `load_matched_item_ids` DB errors explicitly, honors `import_exclusions`
//! and `CancellationToken`, and never holds DB write TXs across upstream HTTP calls.

mod movie;
mod rematch;
mod series;

use std::collections::HashSet;

use marquee_db::entities::{media_external_ids, version_targets};
use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType};
use marquee_integrations::metadata::{TmdbClient, TvdbClient};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use tokio_util::sync::CancellationToken;

use super::{SCAN_DB_BATCH_CHUNK, ScannerService};
use crate::error::CoreError;

impl ScannerService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn match_and_upsert_discovered_item(
        &self,
        media_type: MediaType,
        default_episode_ordering: EpisodeOrdering,
        fallback_title: &str,
        fallback_year: Option<i32>,
        embedded_tmdb_id: Option<i32>,
        embedded_tvdb_id: Option<i32>,
        tmdb: Option<&TmdbClient>,
        tvdb: Option<&TvdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
        excluded_tvdb_ids: &HashSet<i32>,
        cancel: &CancellationToken,
    ) -> Result<Option<(MediaItemId, bool)>, CoreError> {
        if cancel.is_cancelled() {
            return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
        }
        if media_type == MediaType::Movie {
            self.match_and_upsert_discovered_movie(
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
                tmdb,
                excluded_tmdb_ids,
                cancel,
            )
            .await
        } else {
            self.match_and_upsert_discovered_series(
                media_type,
                default_episode_ordering,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
                embedded_tvdb_id,
                tmdb,
                tvdb,
                excluded_tmdb_ids,
                excluded_tvdb_ids,
                cancel,
            )
            .await
        }
    }

    pub(super) async fn load_matched_item_ids(
        &self,
        targets: &[version_targets::Model],
        media_type: MediaType,
    ) -> Result<HashSet<i64>, CoreError> {
        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let providers: Vec<&str> = if media_type == MediaType::Movie {
            vec![ExternalIdProvider::TmdbMovie.as_str()]
        } else {
            vec![
                ExternalIdProvider::TmdbTv.as_str(),
                ExternalIdProvider::Tvdb.as_str(),
            ]
        };
        let conn = self.db.read().conn();
        let mut matched = HashSet::new();
        for chunk in item_ids.chunks(SCAN_DB_BATCH_CHUNK) {
            let rows = media_external_ids::Entity::find()
                .select_only()
                .column(media_external_ids::Column::MediaItemId)
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_external_ids::Column::Provider.is_in(providers.clone()))
                .into_tuple::<i64>()
                .all(conn)
                .await?;
            matched.extend(rows);
        }
        Ok(matched)
    }
}

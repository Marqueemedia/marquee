//! Arr v3 activity bridge (`/api/v3/command`, `queue`, `history`, `calendar`, `wanted`, `release`, `blocklist`, `manualimport`).
//!
//! Owns shared pagination (`arr_page_response`) and re-exports of the activity submodules.
//! Does *not* contain business rules or direct SeaORM queries — every submodule delegates
//! exclusively to `marquee-core` services while enforcing `scoped_library_id` boundaries.

mod blocklist;
mod calendar_wanted;
mod commands;
mod history;
mod manual_import;
mod queue;
mod releases;

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use marquee_core::{AppRuntime, CoreError};
use marquee_domain::{LibraryId, MediaType, VersionTargetId};

use crate::{ArrError, ArrQuery, ArrScope};

pub use blocklist::{delete_blocklist_bulk, delete_blocklist_item, list_blocklist};
pub use calendar_wanted::{list_calendar, list_wanted_cutoff, list_wanted_missing};
pub use commands::{get_command, list_commands, run_command};
pub use history::{
    list_history, list_history_movie, list_history_series, list_history_since, mark_history_failed,
};
pub use manual_import::{manual_import_execute, manual_import_scan, rename_preview};
pub use queue::{
    delete_queue_bulk, delete_queue_item, list_queue, queue_details, queue_status,
};
pub use releases::{grab_release, list_releases, push_release};

pub(super) const MAX_COMMAND_TARGET_IDS: usize = 200;

pub(super) fn scope_media_types(scope: ArrScope) -> Option<Vec<MediaType>> {
    match scope {
        ArrScope::Radarr => Some(vec![MediaType::Movie]),
        ArrScope::Sonarr => Some(vec![MediaType::Series, MediaType::Anime]),
        ArrScope::Unified | ArrScope::Library(_) => None,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct EmbedOptions {
    pub(super) include_movie: bool,
    pub(super) include_series: bool,
    pub(super) include_episode: bool,
    pub(super) include_episode_file: bool,
}

impl EmbedOptions {
    pub(super) fn from_query(q: &ArrQuery) -> Self {
        Self {
            include_movie: q.get_bool("includeMovie").unwrap_or(false),
            include_series: q.get_bool("includeSeries").unwrap_or(false),
            include_episode: q.get_bool("includeEpisode").unwrap_or(false),
            include_episode_file: q.get_bool("includeEpisodeFile").unwrap_or(false),
        }
    }

    pub(super) fn any(self) -> bool {
        self.include_movie || self.include_series || self.include_episode
    }
}

pub(super) async fn load_target_scope_map_for_ids(
    runtime: &AppRuntime,
    target_ids: impl IntoIterator<Item = VersionTargetId>,
) -> Result<HashMap<i64, (LibraryId, MediaType)>, ArrError> {
    let unique_ids: HashSet<VersionTargetId> = target_ids.into_iter().collect();
    if unique_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let libs = runtime.libraries.list().await?;
    let lib_media_types: HashMap<LibraryId, MediaType> =
        libs.into_iter().map(|l| (l.id, l.media_type)).collect();

    let mut out = HashMap::with_capacity(unique_ids.len());
    for tid in unique_ids {
        match runtime.targets.get_target(tid).await {
            Ok(detail) => {
                if let Some(&mt) = lib_media_types.get(&detail.summary.library_id) {
                    out.insert(tid.as_i64(), (detail.summary.library_id, mt));
                }
            }
            Err(CoreError::NotFound(_)) => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(out)
}

pub(super) fn arr_page_response(
    q: &ArrQuery,
    page: u64,
    page_size: u64,
    default_sort_key: &str,
    default_sort_direction: &str,
    total_records: u64,
    records: Vec<Value>,
) -> Value {
    json!({
        "page": page,
        "pageSize": page_size,
        "sortKey": q.sort_key().unwrap_or_else(|| default_sort_key.to_string()),
        "sortDirection": q.sort_direction().unwrap_or_else(|| default_sort_direction.to_string()),
        "totalRecords": total_records,
        "records": records,
    })
}

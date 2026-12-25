//! Download-client queue polling and external-ID reconciliation for CDH cycles.
//!
//! Owns fetching live queues from enabled clients, applying remote path mappings, recording
//! per-client health/poll status, and matching live items to `tracked_downloads` rows.
//! Does *not* execute file imports (`import_exec`) or terminal state transitions (`transitions`).
//! Invariant: client HTTP calls run outside DB write transactions; client adapters are built once per cycle.

use std::collections::{HashMap, HashSet};

use chrono::{Duration, Utc};
use marquee_db::entities::{download_clients, tracked_downloads};
use marquee_domain::{
    ActivityEventType, DownloadClientType, DownloadEvent, DownloadState, EpisodeId,
};
use marquee_integrations::downloads::{
    DownloadClient, QueueItem, RemotePathMappingRule, client_capabilities,
};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tokio_util::sync::CancellationToken;

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;

use super::{
    CdhCycleSummary, apply_mapped_path, category_matches, external_ids_match, normalize_match_title,
};

pub(super) const DEFAULT_VANISH_GRACE_SECS: i64 = 300;
#[cfg(test)]
pub(super) const BLACKHOLE_VANISH_GRACE_SECS: i64 = 7 * 86_400;

pub(super) struct PolledQueues {
    pub polled_clients: HashMap<i64, bool>,
    pub live_items: HashMap<(i64, String), QueueItem>,
    pub adapters_by_client: HashMap<i64, Box<dyn DownloadClient>>,
}

pub(super) fn vanish_grace_seconds(client_type: Option<DownloadClientType>) -> i64 {
    client_type.map_or(DEFAULT_VANISH_GRACE_SECS, |ct| {
        client_capabilities(ct).vanish_grace_seconds
    })
}

pub(super) fn find_live_item<'a>(
    live_items: &'a HashMap<(i64, String), QueueItem>,
    client_id: i64,
    ext_id: &str,
    client_type: Option<DownloadClientType>,
) -> Option<&'a QueueItem> {
    let ext_lower = ext_id.trim().to_ascii_lowercase();
    if let Some(exact) = live_items.get(&(client_id, ext_lower)) {
        return Some(exact);
    }
    live_items.iter().find_map(|((cid, _), item)| {
        (*cid == client_id && external_ids_match(client_type, &item.external_id, ext_id))
            .then_some(item)
    })
}

pub(super) fn find_matching_external_id_candidates<'a>(
    td_client_id: i64,
    client_type: Option<DownloadClientType>,
    release_title: &str,
    expected_category: Option<&str>,
    live_items: &'a HashMap<(i64, String), QueueItem>,
    claimed_ext_ids: &HashSet<(i64, String)>,
) -> Vec<&'a QueueItem> {
    let want_title = normalize_match_title(release_title);
    live_items
        .iter()
        .filter(|((cid, _), item)| {
            *cid == td_client_id
                && !claimed_ext_ids.iter().any(|(claim_cid, claim_ext)| {
                    *claim_cid == td_client_id
                        && external_ids_match(client_type, &item.external_id, claim_ext)
                })
                && normalize_match_title(&item.title) == want_title
                && category_matches(expected_category, item.category.as_deref(), &item.labels)
        })
        .map(|(_, item)| item)
        .collect()
}

impl AcquisitionService {
    pub(super) async fn poll_enabled_download_clients(
        &self,
        clients: &[download_clients::Model],
        active_rows: &[tracked_downloads::Model],
        mappings: &[RemotePathMappingRule],
        cancel: &CancellationToken,
        summary: &mut CdhCycleSummary,
    ) -> Result<PolledQueues, CoreError> {
        let mut polled_clients: HashMap<i64, bool> = HashMap::new();
        let mut live_items: HashMap<(i64, String), QueueItem> = HashMap::new();
        let mut adapters_by_client: HashMap<i64, Box<dyn DownloadClient>> = HashMap::new();

        for c in clients {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("CDH cancelled".into()));
            }
            let adapter = match self.build_client_adapter(c) {
                Ok(a) => a,
                Err(e) => {
                    let msg = redact_urls_in_text(&e.to_string());
                    tracing::warn!(
                        client_id = c.id,
                        client_name = %c.name,
                        error = %msg,
                        "CDH failed to initialize download client adapter"
                    );
                    summary.errors.push(format!("{}: {}", c.name, msg));
                    continue;
                }
            };
            let now = Utc::now().fixed_offset();
            match adapter.list_queue().await {
                Ok(mut items) => {
                    summary.clients_polled += 1;
                    polled_clients.insert(c.id, true);
                    let cid_str = c.id.to_string();
                    for mut item in items.drain(..) {
                        apply_mapped_path(&c.base_url, &cid_str, &mut item, mappings);
                        live_items.insert((c.id, item.external_id.to_ascii_lowercase()), item);
                    }
                    // Look up any tracked IDs for this client that aged past the client's default
                    // history window (e.g. SABnzbd/NZBGet servers with >150 history entries).
                    let client_type = c.client_type.parse::<DownloadClientType>().ok();
                    let missing_ids: Vec<String> = active_rows
                        .iter()
                        .filter(|td| td.client_id == Some(c.id))
                        .filter_map(|td| {
                            let ext = td.external_id.as_deref()?.trim();
                            if ext.is_empty() {
                                return None;
                            }
                            find_live_item(&live_items, c.id, ext, client_type)
                                .is_none()
                                .then(|| ext.to_string())
                        })
                        .collect();
                    if !missing_ids.is_empty()
                        && let Ok(extra_items) = adapter.lookup_missing_ids(&missing_ids).await
                    {
                        for mut item in extra_items {
                            apply_mapped_path(&c.base_url, &cid_str, &mut item, mappings);
                            live_items.insert((c.id, item.external_id.to_ascii_lowercase()), item);
                        }
                    }
                    self.record_client_poll_status(c.id, None, now).await;
                    adapters_by_client.insert(c.id, adapter);
                }
                Err(err) => {
                    let msg = redact_urls_in_text(&err.to_string());
                    tracing::warn!(
                        client_id = c.id,
                        client_name = %c.name,
                        error = %msg,
                        "CDH failed to poll download client queue"
                    );
                    summary.errors.push(format!("{}: {}", c.name, msg));
                    self.record_client_poll_status(c.id, Some(msg), now).await;
                }
            }
        }

        Ok(PolledQueues {
            polled_clients,
            live_items,
            adapters_by_client,
        })
    }

    async fn record_client_poll_status(
        &self,
        client_id: i64,
        last_error: Option<String>,
        now: chrono::DateTime<chrono::FixedOffset>,
    ) {
        let _ = self
            .db
            .write_tx(|tx| {
                let last_error = last_error.clone();
                Box::pin(async move {
                    download_clients::Entity::update_many()
                        .col_expr(
                            download_clients::Column::LastError,
                            sea_orm::sea_query::Expr::value(last_error),
                        )
                        .col_expr(
                            download_clients::Column::LastCheckedAt,
                            sea_orm::sea_query::Expr::value(Some(now)),
                        )
                        .filter(download_clients::Column::Id.eq(client_id))
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn resolve_tracked_external_id(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        client_row: &download_clients::Model,
        td_eps: &[EpisodeId],
        live_items: &HashMap<(i64, String), QueueItem>,
        claimed_ext_ids: &mut HashSet<(i64, String)>,
        auto_blocklist_on_failure: bool,
        summary: &mut CdhCycleSummary,
        any_changed: &mut bool,
    ) -> Result<Option<String>, CoreError> {
        if let Some(e) = td.external_id.as_deref()
            && !e.trim().is_empty()
        {
            return Ok(Some(e.trim().to_string()));
        }

        let td_client_id = client_row.id;
        let client_type = client_row.client_type.parse::<DownloadClientType>().ok();
        let candidates = find_matching_external_id_candidates(
            td_client_id,
            client_type,
            &td.release_title,
            td.category.as_deref(),
            live_items,
            claimed_ext_ids,
        );

        if candidates.len() == 1 {
            let matched_ext = candidates[0].external_id.trim().to_string();
            let td_id = td.id;
            let ext_store = matched_ext.clone();
            let now_fix = Utc::now().fixed_offset();
            let saved = self
                .db
                .write_tx(|tx| {
                    let ext_store = ext_store.clone();
                    Box::pin(async move {
                        let res = tracked_downloads::Entity::update_many()
                            .col_expr(
                                tracked_downloads::Column::ExternalId,
                                sea_orm::sea_query::Expr::value(Some(ext_store)),
                            )
                            .col_expr(
                                tracked_downloads::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now_fix),
                            )
                            .filter(tracked_downloads::Column::Id.eq(td_id))
                            .filter(tracked_downloads::Column::ExternalId.is_null())
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(res.rows_affected == 1)
                    })
                })
                .await?;
            if saved {
                claimed_ext_ids.insert((td_client_id, matched_ext.to_ascii_lowercase()));
                *any_changed = true;
                return Ok(Some(matched_ext));
            }
            return Ok(None);
        }

        let timeout_secs = vanish_grace_seconds(client_type).max(600);
        if td.grabbed_at.with_timezone(&Utc) <= Utc::now() - Duration::seconds(timeout_secs)
            && let Ok(next_state) = cur_state.transition(DownloadEvent::DownloadFailed)
            && self
                .fail_and_blocklist_tracked(
                    td,
                    cur_state,
                    client_row,
                    next_state,
                    &format!(
                        "Tracked download has no external_id and could not be matched in client after {} minutes",
                        timeout_secs / 60
                    ),
                    ActivityEventType::Failed,
                    auto_blocklist_on_failure,
                )
                .await?
        {
            *any_changed = true;
            summary.failed += 1;
            self.try_trigger_fallback_search(td, td_eps).await;
        }
        Ok(None)
    }
}

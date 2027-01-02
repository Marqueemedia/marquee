//! Download-client queue polling and external-ID reconciliation for CDH cycles.
//!
//! Owns fetching live queues from enabled clients, applying remote path mappings, recording
//! per-client health/poll status, and matching live items to `tracked_downloads` rows.
//! Does *not* execute file imports (`import_exec`) or terminal state transitions (`transitions`).
//! Invariant: client HTTP calls run outside DB write transactions; client adapters are built once per cycle.

use std::collections::{HashMap, HashSet};
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use futures::stream::{self, StreamExt};
use marquee_db::entities::{download_clients, tracked_downloads};
use marquee_domain::{
    ActivityEventType, DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState,
    EpisodeId,
};
use marquee_integrations::downloads::{
    DownloadClient, QueueItem, RemotePathMappingRule, client_capabilities,
};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tokio_util::sync::CancellationToken;

use crate::acquisition::AcquisitionService;
use crate::error::{CoreError, is_unique_violation};

use super::{
    CdhCycleSummary, apply_mapped_path, category_matches, external_ids_match, normalize_match_title,
};

pub(super) const DEFAULT_VANISH_GRACE_SECS: i64 = 300;
const CLIENT_POLL_TIMEOUT: StdDuration = StdDuration::from_secs(25);
const CLIENT_POLL_CONCURRENCY: usize = 4;
#[cfg(test)]
pub(super) const BLACKHOLE_VANISH_GRACE_SECS: i64 = 7 * 86_400;

pub(super) struct PolledQueues {
    pub polled_clients: HashMap<i64, bool>,
    pub live_items: HashMap<(i64, String), QueueItem>,
    pub adapters_by_client: HashMap<i64, Box<dyn DownloadClient>>,
    pub unverified_missing_ids: HashSet<(i64, String)>,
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
        let mut unverified_missing_ids: HashSet<(i64, String)> = HashSet::new();
        let mut status_updates: Vec<(i64, Option<String>, chrono::DateTime<chrono::FixedOffset>)> =
            Vec::new();

        enum ClientPollOutcome {
            Cancelled,
            InitError {
                client_id: i64,
                client_name: String,
                msg: String,
            },
            PollError {
                client_id: i64,
                client_name: String,
                msg: String,
                now: chrono::DateTime<chrono::FixedOffset>,
            },
            Polled {
                client_id: i64,
                items: Vec<QueueItem>,
                unverified: Vec<String>,
                adapter: Box<dyn DownloadClient>,
                now: chrono::DateTime<chrono::FixedOffset>,
            },
        }

        let mut init_errors: Vec<ClientPollOutcome> = Vec::new();
        let mut futs = Vec::with_capacity(clients.len());
        let mappings_arc: std::sync::Arc<[RemotePathMappingRule]> =
            std::sync::Arc::from(mappings.to_vec());
        for c in clients {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("CDH cancelled".into()));
            }
            let adapter = match self.build_client_adapter(c) {
                Ok(a) => a,
                Err(e) => {
                    let msg = redact_secrets_in_text(&format!("{e:#}"));
                    init_errors.push(ClientPollOutcome::InitError {
                        client_id: c.id,
                        client_name: c.name.clone(),
                        msg,
                    });
                    continue;
                }
            };
            let c_owned = c.clone();
            let cancel_c = cancel.clone();
            let mappings_c = std::sync::Arc::clone(&mappings_arc);
            let client_tracked_ext_ids: Vec<String> = active_rows
                .iter()
                .filter(|td| td.client_id == Some(c.id))
                .filter_map(|td| {
                    let ext = td.external_id.as_deref()?.trim();
                    (!ext.is_empty()).then(|| ext.to_string())
                })
                .collect();
            futs.push(async move {
                if cancel_c.is_cancelled() {
                    return ClientPollOutcome::Cancelled;
                }
                let now = Utc::now().fixed_offset();
                let list_res = tokio::select! {
                    _ = cancel_c.cancelled() => return ClientPollOutcome::Cancelled,
                    res = tokio::time::timeout(CLIENT_POLL_TIMEOUT, adapter.list_queue()) => res,
                };
                let mut items = match list_res {
                    Ok(Ok(items)) => items,
                    Ok(Err(err)) => {
                        let msg = redact_secrets_in_text(&format!("{err:#}"))
                            .chars()
                            .take(1000)
                            .collect();
                        return ClientPollOutcome::PollError {
                            client_id: c_owned.id,
                            client_name: c_owned.name,
                            msg,
                            now,
                        };
                    }
                    Err(_) => {
                        return ClientPollOutcome::PollError {
                            client_id: c_owned.id,
                            client_name: c_owned.name,
                            msg: format!(
                                "Timed out after {}s polling download client queue",
                                CLIENT_POLL_TIMEOUT.as_secs()
                            ),
                            now,
                        };
                    }
                };

                let cid_str = c_owned.id.to_string();
                let mut local_map: HashMap<(i64, String), QueueItem> = HashMap::new();
                for mut item in items.drain(..) {
                    apply_mapped_path(&c_owned.base_url, &cid_str, &mut item, &mappings_c);
                    let key = item.external_id.trim().to_ascii_lowercase();
                    local_map.insert((c_owned.id, key), item);
                }

                // Look up any tracked IDs for this client that aged past the client's default
                // history window (e.g. SABnzbd/NZBGet servers with >150 history entries).
                let client_type = c_owned.client_type.parse::<DownloadClientType>().ok();
                let missing_ids: Vec<String> = client_tracked_ext_ids
                    .into_iter()
                    .filter(|ext| find_live_item(&local_map, c_owned.id, ext, client_type).is_none())
                    .collect();
                let mut unverified = Vec::new();
                if !missing_ids.is_empty() {
                    let lookup_res = tokio::select! {
                        _ = cancel_c.cancelled() => return ClientPollOutcome::Cancelled,
                        res = tokio::time::timeout(
                            CLIENT_POLL_TIMEOUT,
                            adapter.lookup_missing_ids(&missing_ids),
                        ) => res,
                    };
                    match lookup_res {
                        Ok(Ok(extra_items)) => {
                            for mut item in extra_items {
                                apply_mapped_path(&c_owned.base_url, &cid_str, &mut item, &mappings_c);
                                let key = item.external_id.trim().to_ascii_lowercase();
                                local_map.insert((c_owned.id, key), item);
                            }
                        }
                        Ok(Err(err)) => {
                            tracing::warn!(
                                client_id = c_owned.id,
                                client_name = %c_owned.name,
                                error = %redact_secrets_in_text(&format!("{err:#}")),
                                "CDH lookup_missing_ids failed; deferring vanish removal for missing IDs"
                            );
                            unverified = missing_ids;
                        }
                        Err(_) => {
                            tracing::warn!(
                                client_id = c_owned.id,
                                client_name = %c_owned.name,
                                "CDH lookup_missing_ids timed out; deferring vanish removal for missing IDs"
                            );
                            unverified = missing_ids;
                        }
                    }
                }

                ClientPollOutcome::Polled {
                    client_id: c_owned.id,
                    items: local_map.into_values().collect(),
                    unverified,
                    adapter,
                    now,
                }
            });
        }
        let mut results: Vec<ClientPollOutcome> = stream::iter(futs)
            .buffer_unordered(CLIENT_POLL_CONCURRENCY)
            .collect()
            .await;
        results.splice(0..0, init_errors);

        for outcome in results {
            match outcome {
                ClientPollOutcome::Cancelled => {
                    return Err(CoreError::BadRequest("CDH cancelled".into()));
                }
                ClientPollOutcome::InitError {
                    client_id,
                    client_name,
                    msg,
                } => {
                    tracing::warn!(
                        client_id,
                        client_name = %client_name,
                        error = %msg,
                        "CDH failed to initialize download client adapter"
                    );
                    summary.errors.push(format!("{client_name}: {msg}"));
                }
                ClientPollOutcome::PollError {
                    client_id,
                    client_name,
                    msg,
                    now,
                } => {
                    tracing::warn!(
                        client_id,
                        client_name = %client_name,
                        error = %msg,
                        "CDH failed to poll download client queue"
                    );
                    summary.errors.push(format!("{client_name}: {msg}"));
                    status_updates.push((client_id, Some(msg), now));
                }
                ClientPollOutcome::Polled {
                    client_id,
                    items,
                    unverified,
                    adapter,
                    now,
                } => {
                    summary.clients_polled += 1;
                    polled_clients.insert(client_id, true);
                    for item in items {
                        let key = item.external_id.trim().to_ascii_lowercase();
                        live_items.insert((client_id, key), item);
                    }
                    for ext in unverified {
                        unverified_missing_ids.insert((client_id, ext.trim().to_ascii_lowercase()));
                    }
                    status_updates.push((client_id, None, now));
                    adapters_by_client.insert(client_id, adapter);
                }
            }
        }

        if !status_updates.is_empty() {
            self.record_client_poll_statuses(status_updates).await;
        }

        Ok(PolledQueues {
            polled_clients,
            live_items,
            adapters_by_client,
            unverified_missing_ids,
        })
    }

    async fn record_client_poll_statuses(
        &self,
        mut updates: Vec<(i64, Option<String>, chrono::DateTime<chrono::FixedOffset>)>,
    ) {
        updates.sort_by_key(|(client_id, _, _)| *client_id);
        let _ = self
            .db
            .write_tx_retry(|tx| {
                let updates = updates.clone();
                Box::pin(async move {
                    for (client_id, last_error, now) in updates {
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
                    }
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

        if candidates.len() > 1 {
            tracing::warn!(
                tracked_download_id = td.id,
                client_id = td_client_id,
                release_title = %td.release_title,
                match_count = candidates.len(),
                "CDH found multiple candidate queue items for tracked download without external_id; skipping auto-bind"
            );
            return Ok(None);
        }

        if candidates.len() == 1 {
            let proto = td
                .protocol
                .parse::<DownloadProtocol>()
                .unwrap_or(DownloadProtocol::Torrent);
            let matched_ext = crate::acquisition::grab::normalize_external_id(
                Some(candidates[0].external_id.clone()),
                proto,
            )
            .unwrap_or_else(|| candidates[0].external_id.trim().to_string());
            let td_id = td.id;
            let ext_store = matched_ext.clone();
            let now_fix = Utc::now().fixed_offset();
            let saved_res = self
                .db
                .write_tx_retry(|tx| {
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
                            .filter(
                                sea_orm::Condition::any()
                                    .add(tracked_downloads::Column::ExternalId.is_null())
                                    .add(tracked_downloads::Column::ExternalId.eq("")),
                            )
                            .exec(tx)
                            .await
                            .map_err(|e| {
                                if is_unique_violation(&e) {
                                    CoreError::Conflict("external_id already bound".to_string())
                                } else {
                                    CoreError::from(e)
                                }
                            })?;
                        Ok::<_, CoreError>(res.rows_affected == 1)
                    })
                })
                .await;
            let saved = match saved_res {
                Ok(v) => v,
                Err(CoreError::Conflict(_)) => {
                    tracing::warn!(
                        tracked_download_id = td.id,
                        client_id = td_client_id,
                        external_id = %matched_ext,
                        "CDH skipped external_id bind due to unique constraint conflict"
                    );
                    false
                }
                Err(err) => return Err(err),
            };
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
            self.queue_fallback_search_if_eligible(td, td_eps, summary)
                .await;
        }
        Ok(None)
    }
}

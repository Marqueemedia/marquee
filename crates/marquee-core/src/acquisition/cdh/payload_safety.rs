//! Cross-seed sibling payload-path protection for CDH removals and moves.
//!
//! Owns `AcquisitionService::client_queue_shares_payload_path`: compares a target torrent's
//! resolved leaf payload path (and file lists when either side sits on a bare shared root such
//! as qBittorrent `NoSubfolder`) against all other live torrents (same-client and cross-client).
//! Does *not* own DB sibling checks (`transitions::has_non_terminal_sibling_for_external_id`)
//! or filesystem unlinking (`finalize::cleanup_completed_output_path`).
//! Invariant: fails closed (returns `true` so `delete_files = false`) whenever a shared-root
//! `list_files` lookup errors, returns empty on a non-metadata-stalled torrent, or overlaps a
//! cross-client shared-root item.

use std::path::{Path, PathBuf};

use marquee_db::entities::{download_clients, remote_path_mappings, root_folders};
use marquee_domain::DownloadClientType;
use marquee_integrations::downloads::{
    DownloadClient, QueueItem, RemotePathMappingRule, apply_remote_path_mappings,
};
use sea_orm::EntityTrait;

use crate::acquisition::AcquisitionService;

use super::finalize::is_equal_or_ancestor_norm;
use super::{external_ids_match, relocate_base_dir};

fn normalize_path_str(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let trimmed = replaced.trim_end_matches('/');
    if trimmed.is_empty() && !replaced.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_bare_root_like(norm: &str) -> bool {
    if norm.is_empty() || norm == "/" {
        return true;
    }
    let bytes = norm.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_bare_shared_root(path: &Path, flagged_shared: bool, protected_roots: &[String]) -> bool {
    if flagged_shared {
        return true;
    }
    let norm = normalize_path_str(&path.to_string_lossy());
    if is_bare_root_like(&norm) {
        return true;
    }
    protected_roots.iter().any(|root| {
        if cfg!(windows) {
            norm.eq_ignore_ascii_case(root)
        } else {
            norm == *root
        }
    })
}

fn join_relative_entry_path(base: &Path, entry_rel: &str) -> Option<PathBuf> {
    let cleaned = entry_rel.trim().replace('\\', "/");
    let rel = cleaned.trim_start_matches('/');
    if rel.is_empty() {
        return None;
    }
    let base_norm = normalize_path_str(&base.to_string_lossy());
    if base_norm.is_empty() {
        return None;
    }
    if base_norm == "/" {
        Some(PathBuf::from(format!("/{rel}")))
    } else {
        Some(PathBuf::from(format!("{base_norm}/{rel}")))
    }
}

fn resolve_item_path(
    item: &QueueItem,
    client_row: &download_clients::Model,
    client_id_str: &str,
    mappings: &[RemotePathMappingRule],
) -> Option<PathBuf> {
    if let Some(mapped) = item
        .mapped_output_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(mapped));
    }
    let remote = item
        .remote_output_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let mapped = apply_remote_path_mappings(&client_row.base_url, client_id_str, remote, mappings);
    let trimmed = mapped.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    is_equal_or_ancestor_norm(a, b) || is_equal_or_ancestor_norm(b, a)
}

impl AcquisitionService {
    /// Returns `true` if any other live torrent in `client_live_items` shares (or may share,
    /// when failing closed) payload files on disk with `target_ext_id` at `target_path`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::acquisition) async fn client_queue_shares_payload_path(
        &self,
        client_row: &download_clients::Model,
        client_type: Option<DownloadClientType>,
        target_ext_id: &str,
        target_path: Option<&Path>,
        target_is_shared_root: bool,
        client_live_items: &[QueueItem],
        existing_adapter: Option<&dyn DownloadClient>,
        mappings: &[RemotePathMappingRule],
    ) -> bool {
        let client_id_str = client_row.id.to_string();
        let others: Vec<&QueueItem> = client_live_items
            .iter()
            .filter(|other| {
                let is_self = (other.client_id.is_empty() || other.client_id == client_id_str)
                    && external_ids_match(client_type, &other.external_id, target_ext_id);
                !is_self
            })
            .collect();
        if others.is_empty() {
            return false;
        }

        let target_norm = target_path.map(|p| normalize_path_str(&p.to_string_lossy()));
        if target_norm.as_deref().is_some_and(is_bare_root_like) {
            return true;
        }
        if target_path.is_none() {
            return target_is_shared_root;
        }

        let protected_roots = self.load_protected_shared_roots().await;
        let target_p = target_path.expect("checked Some above");
        let target_shared = is_bare_shared_root(target_p, target_is_shared_root, &protected_roots);

        let mut owned_adapter: Option<Box<dyn DownloadClient>> = None;
        let mut target_files_cache: Option<Vec<PathBuf>> = None;

        for other in others {
            let same_client = other.client_id.is_empty() || other.client_id == client_id_str;
            let other_p_opt = if same_client {
                resolve_item_path(other, client_row, &client_id_str, mappings)
            } else {
                other
                    .mapped_output_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            };
            let Some(other_p) = other_p_opt else {
                continue;
            };
            if !paths_overlap(target_p, &other_p) {
                continue;
            }

            let other_shared =
                is_bare_shared_root(&other_p, other.output_path_is_shared_root, &protected_roots);
            // Fast path: two distinct leaf payload paths overlap -> definitely shared (0 RPC calls).
            if !target_shared && !other_shared {
                return true;
            }

            // Shared-root (`NoSubfolder` / bare category dir) fallback: inspect exact file lists.
            if other.is_metadata_stalled {
                let title_trimmed = other.title.trim();
                if !title_trimmed.is_empty()
                    && target_p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case(title_trimmed))
                {
                    return true;
                }
                continue;
            }
            if !same_client && other_shared {
                // Never call `adapter.list_files` against the wrong client instance; fail safe.
                return true;
            }

            if existing_adapter.is_none() && owned_adapter.is_none() {
                match self.build_client_adapter(client_row) {
                    Ok(a) => owned_adapter = Some(a),
                    Err(err) => {
                        tracing::warn!(
                            client_id = client_row.id,
                            external_id = %target_ext_id,
                            error = %err,
                            "CDH cross-seed payload guard failed to build adapter; failing closed (delete_files=false)"
                        );
                        return true;
                    }
                }
            }
            let adapter: &dyn DownloadClient = match existing_adapter {
                Some(a) => a,
                None => owned_adapter.as_deref().expect("initialized above"),
            };

            let target_entries: Vec<PathBuf> = if target_shared {
                if let Some(ref cached) = target_files_cache {
                    cached.clone()
                } else {
                    match adapter.list_files(target_ext_id).await {
                        Ok(entries) if !entries.is_empty() => {
                            let resolved: Vec<PathBuf> = entries
                                .iter()
                                .filter_map(|e| join_relative_entry_path(target_p, &e.path))
                                .collect();
                            if resolved.is_empty() {
                                return true;
                            }
                            target_files_cache = Some(resolved.clone());
                            resolved
                        }
                        _ => return true,
                    }
                }
            } else {
                vec![target_p.to_path_buf()]
            };

            let other_entries: Vec<PathBuf> = if other_shared {
                match adapter.list_files(&other.external_id).await {
                    Ok(entries) if !entries.is_empty() => {
                        let resolved: Vec<PathBuf> = entries
                            .iter()
                            .filter_map(|e| join_relative_entry_path(&other_p, &e.path))
                            .collect();
                        if resolved.is_empty() {
                            return true;
                        }
                        resolved
                    }
                    _ => return true,
                }
            } else {
                vec![other_p]
            };

            for tp in &target_entries {
                for op in &other_entries {
                    if paths_overlap(tp, op) {
                        return true;
                    }
                }
            }
        }

        false
    }

    async fn load_protected_shared_roots(&self) -> Vec<String> {
        let conn = self.db.read().conn();
        let mut roots = Vec::new();
        if let Ok(rfs) = root_folders::Entity::find().all(conn).await {
            for rf in rfs {
                let n = normalize_path_str(&rf.path);
                if !n.is_empty() {
                    roots.push(n);
                }
            }
        }
        if let Ok(rpms) = remote_path_mappings::Entity::find().all(conn).await {
            for m in rpms {
                for raw in [&m.local_path, &m.remote_path] {
                    let n = normalize_path_str(raw);
                    if !n.is_empty() {
                        roots.push(n);
                    }
                }
            }
        }
        if let Ok(clients) = download_clients::Entity::find().all(conn).await {
            for c in clients {
                if let Some(ref sr) = c.seed_relocate_path {
                    let base = relocate_base_dir(sr);
                    let n = normalize_path_str(&base);
                    if !n.is_empty() {
                        roots.push(n);
                    }
                }
            }
        }
        roots
    }
}

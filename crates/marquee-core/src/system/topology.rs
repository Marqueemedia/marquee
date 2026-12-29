//! Non-destructive storage topology and hardlink-boundary health diagnostics.
//!
//! Owns `SystemService::run_storage_topology_checks`, `probe_path_devices`, and
//! `evaluate_storage_topology`. Does *not* own filesystem browsing (`system::fs_browse`) or
//! outbox health notifications (`system::health`).

use std::collections::{BTreeMap, BTreeSet};

use marquee_db::entities::download_clients;
use marquee_domain::{DownloadClientType, DownloadProtocol};
use marquee_integrations::downloads::{
    RemotePathMappingRule, apply_remote_path_mappings, client_protocol, is_blackhole,
    remote_path_mapping_matches_client, supports_relocate,
};

use crate::acquisition::cdh::relocate_base_dir;
use crate::error::CoreError;

use super::{HealthCheckItem, HealthSeverity, SystemService};

pub(super) struct TopologyClientInput {
    pub(super) name: String,
    pub(super) client_type: DownloadClientType,
    pub(super) seed_relocate_raw: Option<String>,
    pub(super) mapped_relocate_path: Option<String>,
    pub(super) mapped_download_paths: Vec<String>,
}

impl SystemService {
    pub(super) async fn run_storage_topology_checks(
        &self,
        root_folder_paths: &[String],
        clients: &[download_clients::Model],
        mappings: &[RemotePathMappingRule],
        use_hardlinks: bool,
    ) -> Result<Vec<HealthCheckItem>, CoreError> {
        let client_inputs: Vec<TopologyClientInput> = clients
            .iter()
            .filter_map(|c| {
                let ctype = c.client_type.parse::<DownloadClientType>().ok()?;
                let cid_str = c.id.to_string();
                let seed_relocate_raw = c
                    .seed_relocate_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let mapped_relocate_path = seed_relocate_raw.as_deref().map(|raw| {
                    let base = relocate_base_dir(raw);
                    if is_blackhole(ctype) {
                        base
                    } else {
                        apply_remote_path_mappings(&c.base_url, &cid_str, &base, mappings)
                    }
                });
                let mapped_download_paths: Vec<String> = if is_blackhole(ctype) {
                    vec![
                        mapped_relocate_path
                            .clone()
                            .unwrap_or_else(|| c.base_url.trim().to_string()),
                    ]
                } else {
                    mappings
                        .iter()
                        .filter(|m| {
                            remote_path_mapping_matches_client(&m.host, &c.base_url, &cid_str)
                        })
                        .map(|m| m.local_path.trim().to_string())
                        .filter(|p| !p.is_empty())
                        .collect()
                };
                Some(TopologyClientInput {
                    name: c.name.clone(),
                    client_type: ctype,
                    seed_relocate_raw,
                    mapped_relocate_path,
                    mapped_download_paths,
                })
            })
            .collect();

        let mut paths_to_probe: BTreeSet<String> = BTreeSet::new();
        for rf in root_folder_paths {
            paths_to_probe.insert(rf.clone());
        }
        for c in &client_inputs {
            if let Some(ref p) = c.mapped_relocate_path {
                paths_to_probe.insert(p.clone());
            }
            for p in &c.mapped_download_paths {
                paths_to_probe.insert(p.clone());
            }
        }

        let probe_list: Vec<String> = paths_to_probe.into_iter().collect();
        let dev_map = tokio::task::spawn_blocking(move || probe_path_devices(&probe_list))
            .await
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("storage topology probe panicked: {e}"))
            })?;

        Ok(evaluate_storage_topology(
            root_folder_paths,
            &client_inputs,
            &dev_map,
            use_hardlinks,
        ))
    }
}

fn probe_path_devices(paths: &[String]) -> BTreeMap<String, u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mut out = BTreeMap::new();
        for p in paths {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(trimmed) {
                out.insert(p.clone(), meta.dev());
            }
        }
        out
    }
    #[cfg(not(unix))]
    {
        let _ = paths;
        BTreeMap::new()
    }
}

fn is_unraid_user_share(path: &str) -> bool {
    let norm = path.trim().replace('\\', "/");
    norm == "/mnt/user"
        || norm.starts_with("/mnt/user/")
        || norm == "/mnt/user0"
        || norm.starts_with("/mnt/user0/")
}

fn is_unraid_disk_or_cache_share(path: &str) -> bool {
    let norm = path.trim().replace('\\', "/");
    if norm == "/mnt/cache" || norm.starts_with("/mnt/cache/") {
        return true;
    }
    if let Some(rest) = norm.strip_prefix("/mnt/disk") {
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 {
            let tail = &rest[digits_len..];
            return tail.is_empty() || tail.starts_with('/');
        }
    }
    false
}

pub(super) fn evaluate_storage_topology(
    root_folder_paths: &[String],
    clients: &[TopologyClientInput],
    dev_map: &BTreeMap<String, u64>,
    use_hardlinks: bool,
) -> Vec<HealthCheckItem> {
    let mut checks = Vec::new();

    for c in clients {
        if c.seed_relocate_raw.is_some()
            && !is_blackhole(c.client_type)
            && !supports_relocate(c.client_type)
        {
            checks.push(HealthCheckItem {
                source: "StorageTopologyCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: format!(
                    "Download client '{}' ({}) has seed_relocate_path configured, which is not supported by this client; clear it and use the client's native completed downloads folder instead.",
                    c.name, c.client_type
                ),
            });
        }
    }

    let mut all_paths: Vec<&str> = root_folder_paths.iter().map(String::as_str).collect();
    for c in clients {
        if let Some(ref p) = c.mapped_relocate_path {
            all_paths.push(p.as_str());
        }
        for p in &c.mapped_download_paths {
            all_paths.push(p.as_str());
        }
    }
    let has_user_share = all_paths.iter().any(|p| is_unraid_user_share(p));
    let has_disk_or_cache = all_paths.iter().any(|p| is_unraid_disk_or_cache_share(p));
    if has_user_share && has_disk_or_cache {
        checks.push(HealthCheckItem {
            source: "StorageTopologyCheck".to_string(),
            severity: HealthSeverity::Warning,
            message: "Configured paths mix Unraid user shares (/mnt/user) with direct disk or cache pool paths (/mnt/cache or /mnt/disk*). Mixing these breaks hardlinks and risks data corruption — use a single unified share path (e.g. /mnt/user/data) or keep separate pools isolated.".to_string(),
        });
    }

    if !use_hardlinks {
        return checks;
    }
    let root_devs: BTreeSet<u64> = root_folder_paths
        .iter()
        .filter_map(|p| dev_map.get(p).copied())
        .collect();
    if root_devs.is_empty() {
        return checks;
    }

    let mut warned_paths: BTreeSet<(String, String)> = BTreeSet::new();
    for c in clients {
        let is_torrent = client_protocol(c.client_type) == DownloadProtocol::Torrent;
        if !is_torrent && !is_blackhole(c.client_type) {
            continue;
        }
        if supports_relocate(c.client_type)
            && let Some(ref mapped_reloc) = c.mapped_relocate_path
            && let Some(reloc_dev) = dev_map.get(mapped_reloc)
        {
            if !root_devs.contains(reloc_dev)
                && warned_paths.insert((c.name.clone(), mapped_reloc.clone()))
            {
                checks.push(HealthCheckItem {
                    source: "StorageTopologyCheck".to_string(),
                    severity: HealthSeverity::Warning,
                    message: format!(
                        "Download client '{}' seed_relocate_path '{}' is on a different filesystem/mount than your library root folders. Hardlinks cannot cross mounts, Docker volumes, ZFS datasets, or Btrfs subvolumes — point seed_relocate_path onto the same shared mount/dataset as your library (or verify CoW reflinks / ZFS block cloning).",
                        c.name, mapped_reloc
                    ),
                });
            }
            continue;
        }

        for dl_path in &c.mapped_download_paths {
            let Some(dl_dev) = dev_map.get(dl_path) else {
                continue;
            };
            if !root_devs.contains(dl_dev) && warned_paths.insert((c.name.clone(), dl_path.clone()))
            {
                checks.push(HealthCheckItem {
                    source: "StorageTopologyCheck".to_string(),
                    severity: HealthSeverity::Warning,
                    message: format!(
                        "Download path '{}' for '{}' is on a different filesystem/mount than your library root folders. Hardlinks will fail and fall back to CoW reflink (Btrfs/XFS/OpenZFS 2.2+) or full copy (2x disk space). Mount a single shared parent volume (e.g. /data), keep downloads and media on the same ZFS dataset/Unraid share, or configure client-native incomplete→complete folders.",
                        dl_path, c.name
                    ),
                });
            }
        }
    }

    checks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_topology_flags_unsupported_relocate_unraid_mix_and_cross_device_mounts() {
        let roots = vec!["/mnt/user/data/media".to_string()];
        let clients = vec![
            TopologyClientInput {
                name: "Legacy rTorrent".to_string(),
                client_type: DownloadClientType::Rtorrent,
                seed_relocate_raw: Some("/data/seeding".to_string()),
                mapped_relocate_path: Some("/data/seeding".to_string()),
                mapped_download_paths: vec![],
            },
            TopologyClientInput {
                name: "qBit Split".to_string(),
                client_type: DownloadClientType::Qbittorrent,
                seed_relocate_raw: None,
                mapped_relocate_path: None,
                mapped_download_paths: vec!["/mnt/cache/downloads".to_string()],
            },
        ];
        let mut devs = BTreeMap::new();
        devs.insert("/mnt/user/data/media".to_string(), 100);
        devs.insert("/mnt/cache/downloads".to_string(), 200);

        let checks = evaluate_storage_topology(&roots, &clients, &devs, true);
        assert!(
            checks
                .iter()
                .any(|c| c.source == "StorageTopologyCheck"
                    && c.message.contains("Legacy rTorrent")
                    && c.message.contains("not supported"))
        );
        assert!(
            checks
                .iter()
                .any(|c| c.source == "StorageTopologyCheck" && c.message.contains("Unraid"))
        );
        assert!(
            checks
                .iter()
                .any(|c| c.source == "StorageTopologyCheck"
                    && c.message.contains("/mnt/cache/downloads")
                    && c.message.contains("different filesystem"))
        );
    }

    #[test]
    fn storage_topology_accepts_same_device_relocate_and_warns_when_relocate_still_cross_device() {
        let roots = vec!["/data/media/movies".to_string()];
        let good_client = vec![TopologyClientInput {
            name: "qBit Tiered".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            seed_relocate_raw: Some("/data/torrents/seeding/{category}".to_string()),
            mapped_relocate_path: Some("/data/torrents/seeding".to_string()),
            mapped_download_paths: vec!["/nvme/downloads".to_string()],
        }];
        let mut good_devs = BTreeMap::new();
        good_devs.insert("/data/media/movies".to_string(), 100);
        good_devs.insert("/data/torrents/seeding".to_string(), 100);
        good_devs.insert("/nvme/downloads".to_string(), 200);

        assert!(evaluate_storage_topology(&roots, &good_client, &good_devs, true).is_empty());

        let mut bad_devs = good_devs;
        bad_devs.insert("/data/torrents/seeding".to_string(), 300);
        let bad_checks = evaluate_storage_topology(&roots, &good_client, &bad_devs, true);
        assert_eq!(bad_checks.len(), 1);
        assert!(bad_checks[0].message.contains("seed_relocate_path"));
        assert!(evaluate_storage_topology(&roots, &good_client, &bad_devs, false).is_empty());
    }
}

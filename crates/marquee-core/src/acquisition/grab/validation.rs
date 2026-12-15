use std::collections::{BTreeSet, HashMap};

use marquee_db::entities::{download_clients, episodes, media_items, version_targets};
use marquee_domain::{DownloadProtocol, EpisodeId, TagId, VersionTargetId};
use marquee_integrations::downloads::extract_magnet_infohash;
use marquee_integrations::http::{
    is_blocked_metadata_ip, redact_urls_in_text, reject_cloud_metadata_url,
};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};

use crate::error::CoreError;
use crate::quality::{DelayProfileView, PreferredProtocol};

use super::super::SQL_IN_CHUNK_SIZE;

/// Arr-style download client tag routing (candidates pre-sorted by priority, id):
/// 1. Prefer the highest-priority enabled client whose tags overlap with `target_tags`.
/// 2. Otherwise fall back to the highest-priority untagged client.
///
/// Clients with tags that do not overlap `target_tags` are never selected.
pub(crate) fn select_download_client_by_tags(
    candidates: Vec<download_clients::Model>,
    client_tags: &HashMap<i64, Vec<TagId>>,
    target_tags: &[TagId],
) -> Option<download_clients::Model> {
    if !target_tags.is_empty()
        && let Some(pos) = candidates.iter().position(|c| {
            client_tags
                .get(&c.id)
                .is_some_and(|tags| !tags.is_empty() && tags.iter().any(|t| target_tags.contains(t)))
        })
    {
        return Some(candidates.into_iter().nth(pos).unwrap());
    }
    candidates
        .into_iter()
        .find(|c| client_tags.get(&c.id).is_none_or(|tags| tags.is_empty()))
}

pub(crate) fn build_claim_keys(target_id: i64, media_type: &str, ep_ids: &[i64]) -> Vec<String> {
    if media_type == "movie" {
        vec![format!("target:{target_id}:movie")]
    } else {
        ep_ids
            .iter()
            .map(|eid| format!("target:{target_id}:ep:{eid}"))
            .collect()
    }
}

pub(crate) fn dedup_episode_ids(ep_ids: &[EpisodeId]) -> Vec<i64> {
    ep_ids
        .iter()
        .map(|e| e.as_i64())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(crate) async fn load_and_validate_target_and_episodes(
    conn: &sea_orm::DatabaseConnection,
    version_target_id: VersionTargetId,
    ep_ids_raw: &[i64],
) -> Result<(version_targets::Model, media_items::Model), CoreError> {
    let target = version_targets::Entity::find_by_id(version_target_id.as_i64())
        .one(conn)
        .await?
        .ok_or_else(|| {
            CoreError::NotFound(format!(
                "Version target {} not found",
                version_target_id.as_i64()
            ))
        })?;
    let item = media_items::Entity::find_by_id(target.media_item_id)
        .one(conn)
        .await?
        .ok_or_else(|| {
            CoreError::NotFound(format!("Media item {} not found", target.media_item_id))
        })?;

    if item.media_type == "movie" {
        if !ep_ids_raw.is_empty() {
            return Err(CoreError::validation(
                "Movie grabs cannot specify episode_ids",
                Some("episode_ids"),
            ));
        }
    } else {
        if ep_ids_raw.is_empty() {
            return Err(CoreError::validation(
                "Series/anime grabs must specify at least one episode_id",
                Some("episode_ids"),
            ));
        }
        let mut found = 0usize;
        for chunk in ep_ids_raw.chunks(SQL_IN_CHUNK_SIZE) {
            let count = episodes::Entity::find()
                .filter(episodes::Column::Id.is_in(chunk.iter().copied()))
                .filter(episodes::Column::MediaItemId.eq(item.id))
                .count(conn)
                .await?;
            found = found.saturating_add(count as usize);
        }
        if found != ep_ids_raw.len() {
            return Err(CoreError::validation(
                "One or more episode_ids do not belong to the target's media item",
                Some("episode_ids"),
            ));
        }
    }

    Ok((target, item))
}

pub(crate) fn select_delay_profile<'a>(
    profiles: &'a [DelayProfileView],
    target_tags: &[TagId],
) -> Option<&'a DelayProfileView> {
    if let Some(tagged) = profiles.iter().find(|p| {
        p.enabled
            && !p.is_default
            && !p.tag_ids.is_empty()
            && p.tag_ids.iter().any(|t| target_tags.contains(t))
    }) {
        return Some(tagged);
    }
    profiles.iter().find(|p| p.enabled && p.is_default)
}

pub(crate) fn compute_delay_minutes(dp: &DelayProfileView, protocol: DownloadProtocol) -> i64 {
    let proto_delay = match protocol {
        DownloadProtocol::Usenet => i64::from(dp.usenet_delay_mins.max(0)),
        DownloadProtocol::Torrent => i64::from(dp.torrent_delay_mins.max(0)),
    };
    let is_fallback = matches!(
        (&dp.preferred_protocol, protocol),
        (PreferredProtocol::Usenet, DownloadProtocol::Torrent)
            | (PreferredProtocol::Torrent, DownloadProtocol::Usenet)
    );
    if is_fallback {
        proto_delay.max(i64::from(dp.fallback_protocol_delay_mins.max(0)))
    } else {
        proto_delay
    }
}

pub(crate) fn episodes_overlap(a: &[i64], b: &[i64]) -> bool {
    if a.is_empty() || b.is_empty() {
        return true;
    }
    a.iter().any(|ep| b.contains(ep))
}

pub(crate) fn validate_grab_download_url(
    protocol: DownloadProtocol,
    download_url: &str,
) -> Result<(), CoreError> {
    let trimmed = download_url.trim();
    if trimmed.is_empty() {
        return Err(CoreError::validation(
            "download_url cannot be empty",
            Some("download_url"),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "download_url must not contain control characters",
            Some("download_url"),
        ));
    }
    if protocol == DownloadProtocol::Torrent
        && trimmed.to_ascii_lowercase().starts_with("magnet:")
    {
        if extract_magnet_infohash(trimmed).is_some() {
            return Ok(());
        }
        return Err(CoreError::validation(
            "Magnet URL must contain a valid xt=urn:btih or xt=urn:btmh infohash",
            Some("download_url"),
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| {
        CoreError::validation(format!("Invalid download_url: {e}"), Some("download_url"))
    })?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(CoreError::validation(
                format!("Unsupported download_url scheme '{other}' for protocol {protocol}"),
                Some("download_url"),
            ));
        }
    }
    if parsed.host_str().is_none() {
        return Err(CoreError::validation(
            "download_url missing host",
            Some("download_url"),
        ));
    }
    reject_cloud_metadata_url(trimmed).map_err(|e| {
        CoreError::validation(
            format!(
                "Blocked download_url: {}",
                redact_urls_in_text(&e.to_string())
            ),
            Some("download_url"),
        )
    })?;
    Ok(())
}

pub(crate) async fn validate_usenet_dns_target(download_url: &str) -> Result<(), CoreError> {
    let parsed = url::Url::parse(download_url).map_err(|e| {
        CoreError::validation(format!("Invalid download_url: {e}"), Some("download_url"))
    })?;
    let Some(host) = parsed.host_str() else {
        return Err(CoreError::validation(
            "download_url missing host",
            Some("download_url"),
        ));
    };
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        if is_blocked_metadata_ip(ip) {
            return Err(CoreError::validation(
                "Download URL resolves to blocked cloud metadata IP",
                Some("download_url"),
            ));
        }
        return Ok(());
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| {
            CoreError::External(format!("Failed resolving Usenet download host '{host}': {e}"))
        })?
        .collect();
    if addrs.is_empty() {
        return Err(CoreError::External(format!(
            "Usenet download host '{host}' resolved to no IP addresses"
        )));
    }
    for addr in addrs {
        if is_blocked_metadata_ip(addr.ip()) {
            return Err(CoreError::validation(
                "Download URL resolves to blocked cloud metadata IP",
                Some("download_url"),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_grab_download_url_rejects_malformed_magnets_and_control_chars() {
        assert!(validate_grab_download_url(
            DownloadProtocol::Torrent,
            "magnet:?xt=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567"
        )
        .is_ok());
        assert!(validate_grab_download_url(
            DownloadProtocol::Torrent,
            "magnet:?xt=urn:btih:"
        )
        .is_err());
        assert!(validate_grab_download_url(
            DownloadProtocol::Torrent,
            "magnet:?xt=urn:btih:notavalidhash"
        )
        .is_err());
        assert!(validate_grab_download_url(
            DownloadProtocol::Torrent,
            "magnet:?xt=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567\r\nEvil: 1"
        )
        .is_err());
        assert!(validate_grab_download_url(
            DownloadProtocol::Usenet,
            "magnet:?xt=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567"
        )
        .is_err());
        assert!(validate_grab_download_url(
            DownloadProtocol::Usenet,
            "http://169.254.169.254/latest/meta-data"
        )
        .is_err());
        assert!(validate_grab_download_url(
            DownloadProtocol::Usenet,
            "https://nzb.example.org/get?id=123"
        )
        .is_ok());
    }

    #[tokio::test]
    async fn validate_usenet_dns_target_fails_closed_on_unresolvable_host_and_blocks_metadata() {
        // Unresolvable RFC 6761 .invalid domain must fail closed (not Ok(())).
        let err = validate_usenet_dns_target("https://nonexistent.invalid/get.nzb")
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::External(_)));

        // Cloud metadata literal IP is rejected with validation error.
        let meta_err = validate_usenet_dns_target("http://169.254.169.254/latest.nzb")
            .await
            .unwrap_err();
        assert!(matches!(meta_err, CoreError::Validation { .. }));

        // Loopback literal IP succeeds.
        assert!(
            validate_usenet_dns_target("http://127.0.0.1:8080/get.nzb")
                .await
                .is_ok()
        );
    }
}

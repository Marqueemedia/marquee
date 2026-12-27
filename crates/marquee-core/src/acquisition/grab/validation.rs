//! Grab validation, tag-based client/delay-profile selection, claim keys, and URL/SSRF checks.
//!
//! Owns `select_download_client_by_tags`, `select_delay_profile`, `compute_delay_minutes`,
//! `build_claim_keys`, target/episode ownership validation, and grab URL/DNS guards.
//! Does *not* perform HTTP downloads or DB writes (`acquisition::grab`, `acquisition::grab::delayed`).
//! Invariants: rejects cloud metadata SSRF targets and verifies all `episode_ids` belong to the target's `media_item`.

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
/// 1. Eligible clients whose tags overlap with `target_tags` (in priority/id order).
/// 2. Followed by untagged fallback clients (in priority/id order).
///
/// Clients with tags that do not overlap `target_tags` are never included.
pub(crate) fn rank_download_clients_by_tags(
    candidates: Vec<download_clients::Model>,
    client_tags: &HashMap<i64, Vec<TagId>>,
    target_tags: &[TagId],
) -> Vec<download_clients::Model> {
    let mut tagged_matches = Vec::new();
    let mut untagged = Vec::new();
    for c in candidates {
        match client_tags.get(&c.id) {
            Some(tags) if !tags.is_empty() => {
                if !target_tags.is_empty() && tags.iter().any(|t| target_tags.contains(t)) {
                    tagged_matches.push(c);
                }
            }
            _ => untagged.push(c),
        }
    }
    if !tagged_matches.is_empty() {
        tagged_matches.extend(untagged);
        tagged_matches
    } else {
        untagged
    }
}

/// Arr-style download client tag routing (candidates pre-sorted by priority, id):
/// 1. Prefer the highest-priority enabled client whose tags overlap with `target_tags`.
/// 2. Otherwise fall back to the highest-priority untagged client.
///
/// Clients with tags that do not overlap `target_tags` are never selected.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn select_download_client_by_tags(
    candidates: Vec<download_clients::Model>,
    client_tags: &HashMap<i64, Vec<TagId>>,
    target_tags: &[TagId],
) -> Option<download_clients::Model> {
    rank_download_clients_by_tags(candidates, client_tags, target_tags)
        .into_iter()
        .next()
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

/// Selects the highest-priority enabled Delay Profile for a target (input is pre-sorted
/// by `priority ASC, id ASC`):
/// 1. Filters to enabled profiles matching `media_type` (preferring exact `media_type` match over
///    `RuleMediaScope::Any` within the same tag/default tier).
/// 2. First matching tagged profile whose tags overlap `target_tags`.
/// 3. Otherwise, first matching untagged / default profile.
#[cfg(test)]
pub(crate) fn select_delay_profile<'a>(
    profiles: &'a [DelayProfileView],
    target_tags: &[TagId],
) -> Option<&'a DelayProfileView> {
    select_delay_profile_for_media_type(profiles, target_tags, None)
}

pub(crate) fn select_delay_profile_for_media_type<'a>(
    profiles: &'a [DelayProfileView],
    target_tags: &[TagId],
    media_type: Option<marquee_domain::MediaType>,
) -> Option<&'a DelayProfileView> {
    let matches_mt = |p: &DelayProfileView| match media_type {
        Some(mt) => p.media_type.matches_media_type(mt),
        None => true,
    };
    let is_exact_mt = |p: &DelayProfileView| match media_type {
        Some(mt) => p.media_type == marquee_domain::RuleMediaScope::from_media_type(mt),
        None => false,
    };
    if !target_tags.is_empty() {
        if let Some(tagged_exact) = profiles.iter().find(|p| {
            p.enabled
                && matches_mt(p)
                && is_exact_mt(p)
                && !p.is_default
                && !p.tag_ids.is_empty()
                && p.tag_ids.iter().any(|t| target_tags.contains(t))
        }) {
            return Some(tagged_exact);
        }
        if let Some(tagged_any) = profiles.iter().find(|p| {
            p.enabled
                && matches_mt(p)
                && !p.is_default
                && !p.tag_ids.is_empty()
                && p.tag_ids.iter().any(|t| target_tags.contains(t))
        }) {
            return Some(tagged_any);
        }
    }
    if let Some(untagged_exact) = profiles
        .iter()
        .find(|p| p.enabled && matches_mt(p) && is_exact_mt(p) && (p.is_default || p.tag_ids.is_empty()))
    {
        return Some(untagged_exact);
    }
    profiles
        .iter()
        .find(|p| p.enabled && matches_mt(p) && (p.is_default || p.tag_ids.is_empty()))
}

pub(crate) fn effective_preferred_protocol(
    dp: &DelayProfileView,
    global_override: Option<DownloadProtocol>,
) -> PreferredProtocol {
    match global_override {
        Some(DownloadProtocol::Usenet) => PreferredProtocol::Usenet,
        Some(DownloadProtocol::Torrent) => PreferredProtocol::Torrent,
        None => dp.preferred_protocol,
    }
}

pub(crate) fn compute_delay_minutes(
    dp: &DelayProfileView,
    protocol: DownloadProtocol,
    global_override: Option<DownloadProtocol>,
    bypass_quality_wait: bool,
) -> i64 {
    let quality_delay = if bypass_quality_wait {
        0
    } else {
        match protocol {
            DownloadProtocol::Usenet => i64::from(dp.usenet_delay_mins.max(0)),
            DownloadProtocol::Torrent => i64::from(dp.torrent_delay_mins.max(0)),
        }
    };
    let effective_pref = effective_preferred_protocol(dp, global_override);
    let is_fallback = matches!(
        (effective_pref, protocol),
        (PreferredProtocol::Usenet, DownloadProtocol::Torrent)
            | (PreferredProtocol::Torrent, DownloadProtocol::Usenet)
    );
    if is_fallback {
        quality_delay.max(i64::from(dp.fallback_protocol_delay_mins.max(0)))
    } else {
        quality_delay
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DelayedHoldCandidate {
    pub protocol: Option<DownloadProtocol>,
    pub quality_rank: usize,
    pub cf_score: i32,
    pub episode_count: usize,
}

/// Returns `true` when an existing pending delayed hold should be kept instead of
/// superseded by a newly arrived candidate hold.
pub(crate) fn should_keep_existing_delayed_hold(
    existing: DelayedHoldCandidate,
    incoming: DelayedHoldCandidate,
    global_override: Option<DownloadProtocol>,
    effective_pref: PreferredProtocol,
) -> bool {
    if existing.episode_count > 0
        && incoming.episode_count > 0
        && existing.episode_count > incoming.episode_count
    {
        return true;
    }
    if let Some(pref) = global_override {
        let prev_is_pref = existing.protocol == Some(pref);
        let cand_is_pref = incoming.protocol == Some(pref);
        if prev_is_pref != cand_is_pref {
            return prev_is_pref;
        }
    }
    if existing.quality_rank != incoming.quality_rank {
        return existing.quality_rank < incoming.quality_rank;
    }
    if existing.cf_score != incoming.cf_score {
        return existing.cf_score > incoming.cf_score;
    }
    let pref_proto = match effective_pref {
        PreferredProtocol::Usenet => Some(DownloadProtocol::Usenet),
        PreferredProtocol::Torrent => Some(DownloadProtocol::Torrent),
        PreferredProtocol::None => None,
    };
    if let Some(pref) = pref_proto {
        let prev_is_pref = existing.protocol == Some(pref);
        let cand_is_pref = incoming.protocol == Some(pref);
        if cand_is_pref && !prev_is_pref {
            return false;
        }
        if prev_is_pref && !cand_is_pref {
            return true;
        }
    }
    if existing.episode_count > 0
        && incoming.episode_count > 0
        && incoming.episode_count > existing.episode_count
    {
        return false;
    }
    true
}

pub(crate) fn episodes_overlap(a: &[i64], b: &[i64]) -> bool {
    if a.is_empty() || b.is_empty() {
        return true;
    }
    a.iter().any(|ep| b.contains(ep))
}

const MAX_DOWNLOAD_URL_LEN: usize = 8192;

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
    if trimmed.len() > MAX_DOWNLOAD_URL_LEN {
        return Err(CoreError::validation(
            format!("download_url must not exceed {MAX_DOWNLOAD_URL_LEN} bytes"),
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

    fn sample_delay_profile(
        id: i64,
        priority: i32,
        is_default: bool,
        enabled: bool,
        preferred_protocol: PreferredProtocol,
        tag_ids: Vec<i64>,
    ) -> DelayProfileView {
        let now = chrono::Utc::now();
        DelayProfileView {
            id: marquee_domain::DelayProfileId::new(id),
            name: format!("DP-{id}"),
            priority,
            enabled,
            is_default,
            media_type: marquee_domain::RuleMediaScope::Any,
            enable_usenet: true,
            enable_torrent: true,
            preferred_protocol,
            usenet_delay_mins: 30,
            torrent_delay_mins: 60,
            fallback_protocol_delay_mins: 120,
            min_usenet_age_mins: 15,
            bypass_if_highest_quality: true,
            bypass_if_above_cf_score: None,
            tag_ids: tag_ids.into_iter().map(TagId::new).collect(),
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn select_delay_profile_prefers_tagged_then_untagged_by_priority_then_default() {
        // Pre-sorted by priority ASC, id ASC (matching list_delay_profiles)
        let profiles = vec![
            sample_delay_profile(1, 10, false, true, PreferredProtocol::Usenet, vec![]),
            sample_delay_profile(2, 20, false, true, PreferredProtocol::Torrent, vec![7]),
            sample_delay_profile(3, 100, true, true, PreferredProtocol::Usenet, vec![]),
        ];

        // Target with tag 7 matches tagged profile 2 over untagged profile 1
        let selected_tagged = select_delay_profile(&profiles, &[TagId::new(7)]).unwrap();
        assert_eq!(selected_tagged.id.as_i64(), 2);

        // Target without matching tags matches higher-priority untagged profile 1 over Default 3
        let selected_untagged = select_delay_profile(&profiles, &[]).unwrap();
        assert_eq!(selected_untagged.id.as_i64(), 1);

        // If untagged custom profile has lower priority (200) than Default (100), Default wins
        let default_first = vec![
            sample_delay_profile(3, 100, true, true, PreferredProtocol::Usenet, vec![]),
            sample_delay_profile(1, 200, false, true, PreferredProtocol::Torrent, vec![]),
        ];
        let selected_default = select_delay_profile(&default_first, &[]).unwrap();
        assert_eq!(selected_default.id.as_i64(), 3);
    }

    #[test]
    fn compute_delay_minutes_honors_global_override_and_preserves_fallback_wait_on_bypass() {
        let dp = sample_delay_profile(1, 100, true, true, PreferredProtocol::Torrent, vec![]);

        // Global override Usenet First overrides dp.preferred_protocol (Torrent)
        assert_eq!(
            compute_delay_minutes(&dp, DownloadProtocol::Usenet, Some(DownloadProtocol::Usenet), false),
            30
        );
        assert_eq!(
            compute_delay_minutes(&dp, DownloadProtocol::Torrent, Some(DownloadProtocol::Usenet), false),
            120
        );

        // Quality bypass zeroes quality wait for preferred protocol,
        // but still enforces fallback_protocol_delay_mins for fallback protocol
        assert_eq!(
            compute_delay_minutes(&dp, DownloadProtocol::Usenet, Some(DownloadProtocol::Usenet), true),
            0
        );
        assert_eq!(
            compute_delay_minutes(&dp, DownloadProtocol::Torrent, Some(DownloadProtocol::Usenet), true),
            120
        );
    }

    #[test]
    fn should_keep_existing_delayed_hold_honors_global_override_and_tiebreaker() {
        let cand = |protocol: DownloadProtocol, quality_rank: usize, cf_score: i32| {
            DelayedHoldCandidate {
                protocol: Some(protocol),
                quality_rank,
                cf_score,
                episode_count: 0,
            }
        };
        let tv_cand = |protocol: DownloadProtocol,
                       quality_rank: usize,
                       cf_score: i32,
                       episode_count: usize| DelayedHoldCandidate {
            protocol: Some(protocol),
            quality_rank,
            cf_score,
            episode_count,
        };
        // Under Global Override Usenet, Usenet supersedes Torrent even with lower quality/CF
        assert!(!should_keep_existing_delayed_hold(
            cand(DownloadProtocol::Torrent, 1, 500),
            cand(DownloadProtocol::Usenet, 3, 0),
            Some(DownloadProtocol::Usenet),
            PreferredProtocol::Usenet,
        ));
        // Under Global Override Usenet, Torrent cannot supersede Usenet even with higher quality
        assert!(should_keep_existing_delayed_hold(
            cand(DownloadProtocol::Usenet, 3, 0),
            cand(DownloadProtocol::Torrent, 1, 500),
            Some(DownloadProtocol::Usenet),
            PreferredProtocol::Usenet,
        ));
        // Under Score Only (no global override) with Usenet preferred in Delay Profile:
        // equal quality & CF -> Usenet supersedes Torrent
        assert!(!should_keep_existing_delayed_hold(
            cand(DownloadProtocol::Torrent, 2, 100),
            cand(DownloadProtocol::Usenet, 2, 100),
            None,
            PreferredProtocol::Usenet,
        ));
        // Single episode cannot supersede an existing multi-episode season-pack hold
        assert!(should_keep_existing_delayed_hold(
            tv_cand(DownloadProtocol::Torrent, 3, 0, 10),
            tv_cand(DownloadProtocol::Torrent, 1, 500, 1),
            None,
            PreferredProtocol::Torrent,
        ));
        // Equal-quality season pack supersedes a single-episode hold
        assert!(!should_keep_existing_delayed_hold(
            tv_cand(DownloadProtocol::Torrent, 2, 100, 1),
            tv_cand(DownloadProtocol::Torrent, 2, 100, 10),
            None,
            PreferredProtocol::Torrent,
        ));
        // Higher-quality single episode still loses to existing season pack, while equal-tier
        // non-preferred season pack cannot displace an existing preferred single-episode hold
        assert!(should_keep_existing_delayed_hold(
            tv_cand(DownloadProtocol::Usenet, 2, 100, 1),
            tv_cand(DownloadProtocol::Torrent, 2, 100, 10),
            None,
            PreferredProtocol::Usenet,
        ));
    }
}

//! Real-time release push evaluation and grabbing (`AcquisitionService::evaluate_and_push_release`).
//!
//! Owns Autobrr / Arr v3 `/release/push` input validation, `PushReleaseRequest`, `PushReleaseOutcome`,
//! and top-level orchestration. Delegates scope/catalog loading to `push::scope` and per-target
//! evaluation/grabbing to `push::target_eval`.
//! Invariants: blocks in `read_only_mode`, enforces SSRF/scheme validation, and never leaks URL secrets.

mod scope;
mod target_eval;

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use marquee_db::entities::{indexers, media_items, version_targets};
use marquee_domain::parser::{ParsedRelease, parse_release_name};
use marquee_domain::quality::{MatchedFormat, resolve_quality_name};
use marquee_domain::{DownloadClientId, DownloadProtocol, EpisodeId, IndexerId, LibraryId, MediaType, TagId, VersionTargetId};
use marquee_integrations::downloads::extract_magnet_infohash;
use marquee_integrations::http::{redact_url_secrets, redact_urls_in_text, reject_cloud_metadata_url};
use marquee_integrations::indexers::RawRelease;
use serde::Serialize;

use super::matching::{looks_like_tv_release, release_matches_item_constraints};
use crate::acquisition::grab::validate_grab_download_url;
use crate::acquisition::{AcquisitionService, clean_opt, validate_required_name};
use crate::error::CoreError;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

const MAX_PUSH_URL_LEN: usize = 8192;
const MAX_PUSH_INFO_URL_LEN: usize = 2048;

/// Input payload for real-time release pushing (Autobrr / Arr v3 `POST /release/push`).
#[derive(Clone)]
pub struct PushReleaseRequest {
    pub title: String,
    pub download_url: String,
    pub protocol: DownloadProtocol,
    pub publish_date: Option<DateTime<Utc>>,
    pub guid: Option<String>,
    pub size_bytes: Option<i64>,
    pub indexer: Option<String>,
    pub indexer_id: Option<IndexerId>,
    pub download_client_id: Option<DownloadClientId>,
    pub info_url: Option<String>,
    pub magnet_url: Option<String>,
    pub seeders: Option<i32>,
    pub leechers: Option<i32>,
    pub indexer_flags: Option<u32>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<i64>,
    pub tvdb_id: Option<i64>,
    pub media_type_filter: Option<Vec<MediaType>>,
    pub library_id_filter: Option<LibraryId>,
}

impl std::fmt::Debug for PushReleaseRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushReleaseRequest")
            .field("title", &self.title)
            .field("download_url", &redact_url_secrets(&self.download_url))
            .field("protocol", &self.protocol)
            .field("guid", &self.guid)
            .field("size_bytes", &self.size_bytes)
            .field("indexer", &self.indexer)
            .field("indexer_id", &self.indexer_id)
            .field("download_client_id", &self.download_client_id)
            .field("info_url", &self.info_url.as_deref().map(redact_url_secrets))
            .field("magnet_url", &self.magnet_url.as_deref().map(redact_url_secrets))
            .field("imdb_id", &self.imdb_id)
            .field("tmdb_id", &self.tmdb_id)
            .field("tvdb_id", &self.tvdb_id)
            .finish()
    }
}

/// Evaluation and grab outcome for a pushed release against a matched target (or rejection stub).
#[derive(Debug, Clone, Serialize)]
pub struct PushReleaseOutcome {
    pub guid: String,
    pub title: String,
    pub protocol: DownloadProtocol,
    pub download_url_redacted: String,
    pub info_url: Option<String>,
    pub size_bytes: Option<u64>,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: String,
    pub seeders: Option<i32>,
    pub leechers: Option<i32>,
    pub flags: Vec<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub age_hours: Option<f64>,
    pub quality: String,
    pub quality_rank: Option<usize>,
    pub matched_formats: Vec<MatchedFormat>,
    pub custom_format_score: i32,
    pub version_target_id: Option<VersionTargetId>,
    pub media_type: Option<MediaType>,
    pub matched_episode_ids: Vec<EpisodeId>,
    pub is_season_pack: bool,
    pub approved: bool,
    pub rejected: bool,
    pub rejections: Vec<String>,
    pub grabbed: bool,
    pub delayed: bool,
}

pub(super) struct PushReleaseContext {
    pub(super) now: DateTime<Utc>,
    pub(super) title: String,
    pub(super) title_lower: String,
    pub(super) download_url: String,
    pub(super) download_url_redacted: String,
    pub(super) info_url_redacted: Option<String>,
    pub(super) guid: String,
    pub(super) protocol: DownloadProtocol,
    pub(super) publish_date: Option<DateTime<Utc>>,
    pub(super) size_bytes: Option<i64>,
    pub(super) size_u64: Option<u64>,
    pub(super) seeders: Option<i32>,
    pub(super) leechers: Option<i32>,
    pub(super) age_hours: Option<f64>,
    pub(super) info_hash: Option<String>,
    pub(super) hash_lower: Option<String>,
    pub(super) flags: Vec<String>,
    pub(super) is_freeleech: bool,
    pub(super) parsed: ParsedRelease,
    pub(super) parsed_quality: String,
    pub(super) matched_indexer: Option<indexers::Model>,
    pub(super) idx_tags: Vec<TagId>,
    pub(super) effective_indexer_id: Option<IndexerId>,
    pub(super) effective_indexer_name: String,
    pub(super) validated_client_id: Option<DownloadClientId>,
    pub(super) auto_cfg: AutomationSettings,
    pub(super) availability_delay_days: i32,
    pub(super) episode_title_required: marquee_domain::EpisodeTitleRequired,
}

impl PushReleaseContext {
    fn rejected_stub(
        &self,
        target_id: Option<VersionTargetId>,
        media_type: Option<MediaType>,
        rejections: Vec<String>,
    ) -> PushReleaseOutcome {
        PushReleaseOutcome {
            guid: self.guid.clone(),
            title: self.title.clone(),
            protocol: self.protocol,
            download_url_redacted: self.download_url_redacted.clone(),
            info_url: self.info_url_redacted.clone(),
            size_bytes: self.size_u64,
            indexer_id: self.effective_indexer_id,
            indexer_name: self.effective_indexer_name.clone(),
            seeders: self.seeders,
            leechers: self.leechers,
            flags: self.flags.clone(),
            published_at: self.publish_date,
            age_hours: self.age_hours,
            quality: self.parsed_quality.clone(),
            quality_rank: None,
            matched_formats: Vec::new(),
            custom_format_score: 0,
            version_target_id: target_id,
            media_type,
            matched_episode_ids: Vec::new(),
            is_season_pack: false,
            approved: false,
            rejected: true,
            rejections,
            grabbed: false,
            delayed: false,
        }
    }
}

fn decode_arr_indexer_flags(mask: Option<u32>) -> (Vec<String>, bool) {
    const FLAG_BITS: &[(u32, &str)] = &[
        (1, "freeleech"),
        (2, "halfleech"),
        (4, "doubleupload"),
        (8, "ptp_golden"),
        (16, "ptp_approved"),
        (32, "internal"),
        (64, "scene"),
        (128, "freeleech75"),
        (256, "freeleech25"),
        (512, "nuked"),
    ];
    let Some(bits) = mask else {
        return (Vec::new(), false);
    };
    let mut flags = Vec::new();
    for &(bit, name) in FLAG_BITS {
        if (bits & bit) != 0 {
            flags.push(name.to_string());
        }
    }
    (flags, (bits & 1) != 0)
}

fn validate_optional_info_url(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > MAX_PUSH_INFO_URL_LEN || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "info_url is too long or contains control characters",
            Some("info_url"),
        ));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| CoreError::validation(format!("Invalid info_url: {e}"), Some("info_url")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::validation(
            format!("Unsupported info_url scheme '{}'", parsed.scheme()),
            Some("info_url"),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(CoreError::validation(
            "info_url missing host",
            Some("info_url"),
        ));
    }
    reject_cloud_metadata_url(trimmed).map_err(|e| {
        CoreError::validation(
            format!("Blocked info_url: {}", redact_urls_in_text(&e.to_string())),
            Some("info_url"),
        )
    })?;
    Ok(Some(redact_url_secrets(trimmed)))
}

fn validate_optional_magnet_url(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > MAX_PUSH_URL_LEN {
        return Err(CoreError::validation(
            "magnet_url exceeds maximum length",
            Some("magnet_url"),
        ));
    }
    validate_grab_download_url(DownloadProtocol::Torrent, trimmed).map_err(|e| match e {
        CoreError::Validation { message, .. } => {
            CoreError::validation(message.replace("download_url", "magnet_url"), Some("magnet_url"))
        }
        other => other,
    })?;
    Ok(Some(trimmed.to_string()))
}

fn unknown_target_rejection(
    media_type_filter: Option<&[MediaType]>,
    looks_like_tv: bool,
) -> String {
    match media_type_filter {
        Some([MediaType::Movie]) => "Unknown Movie".to_string(),
        Some(types)
            if !types.is_empty()
                && types
                    .iter()
                    .all(|t| matches!(t, MediaType::Series | MediaType::Anime)) =>
        {
            "Unknown Series".to_string()
        }
        _ if looks_like_tv => "Unknown Series".to_string(),
        _ => "Unknown Movie".to_string(),
    }
}

impl AcquisitionService {
    /// Evaluates a real-time pushed release (e.g., from Autobrr) against monitored targets in scope,
    /// running full quality/CF/release-profile/blocklist/upgrade/claim checks and calling
    /// [`Self::hold_or_grab_release`] for each approved target.
    pub async fn evaluate_and_push_release(
        &self,
        req: PushReleaseRequest,
    ) -> Result<Vec<PushReleaseOutcome>, CoreError> {
        if crate::media_fs::load_media_management_config(&self.config_store)
            .await?
            .read_only_mode
        {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; release push grabs are blocked".to_string(),
            ));
        }

        let title = validate_required_name(&req.title, 512, "title")?;
        let download_url = req.download_url.trim().to_string();
        if download_url.chars().count() > MAX_PUSH_URL_LEN {
            return Err(CoreError::validation(
                "download_url exceeds maximum length",
                Some("download_url"),
            ));
        }
        validate_grab_download_url(req.protocol, &download_url)?;
        let info_url_redacted = validate_optional_info_url(req.info_url.as_deref())?;
        let magnet_url = validate_optional_magnet_url(req.magnet_url.as_deref())?;

        let now = Utc::now();
        let download_url_redacted = redact_url_secrets(&download_url);
        let guid = clean_opt(req.guid.clone(), 512)
            .map(|g| redact_url_secrets(&g))
            .unwrap_or_else(|| download_url_redacted.clone());
        let info_hash = extract_magnet_infohash(&download_url)
            .or_else(|| magnet_url.as_deref().and_then(extract_magnet_infohash));
        let size_u64 = req
            .size_bytes
            .and_then(|s| u64::try_from(s).ok())
            .filter(|&s| s > 0);
        let age_hours = req
            .publish_date
            .map(|pub_dt| ((now - pub_dt).num_seconds().max(0) as f64) / 3600.0);
        let (flags, is_freeleech) = decode_arr_indexer_flags(req.indexer_flags);
        let parsed = parse_release_name(&title);
        let parsed_quality = resolve_quality_name(&parsed);
        let looks_like_tv = looks_like_tv_release(&parsed, &[]);

        let raw_rel = RawRelease {
            guid: guid.clone(),
            title: title.clone(),
            download_url: download_url.clone(),
            info_url: info_url_redacted.clone(),
            protocol: req.protocol,
            size_bytes: size_u64,
            seeders: req.seeders,
            leechers: req.leechers,
            peers: None,
            grabs: None,
            info_hash: info_hash.clone(),
            published_at: req.publish_date,
            age_hours,
            imdb_id: clean_opt(req.imdb_id.clone(), 32),
            tmdb_id: req
                .tmdb_id
                .filter(|&v| v > 0)
                .and_then(|v| i32::try_from(v).ok()),
            tvdb_id: req
                .tvdb_id
                .filter(|&v| v > 0)
                .and_then(|v| i32::try_from(v).ok()),
            categories: Vec::new(),
            is_freeleech,
            download_volume_factor: None,
            flags: flags.clone(),
            language: None,
        };

        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();
        let media_cfg = crate::media_fs::load_media_management_config(&self.config_store)
            .await
            .unwrap_or_default();
        let availability_delay_days = media_cfg.availability_delay_days;
        let episode_title_required = media_cfg.episode_title_required;

        let scope = self.load_push_scope(&req).await?;
        let effective_indexer_id = scope.matched_indexer.as_ref().map(|i| IndexerId::new(i.id));
        let effective_indexer_name = clean_opt(req.indexer.clone(), 128)
            .or_else(|| scope.matched_indexer.as_ref().map(|i| i.name.clone()))
            .unwrap_or_default();

        let title_lower = title.to_ascii_lowercase();
        let hash_lower = info_hash.as_deref().map(|h| h.trim().to_ascii_lowercase());
        let ctx = PushReleaseContext {
            now,
            title,
            title_lower,
            download_url,
            download_url_redacted,
            info_url_redacted,
            guid,
            protocol: req.protocol,
            publish_date: req.publish_date,
            size_bytes: req.size_bytes,
            size_u64,
            seeders: req.seeders,
            leechers: req.leechers,
            age_hours,
            info_hash,
            hash_lower,
            flags,
            is_freeleech,
            parsed,
            parsed_quality,
            matched_indexer: scope.matched_indexer,
            idx_tags: scope.idx_tags,
            effective_indexer_id,
            effective_indexer_name,
            validated_client_id: scope.validated_client_id,
            auto_cfg,
            availability_delay_days,
            episode_title_required,
        };

        if scope.scoped_targets.is_empty() {
            return Ok(vec![ctx.rejected_stub(
                None,
                None,
                vec![unknown_target_rejection(
                    req.media_type_filter.as_deref(),
                    looks_like_tv,
                )],
            )]);
        }

        let ext_matched_ids = scope.catalog.ext_lookup.find_matches(&raw_rel);
        let mut candidate_item_ids: BTreeSet<i64> = if !ext_matched_ids.is_empty() {
            ext_matched_ids.iter().copied().collect()
        } else {
            scope.catalog.find_by_title(&ctx.parsed.title)
        };

        candidate_item_ids.retain(|item_id| {
            let Some(item) = scope.catalog.items_by_id.get(item_id) else {
                return false;
            };
            release_matches_item_constraints(
                item,
                &ctx.parsed,
                looks_like_tv,
                scope.catalog.ext_ids_by_item.get(item_id),
                &raw_rel,
                ext_matched_ids.contains(item_id),
            )
        });

        if candidate_item_ids.is_empty() {
            return Ok(vec![ctx.rejected_stub(
                None,
                None,
                vec![unknown_target_rejection(
                    req.media_type_filter.as_deref(),
                    looks_like_tv,
                )],
            )]);
        }

        let mut targets_by_item: HashMap<i64, Vec<version_targets::Model>> = HashMap::new();
        for t in scope.scoped_targets {
            if candidate_item_ids.contains(&t.media_item_id) {
                targets_by_item.entry(t.media_item_id).or_default().push(t);
            }
        }

        let mut matched_monitored: Vec<(&media_items::Model, version_targets::Model)> = Vec::new();
        let mut first_unmonitored: Option<(VersionTargetId, Option<MediaType>)> = None;
        for item_id in &candidate_item_ids {
            let Some(item) = scope.catalog.items_by_id.get(item_id) else {
                continue;
            };
            let Some(item_targets) = targets_by_item.remove(item_id) else {
                continue;
            };
            let mt = item.media_type.parse::<MediaType>().ok();
            for target in item_targets {
                if target.monitored {
                    matched_monitored.push((item, target));
                } else if first_unmonitored.is_none() {
                    first_unmonitored = Some((VersionTargetId::new(target.id), mt));
                }
            }
        }

        if matched_monitored.is_empty() {
            let (tid, mt) = first_unmonitored.unwrap_or((VersionTargetId::new(0), None));
            let tid_opt = (tid.as_i64() > 0).then_some(tid);
            return Ok(vec![ctx.rejected_stub(
                tid_opt,
                mt,
                vec!["Not monitored".to_string()],
            )]);
        }

        let eval_state = self
            .load_push_eval_state(
                &matched_monitored,
                ctx.auto_cfg.broadcast_pre_air_guard_enabled,
            )
            .await?;
        let mut seadex_by_item: HashMap<
            i64,
            Option<marquee_integrations::quality_sync::SeaDexEntry>,
        > = HashMap::new();

        let mut outcomes = Vec::with_capacity(matched_monitored.len());
        for (item, target) in &matched_monitored {
            outcomes.push(
                self.evaluate_and_grab_push_target(
                    item,
                    target,
                    &ctx,
                    &eval_state,
                    &mut seadex_by_item,
                )
                .await?,
            );
        }

        Ok(outcomes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_arr_indexer_flags_maps_bitmask_bits() {
        let (flags, is_fl) = decode_arr_indexer_flags(Some(1 | 32 | 64));
        assert!(is_fl);
        assert_eq!(flags, vec!["freeleech", "internal", "scene"]);

        let (flags2, is_fl2) = decode_arr_indexer_flags(Some(512));
        assert!(!is_fl2);
        assert_eq!(flags2, vec!["nuked"]);

        let (empty, is_fl3) = decode_arr_indexer_flags(None);
        assert!(!is_fl3);
        assert!(empty.is_empty());
    }

    #[test]
    fn validate_optional_info_url_blocks_metadata_and_redacts_secrets() {
        assert!(
            validate_optional_info_url(Some("http://169.254.169.254/latest/meta-data")).is_err()
        );
        assert!(validate_optional_info_url(Some("file:///etc/passwd")).is_err());
        let ok = validate_optional_info_url(Some(
            "https://tracker.example/details?id=42&passkey=supersecret",
        ))
        .unwrap()
        .unwrap();
        assert!(!ok.contains("supersecret"));
    }
}

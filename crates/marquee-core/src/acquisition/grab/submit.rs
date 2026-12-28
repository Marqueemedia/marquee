//! Release payload resolution and download-client submission helpers for grabs.
//!
//! Owns `ResolvedGrabPayload`, `resolve_grab_payload`, `submit_resolved_payload_to_client`,
//! `sanitize_info_hash`, `normalize_external_id`, and `load_client_tag_names`. Does *not* own
//! DB claim creation (`grab::mod`) or post-submit state finalization (`grab::finalize`).
//! Invariants: runs all HTTP payload prefetching and client RPCs outside DB write transactions;
//! classifies permanent URL/SSRF errors via `marquee_integrations::downloads`.

use marquee_db::entities::{download_client_tags, download_clients, tags};
use marquee_domain::{DownloadClientType, DownloadProtocol};
use marquee_integrations::downloads::{
    AddDownloadRequest, ResolvedNzbPayload, ResolvedTorrentPayload, extract_magnet_infohash,
    extract_torrent_infohash, is_ambiguous_download_add_error, is_permanent_download_url_error,
    resolve_nzb_payload_with_proxy, resolve_torrent_payload_with_proxy,
};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};

use crate::error::CoreError;

use super::super::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use super::validation::validate_usenet_dns_target;

pub(super) fn sanitize_info_hash(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 255
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        Some(trimmed.to_string())
    }
}

pub(in crate::acquisition) fn normalize_external_id(
    raw: Option<String>,
    protocol: DownloadProtocol,
) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty() {
        return None;
    }
    if protocol == DownloadProtocol::Torrent && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        Some(trimmed)
    }
}

pub(super) async fn load_client_tag_names(
    conn: &DatabaseConnection,
    client_id: i64,
) -> Result<Vec<String>, CoreError> {
    let client_tag_ids: Vec<i64> = download_client_tags::Entity::find()
        .filter(download_client_tags::Column::DownloadClientId.eq(client_id))
        .all(conn)
        .await?
        .into_iter()
        .map(|r| r.tag_id)
        .collect();
    let mut names = Vec::new();
    for chunk in client_tag_ids.chunks(SQL_IN_CHUNK_SIZE) {
        for t in tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.iter().copied()))
            .order_by_asc(tags::Column::Name)
            .all(conn)
            .await?
        {
            names.push(t.name);
        }
    }
    names.sort();
    Ok(names)
}

pub(super) fn category_for_media_type(client_row: &download_clients::Model, media_type: &str) -> String {
    match media_type {
        "movie" => client_row.category_movies.clone(),
        "anime" => client_row.category_anime.clone(),
        _ => client_row.category_tv.clone(),
    }
}

pub(super) enum SubmitClientError {
    Deterministic(CoreError),
    Ambiguous(CoreError),
}

pub(super) struct ResolvedGrabPayload {
    pub(super) final_url: String,
    pub(super) torrent_bytes: Option<Vec<u8>>,
    pub(super) nzb_bytes: Option<Vec<u8>>,
    pub(super) extracted_hash: Option<String>,
}

impl AcquisitionService {
    /// Prefetches a `.torrent` or `.nzb` payload once so failover across multiple download clients
    /// never re-hits single-use tracker URLs or amplifies indexer 5xx errors.
    pub(super) async fn resolve_grab_payload(
        &self,
        download_url: &str,
        protocol: DownloadProtocol,
        allow_insecure_tls: bool,
        indexer_proxy_url: Option<&str>,
    ) -> Result<ResolvedGrabPayload, CoreError> {
        if protocol == DownloadProtocol::Torrent {
            match resolve_torrent_payload_with_proxy(
                &self.http_factory,
                download_url,
                allow_insecure_tls,
                indexer_proxy_url,
            )
            .await
            {
                Ok(ResolvedTorrentPayload::TorrentBytes(bytes)) => {
                    let h = extract_torrent_infohash(&bytes);
                    Ok(ResolvedGrabPayload {
                        final_url: download_url.to_string(),
                        torrent_bytes: Some(bytes),
                        nzb_bytes: None,
                        extracted_hash: h,
                    })
                }
                Ok(ResolvedTorrentPayload::Url(url)) => {
                    let h = extract_magnet_infohash(&url);
                    Ok(ResolvedGrabPayload {
                        final_url: url,
                        torrent_bytes: None,
                        nzb_bytes: None,
                        extracted_hash: h,
                    })
                }
                Err(err) => {
                    let safe_err = redact_secrets_in_text(&err.to_string());
                    if is_permanent_download_url_error(&safe_err) {
                        return Err(CoreError::validation(
                            format!("Blocked download URL: {safe_err}"),
                            Some("download_url"),
                        ));
                    }
                    Err(CoreError::External(format!(
                        "Transient failure resolving torrent payload: {safe_err}"
                    )))
                }
            }
        } else {
            if indexer_proxy_url.is_none() {
                validate_usenet_dns_target(download_url).await?;
            }
            match resolve_nzb_payload_with_proxy(
                &self.http_factory,
                download_url,
                allow_insecure_tls,
                indexer_proxy_url,
            )
            .await
            {
                Ok(ResolvedNzbPayload::NzbBytes(bytes)) => Ok(ResolvedGrabPayload {
                    final_url: download_url.to_string(),
                    torrent_bytes: None,
                    nzb_bytes: Some(bytes),
                    extracted_hash: None,
                }),
                Ok(ResolvedNzbPayload::Url(url)) => Ok(ResolvedGrabPayload {
                    final_url: url,
                    torrent_bytes: None,
                    nzb_bytes: None,
                    extracted_hash: None,
                }),
                Err(err) => {
                    let safe_err = redact_secrets_in_text(&err.to_string());
                    if is_permanent_download_url_error(&safe_err) {
                        return Err(CoreError::validation(
                            format!("Blocked download URL: {safe_err}"),
                            Some("download_url"),
                        ));
                    }
                    Err(CoreError::External(format!(
                        "Transient failure resolving NZB payload: {safe_err}"
                    )))
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn submit_resolved_payload_to_client(
        &self,
        client_row: &download_clients::Model,
        payload: &ResolvedGrabPayload,
        release_title: &str,
        category: &str,
        client_tags: &[String],
        protocol: DownloadProtocol,
        info_hash_hint: Option<&str>,
        seed_ratio_limit: Option<f64>,
        seed_time_limit_mins: Option<i32>,
        published_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Option<String>, SubmitClientError> {
        // Refuse unprefetched HTTP URLs on Blackhole adapters so `blackhole::add_download`
        // never performs a second unproxied fetch bypassing `indexer.use_proxy = true`.
        match client_row.client_type.parse::<DownloadClientType>().ok() {
            Some(DownloadClientType::TorrentBlackhole)
                if payload.torrent_bytes.is_none()
                    && !payload
                        .final_url
                        .trim_start()
                        .to_ascii_lowercase()
                        .starts_with("magnet:") =>
            {
                return Err(SubmitClientError::Deterministic(CoreError::External(
                    format!(
                        "Download client '{}' requires prefetched torrent bytes or a magnet link (refusing unproxied URL fetch)",
                        client_row.name
                    ),
                )));
            }
            Some(DownloadClientType::UsenetBlackhole) if payload.nzb_bytes.is_none() => {
                return Err(SubmitClientError::Deterministic(CoreError::External(
                    format!(
                        "Download client '{}' requires prefetched NZB bytes (refusing unproxied URL fetch)",
                        client_row.name
                    ),
                )));
            }
            _ => {}
        }

        let client = self
            .build_client_adapter(client_row)
            .map_err(SubmitClientError::Deterministic)?;

        let mut options: marquee_domain::DownloadClientOptions =
            serde_json::from_str(&client_row.options_json).unwrap_or_default();
        options.normalize();
        let is_recent = published_at.map(|pub_dt| {
            (chrono::Utc::now() - pub_dt).num_days() < i64::from(options.effective_recent_age_days())
        });
        let add_res = client
            .add(&AddDownloadRequest {
                download_url: payload.final_url.clone(),
                torrent_bytes: payload.torrent_bytes.clone(),
                nzb_bytes: payload.nzb_bytes.clone(),
                title: release_title.to_string(),
                category: category.to_string(),
                tags: client_tags.to_vec(),
                paused: client_row.add_paused,
                seed_ratio_limit,
                seed_time_limit_mins,
                options,
                is_recent,
            })
            .await
            .map_err(|e| {
                let core_err = CoreError::External(format!(
                    "Download client '{}' rejected grab: {}",
                    client_row.name,
                    redact_secrets_in_text(&e.to_string())
                ));
                if is_ambiguous_download_add_error(&e) {
                    SubmitClientError::Ambiguous(core_err)
                } else {
                    SubmitClientError::Deterministic(core_err)
                }
            })?;

        let raw_ext_id = add_res
            .external_id
            .or_else(|| payload.extracted_hash.clone())
            .or_else(|| info_hash_hint.map(str::to_string))
            .or_else(|| extract_magnet_infohash(&payload.final_url));

        Ok(normalize_external_id(raw_ext_id, protocol))
    }
}

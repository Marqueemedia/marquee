//! Pure SeaORM entity-to-view DTO mappers for acquisition services.
//!
//! Owns `model_to_client_view`, `model_to_mapping_view`, `model_to_indexer_view`,
//! `model_to_blocklist_view`, and `model_to_history_view`. Does *not* perform DB queries or
//! input validation (`validation::mod`, `validation::urls`, `validation::paths`).
//! Invariant: always masks `base_url` and `additional_params` on `IndexerView` and never exposes secrets.

use chrono::Utc;
use marquee_db::entities::{
    activity_history, download_blocklist, download_clients, indexers, remote_path_mappings,
};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, BlocklistId, DownloadClientId, DownloadClientType,
    DownloadProtocol, EpisodeId, FreeleechMode, IndexerId, IndexerProtocol, MediaItemId,
    RemotePathMappingId, TagId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::client_protocol;
use marquee_integrations::http::{
    redact_additional_params, redact_secrets_in_text, redact_urls_in_text,
};
use serde_json::Value;

use super::super::types::{
    ActivityHistoryView, BlocklistEntryView, DownloadClientView, IndexerView,
    RemotePathMappingView,
};
use super::urls::redact_display_url;

pub(crate) fn model_to_client_view(
    r: download_clients::Model,
    tag_ids: Vec<TagId>,
) -> DownloadClientView {
    let client_type = r
        .client_type
        .parse::<DownloadClientType>()
        .unwrap_or(DownloadClientType::Qbittorrent);
    let protocol = r
        .protocol
        .parse::<DownloadProtocol>()
        .unwrap_or_else(|_| client_protocol(client_type));
    DownloadClientView {
        id: DownloadClientId::new(r.id),
        name: r.name,
        client_type,
        protocol,
        base_url: r.base_url,
        username: r.username,
        has_secret: r.secret_enc.is_some(),
        category_movies: r.category_movies,
        category_tv: r.category_tv,
        category_anime: r.category_anime,
        priority: r.priority,
        enabled: r.enabled,
        remove_completed: r.remove_completed,
        remove_failed: r.remove_failed,
        add_paused: r.add_paused,
        ignore_tls_errors: r.ignore_tls_errors,
        seed_relocate_path: r.seed_relocate_path,
        options: serde_json::from_str(&r.options_json).unwrap_or_default(),
        tag_ids,
        source: "manual".to_string(),
        last_error: r.last_error,
        last_checked_at: r.last_checked_at.map(|dt| dt.with_timezone(&Utc)),
        created_at: r.created_at.with_timezone(&Utc),
        updated_at: r.updated_at.with_timezone(&Utc),
    }
}

pub(crate) fn model_to_mapping_view(r: remote_path_mappings::Model) -> RemotePathMappingView {
    RemotePathMappingView {
        id: RemotePathMappingId::new(r.id),
        host: r.host,
        remote_path: r.remote_path,
        local_path: r.local_path,
        created_at: r.created_at.with_timezone(&Utc),
        updated_at: r.updated_at.with_timezone(&Utc),
    }
}

pub(crate) fn model_to_indexer_view(
    r: indexers::Model,
    decrypted_base_url: String,
    decrypted_additional_params: Option<String>,
    tag_ids: Vec<TagId>,
) -> IndexerView {
    let protocol = r
        .protocol
        .parse::<IndexerProtocol>()
        .unwrap_or(IndexerProtocol::Torznab);
    let freeleech_mode = r
        .freeleech_mode
        .parse::<FreeleechMode>()
        .unwrap_or(FreeleechMode::None);
    let categories: Vec<i32> = serde_json::from_str(&r.categories_json).unwrap_or_default();
    IndexerView {
        id: IndexerId::new(r.id),
        name: r.name,
        protocol,
        base_url: redact_display_url(&decrypted_base_url),
        has_api_key: r.api_key_enc.is_some(),
        categories,
        enabled: r.enabled,
        enable_rss: r.enable_rss,
        enable_interactive_search: r.enable_interactive_search,
        enable_automatic_search: r.enable_automatic_search,
        priority: r.priority,
        rate_limit_per_min: r.rate_limit_per_min,
        minimum_seeders: r.minimum_seeders,
        use_proxy: r.use_proxy,
        download_client_id: r.download_client_id.map(DownloadClientId::new),
        api_path: r.api_path,
        additional_params: decrypted_additional_params
            .as_deref()
            .map(redact_additional_params),
        retention_days: r.retention_days,
        allow_insecure_tls: r.allow_insecure_tls,
        total_queries: r.total_queries,
        total_failures: r.total_failures,
        consecutive_failures: r.consecutive_failures,
        avg_response_ms: r.avg_response_ms,
        last_error: r.last_error,
        backoff_until: r.backoff_until.map(|dt| dt.with_timezone(&Utc)),
        last_checked_at: r.last_checked_at.map(|dt| dt.with_timezone(&Utc)),
        seed_ratio_limit: r.seed_ratio_limit,
        seed_time_limit_mins: r.seed_time_limit_mins,
        season_pack_seed_time_mins: r.season_pack_seed_time_mins,
        freeleech_mode,
        skip_stalled_strikes: r.skip_stalled_strikes,
        tag_ids,
        last_rss_guid: r
            .last_rss_guid
            .map(|g| redact_urls_in_text(&redact_secrets_in_text(&g))),
        last_rss_pub_date: r.last_rss_pub_date.map(|dt| dt.with_timezone(&Utc)),
        source: "manual".to_string(),
        created_at: r.created_at.with_timezone(&Utc),
        updated_at: r.updated_at.with_timezone(&Utc),
    }
}

pub(crate) fn model_to_blocklist_view(r: download_blocklist::Model) -> BlocklistEntryView {
    let protocol = r
        .protocol
        .parse::<DownloadProtocol>()
        .unwrap_or(DownloadProtocol::Torrent);
    BlocklistEntryView {
        id: BlocklistId::new(r.id),
        media_item_id: r.media_item_id.map(MediaItemId::new),
        episode_ids: Vec::new(),
        indexer_name: r.indexer_name,
        protocol,
        release_title: r.release_title,
        download_id: r.download_id,
        reason: r.reason,
        created_at: r.created_at.with_timezone(&Utc),
    }
}

pub(crate) fn model_to_history_view(r: activity_history::Model) -> ActivityHistoryView {
    let event_type = r
        .event_type
        .parse::<ActivityEventType>()
        .unwrap_or(ActivityEventType::Grabbed);
    let protocol = r
        .protocol
        .as_deref()
        .and_then(|s| s.parse::<DownloadProtocol>().ok());
    let details = serde_json::from_str(&r.details_json).unwrap_or(Value::Null);
    ActivityHistoryView {
        id: ActivityHistoryId::new(r.id),
        event_type,
        media_item_id: r.media_item_id.map(MediaItemId::new),
        version_target_id: r.version_target_id.map(VersionTargetId::new),
        episode_id: r.episode_id.map(EpisodeId::new),
        episode_ids: r.episode_id.into_iter().map(EpisodeId::new).collect(),
        tracked_download_id: r.tracked_download_id.map(TrackedDownloadId::new),
        source_title: r.source_title,
        quality: r.quality,
        custom_format_score: r.custom_format_score,
        protocol,
        indexer_name: r.indexer_name,
        download_client_name: r.download_client_name,
        details,
        created_at: r.created_at.with_timezone(&Utc),
    }
}

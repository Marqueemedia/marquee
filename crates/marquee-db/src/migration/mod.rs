pub use sea_orm_migration::prelude::*;

mod m20260101_000001_v2_initial;
mod m20261215_000002_library_routing;
mod m20261216_000003_scan_profile_best_match;
mod m20261217_000004_schema_hardening;
mod m20261218_000005_wave2_stability;
mod m20261219_000006_wave3_parity;
mod m20261220_000007_wave4_sqlite_check_parity;
mod m20261221_000008_people_and_credits;
mod m20261222_000009_scan_label_mode;
mod m20261223_000010_target_preferred_language;
mod m20261224_000011_media_ratings;
mod m20261225_000012_api_key_expiration;
mod m20261226_000013_scan_custom_label;
mod m20261227_000014_requests_and_watchlist;
mod m20261228_000015_user_invites;
mod m20261229_000016_import_lists_and_mdblist;
mod m20261230_000017_library_default;
mod m20261231_000018_iam_and_identity_hardening;
mod m20270101_000019_sidecar_boundaries;
mod m20270101_000020_media_server_silo;
mod m20270101_000021_trakt_support;
mod m20270101_000022_notification_apprise_and_script;
mod m20270101_000023_notification_email_and_request_events;
mod m20270101_000024_import_lists_expansion;
mod m20270101_000025_import_lists_oauth_providers;
mod m20270101_000026_multi_user_import_lists;
mod m20270101_000027_sonarr_radarr_parity_phase0;
mod m20270101_000028_sonarr_radarr_parity_track_a;
mod m20270101_000029_media_artwork_cache;
mod m20270101_000030_indexers_base_url_text;
mod m20270101_000031_media_artwork_evicted_state;
mod m20270102_000032_pipeline_and_metadata_parity;
mod m20270102_000033_library_daily_quality_profile;
mod m20270103_000034_tracked_downloads_dead_tracker;
mod m20270104_000035_media_issues_and_notifications;
mod m20270105_000036_retention_and_watch_state;
mod m20270106_000037_request_status_archived;
mod m20270107_000038_subtitles;
mod m20270108_000039_subtitle_skip_hardcoded;
mod m20270109_000040_mobile_device_sessions;
mod m20270110_000041_mobile_push_and_inbox;
mod m20270111_000042_activity_monitors;
mod m20270112_000043_subtitle_provider_sub_id_text;
mod m20270113_000044_quality_profile_default_label;
mod sqlite_rebuild;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20260101_000001_v2_initial::Migration),
            Box::new(m20261215_000002_library_routing::Migration),
            Box::new(m20261216_000003_scan_profile_best_match::Migration),
            Box::new(m20261217_000004_schema_hardening::Migration),
            Box::new(m20261218_000005_wave2_stability::Migration),
            Box::new(m20261219_000006_wave3_parity::Migration),
            Box::new(m20261220_000007_wave4_sqlite_check_parity::Migration),
            Box::new(m20261221_000008_people_and_credits::Migration),
            Box::new(m20261222_000009_scan_label_mode::Migration),
            Box::new(m20261223_000010_target_preferred_language::Migration),
            Box::new(m20261224_000011_media_ratings::Migration),
            Box::new(m20261225_000012_api_key_expiration::Migration),
            Box::new(m20261226_000013_scan_custom_label::Migration),
            Box::new(m20261227_000014_requests_and_watchlist::Migration),
            Box::new(m20261228_000015_user_invites::Migration),
            Box::new(m20261229_000016_import_lists_and_mdblist::Migration),
            Box::new(m20261230_000017_library_default::Migration),
            Box::new(m20261231_000018_iam_and_identity_hardening::Migration),
            Box::new(m20270101_000019_sidecar_boundaries::Migration),
            Box::new(m20270101_000020_media_server_silo::Migration),
            Box::new(m20270101_000021_trakt_support::Migration),
            Box::new(m20270101_000022_notification_apprise_and_script::Migration),
            Box::new(m20270101_000023_notification_email_and_request_events::Migration),
            Box::new(m20270101_000024_import_lists_expansion::Migration),
            Box::new(m20270101_000025_import_lists_oauth_providers::Migration),
            Box::new(m20270101_000026_multi_user_import_lists::Migration),
            Box::new(m20270101_000027_sonarr_radarr_parity_phase0::Migration),
            Box::new(m20270101_000028_sonarr_radarr_parity_track_a::Migration),
            Box::new(m20270101_000029_media_artwork_cache::Migration),
            Box::new(m20270101_000030_indexers_base_url_text::Migration),
            Box::new(m20270101_000031_media_artwork_evicted_state::Migration),
            Box::new(m20270102_000032_pipeline_and_metadata_parity::Migration),
            Box::new(m20270102_000033_library_daily_quality_profile::Migration),
            Box::new(m20270103_000034_tracked_downloads_dead_tracker::Migration),
            Box::new(m20270104_000035_media_issues_and_notifications::Migration),
            Box::new(m20270105_000036_retention_and_watch_state::Migration),
            Box::new(m20270106_000037_request_status_archived::Migration),
            Box::new(m20270107_000038_subtitles::Migration),
            Box::new(m20270108_000039_subtitle_skip_hardcoded::Migration),
            Box::new(m20270109_000040_mobile_device_sessions::Migration),
            Box::new(m20270110_000041_mobile_push_and_inbox::Migration),
            Box::new(m20270111_000042_activity_monitors::Migration),
            Box::new(m20270112_000043_subtitle_provider_sub_id_text::Migration),
            Box::new(m20270113_000044_quality_profile_default_label::Migration),
        ]
    }
}

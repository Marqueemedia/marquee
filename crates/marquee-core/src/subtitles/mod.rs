//! Native Subtitles sidecar (`subtitles/`): inventory, lifecycle hooks, atomic sidecar writes,
//! and deterministic unflagged forced-track extraction.
//!
//! Does *not* own Core media import/scan/organize pipelines (`importer`, `scanner`, `targets`),
//! raw `ffprobe`/`ffmpeg` execution (`marquee-integrations::mediainfo`), or Wave S2/S3 provider
//! adapters and timing alignment.
//! Invariants: strictly 1-way sidecar (plugs into Core via `FileLifecycleHook`); zero blocking
//! `std::fs` inside `async fn`; every provider secret uses AAD `subtitle_provider:{id}`.

mod inventory;
#[cfg(test)]
mod tests;

pub use self::inventory::{
    DiscoveredSidecarSubtitle, ParsedSidecarTags, SubtitleFileLifecycleHook,
    discover_sidecar_subtitles_for_video, extract_unflagged_forced_subtitles_for_file,
    parse_sidecar_subtitle_tags, rewrite_sidecar_rel_path_for_move, sync_media_file_subtitles_tx,
    write_subtitle_atomic,
};

/// Canonical ChaCha20-Poly1305 AAD binding for `subtitle_providers.secret_enc`.
pub fn aad_subtitle_provider(provider_id: i64) -> Vec<u8> {
    format!("subtitle_provider:{provider_id}").into_bytes()
}

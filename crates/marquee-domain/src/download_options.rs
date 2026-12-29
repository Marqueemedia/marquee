//! Typed per-client advanced options persisted as JSON on `download_clients.options_json`.
//!
//! Owns `DownloadClientOptions` and its normalization helper for qBittorrent, SABnzbd, NZBGet,
//! and post-import category routing. Does *not* own wire protocol serialization
//! (`marquee-integrations::downloads`) or database persistence (`marquee-core::acquisition`).
//! Invariant: all fields deserialize with `#[serde(default)]` so legacy `{}` rows load cleanly.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{QbitContentLayout, UsenetPriority};

const MAX_QBIT_TAGS: usize = 20;
const MAX_OPTION_STR_LEN: usize = 64;
const MIN_RECENT_AGE_DAYS: i32 = 1;
const MAX_RECENT_AGE_DAYS: i32 = 3_650;

/// Per-client advanced behavior options shared between `marquee-core`, `marquee-integrations`,
/// and the REST/UI contracts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(default)]
pub struct DownloadClientOptions {
    /// Category to apply after a completed torrent import when supported (e.g. qBittorrent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_import_category: Option<String>,
    /// Download torrent pieces sequentially (qBittorrent `sequentialDownload`).
    pub qbit_sequential_download: bool,
    /// Prioritize first and last pieces (qBittorrent `firstLastPiecePrio`).
    pub qbit_first_last_piece_prio: bool,
    /// Bypass qBittorrent queue limits via `setForceStart` when not added paused.
    pub qbit_force_start: bool,
    /// Content layout override sent to qBittorrent `contentLayout`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qbit_content_layout: Option<QbitContentLayout>,
    /// Additional static tags merged onto every torrent added to qBittorrent.
    pub qbit_tags: Vec<String>,
    /// Priority applied to Usenet releases younger than `usenet_recent_age_days`.
    pub usenet_recent_priority: UsenetPriority,
    /// Priority applied to Usenet releases older than `usenet_recent_age_days`.
    pub usenet_older_priority: UsenetPriority,
    /// Age threshold in days separating recent vs. older Usenet releases (effective default: 14).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usenet_recent_age_days: Option<i32>,
}

impl DownloadClientOptions {
    /// Trim, sanitize control characters, deduplicate tags, and clamp numeric bounds.
    pub fn normalize(&mut self) {
        self.post_import_category = clean_option_str(self.post_import_category.take());

        let mut seen = BTreeSet::new();
        let mut clean_tags = Vec::new();
        for tag in std::mem::take(&mut self.qbit_tags) {
            let cleaned: String = tag
                .trim()
                .chars()
                .filter(|c| !c.is_control() && *c != ',')
                .take(MAX_OPTION_STR_LEN)
                .collect();
            let trimmed = cleaned.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen.insert(trimmed.to_ascii_lowercase()) {
                clean_tags.push(trimmed.to_string());
                if clean_tags.len() >= MAX_QBIT_TAGS {
                    break;
                }
            }
        }
        self.qbit_tags = clean_tags;

        self.usenet_recent_age_days = self
            .usenet_recent_age_days
            .map(|d| d.clamp(MIN_RECENT_AGE_DAYS, MAX_RECENT_AGE_DAYS));
    }

    /// Validate user-supplied advanced options before persisting, returning clear field errors
    /// instead of silently clamping out-of-range values or accepting malformed category paths.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(ref cat) = self.post_import_category {
            let trimmed = cat.trim();
            if !trimmed.is_empty() {
                if trimmed.chars().count() > MAX_OPTION_STR_LEN {
                    return Err(format!(
                        "post_import_category cannot exceed {MAX_OPTION_STR_LEN} characters"
                    ));
                }
                if trimmed.chars().any(char::is_control) {
                    return Err("post_import_category cannot contain control characters".to_string());
                }
                if trimmed.contains('\\')
                    || trimmed.starts_with('/')
                    || trimmed.ends_with('/')
                    || trimmed.contains("//")
                    || trimmed.split('/').any(|seg| seg == "..")
                {
                    return Err(
                        "post_import_category cannot contain backslashes, '..' segments, or leading/trailing/double slashes"
                            .to_string(),
                    );
                }
            }
        }
        if self.qbit_tags.len() > MAX_QBIT_TAGS {
            return Err(format!("qbit_tags cannot exceed {MAX_QBIT_TAGS} entries"));
        }
        if let Some(days) = self.usenet_recent_age_days
            && !(MIN_RECENT_AGE_DAYS..=MAX_RECENT_AGE_DAYS).contains(&days)
        {
            return Err(format!(
                "usenet_recent_age_days must be between {MIN_RECENT_AGE_DAYS} and {MAX_RECENT_AGE_DAYS}"
            ));
        }
        Ok(())
    }

    /// Effective age threshold in days used to classify a release as "recent" for Usenet priority.
    #[must_use]
    pub fn effective_recent_age_days(&self) -> i32 {
        self.usenet_recent_age_days
            .unwrap_or(14)
            .clamp(MIN_RECENT_AGE_DAYS, MAX_RECENT_AGE_DAYS)
    }
}

fn clean_option_str(raw: Option<String>) -> Option<String> {
    let s = raw?;
    let cleaned: String = s
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_OPTION_STR_LEN)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_trims_dedups_and_clamps() {
        let mut opts = DownloadClientOptions {
            post_import_category: Some("  seeded\n\t ".to_string()),
            qbit_tags: vec![
                "marquee".to_string(),
                "MARQUEE".to_string(),
                "bad,tag".to_string(),
                "  ".to_string(),
            ],
            usenet_recent_age_days: Some(9_999),
            ..Default::default()
        };
        opts.normalize();
        assert_eq!(opts.post_import_category.as_deref(), Some("seeded"));
        assert_eq!(opts.qbit_tags, vec!["marquee", "badtag"]);
        assert_eq!(opts.usenet_recent_age_days, Some(MAX_RECENT_AGE_DAYS));
        assert_eq!(opts.effective_recent_age_days(), MAX_RECENT_AGE_DAYS);
    }

    #[test]
    fn empty_json_deserializes_with_defaults() {
        let parsed: DownloadClientOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, DownloadClientOptions::default());
        assert_eq!(parsed.effective_recent_age_days(), 14);
    }
}

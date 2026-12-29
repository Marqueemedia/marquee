//! Acquisition input validation, error classification, Prowlarr provenance, and submodule exports.
//!
//! Owns `SQL_IN_CHUNK_SIZE`, `classify_indexer_error`, scalar/category/secret/tag validators, and
//! Prowlarr tag/origin helpers, re-exporting `urls`, `paths`, and `views`.
//! Does *not* own HTTP adapters (`marquee-integrations`) or DB CRUD transactions (`acquisition::indexers`).
//! Invariants: rejects control bytes and oversized secrets/categories; `is_prowlarr_indexer`
//! verifies the exact `{prowlarr_base}/{digits}/api` proxy form instead of a naive URL prefix.

mod paths;
mod urls;
mod views;

use std::collections::BTreeSet;

use marquee_db::entities::tags;
use marquee_domain::TagId;
use marquee_integrations::indexers::{IndexerError, is_prowlarr_proxy_url};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};

use crate::error::CoreError;

use super::types::IndexerView;

pub(crate) use self::paths::*;
pub(crate) use self::urls::*;
pub(crate) use self::views::*;

pub(crate) const SQL_IN_CHUNK_SIZE: usize = 500;
pub(crate) const MAX_INDEXER_CATEGORIES: usize = 500;
pub(crate) const MAX_PROWLARR_API_KEY_BYTES: usize = 512;
pub(crate) const MAX_GENERAL_API_SECRET_BYTES: usize = 4096;

pub(crate) fn classify_indexer_error(err: &anyhow::Error) -> (Option<u64>, bool) {
    if let Some(ie) = err.downcast_ref::<IndexerError>() {
        match ie {
            IndexerError::LocalRateLimited(_) => return (None, true),
            IndexerError::RateLimited { retry_after_secs } => {
                return (Some(retry_after_secs.unwrap_or(60)), false);
            }
            IndexerError::ApiError {
                code: 429 | 500 | 501,
                ..
            } => {
                return (Some(60), false);
            }
            _ => {}
        }
    }
    (None, false)
}

pub(crate) fn validate_required_name(
    raw: &str,
    max_len: usize,
    field: &str,
) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    let char_count = trimmed.chars().count();
    if char_count == 0 || char_count > max_len {
        return Err(CoreError::validation(
            format!("{field} must be between 1 and {max_len} characters"),
            Some(field),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must not contain control characters"),
            Some(field),
        ));
    }
    Ok(trimmed.to_string())
}

/// Validates an optional API key/secret against control characters and byte length limits
/// (matching backup restore validation bounds).
pub(crate) fn validate_optional_api_secret(
    raw: Option<&str>,
    field: &str,
    max_bytes: usize,
) -> Result<Option<String>, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must not contain control characters"),
            Some(field),
        ));
    }
    if trimmed.len() > max_bytes {
        return Err(CoreError::validation(
            format!("{field} must not exceed {max_bytes} bytes"),
            Some(field),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

pub(crate) fn validate_indexer_categories(raw: &[i32]) -> Result<Vec<i32>, CoreError> {
    let mut set = BTreeSet::new();
    for &cat in raw {
        if cat <= 0 {
            return Err(CoreError::validation(
                "categories entries must be positive integers",
                Some("categories"),
            ));
        }
        set.insert(cat);
    }
    if set.len() > MAX_INDEXER_CATEGORIES {
        return Err(CoreError::validation(
            format!("categories must contain at most {MAX_INDEXER_CATEGORIES} entries"),
            Some("categories"),
        ));
    }
    Ok(set.into_iter().collect())
}

pub(crate) fn validate_seed_ratio_limit(raw: Option<f64>) -> Result<Option<f64>, CoreError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    if !val.is_finite() || !(0.0..=1_000.0).contains(&val) {
        return Err(CoreError::validation(
            "seed_ratio_limit must be a finite number between 0 and 1000",
            Some("seed_ratio_limit"),
        ));
    }
    Ok(Some(val))
}

#[cfg(test)]
pub(crate) fn normalize_seed_ratio_limit(raw: Option<f64>) -> Option<f64> {
    validate_seed_ratio_limit(raw).ok().flatten()
}

pub(crate) fn normalize_category(raw: Option<&str>, fallback: &str) -> String {
    let cleaned: String = raw
        .map(str::trim)
        .map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>())
        .unwrap_or_default();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

pub(crate) fn clean_opt(raw: Option<String>, max_len: usize) -> Option<String> {
    let s = raw?;
    let cleaned: String = s
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_len)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(crate) fn dedup_tag_ids(raw: &[TagId]) -> Vec<TagId> {
    let uniq: BTreeSet<i64> = raw.iter().map(|t| t.as_i64()).collect();
    uniq.into_iter().map(TagId::new).collect()
}

pub(crate) async fn ensure_tags_exist(
    tx: &sea_orm::DatabaseTransaction,
    tag_ids: &[TagId],
) -> Result<(), CoreError> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    let raw_ids: Vec<i64> = tag_ids.iter().map(|t| t.as_i64()).collect();
    let mut found = 0usize;
    for chunk in raw_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let count = tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.iter().copied()))
            .count(tx)
            .await?;
        found = found.saturating_add(count as usize);
    }
    if found != tag_ids.len() {
        return Err(CoreError::validation(
            "One or more tag_ids do not exist",
            Some("tag_ids"),
        ));
    }
    Ok(())
}

pub(crate) fn is_prowlarr_indexer(
    v: &IndexerView,
    synced_ids: &[i64],
    prowlarr_base_url: &str,
) -> bool {
    if synced_ids.contains(&v.id.as_i64()) {
        return true;
    }
    !prowlarr_base_url.trim().is_empty() && is_prowlarr_proxy_url(&v.base_url, prowlarr_base_url)
}

pub(crate) fn parse_prowlarr_tag_filter(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

pub(crate) fn matches_prowlarr_tag_filter(filter_tags: &[String], remote_labels: &[String]) -> bool {
    if filter_tags.is_empty() {
        return true;
    }
    remote_labels.iter().any(|label| {
        let lower = label.trim().to_ascii_lowercase();
        filter_tags.iter().any(|f| f == &lower)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_seed_ratio_limit_rejects_nan_infinity_and_negative() {
        assert_eq!(normalize_seed_ratio_limit(Some(1.5)), Some(1.5));
        assert_eq!(normalize_seed_ratio_limit(Some(0.0)), Some(0.0));
        assert_eq!(normalize_seed_ratio_limit(Some(-0.1)), None);
        assert_eq!(normalize_seed_ratio_limit(Some(1000.1)), None);
        assert_eq!(normalize_seed_ratio_limit(Some(f64::NAN)), None);
        assert_eq!(normalize_seed_ratio_limit(Some(f64::INFINITY)), None);
        assert_eq!(normalize_seed_ratio_limit(Some(f64::NEG_INFINITY)), None);
    }

    #[test]
    fn validate_required_name_counts_chars_and_rejects_control_chars() {
        let cjk = "映画".repeat(64);
        assert!(validate_required_name(&cjk, 128, "name").is_ok());
        assert!(validate_required_name(&format!("{cjk}一"), 128, "name").is_err());
        assert!(validate_required_name("bad\nname", 128, "name").is_err());
        assert!(validate_required_name("bad\0name", 128, "name").is_err());
        assert!(validate_required_name("   ", 128, "name").is_err());
    }

    #[test]
    fn validate_optional_api_secret_and_categories() {
        assert!(validate_optional_api_secret(Some("bad\r\nkey"), "api_key", 512).is_err());
        assert!(validate_optional_api_secret(Some(&"a".repeat(513)), "api_key", 512).is_err());
        assert_eq!(
            validate_optional_api_secret(Some("  ok_key  "), "api_key", 512).unwrap(),
            Some("ok_key".to_string())
        );
        assert_eq!(validate_optional_api_secret(Some("   "), "api_key", 512).unwrap(), None);

        assert!(validate_indexer_categories(&[0]).is_err());
        assert!(validate_indexer_categories(&[-1]).is_err());
        assert_eq!(
            validate_indexer_categories(&[5000, 2000, 5000]).unwrap(),
            vec![2000, 5000]
        );
    }

    #[test]
    fn prowlarr_tag_filter_parsing_and_matching() {
        let empty = parse_prowlarr_tag_filter(" ,  ");
        assert!(empty.is_empty());
        assert!(matches_prowlarr_tag_filter(&empty, &[]));

        let filters = parse_prowlarr_tag_filter("Marquee, anime ");
        assert_eq!(filters, vec!["marquee", "anime"]);
        assert!(matches_prowlarr_tag_filter(&filters, &["MARQUEE".to_string()]));
        assert!(matches_prowlarr_tag_filter(
            &filters,
            &["other".to_string(), "Anime".to_string()]
        ));
        assert!(!matches_prowlarr_tag_filter(&filters, &["sonarr".to_string()]));
        assert!(!matches_prowlarr_tag_filter(&filters, &[]));
    }
}

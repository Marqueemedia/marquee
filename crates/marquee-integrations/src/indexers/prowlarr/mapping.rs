//! Pure field-extraction, download-client URL building, category flattening, and tag helpers for Prowlarr.
//!
//! Owns `build_client_url`, `is_masked_secret`, `is_prowlarr_proxy_url`, `indexer_matches_tags`,
//! and internal mapping helpers. Does *not* perform HTTP calls (`prowlarr::mod`).
//! Invariants: rejects `..`, backslashes, whitespace, `?`, `#`, and control chars in `urlBase`
//! and blackhole paths, and validates all HTTP URLs via `validate_base_url` without credentials.

use std::net::Ipv6Addr;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use marquee_domain::DownloadClientType;

use crate::http::validate_base_url;

use super::types::{ProwlarrCapsCategoryRaw, ProwlarrFieldRaw};

pub(super) fn field_str(fields: &[ProwlarrFieldRaw], name: &str) -> Option<String> {
    fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(name))
        .and_then(|f| f.value.as_ref())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(super) fn field_i32(fields: &[ProwlarrFieldRaw], name: &str) -> Option<i32> {
    fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(name))
        .and_then(|f| f.value.as_ref())
        .and_then(|v| {
            v.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
        })
}

pub(super) fn field_bool(fields: &[ProwlarrFieldRaw], name: &str) -> Option<bool> {
    fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(name))
        .and_then(|f| f.value.as_ref())
        .and_then(|v| {
            v.as_bool()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<bool>().ok()))
        })
}

pub(super) fn map_prowlarr_download_client(implementation: &str) -> Option<DownloadClientType> {
    match implementation.trim().to_ascii_lowercase().as_str() {
        "qbittorrent" => Some(DownloadClientType::Qbittorrent),
        "transmission" => Some(DownloadClientType::Transmission),
        "deluge" => Some(DownloadClientType::Deluge),
        "rtorrent" | "rutorrent" | "rutorent" => Some(DownloadClientType::Rtorrent),
        "torrentblackhole" => Some(DownloadClientType::TorrentBlackhole),
        "sabnzbd" => Some(DownloadClientType::Sabnzbd),
        "nzbget" => Some(DownloadClientType::Nzbget),
        "usenetblackhole" => Some(DownloadClientType::UsenetBlackhole),
        _ => None,
    }
}

/// Detect placeholder masked secrets like `"********"` returned by Prowlarr APIs.
pub fn is_masked_secret(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty() && trimmed.chars().all(|c| c == '*')
}

/// Format a Prowlarr download-client field set into a Marquee `base_url` / blackhole watch folder.
pub fn build_client_url(
    client_type: DownloadClientType,
    fields_json: &[serde_json::Value],
) -> Result<String> {
    let raw_fields: Vec<ProwlarrFieldRaw> = fields_json
        .iter()
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect();
    build_client_url_internal(client_type, &raw_fields)
}

pub(super) fn build_client_url_internal(
    client_type: DownloadClientType,
    fields: &[ProwlarrFieldRaw],
) -> Result<String> {
    if matches!(
        client_type,
        DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole
    ) {
        let folder = match client_type {
            DownloadClientType::TorrentBlackhole => field_str(fields, "torrentFolder"),
            DownloadClientType::UsenetBlackhole => field_str(fields, "nzbFolder"),
            _ => None,
        }
        .or_else(|| field_str(fields, "watchFolder"))
        .context("Blackhole client missing folder path")?;
        if folder.chars().any(char::is_control)
            || folder.split(['/', '\\']).any(|seg| seg == "..")
        {
            bail!("Blackhole folder path contains disallowed control characters or '..'");
        }
        return Ok(folder);
    }

    let host = field_str(fields, "host").context("Download client missing host")?;
    let host_lower = host.to_ascii_lowercase();
    if host_lower.starts_with("http://") || host_lower.starts_with("https://") {
        return validate_http_url_no_creds(&host);
    }

    if host.contains('@')
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '?' | '#' | '\\'))
    {
        bail!("Download client host contains disallowed characters");
    }

    let use_ssl = field_bool(fields, "useSsl").unwrap_or(false);
    let scheme = if use_ssl { "https" } else { "http" };
    let default_port = match client_type {
        DownloadClientType::Qbittorrent
        | DownloadClientType::Sabnzbd
        | DownloadClientType::Rtorrent => 8080,
        DownloadClientType::Transmission => 9091,
        DownloadClientType::Deluge => 8112,
        DownloadClientType::Nzbget => 6789,
        DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole => 0,
    };
    let port = match field_i32(fields, "port") {
        Some(p) if (1..=65535).contains(&p) => p,
        Some(p) => bail!("Download client port {p} is out of valid range (1..=65535)"),
        None => default_port,
    };

    let url_base = field_str(fields, "urlBase").or_else(|| {
        (client_type == DownloadClientType::Rtorrent).then(|| "RPC2".to_string())
    });
    let suffix = if let Some(raw_base) = url_base.as_deref() {
        let trimmed = raw_base.trim().trim_matches('/');
        if trimmed.is_empty() {
            String::new()
        } else {
            if trimmed
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '\\'))
                || trimmed.split('/').any(|seg| seg == "..")
            {
                bail!("Download client urlBase contains disallowed path traversal or characters");
            }
            format!("/{trimmed}")
        }
    } else {
        String::new()
    };

    let authority = if let Ok(v6) = host.parse::<Ipv6Addr>() {
        format!("[{v6}]:{port}")
    } else if let Some(rest) = host.strip_prefix('[') {
        if let Some(inner) = rest.strip_suffix(']') {
            let v6 = inner
                .parse::<Ipv6Addr>()
                .context("Invalid bracketed IPv6 host")?;
            format!("[{v6}]:{port}")
        } else if let Some((inner, port_str)) = rest.split_once("]:") {
            let v6 = inner
                .parse::<Ipv6Addr>()
                .context("Invalid bracketed IPv6 host")?;
            let inline_port: u16 = port_str
                .parse()
                .ok()
                .filter(|&p| p >= 1)
                .context("Invalid port on bracketed IPv6 host")?;
            format!("[{v6}]:{inline_port}")
        } else {
            bail!("Invalid bracketed IPv6 download client host");
        }
    } else if let Some((h, port_str)) = host.split_once(':') {
        if h.is_empty() || port_str.contains(':') {
            bail!("Invalid host:port format on download client");
        }
        let inline_port: u16 = port_str
            .parse()
            .ok()
            .filter(|&p| p >= 1)
            .context("Invalid inline port on download client host")?;
        format!("{h}:{inline_port}")
    } else {
        format!("{host}:{port}")
    };

    let built = format!("{scheme}://{authority}{suffix}");
    validate_http_url_no_creds(&built)
}

pub(super) fn validate_http_url_no_creds(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        bail!("URL contains disallowed control characters");
    }
    let clean = validate_base_url(trimmed, trimmed)?;
    let parsed = url::Url::parse(&clean).context("Invalid URL")?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("URL must not contain embedded username or password credentials");
    }
    Ok(clean)
}

pub(super) fn flatten_caps_categories(
    cats: &[ProwlarrCapsCategoryRaw],
    depth: usize,
    out: &mut Vec<i32>,
) {
    if depth >= 8 {
        return;
    }
    for cat in cats {
        out.push(cat.id);
        if !cat.sub_categories.is_empty() {
            flatten_caps_categories(&cat.sub_categories, depth + 1, out);
        }
    }
}

/// Returns true if `indexer_url` matches Prowlarr's `{prowlarr_base}/{digits}/api` proxy form.
pub fn is_prowlarr_proxy_url(indexer_url: &str, prowlarr_base: &str) -> bool {
    let base = prowlarr_base.trim().trim_end_matches('/');
    if base.is_empty() {
        return false;
    }
    let url = indexer_url.trim().trim_end_matches('/');
    let Some(prefix_stripped) = url
        .get(..base.len())
        .filter(|head| head.eq_ignore_ascii_case(base))
        .map(|_| &url[base.len()..])
    else {
        return false;
    };
    let Some(rest) = prefix_stripped.strip_prefix('/') else {
        return false;
    };
    let Some((digits, tail)) = rest.split_once('/') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && tail.eq_ignore_ascii_case("api")
}

/// Tag routing check that ignores the `"prowlarr"` provenance tag so all indexers stay usable unless
/// explicit media-routing tags were configured. Untagged media does NOT match tag-restricted indexers.
pub fn indexer_matches_tags(item_tags: &[i64], indexer_tags: &[(i64, &str)]) -> bool {
    let routing: Vec<i64> = indexer_tags
        .iter()
        .filter(|(_, label)| !label.trim().eq_ignore_ascii_case("prowlarr"))
        .map(|(id, _)| *id)
        .collect();
    if routing.is_empty() {
        return true;
    }
    routing.iter().any(|id| item_tags.contains(id))
}

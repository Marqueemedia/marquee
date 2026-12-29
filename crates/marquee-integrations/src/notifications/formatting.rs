//! Shared notification message formatting, HMAC signing, header validation, and error redaction.
//!
//! Owns [`hmac_sha256_hex`], detail-field extraction, plain-text formatting, HTTP error
//! classification with longest-first secret scrubbing, and header/Basic-Auth validators.
//! Does *not* own provider transport logic (`notifications::mod`) or email HTML rendering (`email::templates`).
//! Invariant: explicit secrets are scrubbed longest-first before [`redact_secrets_in_text`].

use reqwest::header::HeaderValue;
use serde_json::Value;
use sha2::Sha256;

use crate::http::{read_limited_text, redact_secrets_in_text};
use crate::resilience::{ClassifiedHttpError, parse_rate_limit_retry_after};

/// RFC 2104 HMAC-SHA256 hex digest for signing outbound webhook payloads.
///
/// Uses RustCrypto's audited `hmac` crate (which zeroizes internal key state on drop).
pub fn hmac_sha256_hex(secret: &[u8], data: &[u8]) -> String {
    use hmac::{Hmac, KeyInit, Mac};

    type HmacSha256 = Hmac<Sha256>;
    // HMAC accepts keys of any length; `new_from_slice` is infallible for `Hmac<Sha256>`.
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC-SHA256 accepts any key length");
    mac.update(data);
    hex::encode(mac.finalize().into_bytes())
}

pub(crate) fn extract_detail_fields(details: Option<&Value>) -> Vec<(String, String)> {
    let Some(Value::Object(map)) = details else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, val) in map {
        if matches!(
            key.as_str(),
            "media_item_id" | "version_target_id" | "episode_id" | "source"
        ) {
            continue;
        }
        let formatted_val = match val {
            Value::Null => continue,
            Value::String(s) if s.trim().is_empty() => continue,
            Value::String(s) => s.trim().chars().take(200).collect::<String>(),
            Value::Bool(b) => if *b { "Yes" } else { "No" }.to_string(),
            Value::Number(n) => n.to_string(),
            other => other.to_string().chars().take(200).collect::<String>(),
        };
        let label = match key.as_str() {
            "release_title" => "Release".to_string(),
            "relative_path" | "destination_path" => "Path".to_string(),
            "transfer_method" => "Transfer".to_string(),
            "download_client" => "Client".to_string(),
            "renamed" => "Files Renamed".to_string(),
            other => other
                .split('_')
                .filter(|part| !part.is_empty())
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        };
        if label.trim().is_empty() || formatted_val.trim().is_empty() {
            continue;
        }
        out.push((label, formatted_val));
        if out.len() >= 10 {
            break;
        }
    }
    out
}

pub(in crate::notifications) fn format_plain_message(message: &str, details: Option<&Value>) -> String {
    let fields = extract_detail_fields(details);
    if fields.is_empty() {
        return message.to_string();
    }
    let mut out = String::from(message);
    out.push('\n');
    for (k, v) in fields {
        out.push_str(&format!("\n{k}: {v}"));
    }
    out
}

pub(in crate::notifications) fn validate_http_header_token<'a>(
    label: &str,
    value: &'a str,
) -> Result<&'a str, ClassifiedHttpError> {
    if value.chars().any(char::is_control) || HeaderValue::from_str(value).is_err() {
        return Err(ClassifiedHttpError::permanent(format!(
            "{label} contains invalid HTTP header characters"
        )));
    }
    Ok(value)
}

pub(in crate::notifications) fn validate_basic_auth_username(username: &str) -> Result<&str, ClassifiedHttpError> {
    if username.contains(':') || username.chars().any(char::is_control) {
        return Err(ClassifiedHttpError::permanent(
            "Basic Auth username must not contain ':' or control characters",
        ));
    }
    Ok(username)
}

/// Scrubs explicit secret values longest-first before applying generic secret/URL redaction.
pub(in crate::notifications) fn scrub_secrets_in_error_text(raw: &str, secrets: &[&str]) -> String {
    let mut ordered: Vec<&str> = secrets
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    ordered.sort_by_key(|s| std::cmp::Reverse(s.len()));
    ordered.dedup();

    let mut scrubbed = raw.to_string();
    for secret in ordered {
        scrubbed = scrubbed.replace(secret, "[REDACTED]");
    }
    redact_secrets_in_text(&scrubbed)
}

/// Redacts arbitrary `scheme://...` tokens (such as Apprise URLs like `slack://TokenA/TokenB`,
/// `mailto://user:pass@host`, `tgram://bot/chat`) inside error prose.
pub(super) fn redact_generic_scheme_tokens(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;

    while i < bytes.len() {
        if let Some(rel) = raw[i..].find("://") {
            let sep = i + rel;
            let mut start = sep;
            while start > i {
                let b = bytes[start - 1];
                if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') {
                    start -= 1;
                } else {
                    break;
                }
            }
            let has_valid_scheme = start < sep && bytes[start].is_ascii_alphabetic();
            if has_valid_scheme {
                out.push_str(&raw[i..sep]);
                out.push_str("://[REDACTED]");
                let mut end = sep + 3;
                while end < bytes.len() {
                    let b = bytes[end];
                    if b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'`' | b',' | b';' | b')' | b'}' | b']') {
                        break;
                    }
                    end += 1;
                }
                i = end;
                continue;
            }
            out.push_str(&raw[i..sep + 3]);
            i = sep + 3;
        } else {
            out.push_str(&raw[i..]);
            break;
        }
    }
    out
}

pub(in crate::notifications) async fn classified_http_error(
    provider: &str,
    res: reqwest::Response,
    secrets: &[&str],
) -> ClassifiedHttpError {
    classified_http_error_with_options(provider, res, secrets, false).await
}

pub(in crate::notifications) async fn classified_http_error_with_options(
    provider: &str,
    res: reqwest::Response,
    secrets: &[&str],
    redact_all_schemes: bool,
) -> ClassifiedHttpError {
    let status = res.status();
    let retry_after = matches!(
        status,
        reqwest::StatusCode::TOO_MANY_REQUESTS | reqwest::StatusCode::SERVICE_UNAVAILABLE
    )
    .then(|| parse_rate_limit_retry_after(res.headers()))
    .flatten();
    let msg = format_http_error(provider, res, secrets, redact_all_schemes).await;
    ClassifiedHttpError::from_status_and_retry(status, retry_after, msg)
}

async fn format_http_error(
    provider: &str,
    res: reqwest::Response,
    secrets: &[&str],
    redact_all_schemes: bool,
) -> String {
    let status = res.status();
    let snippet = read_limited_text(res, 64 * 1024)
        .await
        .ok()
        .map(|body| {
            let trimmed = body.trim();
            let raw = if let Ok(json_val) = serde_json::from_str::<Value>(trimmed) {
                json_val
                    .get("message")
                    .or_else(|| json_val.get("description"))
                    .or_else(|| json_val.get("error"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        json_val
                            .get("errors")
                            .and_then(Value::as_array)
                            .and_then(|arr| {
                                let joined: Vec<&str> =
                                    arr.iter().filter_map(Value::as_str).collect();
                                (!joined.is_empty()).then(|| joined.join("; "))
                            })
                    })
                    .unwrap_or_else(|| trimmed.replace(['\r', '\n'], " "))
            } else {
                trimmed.replace(['\r', '\n'], " ")
            };
            let mut scrubbed = scrub_secrets_in_error_text(&raw, secrets);
            if redact_all_schemes {
                scrubbed = redact_generic_scheme_tokens(&scrubbed);
            }
            scrubbed.chars().take(180).collect::<String>()
        })
        .filter(|s| !s.is_empty());

    match snippet {
        Some(detail) => format!("{provider} returned HTTP {status}: {detail}"),
        None => format!("{provider} returned HTTP {status}"),
    }
}

pub(in crate::notifications) fn percent_decode_segment(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|s| u8::from_str_radix(s, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

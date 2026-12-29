//! URL and query-parameter secret redaction helpers.
//!
//! Owns `redact_additional_params`, `redact_url_secrets`, and `redact_urls_in_text`.
//! Does *not* own JSON/header/cookie free-text redaction (`redact::text`).
//! Invariant: strict O(N) URL-token scanning, percent-decoded key matching, SPA hash-fragment
//! query redaction, and recursive redaction of nested URL query values.

use url::Url;

use super::SENSITIVE_KEYS;

const URL_SCHEMES: &[&str] = &[
    "https://",
    "http://",
    "magnet:",
    "smtps://",
    "smtp://",
    "wss://",
    "ws://",
    "socks5h://",
    "socks5://",
    "socks4a://",
    "socks4://",
    "postgresql://",
    "postgres://",
    "ftps://",
    "ftp://",
    "sftp://",
    "ldaps://",
    "ldap://",
];

const MAX_NESTED_URL_DEPTH: usize = 4;

fn starts_with_url_scheme(raw: &str) -> bool {
    URL_SCHEMES.iter().any(|scheme| {
        raw.len() >= scheme.len()
            && raw.is_char_boundary(scheme.len())
            && raw[..scheme.len()].eq_ignore_ascii_case(scheme)
    })
}

fn percent_decode_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((h << 4) | l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn redact_additional_params(raw: &str) -> String {
    redact_additional_params_depth(raw, 0)
}

fn redact_additional_params_depth(raw: &str, depth: usize) -> String {
    raw.trim()
        .trim_start_matches(['?', '&'])
        .split('&')
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            if let Some((k, v)) = part.split_once('=') {
                let raw_key = k.trim();
                let decoded_key = percent_decode_component(&raw_key.replace('+', " "))
                    .trim()
                    .to_ascii_lowercase();
                if SENSITIVE_KEYS.contains(&decoded_key.as_str()) {
                    format!("{raw_key}=REDACTED")
                } else {
                    let decoded_val = percent_decode_component(v);
                    if starts_with_url_scheme(&decoded_val) {
                        if depth >= MAX_NESTED_URL_DEPTH {
                            format!("{raw_key}=[nested URL redacted]")
                        } else {
                            format!("{raw_key}={}", redact_url_secrets_depth(&decoded_val, depth + 1))
                        }
                    } else {
                        part.to_string()
                    }
                }
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Redact secret-bearing HTTP path segments such as `/auth/invites/{code}` and `/invite/{code}`
/// while leaving non-secret routes like `/api/v1/invites/email-status` untouched.
/// Percent-decodes segments before matching and inspects the original slice so encoded or
/// repeated markers (`/invite/invite/{secret}`, `/%69nvite/{code}`) are still scrubbed.
pub fn redact_http_path_secrets(path: &str) -> String {
    let orig: Vec<&str> = path.split('/').collect();
    let decoded: Vec<String> = orig.iter().map(|s| percent_decode_component(s)).collect();
    let mut parts: Vec<String> = orig.iter().map(|s| (*s).to_string()).collect();
    let mut modified = false;
    for i in 0..decoded.len() {
        // Match `.../auth/invites/{code}` (case-insensitive, percent-decoded)
        if i + 2 < decoded.len()
            && decoded[i].eq_ignore_ascii_case("auth")
            && decoded[i + 1].eq_ignore_ascii_case("invites")
            && !orig[i + 2].is_empty()
            && orig[i + 2] != "REDACTED"
        {
            parts[i + 2] = "REDACTED".to_string();
            modified = true;
        }
        // Match `.../invite/{code}` (SPA link, case-insensitive, percent-decoded)
        if i + 1 < decoded.len()
            && decoded[i].eq_ignore_ascii_case("invite")
            && !orig[i + 1].is_empty()
            && orig[i + 1] != "REDACTED"
        {
            parts[i + 1] = "REDACTED".to_string();
            modified = true;
        }
    }
    if modified {
        parts.join("/")
    } else {
        path.to_string()
    }
}

/// Redact credentials, path-embedded webhook/bot tokens, invite codes, nested URL values,
/// fragments, and sensitive query parameters from a URL.
pub fn redact_url_secrets(raw: &str) -> String {
    redact_url_secrets_depth(raw, 0)
}

fn redact_url_secrets_depth(raw: &str, depth: usize) -> String {
    if depth > MAX_NESTED_URL_DEPTH {
        return "[nested URL redacted]".to_string();
    }
    let Ok(mut parsed) = Url::parse(raw.trim()) else {
        return "[unparseable URL redacted]".to_string();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);

    let orig_path = parsed.path().to_string();
    let invite_redacted = redact_http_path_secrets(&orig_path);
    if invite_redacted != orig_path {
        parsed.set_path(&invite_redacted);
    }

    // Redact Discord webhook tokens (`.../webhooks/{id}/{token}`), Telegram bot tokens
    // (`/bot{id}:{token}/...`, case-insensitive & percent-decoded), Slack webhooks
    // (`.../services/T.../B.../{token}`), and Plex Watchlist RSS feed tokens (`https://rss.plex.tv/{token}`).
    let is_plex_rss_host = parsed
        .host_str()
        .is_some_and(|h| h.trim_end_matches('.').eq_ignore_ascii_case("rss.plex.tv"));
    if let Some(segments) = parsed
        .path_segments()
        .map(|it| it.map(str::to_string).collect::<Vec<_>>())
    {
        let decoded_segs: Vec<String> = segments
            .iter()
            .map(|seg| percent_decode_component(seg))
            .collect();
        let mut modified = false;
        let mut next_segs = segments.clone();
        if is_plex_rss_host {
            for (i, seg) in segments.iter().enumerate() {
                if !seg.is_empty() {
                    next_segs[i] = "REDACTED".to_string();
                    modified = true;
                }
            }
        }
        for (i, decoded) in decoded_segs.iter().enumerate() {
            if decoded.len() > 3
                && decoded.as_bytes()[..3].eq_ignore_ascii_case(b"bot")
                && decoded.contains(':')
            {
                next_segs[i] = "botREDACTED".to_string();
                modified = true;
            }
            if decoded.eq_ignore_ascii_case("webhooks")
                && i + 2 < decoded_segs.len()
                && !segments[i + 1].is_empty()
                && !segments[i + 2].is_empty()
            {
                next_segs[i + 2] = "REDACTED".to_string();
                modified = true;
            }
            if decoded.eq_ignore_ascii_case("services")
                && i + 3 < decoded_segs.len()
                && decoded_segs[i + 1].len() > 1
                && decoded_segs[i + 2].len() > 1
                && decoded_segs[i + 1].as_bytes()[0].eq_ignore_ascii_case(&b't')
                && decoded_segs[i + 2].as_bytes()[0].eq_ignore_ascii_case(&b'b')
                && !segments[i + 3].is_empty()
            {
                next_segs[i + 3] = "REDACTED".to_string();
                modified = true;
            }
        }
        if modified {
            parsed.set_path(&format!("/{}", next_segs.join("/")));
        }
    }

    let is_magnet = parsed.scheme().eq_ignore_ascii_case("magnet");
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| {
            let lower = k.trim().to_ascii_lowercase();
            if SENSITIVE_KEYS.contains(&lower.as_str()) {
                (k.into_owned(), "REDACTED".to_string())
            } else if (is_magnet && lower == "tr") || starts_with_url_scheme(&v) {
                if depth >= MAX_NESTED_URL_DEPTH {
                    (k.into_owned(), "[nested URL redacted]".to_string())
                } else {
                    (k.into_owned(), redact_url_secrets_depth(&v, depth + 1))
                }
            } else {
                let decoded_v = percent_decode_component(&v);
                if starts_with_url_scheme(&decoded_v) {
                    if depth >= MAX_NESTED_URL_DEPTH {
                        (k.into_owned(), "[nested URL redacted]".to_string())
                    } else {
                        (
                            k.into_owned(),
                            redact_url_secrets_depth(&decoded_v, depth + 1),
                        )
                    }
                } else {
                    (k.into_owned(), v.into_owned())
                }
            }
        })
        .collect();

    if pairs.is_empty() {
        parsed.set_query(None);
    } else {
        let mut ser = parsed.query_pairs_mut();
        ser.clear();
        for (k, v) in pairs {
            ser.append_pair(&k, &v);
        }
    }

    if let Some(frag) = parsed.fragment().map(str::to_string)
        && frag.contains('=')
    {
        // Support SPA hash fragments such as `#/callback?access_token=SECRET&state=1`.
        let redacted_frag = if let Some((prefix, query)) = frag.split_once('?') {
            format!("{prefix}?{}", redact_additional_params_depth(query, depth))
        } else {
            redact_additional_params_depth(&frag, depth)
        };
        parsed.set_fragment(Some(&redacted_frag));
    }

    parsed.to_string()
}

/// Redact any embedded URLs inside free-form prose (e.g. error bodies) in strict O(N) time while
/// preserving surrounding diagnostic text verbatim.
pub fn redact_urls_in_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let bytes = raw.as_bytes();
    while i < bytes.len() {
        let rest = &raw[i..];
        let boundary_ok =
            i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_');
        if boundary_ok && starts_with_url_scheme(rest) {
            let mut end = i;
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'`') {
                    break;
                }
                if matches!(b, b',' | b';') && starts_with_url_scheme(&raw[end + 1..]) {
                    break;
                }
                end += 1;
            }
            // Count brackets once before trimming trailing punctuation to stay strictly O(N).
            let mut opens = 0usize;
            let mut closes = 0usize;
            for &b in &bytes[i..end] {
                if b == b'[' {
                    opens += 1;
                } else if b == b']' {
                    closes += 1;
                }
            }
            let mut token_end = end;
            while token_end > i {
                let last = bytes[token_end - 1];
                let should_trim = match last {
                    b',' | b';' | b')' | b'}' | b'.' | b'!' => true,
                    b']' if closes > opens => {
                        closes -= 1;
                        true
                    }
                    _ => false,
                };
                if !should_trim {
                    break;
                }
                token_end -= 1;
            }
            let candidate_end = if token_end > i { token_end } else { end };
            out.push_str(&redact_url_secrets(&raw[i..candidate_end]));
            out.push_str(&raw[candidate_end..end]);
            i = end;
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

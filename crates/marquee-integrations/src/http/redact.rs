//! URL, header, cookie, and free-text secret redaction helpers for safe logging and error messages.
//!
//! Owns `redact_additional_params`, `redact_url_secrets`, `redact_urls_in_text`, and
//! `redact_secrets_in_text`. Does *not* own SSRF checks (`http::ssrf`) or HTTP client pooling
//! (`http::mod`).
//! Invariant: strips credentials, API keys, Bearer/Basic tokens, cookies, and query secrets
//! before any external error or URL reaches logs, audit trails, or API responses.

use url::Url;

use super::SENSITIVE_QUERY_KEYS;

pub fn redact_additional_params(raw: &str) -> String {
    raw.split('&')
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            if let Some((k, _)) = part.split_once('=') {
                let kl = k.trim().to_ascii_lowercase();
                if SENSITIVE_QUERY_KEYS.contains(&kl.as_str()) {
                    format!("{}=REDACTED", k.trim())
                } else {
                    part.to_string()
                }
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Redact credentials, path-embedded webhook/bot tokens, and sensitive query parameters from a URL.
pub fn redact_url_secrets(raw: &str) -> String {
    let Ok(mut parsed) = Url::parse(raw.trim()) else {
        return "[unparseable URL redacted]".to_string();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);

    // Redact Discord webhook tokens (`/api/webhooks/{id}/{token}`), Telegram bot tokens
    // (`/bot{token}/...`), Slack webhooks (`/services/T.../B.../{token}`), and Plex Watchlist
    // RSS feed tokens (`https://rss.plex.tv/{token}`).
    let is_plex_rss_host = parsed
        .host_str()
        .is_some_and(|h| h.trim_end_matches('.').eq_ignore_ascii_case("rss.plex.tv"));
    if let Some(segments) = parsed
        .path_segments()
        .map(|it| it.map(str::to_string).collect::<Vec<_>>())
    {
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
        for (i, seg) in segments.iter().enumerate() {
            if seg.starts_with("bot") && seg.len() > 3 && seg.contains(':') {
                next_segs[i] = "botREDACTED".to_string();
                modified = true;
            }
        }
        if segments.len() >= 4
            && segments[0].eq_ignore_ascii_case("api")
            && segments[1].eq_ignore_ascii_case("webhooks")
        {
            next_segs[3] = "REDACTED".to_string();
            modified = true;
        } else if segments.len() >= 5
            && segments[0].eq_ignore_ascii_case("api")
            && segments[1].len() >= 2
            && segments[1].as_bytes()[0].eq_ignore_ascii_case(&b'v')
            && segments[1][1..].bytes().all(|b| b.is_ascii_digit())
            && segments[2].eq_ignore_ascii_case("webhooks")
        {
            next_segs[4] = "REDACTED".to_string();
            modified = true;
        } else if segments.len() >= 4
            && segments[0].eq_ignore_ascii_case("services")
            && segments[1].len() > 1
            && segments[2].len() > 1
            && segments[1].starts_with(['T', 't'])
            && segments[2].starts_with(['B', 'b'])
        {
            next_segs[3] = "REDACTED".to_string();
            modified = true;
        }
        if modified {
            parsed.set_path(&format!("/{}", next_segs.join("/")));
        }
    }

    let is_magnet = parsed.scheme().eq_ignore_ascii_case("magnet");
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            if SENSITIVE_QUERY_KEYS.contains(&lower.as_str()) {
                (k.into_owned(), "REDACTED".to_string())
            } else if is_magnet && lower == "tr" {
                (k.into_owned(), redact_url_secrets(&v))
            } else {
                (k.into_owned(), v.into_owned())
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
        let redacted_frag = redact_additional_params(&frag);
        parsed.set_fragment(Some(&redacted_frag));
    }

    parsed.to_string()
}

/// Redact any embedded URLs (`http://`, `https://`, `magnet:`, `socks4(a)://`, `socks5(h)://`,
/// `postgres(ql)://`) inside free-form prose (e.g. error bodies) while preserving surrounding
/// diagnostic text verbatim.
pub fn redact_urls_in_text(raw: &str) -> String {
    const URL_SCHEMES: &[&str] = &[
        "https://",
        "http://",
        "magnet:",
        "socks5h://",
        "socks5://",
        "socks4a://",
        "socks4://",
        "postgresql://",
        "postgres://",
    ];

    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let bytes = raw.as_bytes();
    while i < bytes.len() {
        let rest = &raw[i..];
        let boundary_ok =
            i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_');
        let matched_scheme = boundary_ok
            && URL_SCHEMES.iter().any(|scheme| {
                rest.len() >= scheme.len()
                    && rest.is_char_boundary(scheme.len())
                    && rest[..scheme.len()].eq_ignore_ascii_case(scheme)
            });
        if matched_scheme {
            let mut end = i;
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'`') {
                    break;
                }
                end += 1;
            }
            let mut token_end = end;
            while token_end > i {
                let last = bytes[token_end - 1];
                let should_trim = match last {
                    b',' | b';' | b')' | b'}' | b'.' | b'!' => true,
                    b']' => {
                        let slice = &bytes[i..token_end];
                        let opens = slice.iter().filter(|&&b| b == b'[').count();
                        let closes = slice.iter().filter(|&&b| b == b']').count();
                        closes > opens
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

fn match_case_insensitive_prefix(
    text: &str,
    bytes: &[u8],
    offset: usize,
    prefix: &str,
) -> Option<usize> {
    let rest = &text[offset..];
    let plen = prefix.len();
    if rest.len() >= plen
        && rest.is_char_boundary(plen)
        && rest[..plen].eq_ignore_ascii_case(prefix)
    {
        let boundary_ok =
            offset == 0 || (!bytes[offset - 1].is_ascii_alphanumeric() && bytes[offset - 1] != b'_');
        boundary_ok.then_some(plen)
    } else {
        None
    }
}

fn redact_cookie_pairs(raw_value: &str) -> String {
    raw_value
        .split(';')
        .map(|part| {
            let trimmed_start = part.trim_start();
            let leading = &part[..part.len() - trimmed_start.len()];
            if let Some((name, val)) = trimmed_start.split_once('=') {
                if val.trim().is_empty() {
                    part.to_string()
                } else {
                    format!("{leading}{name}=REDACTED")
                }
            } else if trimmed_start.trim().is_empty() {
                part.to_string()
            } else {
                format!("{leading}REDACTED")
            }
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Redact embedded URL secrets as well as common auth headers, cookies, bearer/basic tokens,
/// webhook signatures, and sensitive key=value secrets inside free-form log/error text.
pub fn redact_secrets_in_text(raw: &str) -> String {
    let url_redacted = redact_urls_in_text(raw);
    let mut out = String::with_capacity(url_redacted.len());
    let bytes = url_redacted.as_bytes();
    let mut i = 0;

    // Prefixes followed by a single secret token value up to whitespace or delimiter.
    const TOKEN_PREFIXES: &[&str] = &[
        "bearer ",
        "basic ",
        "x-api-key:",
        "x-plex-token:",
        "x-emby-token:",
        "x-gotify-key:",
        "x-marquee-signature-256:",
        "trakt-api-key:",
        "marquee_v2_session=",
        "apikey=",
        "api_key=",
        "passkey=",
        "client_secret=",
        "refresh_token=",
        "access_token=",
        "password=",
    ];

    while i < bytes.len() {
        let rest = &url_redacted[i..];

        // 1. Authorization header: preserve `Bearer`/`Basic` scheme label via the token prefix
        //    matcher on the next iteration, and redact any other scheme/raw value completely.
        if let Some(plen) = match_case_insensitive_prefix(&url_redacted, bytes, i, "authorization:")
        {
            out.push_str(&rest[..plen]);
            i += plen;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                out.push(bytes[i] as char);
                i += 1;
            }
            let after = &url_redacted[i..];
            let starts_with_known_scheme = (after.len() >= 7
                && after.is_char_boundary(7)
                && after[..7].eq_ignore_ascii_case("bearer "))
                || (after.len() >= 6
                    && after.is_char_boundary(6)
                    && after[..6].eq_ignore_ascii_case("basic "));
            if starts_with_known_scheme {
                continue;
            }
            if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let quote = bytes[i];
                out.push(quote as char);
                i += 1;
                let after_q = &url_redacted[i..];
                if (after_q.len() >= 7
                    && after_q.is_char_boundary(7)
                    && after_q[..7].eq_ignore_ascii_case("bearer "))
                    || (after_q.len() >= 6
                        && after_q.is_char_boundary(6)
                        && after_q[..6].eq_ignore_ascii_case("basic "))
                {
                    continue;
                }
                let tok_start = i;
                while i < bytes.len() && bytes[i] != quote && !matches!(bytes[i], b'\r' | b'\n') {
                    i += 1;
                }
                if i > tok_start {
                    out.push_str("REDACTED");
                }
                if i < bytes.len() && bytes[i] == quote {
                    out.push(quote as char);
                    i += 1;
                }
            } else {
                let tok_start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b'\r' | b'\n' | b',' | b';' | b'"' | b'\'' | b')' | b'}' | b']'
                    )
                {
                    i += 1;
                }
                if i > tok_start {
                    out.push_str("REDACTED");
                }
            }
            continue;
        }

        // 2. Set-Cookie header: redact the cookie value before attributes (`; Path=/; HttpOnly`).
        if let Some(plen) = match_case_insensitive_prefix(&url_redacted, bytes, i, "set-cookie:") {
            out.push_str(&rest[..plen]);
            i += plen;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                out.push(bytes[i] as char);
                i += 1;
            }
            let quote = (i < bytes.len() && matches!(bytes[i], b'"' | b'\'')).then(|| {
                let q = bytes[i];
                out.push(q as char);
                i += 1;
                q
            });
            let tok_start = i;
            while i < bytes.len()
                && !matches!(
                    bytes[i],
                    b'\r' | b'\n' | b';' | b',' | b')' | b'}' | b']'
                )
                && quote.map_or(!matches!(bytes[i], b'"' | b'\''), |q| bytes[i] != q)
            {
                i += 1;
            }
            let seg = &url_redacted[tok_start..i];
            if let Some((name, val)) = seg.split_once('=') {
                out.push_str(name);
                out.push('=');
                if !val.trim().is_empty() {
                    out.push_str("REDACTED");
                }
            } else if !seg.trim().is_empty() {
                out.push_str("REDACTED");
            }
            if let Some(q) = quote
                && i < bytes.len()
                && bytes[i] == q
            {
                out.push(q as char);
                i += 1;
            }
            continue;
        }

        // 3. Cookie header: redact all cookie values in the header.
        if let Some(plen) = match_case_insensitive_prefix(&url_redacted, bytes, i, "cookie:") {
            out.push_str(&rest[..plen]);
            i += plen;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                out.push(bytes[i] as char);
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let q = bytes[i];
                out.push(q as char);
                i += 1;
                let tok_start = i;
                while i < bytes.len() && bytes[i] != q && !matches!(bytes[i], b'\r' | b'\n') {
                    i += 1;
                }
                out.push_str(&redact_cookie_pairs(&url_redacted[tok_start..i]));
                if i < bytes.len() && bytes[i] == q {
                    out.push(q as char);
                    i += 1;
                }
            } else {
                let tok_start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b'\r' | b'\n' | b',' | b'"' | b'\'' | b')' | b'}' | b']'
                    )
                {
                    i += 1;
                }
                out.push_str(&redact_cookie_pairs(&url_redacted[tok_start..i]));
            }
            continue;
        }

        let matched_prefix = TOKEN_PREFIXES
            .iter()
            .find_map(|prefix| match_case_insensitive_prefix(&url_redacted, bytes, i, prefix));

        if let Some(plen) = matched_prefix {
            out.push_str(&rest[..plen]);
            i += plen;
            // Preserve optional whitespace after `:` / `=` before the token.
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                out.push(bytes[i] as char);
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let q = bytes[i];
                out.push(q as char);
                i += 1;
                let tok_start = i;
                while i < bytes.len() && bytes[i] != q && !matches!(bytes[i], b'\r' | b'\n') {
                    i += 1;
                }
                if i > tok_start {
                    out.push_str("REDACTED");
                }
                if i < bytes.len() && bytes[i] == q {
                    out.push(q as char);
                    i += 1;
                }
            } else {
                let tok_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(
                        bytes[i],
                        b'"' | b'\'' | b';' | b',' | b'&' | b')' | b'}' | b']'
                    )
                {
                    i += 1;
                }
                if i > tok_start {
                    out.push_str("REDACTED");
                }
            }
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    out
}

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

fn redact_json_secret_fields(input: &str) -> String {
    const JSON_SECRET_KEYS: &[&str] = &[
        "access_token",
        "refresh_token",
        "id_token",
        "auth_token",
        "session_token",
        "password",
        "client_secret",
        "api_key",
        "apikey",
        "passkey",
        "webhook_secret",
        "token",
        "secret",
        "authorization",
        "cookie",
        "set-cookie",
        "x-api-key",
        "x-plex-token",
        "x-emby-token",
        "x-mediabrowser-token",
        "x-gotify-key",
        "x-auth-token",
        "trakt-api-key",
    ];

    if !input.contains('"') || !input.contains(':') {
        return input.to_string();
    }

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let key_start = i + 1;
            let mut j = key_start;
            while j < bytes.len() {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'"' {
                    break;
                }
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                let key = &input[key_start..j];
                let is_secret_key = JSON_SECRET_KEYS
                    .iter()
                    .any(|k| key.eq_ignore_ascii_case(k));
                if is_secret_key {
                    let mut k = j + 1;
                    while k < bytes.len() && matches!(bytes[k], b' ' | b'\t') {
                        k += 1;
                    }
                    if k < bytes.len() && bytes[k] == b':' {
                        k += 1;
                        while k < bytes.len() && matches!(bytes[k], b' ' | b'\t') {
                            k += 1;
                        }
                        if k < bytes.len() && bytes[k] == b'"' {
                            let val_start = k + 1;
                            let mut v = val_start;
                            while v < bytes.len() {
                                if bytes[v] == b'\\' && v + 1 < bytes.len() {
                                    v += 2;
                                    continue;
                                }
                                if bytes[v] == b'"' {
                                    break;
                                }
                                v += 1;
                            }
                            if v < bytes.len() && bytes[v] == b'"' {
                                out.push_str(&input[i..val_start]);
                                if v > val_start {
                                    out.push_str("REDACTED");
                                }
                                out.push('"');
                                i = v + 1;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Redact embedded URL secrets as well as common auth headers, cookies, bearer/basic tokens,
/// webhook signatures, JSON secret fields, and sensitive key=value secrets inside free-form log/error text.
pub fn redact_secrets_in_text(raw: &str) -> String {
    let url_redacted = redact_urls_in_text(raw);
    let json_redacted = redact_json_secret_fields(&url_redacted);
    let mut out = String::with_capacity(json_redacted.len());
    let bytes = json_redacted.as_bytes();
    let mut i = 0;

    // Prefixes followed by a single secret token value up to whitespace or delimiter.
    const TOKEN_PREFIXES: &[&str] = &[
        "bearer ",
        "basic ",
        "x-api-key:",
        "x-plex-token:",
        "x-emby-token:",
        "x-mediabrowser-token:",
        "x-gotify-key:",
        "x-auth-token:",
        "x-marquee-signature-256:",
        "trakt-api-key:",
        "marquee_v2_session=",
        "apikey=",
        "api_key=",
        "passkey=",
        "client_secret=",
        "webhook_secret=",
        "refresh_token=",
        "access_token=",
        "id_token=",
        "auth_token=",
        "session_token=",
        "token=",
        "secret=",
        "password=",
    ];

    while i < bytes.len() {
        let rest = &json_redacted[i..];

        // 1. Authorization header: preserve `Bearer`/`Basic` scheme label via the token prefix
        //    matcher on the next iteration, and redact any other scheme/raw value completely
        //    (including multi-parameter Jellyfin/Emby headers like `MediaBrowser Client="...", Token="..."`).
        if let Some(plen) = match_case_insensitive_prefix(&json_redacted, bytes, i, "authorization:")
        {
            out.push_str(&rest[..plen]);
            i += plen;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                out.push(bytes[i] as char);
                i += 1;
            }
            let after = &json_redacted[i..];
            let starts_with_known_scheme = (after.len() >= 7
                && after.is_char_boundary(7)
                && after[..7].eq_ignore_ascii_case("bearer "))
                || (after.len() >= 6
                    && after.is_char_boundary(6)
                    && after[..6].eq_ignore_ascii_case("basic "));
            if starts_with_known_scheme {
                continue;
            }
            let starts_with_mediabrowser = (after.len() >= 13
                && after.is_char_boundary(13)
                && after[..13].eq_ignore_ascii_case("mediabrowser "))
                || (after.len() >= 5
                    && after.is_char_boundary(5)
                    && after[..5].eq_ignore_ascii_case("emby "));
            if starts_with_mediabrowser {
                let tok_start = i;
                while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n' | b';' | b'}' | b']') {
                    if bytes[i] == b'"' {
                        i += 1;
                        while i < bytes.len() && bytes[i] != b'"' && !matches!(bytes[i], b'\r' | b'\n')
                        {
                            i += 1;
                        }
                        if i < bytes.len() && bytes[i] == b'"' {
                            i += 1;
                        }
                        continue;
                    }
                    i += 1;
                }
                if i > tok_start {
                    out.push_str("REDACTED");
                }
            } else if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let quote = bytes[i];
                out.push(quote as char);
                i += 1;
                let after_q = &json_redacted[i..];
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
        if let Some(plen) = match_case_insensitive_prefix(&json_redacted, bytes, i, "set-cookie:") {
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
            let seg = &json_redacted[tok_start..i];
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
        if let Some(plen) = match_case_insensitive_prefix(&json_redacted, bytes, i, "cookie:") {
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
                out.push_str(&redact_cookie_pairs(&json_redacted[tok_start..i]));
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
                out.push_str(&redact_cookie_pairs(&json_redacted[tok_start..i]));
            }
            continue;
        }

        let matched_prefix = TOKEN_PREFIXES
            .iter()
            .find_map(|prefix| match_case_insensitive_prefix(&json_redacted, bytes, i, prefix));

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_secrets_scrubs_json_fields_jellyfin_mediabrowser_and_new_schemes() {
        let json_line = r#"{"level":"ERROR","access_token":"tok_abc","password":"pw\"quoted","api_key":"k123","client_secret":"cs99","msg":"ok"}"#;
        let out = redact_secrets_in_text(json_line);
        assert!(!out.contains("tok_abc"), "{out}");
        assert!(!out.contains("quoted"), "{out}");
        assert!(!out.contains("k123"), "{out}");
        assert!(!out.contains("cs99"), "{out}");
        assert!(out.contains(r#""access_token":"REDACTED""#), "{out}");
        assert!(out.contains(r#""msg":"ok""#), "{out}");

        let jellyfin = r#"Authorization: MediaBrowser Client="Marquee", Device="Server", Token="jf_secret_token""#;
        let jf_out = redact_secrets_in_text(jellyfin);
        assert!(!jf_out.contains("jf_secret_token"), "{jf_out}");
        assert!(jf_out.contains("Authorization: REDACTED"), "{jf_out}");

        let urls = "dial smtp://alice:s3cr3t@mail.local:587 and wss://bob:ws_pw@stream.local/ws";
        let url_out = redact_secrets_in_text(urls);
        assert!(!url_out.contains("s3cr3t"), "{url_out}");
        assert!(!url_out.contains("ws_pw"), "{url_out}");

        let kv = "token=abc webhook_secret=whs x-auth-token: xat x-mediabrowser-token: mbt";
        let kv_out = redact_secrets_in_text(kv);
        for leaked in ["abc", "whs", "xat", "mbt"] {
            assert!(!kv_out.contains(leaked), "leaked {leaked}: {kv_out}");
        }
    }
}

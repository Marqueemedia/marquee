//! Free-text, HTTP header, cookie, and JSON secret redaction helpers.
//!
//! Owns `redact_secrets_in_text`, delegating URL redaction to `redact::url`.
//! Does *not* own URL parsing (`redact::url`) or SSRF checks (`http::ssrf`).
//! Invariant: strict O(N) scanning via bounded JSON key lookahead (and early EOF return on
//! unclosed secret values), handling pretty-printed/escaped JSON, JSON string arrays,
//! comma-folded `Set-Cookie`, DQUOTE cookies, and MediaBrowser/Digest/OAuth auth headers.

use super::url::redact_urls_in_text;

const JSON_SECRET_KEYS: &[&str] = &[
    "access_token",
    "refresh_token",
    "id_token",
    "auth_token",
    "session_token",
    "request_token",
    "password",
    "pwd",
    "pass",
    "client_secret",
    "api_key",
    "apikey",
    "api_token",
    "passkey",
    "torrent_pass",
    "authkey",
    "rsskey",
    "rss_key",
    "dlkey",
    "download_key",
    "signature",
    "hmac",
    "pid",
    "sig",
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
    "api_token=",
    "passkey=",
    "torrent_pass=",
    "authkey=",
    "rsskey=",
    "rss_key=",
    "dlkey=",
    "download_key=",
    "client_secret=",
    "webhook_secret=",
    "refresh_token=",
    "request_token=",
    "access_token=",
    "id_token=",
    "auth_token=",
    "session_token=",
    "signature=",
    "hmac=",
    "token=",
    "secret=",
    "password=",
    "pwd=",
    "pass=",
];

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

const MAX_JSON_KEY_LEN: usize = 32;

fn match_json_quote(bytes: &[u8], pos: usize) -> Option<(bool, usize)> {
    if pos < bytes.len() && bytes[pos] == b'"' {
        Some((false, 1))
    } else if pos + 1 < bytes.len() && bytes[pos] == b'\\' && bytes[pos + 1] == b'"' {
        Some((true, 2))
    } else {
        None
    }
}

fn scan_json_key_end_bounded(bytes: &[u8], quote_pos: usize, escaped: bool) -> Option<usize> {
    let q_len = if escaped { 2 } else { 1 };
    let mut j = quote_pos + q_len;
    let limit = (j + MAX_JSON_KEY_LEN).min(bytes.len());
    while j < limit {
        if matches!(bytes[j], b'\r' | b'\n') {
            return None;
        }
        if escaped {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                if bytes[j + 1] == b'"' {
                    return Some(j);
                }
                j += 2;
                continue;
            }
            if bytes[j] == b'"' {
                return None;
            }
        } else {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 2;
                continue;
            }
            if bytes[j] == b'"' {
                return Some(j);
            }
        }
        j += 1;
    }
    None
}

fn scan_json_string_end_mode(bytes: &[u8], quote_pos: usize, escaped: bool) -> Option<usize> {
    let q_len = if escaped { 2 } else { 1 };
    let mut j = quote_pos + q_len;
    while j < bytes.len() {
        if escaped {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                // In escaped JSON-in-JSON: `\\\\` is a literal backslash, `\\\"` is a literal
                // quote, and `\"` closes the inner JSON string. Check 4-byte runs first.
                if j + 3 < bytes.len()
                    && bytes[j + 1] == b'\\'
                    && bytes[j + 2] == b'\\'
                    && matches!(bytes[j + 3], b'\\' | b'"')
                {
                    j += 4;
                    continue;
                }
                if bytes[j + 1] == b'"' {
                    return Some(j);
                }
                j += 2;
                continue;
            }
        } else {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 2;
                continue;
            }
            if bytes[j] == b'"' {
                return Some(j);
            }
        }
        j += 1;
    }
    None
}

fn skip_json_ws(bytes: &[u8], mut k: usize) -> usize {
    while k < bytes.len() && matches!(bytes[k], b' ' | b'\t' | b'\r' | b'\n') {
        k += 1;
    }
    k
}

fn redact_json_secret_fields(input: &str) -> String {
    if !input.contains('"') || !input.contains(':') {
        return input.to_string();
    }

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if let Some((escaped, q_len)) = match_json_quote(bytes, i) {
            if let Some(j) = scan_json_key_end_bounded(bytes, i, escaped) {
                let key = &input[i + q_len..j];
                let is_secret_key = JSON_SECRET_KEYS
                    .iter()
                    .any(|k| key.eq_ignore_ascii_case(k));
                if is_secret_key {
                    let after_key = skip_json_ws(bytes, j + q_len);
                    if after_key < bytes.len() && bytes[after_key] == b':' {
                        let val_pos = skip_json_ws(bytes, after_key + 1);
                        if match_json_quote(bytes, val_pos) == Some((escaped, q_len)) {
                            let val_start = val_pos + q_len;
                            if let Some(v_end) = scan_json_string_end_mode(bytes, val_pos, escaped) {
                                out.push_str(&input[i..val_start]);
                                if v_end > val_start {
                                    out.push_str("REDACTED");
                                }
                                out.push_str(&input[v_end..v_end + q_len]);
                                i = v_end + q_len;
                                continue;
                            } else {
                                // Truncated secret value at EOF: redact remaining tail in O(N).
                                out.push_str(&input[i..val_start]);
                                if val_start < bytes.len() {
                                    out.push_str("REDACTED");
                                }
                                return out;
                            }
                        } else if val_pos < bytes.len() && bytes[val_pos] == b'[' {
                            let mut k = val_pos;
                            out.push_str(&input[i..=val_pos]);
                            k += 1;
                            while k < bytes.len() {
                                let ws_end = skip_json_ws(bytes, k);
                                out.push_str(&input[k..ws_end]);
                                k = ws_end;
                                if k >= bytes.len() {
                                    break;
                                }
                                if bytes[k] == b']' {
                                    out.push(']');
                                    k += 1;
                                    break;
                                }
                                if match_json_quote(bytes, k) == Some((escaped, q_len)) {
                                    let elem_val_start = k + q_len;
                                    if let Some(elem_end) =
                                        scan_json_string_end_mode(bytes, k, escaped)
                                    {
                                        out.push_str(&input[k..elem_val_start]);
                                        if elem_end > elem_val_start {
                                            out.push_str("REDACTED");
                                        }
                                        out.push_str(&input[elem_end..elem_end + q_len]);
                                        k = elem_end + q_len;
                                        let after_elem = skip_json_ws(bytes, k);
                                        out.push_str(&input[k..after_elem]);
                                        k = after_elem;
                                        if k < bytes.len() && bytes[k] == b',' {
                                            out.push(',');
                                            k += 1;
                                            continue;
                                        }
                                        continue;
                                    } else {
                                        out.push_str(&input[k..elem_val_start]);
                                        if elem_val_start < bytes.len() {
                                            out.push_str("REDACTED");
                                        }
                                        return out;
                                    }
                                }
                                break;
                            }
                            i = k;
                            continue;
                        }
                    }
                }
            }
            out.push_str(&input[i..i + q_len]);
            i += q_len;
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Redact embedded URL secrets as well as common auth headers, cookies, bearer/basic tokens,
/// webhook signatures, JSON secret fields (including pretty-printed & string arrays), and
/// sensitive key=value secrets inside free-form log/error text.
pub fn redact_secrets_in_text(raw: &str) -> String {
    let url_redacted = redact_urls_in_text(raw);
    let json_redacted = redact_json_secret_fields(&url_redacted);
    let mut out = String::with_capacity(json_redacted.len());
    let bytes = json_redacted.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let rest = &json_redacted[i..];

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
            let is_param_auth_scheme = |s: &str| {
                ["mediabrowser ", "emby ", "digest ", "oauth "]
                    .iter()
                    .any(|p| {
                        s.len() >= p.len()
                            && s.is_char_boundary(p.len())
                            && s[..p.len()].eq_ignore_ascii_case(p)
                    })
            };
            if is_param_auth_scheme(after) {
                let tok_start = i;
                while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n' | b';' | b'}' | b']') {
                    if bytes[i] == b'"' {
                        i += 1;
                        while i < bytes.len()
                            && bytes[i] != b'"'
                            && !matches!(bytes[i], b'\r' | b'\n')
                        {
                            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                                i += 2;
                                continue;
                            }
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
            } else if i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'"' {
                out.push_str("\\\"");
                i += 2;
                let tok_start = i;
                let after_esc = &json_redacted[i..];
                if is_param_auth_scheme(after_esc) {
                    // Single-escaped inner quotes (`Authorization: \"MediaBrowser Client=\"...\"\"`):
                    // scrub the full parameter list until line/header/container delimiter.
                    while i < bytes.len()
                        && !matches!(bytes[i], b'\r' | b'\n' | b';' | b'}' | b']')
                    {
                        if bytes[i] == b'\\' && i + 1 < bytes.len() {
                            if i + 3 < bytes.len()
                                && bytes[i + 1] == b'\\'
                                && bytes[i + 2] == b'\\'
                                && matches!(bytes[i + 3], b'\\' | b'"')
                            {
                                i += 4;
                                continue;
                            }
                            i += 2;
                            continue;
                        }
                        i += 1;
                    }
                    if i > tok_start {
                        out.push_str("REDACTED");
                    }
                    if bytes[..i].ends_with(b"\\\"") && i >= tok_start + 2 {
                        out.push_str("\\\"");
                    }
                } else {
                    while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n') {
                        if bytes[i] == b'\\' && i + 1 < bytes.len() {
                            if i + 3 < bytes.len()
                                && bytes[i + 1] == b'\\'
                                && bytes[i + 2] == b'\\'
                                && matches!(bytes[i + 3], b'\\' | b'"')
                            {
                                i += 4;
                                continue;
                            }
                            if bytes[i + 1] == b'"' {
                                break;
                            }
                            i += 2;
                            continue;
                        }
                        i += 1;
                    }
                    if i > tok_start {
                        out.push_str("REDACTED");
                    }
                    if i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'"' {
                        out.push_str("\\\"");
                        i += 2;
                    }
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
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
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
            loop {
                let tok_start = i;
                while i < bytes.len()
                    && !matches!(bytes[i], b'\r' | b'\n' | b';' | b',' | b')' | b'}' | b']')
                    && quote.map_or(bytes[i] != b'\'', |q| bytes[i] != q)
                {
                    if quote.is_none() && bytes[i] == b'"' {
                        i += 1;
                        while i < bytes.len()
                            && bytes[i] != b'"'
                            && !matches!(bytes[i], b'\r' | b'\n')
                        {
                            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                                i += 2;
                                continue;
                            }
                            i += 1;
                        }
                        if i < bytes.len() && bytes[i] == b'"' {
                            i += 1;
                        }
                        continue;
                    }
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
                if i < bytes.len() && bytes[i] == b';' {
                    let mut attr_found_next = None;
                    let attr_start = i;
                    while i < bytes.len()
                        && !matches!(bytes[i], b'\r' | b'\n' | b')' | b'}' | b']')
                        && quote.map_or(!matches!(bytes[i], b'"' | b'\''), |q| bytes[i] != q)
                    {
                        if bytes[i] == b',' {
                            let mut look = i + 1;
                            while look < bytes.len() && matches!(bytes[look], b' ' | b'\t') {
                                look += 1;
                            }
                            let mut scan = look;
                            let mut saw_eq = false;
                            while scan < bytes.len()
                                && !matches!(
                                    bytes[scan],
                                    b'\r' | b'\n' | b';' | b',' | b' ' | b'\t'
                                )
                            {
                                if bytes[scan] == b'=' {
                                    saw_eq = true;
                                    break;
                                }
                                scan += 1;
                            }
                            if saw_eq {
                                attr_found_next = Some(look);
                                break;
                            }
                        }
                        i += 1;
                    }
                    if let Some(next_start) = attr_found_next {
                        out.push_str(&json_redacted[attr_start..next_start]);
                        i = next_start;
                        continue;
                    }
                    out.push_str(&json_redacted[attr_start..i]);
                    break;
                }
                if i < bytes.len() && bytes[i] == b',' {
                    let mut look = i + 1;
                    while look < bytes.len() && matches!(bytes[look], b' ' | b'\t') {
                        look += 1;
                    }
                    let mut scan = look;
                    let mut saw_eq = false;
                    while scan < bytes.len()
                        && !matches!(bytes[scan], b'\r' | b'\n' | b';' | b',' | b' ' | b'\t')
                    {
                        if bytes[scan] == b'=' {
                            saw_eq = true;
                            break;
                        }
                        scan += 1;
                    }
                    if saw_eq {
                        out.push_str(&json_redacted[i..look]);
                        i = look;
                        continue;
                    }
                }
                break;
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
                    && !matches!(bytes[i], b'\r' | b'\n' | b',' | b')' | b'}' | b']')
                {
                    if bytes[i] == b'"' {
                        i += 1;
                        while i < bytes.len()
                            && bytes[i] != b'"'
                            && !matches!(bytes[i], b'\r' | b'\n')
                        {
                            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                                i += 2;
                                continue;
                            }
                            i += 1;
                        }
                        if i < bytes.len() && bytes[i] == b'"' {
                            i += 1;
                        }
                        continue;
                    }
                    if bytes[i] == b'\'' {
                        break;
                    }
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

    redact_invite_paths_in_text(&out)
}

fn redact_invite_paths_in_text(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(
                    bytes[i],
                    b'?' | b'#' | b'"' | b'\'' | b',' | b';' | b')' | b'}' | b']'
                )
            {
                i += 1;
            }
            let token = &raw[start..i];
            if token.contains('%') || token.to_ascii_lowercase().contains("invite") {
                out.push_str(&super::url::redact_http_path_secrets(token));
            } else {
                out.push_str(token);
            }
        } else {
            let ch = raw[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

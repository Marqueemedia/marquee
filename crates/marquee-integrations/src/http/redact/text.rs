//! Free-text, HTTP header, cookie, and JSON secret redaction helpers.
//!
//! Owns `redact_secrets_in_text`, delegating URL redaction to `redact::url`.
//! Does *not* own URL parsing (`redact::url`) or SSRF checks (`http::ssrf`).
//! Invariant: strict O(N) scanning via unclosed-EOF watermark on JSON quotes and handles
//! pretty-printed JSON, JSON string arrays, comma-folded `Set-Cookie`, and MediaBrowser auth headers.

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

fn scan_json_string_end(bytes: &[u8], quote_pos: usize) -> Option<usize> {
    let mut j = quote_pos + 1;
    while j < bytes.len() {
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if bytes[j] == b'"' {
            return Some(j);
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
    // Once a quote scan hits EOF without a closing `"`, never rescan the unclosed tail.
    let mut unclosed_eof = false;

    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            out.push('\\');
            let ch = input[i + 1..].chars().next().unwrap();
            out.push(ch);
            i += 1 + ch.len_utf8();
            continue;
        }
        if !unclosed_eof && bytes[i] == b'"' {
            let Some(j) = scan_json_string_end(bytes, i) else {
                unclosed_eof = true;
                out.push('"');
                i += 1;
                continue;
            };
            let key = &input[i + 1..j];
            let is_secret_key = JSON_SECRET_KEYS
                .iter()
                .any(|k| key.eq_ignore_ascii_case(k));
            if is_secret_key {
                let after_key = skip_json_ws(bytes, j + 1);
                if after_key < bytes.len() && bytes[after_key] == b':' {
                    let val_pos = skip_json_ws(bytes, after_key + 1);
                    if val_pos < bytes.len() && bytes[val_pos] == b'"' {
                        if let Some(v) = scan_json_string_end(bytes, val_pos) {
                            let val_start = val_pos + 1;
                            out.push_str(&input[i..val_start]);
                            if v > val_start {
                                out.push_str("REDACTED");
                            }
                            out.push('"');
                            i = v + 1;
                            continue;
                        } else {
                            unclosed_eof = true;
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
                            if bytes[k] == b'"' {
                                if let Some(elem_end) = scan_json_string_end(bytes, k) {
                                    out.push('"');
                                    if elem_end > k + 1 {
                                        out.push_str("REDACTED");
                                    }
                                    out.push('"');
                                    k = elem_end + 1;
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
                                    unclosed_eof = true;
                                    break;
                                }
                            }
                            break;
                        }
                        i = k;
                        continue;
                    }
                }
            }
            out.push_str(&input[i..=j]);
            i = j + 1;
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
                        while i < bytes.len()
                            && bytes[i] != b'"'
                            && !matches!(bytes[i], b'\r' | b'\n')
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
        let rest = &raw[i..];
        let matched = ["/auth/invites/", "/invite/"].iter().find_map(|prefix| {
            let plen = prefix.len();
            (rest.len() >= plen
                && rest.is_char_boundary(plen)
                && rest[..plen].eq_ignore_ascii_case(prefix))
            .then_some(plen)
        });
        if let Some(plen) = matched {
            out.push_str(&rest[..plen]);
            i += plen;
            let seg_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(
                    bytes[i],
                    b'/' | b'?' | b'#' | b'"' | b'\'' | b',' | b';' | b')' | b'}' | b']'
                )
            {
                i += 1;
            }
            if i > seg_start {
                out.push_str("REDACTED");
            }
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

//! BitTorrent v1/v2 bencode and `magnet:` URI infohash extraction and normalization.
//!
//! Owns `extract_torrent_infohash`, `extract_magnet_infohash`, `normalize_infohash`, strict
//! depth-bounded bencode walking, and RFC 4648 base32 decoding. Does *not* perform HTTP or
//! filesystem I/O (`downloads::payload`).
//! Invariants: prefers v1 SHA-1 (`pieces` / `urn:btih:`) over v2 SHA-256 (`file tree` /
//! `urn:btmh:1220`) on hybrid torrents so 40-char download client hashes match reliably.

use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use super::payload::starts_with_ascii_ci;

/// Extract lowercase hex BitTorrent infohash from raw bencoded `.torrent` bytes (`info` dict).
/// Returns v1 SHA-1 hex (40 chars) for standard/hybrid torrents, or v2 SHA-256 hex (64 chars)
/// for v2-only torrents without `pieces`. Returns `None` if the bencode structure is invalid.
pub fn extract_torrent_infohash(bytes: &[u8]) -> Option<String> {
    let info_slice = find_top_level_info_slice(bytes)?;
    // If the `info` dict contains `6:pieces`, compute v1 SHA-1; otherwise check for v2 `file tree`.
    let has_v1_pieces = info_dict_has_key(info_slice, b"pieces");
    if has_v1_pieces || !info_dict_has_key(info_slice, b"file tree") {
        let mut h = Sha1::new();
        h.update(info_slice);
        Some(hex::encode(h.finalize()))
    } else {
        let mut h = Sha256::new();
        h.update(info_slice);
        Some(hex::encode(h.finalize()))
    }
}

fn find_top_level_info_slice(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.first() != Some(&b'd') || bytes.len() < 4 {
        return None;
    }
    let mut pos = 1usize;
    let mut found: Option<&[u8]> = None;
    while pos < bytes.len() {
        if bytes[pos] == b'e' {
            return found;
        }
        let key = parse_bencode_byte_string(bytes, &mut pos)?;
        let val_start = pos;
        skip_bencode_value(bytes, &mut pos, 0)?;
        if key == b"info" && bytes.get(val_start) == Some(&b'd') {
            found = Some(&bytes[val_start..pos]);
        }
    }
    None
}

fn info_dict_has_key(dict_bytes: &[u8], target: &[u8]) -> bool {
    if dict_bytes.first() != Some(&b'd') {
        return false;
    }
    let mut pos = 1usize;
    while pos < dict_bytes.len() {
        if dict_bytes[pos] == b'e' {
            return false;
        }
        let Some(key) = parse_bencode_byte_string(dict_bytes, &mut pos) else {
            return false;
        };
        if key == target {
            return true;
        }
        if skip_bencode_value(dict_bytes, &mut pos, 0).is_none() {
            return false;
        }
    }
    false
}

fn parse_bencode_byte_string<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let colon_rel = bytes[*pos..].iter().position(|&b| b == b':')?;
    let len_str = std::str::from_utf8(&bytes[*pos..*pos + colon_rel]).ok()?;
    if len_str.is_empty() || !len_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let len: usize = len_str.parse().ok()?;
    let start = (*pos).checked_add(colon_rel + 1)?;
    let end = start.checked_add(len)?;
    if end > bytes.len() {
        return None;
    }
    *pos = end;
    Some(&bytes[start..end])
}

fn skip_bencode_value(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<()> {
    if depth >= 32 || *pos >= bytes.len() {
        return None;
    }
    match bytes[*pos] {
        b'i' => {
            *pos += 1;
            let end_rel = bytes[*pos..].iter().position(|&b| b == b'e')?;
            if end_rel == 0 {
                return None;
            }
            let num = &bytes[*pos..*pos + end_rel];
            let digits = if num[0] == b'-' {
                if num.len() < 2 || num[1] == b'0' {
                    return None;
                }
                &num[1..]
            } else {
                if num.len() > 1 && num[0] == b'0' {
                    return None;
                }
                num
            };
            if !digits.iter().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *pos += end_rel + 1;
            Some(())
        }
        b'l' => {
            *pos += 1;
            while *pos < bytes.len() {
                if bytes[*pos] == b'e' {
                    *pos += 1;
                    return Some(());
                }
                skip_bencode_value(bytes, pos, depth + 1)?;
            }
            None
        }
        b'd' => {
            *pos += 1;
            while *pos < bytes.len() {
                if bytes[*pos] == b'e' {
                    *pos += 1;
                    return Some(());
                }
                parse_bencode_byte_string(bytes, pos)?;
                skip_bencode_value(bytes, pos, depth + 1)?;
            }
            None
        }
        b'0'..=b'9' => {
            parse_bencode_byte_string(bytes, pos)?;
            Some(())
        }
        _ => None,
    }
}

/// Extract a lowercase hex BitTorrent infohash from a `magnet:` URI when present.
/// Supports 40-char SHA1 hex, 32-char SHA1 base32 (`xt=urn:btih:...`), and 64-char SHA256 hex (`xt=urn:btmh:1220...`).
/// Prefers `urn:btih:` over `urn:btmh:` on hybrid v1/v2 magnets so 40-char client hashes match.
pub fn extract_magnet_infohash(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if !starts_with_ascii_ci(trimmed, b"magnet:") {
        return None;
    }
    let query = trimmed.split_once('?')?.1;
    let mut v2_fallback: Option<String> = None;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if !k.eq_ignore_ascii_case("xt") {
            continue;
        }
        let decoded = url::form_urlencoded::parse(format!("v={v}").as_bytes())
            .next()
            .map(|(_, val)| val.into_owned())
            .unwrap_or_else(|| v.to_string());
        let lower = decoded.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("urn:btih:") {
            let hash = rest.trim();
            if hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(hash.to_string());
            }
            if hash.len() == 32
                && let Some(bytes) = decode_base32(hash)
                && bytes.len() == 20
            {
                return Some(bytes.iter().map(|b| format!("{b:02x}")).collect());
            }
        } else if let Some(rest) = lower.strip_prefix("urn:btmh:1220") {
            let hash = rest.trim();
            if hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && v2_fallback.is_none()
            {
                v2_fallback = Some(hash.to_string());
            }
        }
    }
    v2_fallback
}

/// Normalize a standalone torrent infohash (`40`-char hex SHA1, `64`-char hex SHA256,
/// or `32`-char RFC 4648 base32 SHA1 decoded to lowercase 40-char hex).
pub(crate) fn normalize_infohash(raw: &str) -> Option<String> {
    let hash = raw.trim();
    if (hash.len() == 40 || hash.len() == 64) && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(hash.to_ascii_lowercase());
    }
    if hash.len() == 32
        && let Some(bytes) = decode_base32(hash)
        && bytes.len() == 20
    {
        return Some(bytes.iter().map(|b| format!("{b:02x}")).collect());
    }
    None
}

fn decode_base32(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 5) / 8);
    let mut buffer: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        let val = match b {
            b'a'..=b'z' => b - b'a',
            b'A'..=b'Z' => b - b'A',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

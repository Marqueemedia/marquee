//! BitTorrent v1/v2 bencode and `magnet:` URI infohash extraction and normalization.
//!
//! Owns `extract_torrent_infohash`, `extract_magnet_infohash`, `normalize_infohash`, strict
//! depth-bounded bencode walking, and RFC 4648 base32 decoding. Does *not* perform HTTP or
//! filesystem I/O (`downloads::payload`).
//! Invariants: prefers v1 SHA-1 (`pieces` / `urn:btih:`) over v2 SHA-256 (`file tree` /
//! `urn:btmh:1220`) on hybrid torrents so 40-char download client hashes match reliably.

use anyhow::{Result, bail};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use super::payload::starts_with_ascii_ci;

/// Validates a torrent infohash string for download-client RPC calls.
/// Requires 40-char (v1) or 64-char (v2) ASCII hex; optionally truncates 64-char v2 hashes to
/// their 40-char client prefix and normalizes casing (lowercase by default, uppercase for rTorrent).
pub fn validate_torrent_hash(
    raw: &str,
    truncate_v2_to_40: bool,
    uppercase: bool,
) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        bail!("Invalid torrent hash: must be a non-empty 40- or 64-char hex string");
    }
    if !(trimmed.len() == 40 || trimmed.len() == 64)
        || !trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        bail!("Invalid torrent hash: expected 40- or 64-char ASCII hex");
    }
    let slice = if truncate_v2_to_40 && trimmed.len() == 64 {
        &trimmed[..40]
    } else {
        trimmed
    };
    Ok(if uppercase {
        slice.to_ascii_uppercase()
    } else {
        slice.to_ascii_lowercase()
    })
}

/// Extract lowercase hex BitTorrent infohash from raw bencoded `.torrent` bytes (`info` dict).
/// Returns v1 SHA-1 hex (40 chars) for standard/hybrid torrents, or v2 SHA-256 hex (64 chars)
/// for v2-only torrents without `pieces`. Returns `None` if the bencode structure is invalid.
pub fn extract_torrent_infohash(bytes: &[u8]) -> Option<String> {
    let info_slice = find_top_level_info_slice(bytes)?;
    let has_v1_pieces = info_dict_has_key(info_slice, b"pieces");
    let has_v2_file_tree = info_dict_has_key(info_slice, b"file tree");
    if !has_v1_pieces && !has_v2_file_tree {
        return None;
    }
    if has_v1_pieces {
        let mut h = Sha1::new();
        h.update(info_slice);
        Some(hex::encode(h.finalize()))
    } else {
        let mut h = Sha256::new();
        h.update(info_slice);
        Some(hex::encode(h.finalize()))
    }
}

/// Extract the display/output `name` (`name.utf-8` preferred over `name`) from raw bencoded
/// `.torrent` bytes. Rejects empty strings, control characters, path traversal (`..`), and
/// strings composed solely of path separators.
pub fn extract_torrent_name(bytes: &[u8]) -> Option<String> {
    let info_slice = find_top_level_info_slice(bytes)?;
    let raw_name = find_info_dict_byte_string(info_slice, b"name.utf-8")
        .or_else(|| find_info_dict_byte_string(info_slice, b"name"))?;
    let name = std::str::from_utf8(raw_name).ok()?.trim();
    if name.is_empty()
        || name.chars().any(char::is_control)
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
    {
        return None;
    }
    Some(name.to_string())
}

fn find_info_dict_byte_string<'a>(dict_bytes: &'a [u8], target: &[u8]) -> Option<&'a [u8]> {
    if dict_bytes.first() != Some(&b'd') {
        return None;
    }
    let mut pos = 1usize;
    while pos < dict_bytes.len() {
        if dict_bytes[pos] == b'e' {
            return None;
        }
        let key = parse_bencode_byte_string(dict_bytes, &mut pos)?;
        if key == target {
            return parse_bencode_byte_string(dict_bytes, &mut pos);
        }
        skip_bencode_value(dict_bytes, &mut pos, 0)?;
    }
    None
}

fn find_top_level_info_slice(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.first() != Some(&b'd') || bytes.len() < 4 {
        return None;
    }
    let mut pos = 1usize;
    let mut found: Option<&[u8]> = None;
    while pos < bytes.len() {
        if bytes[pos] == b'e' {
            pos += 1;
            return (pos == bytes.len()).then_some(found).flatten();
        }
        let key = parse_bencode_byte_string(bytes, &mut pos)?;
        let val_start = pos;
        skip_bencode_value(bytes, &mut pos, 0)?;
        if key == b"info" {
            if found.is_some() || bytes.get(val_start) != Some(&b'd') {
                return None;
            }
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
    if len_str.is_empty()
        || !len_str.bytes().all(|b| b.is_ascii_digit())
        || (len_str.len() > 1 && len_str.starts_with('0'))
    {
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
    if depth >= 64 || *pos >= bytes.len() {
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
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let query = without_frag.split_once('?')?.1;
    let mut v2_fallback: Option<String> = None;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        let is_xt = k.eq_ignore_ascii_case("xt")
            || k.len() > 3
                && k[..3].eq_ignore_ascii_case("xt.")
                && k[3..].bytes().all(|b| b.is_ascii_digit());
        if !is_xt {
            continue;
        }
        let lower = v.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("urn:btih:") {
            let hash = rest.trim();
            if hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(hash.to_string());
            }
            if hash.len() == 32
                && let Some(bytes) = decode_base32(hash)
                && bytes.len() == 20
            {
                return Some(hex::encode(bytes));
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
pub fn normalize_infohash(raw: &str) -> Option<String> {
    let hash = raw.trim();
    if (hash.len() == 40 || hash.len() == 64) && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(hash.to_ascii_lowercase());
    }
    if hash.len() == 32
        && let Some(bytes) = decode_base32(hash)
        && bytes.len() == 20
    {
        return Some(hex::encode(bytes));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloads::validate_download_url;

    #[test]
    fn extracts_hex_base32_indexed_and_fragment_magnet_infohash() {
        let hex_magnet = "magnet:?xt=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567&dn=Movie";
        assert_eq!(
            extract_magnet_infohash(hex_magnet).as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        let frag_magnet =
            "magnet:?xt.1=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567#section";
        assert_eq!(
            extract_magnet_infohash(frag_magnet).as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );

        let b32_padded = "magnet:?xt=urn:btih:AEBAGBAFAYDQQCIKBMGA2DQPCA======&dn=Movie";
        assert!(extract_magnet_infohash(b32_padded).is_none());

        let b32_exact = "magnet:?xt=urn:btih:AEBAGBAFAYDQQCIKBMGA2DQPCAIREEYU";
        assert_eq!(extract_magnet_infohash(b32_exact).unwrap().len(), 40);

        assert!(validate_download_url(hex_magnet, true).is_ok());
        assert!(validate_download_url("magnet:?xt=urn:btih:", true).is_err());
        assert!(validate_download_url("magnet:?dn=NoHash", true).is_err());
    }

    #[test]
    fn bencode_parser_rejects_malformed_empty_and_duplicate_info() {
        let valid = b"d4:infod6:lengthi1234e4:name4:test6:pieces20:01234567890123456789ee";
        assert!(extract_torrent_infohash(valid).is_some());

        let empty_info = b"d4:infodee";
        assert!(extract_torrent_infohash(empty_info).is_none());

        let bad_int = b"d4:infod6:lengthiNOTANUMe4:name4:test6:pieces20:01234567890123456789ee";
        assert!(extract_torrent_infohash(bad_int).is_none());

        let neg_zero = b"d4:infod6:lengthi-0e4:name4:test6:pieces20:01234567890123456789ee";
        assert!(extract_torrent_infohash(neg_zero).is_none());

        let leading_zero = b"d04:infod6:pieces20:01234567890123456789ee";
        assert!(extract_torrent_infohash(leading_zero).is_none());

        let dup_info =
            b"d4:infod6:pieces20:01234567890123456789e4:infod6:pieces20:01234567890123456789ee";
        assert!(extract_torrent_infohash(dup_info).is_none());

        let trailing = b"d4:infod6:pieces20:01234567890123456789eejunk";
        assert!(extract_torrent_infohash(trailing).is_none());
    }

    #[test]
    fn validate_torrent_hash_handles_v1_v2_truncation_and_case() {
        let v1 = "0123456789ABCDEF0123456789abcdef01234567";
        assert_eq!(validate_torrent_hash(v1, true, false).unwrap(), v1.to_ascii_lowercase());
        assert_eq!(validate_torrent_hash(v1, true, true).unwrap(), v1.to_ascii_uppercase());

        let v2 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(validate_torrent_hash(v2, true, false).unwrap().len(), 40);
        assert_eq!(validate_torrent_hash(v2, false, false).unwrap().len(), 64);

        assert!(validate_torrent_hash("all", true, false).is_err());
        assert!(validate_torrent_hash("abc", true, false).is_err());
    }

    #[test]
    fn extract_torrent_name_prefers_utf8_and_rejects_traversal() {
        let standard =
            b"d4:infod4:name10:Movie.20256:pieces20:01234567890123456789ee";
        assert_eq!(extract_torrent_name(standard).as_deref(), Some("Movie.2025"));

        let utf8 =
            b"d4:infod4:name5:ascii10:name.utf-811:Movie.UTF-86:pieces20:01234567890123456789ee";
        assert_eq!(extract_torrent_name(utf8).as_deref(), Some("Movie.UTF-8"));

        let traversal = b"d4:infod4:name7:../evil6:pieces20:01234567890123456789ee";
        assert!(extract_torrent_name(traversal).is_none());
    }
}

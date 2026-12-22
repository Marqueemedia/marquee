//! rTorrent XML-RPC download client adapter.
//!
//! Owns XML-RPC 1.0 request serialization and `quick_xml` response parsing for `system.client_version`,
//! `load.raw_start`/`load.start`, `d.multicall2` queue polling, file listing, and `d.erase`.
//! Does *not* own torrent prefetch (`downloads::payload`) or CDH orchestration (`marquee-core`).
//! Quirks: strips illegal XML 1.0 control characters on encode; supports optional Basic Auth;
//! does *not* support API-driven `seed_relocate_path` relocation.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use quick_xml::{Reader, events::Event};

use marquee_domain::{DownloadClientType, DownloadProtocol};

use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, TorrentFileEntry,
    extract_magnet_infohash, extract_torrent_infohash,
};
use crate::http::{DEFAULT_MAX_RESPONSE_BYTES, read_limited_text, redact_url_secrets};

#[derive(Debug, Clone, PartialEq)]
enum XmlVal {
    Str(String),
    Int(i64),
    Bool(bool),
    Array(Vec<XmlVal>),
    Nil,
}

impl XmlVal {
    fn as_str(&self) -> String {
        match self {
            XmlVal::Str(s) => s.clone(),
            XmlVal::Int(n) => n.to_string(),
            XmlVal::Bool(b) => b.to_string(),
            XmlVal::Array(_) | XmlVal::Nil => String::new(),
        }
    }

    fn as_i64(&self) -> i64 {
        match self {
            XmlVal::Int(n) => *n,
            XmlVal::Str(s) => s.trim().parse::<i64>().unwrap_or(0),
            XmlVal::Bool(b) => i64::from(*b),
            XmlVal::Array(_) | XmlVal::Nil => 0,
        }
    }
}

fn is_valid_xml10_char(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r')
        || ('\u{20}'..='\u{D7FF}').contains(&ch)
        || ('\u{E000}'..='\u{FFFD}').contains(&ch)
        || ('\u{10000}'..='\u{10FFFF}').contains(&ch)
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars().filter(|&c| is_valid_xml10_char(c)) {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

enum XmlParam<'a> {
    Str(&'a str),
    Base64(String),
}

fn build_xmlrpc_call_typed(method: &str, params: &[XmlParam<'_>]) -> String {
    let mut xml = format!(
        "<?xml version=\"1.0\"?><methodCall><methodName>{}</methodName><params>",
        xml_escape(method)
    );
    for p in params {
        match p {
            XmlParam::Str(s) => {
                xml.push_str("<param><value><string>");
                xml.push_str(&xml_escape(s));
                xml.push_str("</string></value></param>");
            }
            XmlParam::Base64(b64) => {
                xml.push_str("<param><value><base64>");
                xml.push_str(b64);
                xml.push_str("</base64></value></param>");
            }
        }
    }
    xml.push_str("</params></methodCall>");
    xml
}

const MAX_XMLRPC_DEPTH: usize = 16;

fn parse_xmlrpc_response(xml: &str) -> Result<Result<XmlVal, String>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut in_fault = false;

    enum Frame {
        Array(Vec<XmlVal>),
        Struct(Vec<(Option<String>, XmlVal)>, Option<String>),
        TypedValue(String, String),
        BareValue(String),
    }

    let mut stack: Vec<Frame> = Vec::new();
    let mut top_value: Option<XmlVal> = None;
    let mut in_name = false;
    let mut current_name = String::new();

    let push_completed = |val: XmlVal, stack: &mut Vec<Frame>, top: &mut Option<XmlVal>| {
        if let Some(parent) = stack.last_mut() {
            match parent {
                Frame::Array(items) => items.push(val),
                Frame::Struct(entries, pending_key) => {
                    entries.push((pending_key.take(), val));
                }
                _ => {
                    // Inner typed value completes an enclosing BareValue frame when popped next.
                    *top = Some(val);
                }
            }
        } else {
            *top = Some(val);
        }
    };

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let name = e.name().as_ref().to_string();
                if name.eq_ignore_ascii_case("fault") {
                    in_fault = true;
                } else if name.eq_ignore_ascii_case("value") {
                    if stack.len() >= MAX_XMLRPC_DEPTH * 2 {
                        bail!("XML-RPC nesting depth exceeded {MAX_XMLRPC_DEPTH}");
                    }
                    stack.push(Frame::BareValue(String::new()));
                } else if name.eq_ignore_ascii_case("array") {
                    if stack.len() >= MAX_XMLRPC_DEPTH * 2 {
                        bail!("XML-RPC nesting depth exceeded {MAX_XMLRPC_DEPTH}");
                    }
                    stack.push(Frame::Array(Vec::new()));
                } else if name.eq_ignore_ascii_case("struct") {
                    if stack.len() >= MAX_XMLRPC_DEPTH * 2 {
                        bail!("XML-RPC nesting depth exceeded {MAX_XMLRPC_DEPTH}");
                    }
                    stack.push(Frame::Struct(Vec::new(), None));
                } else if name.eq_ignore_ascii_case("name") {
                    in_name = true;
                    current_name.clear();
                } else if matches!(
                    name.to_ascii_lowercase().as_str(),
                    "string" | "i4" | "int" | "i8" | "ex:i8" | "boolean" | "double" | "base64"
                ) {
                    if stack.len() >= MAX_XMLRPC_DEPTH * 2 {
                        bail!("XML-RPC nesting depth exceeded {MAX_XMLRPC_DEPTH}");
                    }
                    stack.push(Frame::TypedValue(name, String::new()));
                }
            }
            Ok(Event::Empty(ref e)) => {
                let name = e.name().as_ref().to_string();
                let lower = name.to_ascii_lowercase();
                if matches!(lower.as_str(), "string" | "nil" | "array") {
                    let val = match lower.as_str() {
                        "string" => XmlVal::Str(String::new()),
                        "array" => XmlVal::Array(Vec::new()),
                        _ => XmlVal::Nil,
                    };
                    if matches!(stack.last(), Some(Frame::BareValue(_))) {
                        stack.pop();
                    }
                    push_completed(val, &mut stack, &mut top_value);
                } else if lower == "value" {
                    push_completed(XmlVal::Str(String::new()), &mut stack, &mut top_value);
                }
            }
            Ok(Event::Text(ref e)) => {
                let text = e.as_ref();
                if in_name {
                    current_name.push_str(text);
                } else if let Some(frame) = stack.last_mut() {
                    match frame {
                        Frame::TypedValue(_, acc) => acc.push_str(text),
                        Frame::BareValue(acc) => acc.push_str(text),
                        _ => {}
                    }
                }
            }
            Ok(Event::CData(ref e)) => {
                let text = e.as_ref();
                if in_name {
                    current_name.push_str(text);
                } else if let Some(frame) = stack.last_mut() {
                    match frame {
                        Frame::TypedValue(_, acc) => acc.push_str(text),
                        Frame::BareValue(acc) => acc.push_str(text),
                        _ => {}
                    }
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                let resolved = match e.resolve_char_ref() {
                    Ok(Some(ch)) => ch.to_string(),
                    _ => match e.as_ref() {
                        "lt" => "<".to_string(),
                        "gt" => ">".to_string(),
                        "amp" => "&".to_string(),
                        "quot" => "\"".to_string(),
                        "apos" => "'".to_string(),
                        _ => String::new(),
                    },
                };
                if in_name {
                    current_name.push_str(&resolved);
                } else if let Some(frame) = stack.last_mut() {
                    match frame {
                        Frame::TypedValue(_, acc) => acc.push_str(&resolved),
                        Frame::BareValue(acc) => acc.push_str(&resolved),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let name = e.name().as_ref().to_string();
                let lower = name.to_ascii_lowercase();
                if lower == "name" {
                    in_name = false;
                    if let Some(Frame::Struct(_, pending_key)) = stack.last_mut() {
                        *pending_key = Some(current_name.trim().to_string());
                    }
                } else if matches!(
                    lower.as_str(),
                    "string" | "i4" | "int" | "i8" | "ex:i8" | "boolean" | "double" | "base64"
                ) {
                    if let Some(Frame::TypedValue(tag, acc)) = stack.pop() {
                        let val = match tag.to_ascii_lowercase().as_str() {
                            "i4" | "int" | "i8" | "ex:i8" => {
                                XmlVal::Int(acc.trim().parse::<i64>().unwrap_or(0))
                            }
                            "boolean" => XmlVal::Bool(matches!(acc.trim(), "1" | "true")),
                            _ => XmlVal::Str(acc),
                        };
                        if matches!(stack.last(), Some(Frame::BareValue(_))) {
                            stack.pop();
                        }
                        push_completed(val, &mut stack, &mut top_value);
                    }
                } else if name.eq_ignore_ascii_case("array") {
                    if let Some(Frame::Array(items)) = stack.pop() {
                        if matches!(stack.last(), Some(Frame::BareValue(_))) {
                            stack.pop();
                        }
                        push_completed(XmlVal::Array(items), &mut stack, &mut top_value);
                    }
                } else if name.eq_ignore_ascii_case("struct") {
                    if let Some(Frame::Struct(entries, _)) = stack.pop() {
                        let summary = entries
                            .into_iter()
                            .filter_map(|(k, v)| match k.as_deref() {
                                Some("faultString") => Some(v.as_str()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join(": ");
                        if matches!(stack.last(), Some(Frame::BareValue(_))) {
                            stack.pop();
                        }
                        push_completed(XmlVal::Str(summary), &mut stack, &mut top_value);
                    }
                } else if name.eq_ignore_ascii_case("value")
                    && matches!(stack.last(), Some(Frame::BareValue(_)))
                    && let Some(Frame::BareValue(acc)) = stack.pop()
                {
                    let val = XmlVal::Str(acc.trim().to_string());
                    push_completed(val, &mut stack, &mut top_value);
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => bail!("Malformed rTorrent XML-RPC response: {err}"),
            _ => {}
        }
        buf.clear();
    }

    let parsed = top_value.context("XML-RPC response contained no <value>")?;
    if in_fault {
        let msg = parsed.as_str();
        return Ok(Err(if msg.is_empty() {
            "XML-RPC fault".to_string()
        } else {
            msg
        }));
    }
    Ok(Ok(parsed))
}

async fn xmlrpc_call_typed(
    http: &reqwest::Client,
    conn: &ClientConnection,
    method: &str,
    params: &[XmlParam<'_>],
) -> Result<XmlVal> {
    let url = conn.base_url.trim().to_string();
    let payload = build_xmlrpc_call_typed(method, params);

    let mut req = http
        .post(&url)
        .header("Content-Type", "text/xml")
        .body(payload);
    if let Some(user) = conn.username.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        req = req.basic_auth(user, conn.secret.as_deref());
    }

    let res = req
        .send()
        .await
        .map_err(|e| e.without_url())
        .with_context(|| {
            format!(
                "rTorrent XML-RPC request '{method}' failed at {}",
                redact_url_secrets(&url)
            )
        })?;

    if !res.status().is_success() {
        bail!("rTorrent XML-RPC returned HTTP {}", res.status());
    }

    let body = read_limited_text(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Failed to read rTorrent XML-RPC response")?;

    match parse_xmlrpc_response(&body)
        .with_context(|| format!("Failed to parse rTorrent XML-RPC response for '{method}'"))?
    {
        Ok(val) => Ok(val),
        Err(fault) => bail!("rTorrent XML-RPC fault on '{method}': {fault}"),
    }
}

async fn xmlrpc_call(
    http: &reqwest::Client,
    conn: &ClientConnection,
    method: &str,
    params: &[&str],
) -> Result<XmlVal> {
    let typed: Vec<XmlParam<'_>> = params.iter().copied().map(XmlParam::Str).collect();
    xmlrpc_call_typed(http, conn, method, &typed).await
}

pub async fn test(http: &reqwest::Client, conn: &ClientConnection) -> Result<ClientTestResult> {
    let version = xmlrpc_call(http, conn, "system.client_version", &[])
        .await?
        .as_str()
        .trim()
        .to_string();
    let version_opt = (!version.is_empty()).then_some(version.clone());
    Ok(ClientTestResult {
        ok: true,
        client_type: DownloadClientType::Rtorrent,
        version: version_opt,
        message: if version.is_empty() {
            "Connected to rTorrent XML-RPC".to_string()
        } else {
            format!("Connected to rTorrent {version}")
        },
    })
}

/// Strictly validate an inline category token passed to `d.custom1.set=...` to prevent
/// rTorrent command substitution (`$execute2=...`, `,`, `{`, `}`, whitespace, etc.).
fn validate_inline_category(raw: &str) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!(
            "Invalid rTorrent category '{trimmed}': only ASCII letters, digits, '-', '_', and '.' are allowed"
        );
    }
    Ok(Some(trimmed.to_string()))
}

fn validate_rtorrent_hash(external_id: &str) -> Result<&str> {
    let trimmed = external_id.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("Invalid rTorrent infohash '{external_id}'");
    }
    Ok(trimmed)
}

pub async fn add_download(
    http: &reqwest::Client,
    conn: &ClientConnection,
    add: &AddDownloadRequest,
) -> Result<Option<String>> {
    let safe_cat = validate_inline_category(&add.category)?;
    let cat_cmd = safe_cat.map(|c| format!("d.custom1.set={c}"));

    if let Some(bytes) = &add.torrent_bytes {
        let method = if add.paused {
            "load.raw"
        } else {
            "load.raw_start"
        };
        let mut params: Vec<XmlParam<'_>> = vec![
            XmlParam::Str(""),
            XmlParam::Base64(BASE64_STANDARD.encode(bytes)),
        ];
        if let Some(ref cmd) = cat_cmd {
            params.push(XmlParam::Str(cmd.as_str()));
        }
        xmlrpc_call_typed(http, conn, method, &params).await?;
    } else {
        let valid_url = crate::downloads::validate_download_url(&add.download_url, true)?;
        let method = if add.paused {
            "load.normal"
        } else {
            "load.start"
        };
        let mut params: Vec<&str> = vec!["", valid_url];
        if let Some(ref cmd) = cat_cmd {
            params.push(cmd.as_str());
        }
        xmlrpc_call(http, conn, method, &params).await?;
    }

    let external_id = add
        .torrent_bytes
        .as_deref()
        .and_then(extract_torrent_infohash)
        .or_else(|| extract_magnet_infohash(&add.download_url));
    Ok(external_id)
}

pub async fn fetch_queue(
    http: &reqwest::Client,
    conn: &ClientConnection,
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    let val = xmlrpc_call(
        http,
        conn,
        "d.multicall2",
        &[
            "",
            "main",
            "d.hash=",
            "d.name=",
            "d.custom1=",
            "d.size_bytes=",
            "d.left_bytes=",
            "d.down.rate=",
            "d.ratio=",
            "d.complete=",
            "d.is_active=",
            "d.directory=",
            "d.base_path=",
            "d.message=",
            "d.hashing=",
            "d.is_meta=",
            "d.peers_complete=",
            "d.timestamp.finished=",
        ],
    )
    .await?;

    let XmlVal::Array(rows) = val else {
        return Ok(Vec::new());
    };

    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let XmlVal::Array(cols) = row else {
            continue;
        };
        if cols.len() < 12 {
            continue;
        }
        let hash = cols[0].as_str();
        let name = cols[1].as_str();
        let category = cols[2].as_str().trim().to_string();
        let size_bytes = cols[3].as_i64().max(0) as u64;
        let left_bytes = cols[4].as_i64().max(0) as u64;
        let down_rate = cols[5].as_i64().max(0) as u64;
        let ratio_permille = cols[6].as_i64();
        let complete = cols[7].as_i64() == 1;
        let is_active = cols[8].as_i64() == 1;
        let directory = cols[9].as_str();
        let base_path = cols[10].as_str();
        let message = cols[11].as_str().trim().to_string();
        let hashing = cols.get(12).is_some_and(|v| v.as_i64() > 0);
        let is_meta = cols.get(13).is_some_and(|v| v.as_i64() == 1);
        let seeder_count = cols
            .get(14)
            .map(|v| v.as_i64())
            .filter(|&n| n >= 0)
            .map(|n| n as i32);
        let finished_ts = cols.get(15).map(XmlVal::as_i64).unwrap_or(0);
        let seed_time_secs = if complete && finished_ts > 0 && now_unix >= finished_ts {
            Some(now_unix - finished_ts)
        } else {
            None
        };

        let progress_pct = if size_bytes > 0 {
            (((size_bytes.saturating_sub(left_bytes)) as f64 / size_bytes as f64) * 100.0)
                .clamp(0.0, 100.0)
        } else if complete {
            100.0
        } else {
            0.0
        };

        let status = if is_fatal_rtorrent_message(&message, complete, is_active) {
            "failed"
        } else if hashing {
            "verifying"
        } else if complete && is_active {
            "seeding"
        } else if complete {
            "completed"
        } else if !is_active {
            "paused"
        } else {
            "downloading"
        };

        let output_path = resolve_output_path(&base_path, &directory, &name);

        let eta_seconds = if down_rate > 0 && left_bytes > 0 {
            Some((left_bytes / down_rate) as i64)
        } else {
            None
        };

        out.push(QueueItem {
            client_id: client_id.to_string(),
            client_name: client_name.to_string(),
            client_type: DownloadClientType::Rtorrent,
            protocol: DownloadProtocol::Torrent,
            external_id: hash,
            title: name,
            category: (!category.is_empty()).then_some(category),
            labels: Vec::new(),
            status: status.to_string(),
            status_detail: None,
            size_bytes,
            remaining_bytes: left_bytes,
            progress_pct,
            download_speed_bps: down_rate,
            eta_seconds,
            seed_ratio: (ratio_permille >= 0).then_some(ratio_permille as f64 / 1000.0),
            seed_time_secs,
            is_metadata_stalled: is_meta && is_active,
            is_stalled: !complete && !hashing && !is_meta && is_active && down_rate == 0,
            seeder_count,
            remote_output_path: output_path,
            mapped_output_path: None,
            error_message: (status == "failed").then_some(message),
        });
    }

    Ok(out)
}

pub async fn remove_download(
    http: &reqwest::Client,
    conn: &ClientConnection,
    external_id: &str,
    delete_files: bool,
) -> Result<()> {
    let hash = validate_rtorrent_hash(external_id)?;
    if delete_files {
        tracing::warn!(
            hash,
            "rTorrent XML-RPC d.erase removes the torrent from the client without deleting local files on disk"
        );
    }
    xmlrpc_call(http, conn, "d.erase", &[hash]).await?;
    Ok(())
}

pub async fn fetch_torrent_files(
    http: &reqwest::Client,
    conn: &ClientConnection,
    external_id: &str,
) -> Result<Vec<TorrentFileEntry>> {
    let hash = validate_rtorrent_hash(external_id)?;
    let val = xmlrpc_call(http, conn, "f.multicall", &[hash, "", "f.path=", "f.size_bytes="]).await?;

    let XmlVal::Array(rows) = val else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let XmlVal::Array(cols) = row else {
            continue;
        };
        if cols.len() >= 2 {
            out.push(TorrentFileEntry {
                path: cols[0].as_str(),
                size_bytes: cols[1].as_i64().max(0) as u64,
            });
        }
    }
    Ok(out)
}

pub async fn relocate_download(
    _http: &reqwest::Client,
    _conn: &ClientConnection,
    _external_id: &str,
    _destination_path: &str,
) -> Result<()> {
    bail!("rTorrent XML-RPC relocate is unsupported (d.directory.set updates metadata without moving existing files)")
}

fn resolve_output_path(base_path: &str, directory: &str, name: &str) -> Option<String> {
    let primary = base_path.trim();
    if !primary.is_empty() {
        return Some(primary.to_string());
    }
    let dir = directory.trim();
    if dir.is_empty() {
        return None;
    }
    let leaf = name.trim();
    if leaf.is_empty()
        || leaf == "."
        || leaf == ".."
        || leaf.contains('/')
        || leaf.contains('\\')
        || leaf.contains('\0')
    {
        return None;
    }
    let sep = if dir.contains('\\') && !dir.contains('/') {
        '\\'
    } else {
        '/'
    };
    let clean_dir = dir.trim_end_matches(['/', '\\']);
    if clean_dir.is_empty() {
        Some(format!("{sep}{leaf}"))
    } else {
        Some(format!("{clean_dir}{sep}{leaf}"))
    }
}

/// Returns true for fatal local rTorrent errors (e.g. disk full / storage / hash errors)
/// or permanent release-specific tracker rejections (e.g. unregistered/deleted/banned) while
/// incomplete, while ignoring transient `Tracker:` network warnings and already-completed torrents.
fn is_fatal_rtorrent_message(message: &str, complete: bool, is_active: bool) -> bool {
    let trimmed = message.trim();
    if trimmed.is_empty() || complete {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("tracker:") {
        return crate::downloads::is_fatal_tracker_error(trimmed);
    }
    !is_active
        && (lower.contains("storage error")
            || lower.contains("no space")
            || lower.contains("disk full")
            || lower.contains("permission denied")
            || lower.contains("hash check")
            || lower.contains("error"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_tracker_warnings_and_completed_torrents_in_rtorrent_message() {
        assert!(!is_fatal_rtorrent_message(
            "Tracker: [v4 : network error: ETIMEDOUT | v6 : network error: ENETUNREACH]",
            true,
            true
        ));
        assert!(!is_fatal_rtorrent_message(
            "Tracker: [v4 : network error: ETIMEDOUT | v6 : network error: ENETUNREACH]",
            false,
            false
        ));
        assert!(is_fatal_rtorrent_message(
            "Storage error: [No space left on device]",
            false,
            false
        ));
        assert!(is_fatal_rtorrent_message(
            "Tracker: [Unregistered torrent]",
            false,
            true
        ));
        assert!(!is_fatal_rtorrent_message(
            "Tracker: [Unregistered torrent]",
            true,
            true
        ));
    }

    #[test]
    fn rejects_inline_command_injection_categories() {
        assert!(validate_inline_category("movies-4k").is_ok());
        assert!(validate_inline_category("movies,execute2={id}").is_err());
        assert!(validate_inline_category("$execute2=rm").is_err());
        assert!(validate_inline_category("movies;reboot").is_err());
        assert!(validate_inline_category("two words").is_err());
    }

    #[test]
    fn parses_nested_multicall_xmlrpc_response_with_quick_xml() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<methodResponse><params><param><value><array><data>
  <value><array><data>
    <value><string>ABC123HASH</string></value>
    <value><string>Movie.2025.1080p &amp; Bonus</string></value>
    <value><string>marquee-movies</string></value>
    <value><i8>1000000</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>1500</i8></value>
    <value><i8>1</i8></value>
    <value><i8>1</i8></value>
    <value><string>/downloads</string></value>
    <value><string>/downloads/Movie.2025.1080p</string></value>
    <value><string /></value>
  </data></array></value>
</data></array></value></param></params></methodResponse>"#;

        let val = parse_xmlrpc_response(xml)
            .expect("valid xmlrpc")
            .expect("not fault");
        let XmlVal::Array(rows) = val else {
            panic!("expected outer array");
        };
        assert_eq!(rows.len(), 1);
        let XmlVal::Array(cols) = &rows[0] else {
            panic!("expected inner array");
        };
        assert_eq!(cols[0].as_str(), "ABC123HASH");
        assert_eq!(cols[1].as_str(), "Movie.2025.1080p & Bonus");
        assert_eq!(cols[6].as_i64(), 1500);
        assert_eq!(cols[11].as_str(), "");
    }

    #[test]
    fn enforces_depth_on_arrays_structs_and_parses_cdata_and_empty_array() {
        let nested_arrays = format!(
            "<methodResponse><params><param><value>{}{}</value></param></params></methodResponse>",
            "<array>".repeat(100),
            "</array>".repeat(100)
        );
        assert!(parse_xmlrpc_response(&nested_arrays).is_err());

        let nested_structs = format!(
            "<methodResponse><params><param><value>{}{}</value></param></params></methodResponse>",
            "<struct>".repeat(100),
            "</struct>".repeat(100)
        );
        assert!(parse_xmlrpc_response(&nested_structs).is_err());

        let cdata_and_empty = r#"<methodResponse><params><param><value><array><data>
            <value><string><![CDATA[Movie & Bonus]]></string></value>
            <value><array/></value>
        </data></array></value></param></params></methodResponse>"#;
        let parsed = parse_xmlrpc_response(cdata_and_empty)
            .expect("parses cleanly")
            .expect("not fault");
        let XmlVal::Array(items) = parsed else {
            panic!("expected array");
        };
        assert_eq!(items[0].as_str(), "Movie & Bonus");
        assert!(matches!(items[1], XmlVal::Array(ref v) if v.is_empty()));
    }

    #[test]
    fn resolve_output_path_joins_directory_with_safe_name_and_rejects_unsafe_names() {
        assert_eq!(
            resolve_output_path("/downloads/Movie.2025", "/downloads", "Other").as_deref(),
            Some("/downloads/Movie.2025")
        );
        assert_eq!(
            resolve_output_path("", "/downloads/", "Movie.2025.1080p").as_deref(),
            Some("/downloads/Movie.2025.1080p")
        );
        assert_eq!(resolve_output_path("", "/downloads", ""), None);
        assert_eq!(resolve_output_path("", "/downloads", "  "), None);
        assert_eq!(resolve_output_path("", "/downloads", "."), None);
        assert_eq!(resolve_output_path("", "/downloads", ".."), None);
        assert_eq!(resolve_output_path("", "/downloads", "../escape"), None);
        assert_eq!(resolve_output_path("", "/downloads", "nested/dir"), None);
        assert_eq!(resolve_output_path("", "/downloads", r"nested\dir"), None);
        assert_eq!(resolve_output_path("", "/downloads", "bad\0name"), None);
        assert_eq!(resolve_output_path("", "", "Movie.2025"), None);
    }

    #[tokio::test]
    async fn fetch_queue_populates_seed_time_secs_from_timestamp_finished() {
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let finished_ts = now_unix - 3600;

        let xml_body = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<methodResponse><params><param><value><array><data>
  <value><array><data>
    <value><string>AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA</string></value>
    <value><string>Completed.Movie.2025</string></value>
    <value><string>movies</string></value>
    <value><i8>1000</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>1250</i8></value>
    <value><i8>1</i8></value>
    <value><i8>1</i8></value>
    <value><string>/downloads</string></value>
    <value><string>/downloads/Completed.Movie.2025</string></value>
    <value><string /></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>5</i8></value>
    <value><i8>{finished_ts}</i8></value>
  </data></array></value>
  <value><array><data>
    <value><string>BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB</string></value>
    <value><string>Downloading.Movie.2025</string></value>
    <value><string>movies</string></value>
    <value><i8>1000</i8></value>
    <value><i8>500</i8></value>
    <value><i8>100</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>1</i8></value>
    <value><string>/downloads</string></value>
    <value><string>/downloads/Downloading.Movie.2025</string></value>
    <value><string /></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>2</i8></value>
    <value><i8>0</i8></value>
  </data></array></value>
</data></array></value></param></params></methodResponse>"#
        );

        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/RPC2"))
            .and(body_string_contains("d.timestamp.finished="))
            .respond_with(ResponseTemplate::new(200).set_body_string(xml_body))
            .expect(1)
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Rtorrent,
            base_url: format!("{}/RPC2", srv.uri()),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let items = fetch_queue(&http, &conn, "1", "rTorrent").await.unwrap();
        assert_eq!(items.len(), 2);
        let seed_secs = items[0].seed_time_secs.expect("seed_time_secs populated");
        assert!((3595..=3610).contains(&seed_secs), "got {seed_secs}");
        assert_eq!(items[1].seed_time_secs, None);
    }
}

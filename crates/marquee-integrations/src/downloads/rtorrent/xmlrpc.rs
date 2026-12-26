//! XML-RPC 1.0 serializer, zero-alloc-tag `quick_xml` parser, and HTTP transport for rTorrent.
//!
//! Owns `XmlVal`, `XmlParam`, `parse_xmlrpc_response`, `xmlrpc_call`, and `xmlrpc_call_read`.
//! Does *not* own rTorrent torrent operations or status mapping (`rtorrent::mod`).
//! Invariants: strips illegal XML 1.0 control chars on encode; enforces `MAX_XMLRPC_DEPTH`;
//! handles `<ex:nil/>`, `<base64/>`, `<struct/>`, preserves `faultCode`, and redacts fault text.

use anyhow::{Context, Result, bail};
use quick_xml::{Reader, events::Event};
use reqwest::StatusCode;

use crate::downloads::ClientConnection;
use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_text, redact_secrets_in_text, redact_url_secrets,
};
use crate::resilience::HttpResilience;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum XmlVal {
    Str(String),
    Int(i64),
    Bool(bool),
    Array(Vec<XmlVal>),
    Nil,
}

impl XmlVal {
    pub(super) fn as_str(&self) -> String {
        match self {
            XmlVal::Str(s) => s.clone(),
            XmlVal::Int(n) => n.to_string(),
            XmlVal::Bool(b) => b.to_string(),
            XmlVal::Array(_) | XmlVal::Nil => String::new(),
        }
    }

    pub(super) fn as_i64(&self) -> i64 {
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

pub(super) enum XmlParam<'a> {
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

#[derive(Copy, Clone)]
enum TypedTag {
    Str,
    Int,
    Bool,
    Other,
}

fn classify_typed_tag(name: &str) -> Option<TypedTag> {
    if name.eq_ignore_ascii_case("string") {
        Some(TypedTag::Str)
    } else if name.eq_ignore_ascii_case("i4")
        || name.eq_ignore_ascii_case("int")
        || name.eq_ignore_ascii_case("i8")
        || name.eq_ignore_ascii_case("ex:i8")
    {
        Some(TypedTag::Int)
    } else if name.eq_ignore_ascii_case("boolean") {
        Some(TypedTag::Bool)
    } else if name.eq_ignore_ascii_case("double") || name.eq_ignore_ascii_case("base64") {
        Some(TypedTag::Other)
    } else {
        None
    }
}

const MAX_XMLRPC_DEPTH: usize = 16;

pub(super) fn parse_xmlrpc_response(xml: &str) -> Result<Result<XmlVal, String>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut in_fault = false;

    enum Frame {
        Array(Vec<XmlVal>),
        Struct(Vec<(Option<String>, XmlVal)>, Option<String>),
        TypedValue(TypedTag, String),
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
                let qname = e.name();
                let raw_name = qname.as_ref();
                if raw_name.eq_ignore_ascii_case("fault") {
                    in_fault = true;
                } else if raw_name.eq_ignore_ascii_case("value") {
                    if stack.len() >= MAX_XMLRPC_DEPTH * 2 {
                        bail!("XML-RPC nesting depth exceeded {MAX_XMLRPC_DEPTH}");
                    }
                    stack.push(Frame::BareValue(String::new()));
                } else if raw_name.eq_ignore_ascii_case("array") {
                    if stack.len() >= MAX_XMLRPC_DEPTH * 2 {
                        bail!("XML-RPC nesting depth exceeded {MAX_XMLRPC_DEPTH}");
                    }
                    stack.push(Frame::Array(Vec::new()));
                } else if raw_name.eq_ignore_ascii_case("struct") {
                    if stack.len() >= MAX_XMLRPC_DEPTH * 2 {
                        bail!("XML-RPC nesting depth exceeded {MAX_XMLRPC_DEPTH}");
                    }
                    stack.push(Frame::Struct(Vec::new(), None));
                } else if raw_name.eq_ignore_ascii_case("name") {
                    in_name = true;
                    current_name.clear();
                } else if let Some(tag) = classify_typed_tag(raw_name) {
                    if stack.len() >= MAX_XMLRPC_DEPTH * 2 {
                        bail!("XML-RPC nesting depth exceeded {MAX_XMLRPC_DEPTH}");
                    }
                    stack.push(Frame::TypedValue(tag, String::new()));
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qname = e.name();
                let raw_name = qname.as_ref();
                let val_opt = if raw_name.eq_ignore_ascii_case("string")
                    || raw_name.eq_ignore_ascii_case("base64")
                    || raw_name.eq_ignore_ascii_case("struct")
                {
                    Some(XmlVal::Str(String::new()))
                } else if raw_name.eq_ignore_ascii_case("array") {
                    Some(XmlVal::Array(Vec::new()))
                } else if raw_name.eq_ignore_ascii_case("nil")
                    || raw_name.eq_ignore_ascii_case("ex:nil")
                {
                    Some(XmlVal::Nil)
                } else {
                    None
                };
                if let Some(val) = val_opt {
                    if matches!(stack.last(), Some(Frame::BareValue(_))) {
                        stack.pop();
                    }
                    push_completed(val, &mut stack, &mut top_value);
                } else if raw_name.eq_ignore_ascii_case("value") {
                    push_completed(XmlVal::Str(String::new()), &mut stack, &mut top_value);
                }
            }
            Ok(Event::Text(ref e)) => {
                let text = e.as_ref();
                if in_name {
                    current_name.push_str(text);
                } else if let Some(Frame::TypedValue(_, acc) | Frame::BareValue(acc)) =
                    stack.last_mut()
                {
                    acc.push_str(text);
                }
            }
            Ok(Event::CData(ref e)) => {
                let text = e.as_ref();
                if in_name {
                    current_name.push_str(text);
                } else if let Some(Frame::TypedValue(_, acc) | Frame::BareValue(acc)) =
                    stack.last_mut()
                {
                    acc.push_str(text);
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
                } else if let Some(Frame::TypedValue(_, acc) | Frame::BareValue(acc)) =
                    stack.last_mut()
                {
                    acc.push_str(&resolved);
                }
            }
            Ok(Event::End(ref e)) => {
                let qname = e.name();
                let raw_name = qname.as_ref();
                if raw_name.eq_ignore_ascii_case("name") {
                    in_name = false;
                    if let Some(Frame::Struct(_, pending_key)) = stack.last_mut() {
                        *pending_key = Some(current_name.trim().to_string());
                    }
                } else if classify_typed_tag(raw_name).is_some() {
                    if let Some(Frame::TypedValue(tag, acc)) = stack.pop() {
                        let val = match tag {
                            TypedTag::Int => XmlVal::Int(acc.trim().parse::<i64>().unwrap_or(0)),
                            TypedTag::Bool => XmlVal::Bool(matches!(acc.trim(), "1" | "true")),
                            TypedTag::Str | TypedTag::Other => XmlVal::Str(acc),
                        };
                        if matches!(stack.last(), Some(Frame::BareValue(_))) {
                            stack.pop();
                        }
                        push_completed(val, &mut stack, &mut top_value);
                    }
                } else if raw_name.eq_ignore_ascii_case("array") {
                    if let Some(Frame::Array(items)) = stack.pop() {
                        if matches!(stack.last(), Some(Frame::BareValue(_))) {
                            stack.pop();
                        }
                        push_completed(XmlVal::Array(items), &mut stack, &mut top_value);
                    }
                } else if raw_name.eq_ignore_ascii_case("struct") {
                    if let Some(Frame::Struct(entries, _)) = stack.pop() {
                        let mut fault_string = None;
                        let mut fault_code = None;
                        for (k, v) in entries {
                            match k.as_deref() {
                                Some("faultString") => {
                                    let s = v.as_str();
                                    if !s.trim().is_empty() {
                                        fault_string = Some(s);
                                    }
                                }
                                Some("faultCode") => fault_code = Some(v.as_str()),
                                _ => {}
                            }
                        }
                        let summary = match (fault_code, fault_string) {
                            (_, Some(s)) => s,
                            (Some(c), None) => format!("faultCode {c}"),
                            (None, None) => String::new(),
                        };
                        if matches!(stack.last(), Some(Frame::BareValue(_))) {
                            stack.pop();
                        }
                        push_completed(XmlVal::Str(summary), &mut stack, &mut top_value);
                    }
                } else if raw_name.eq_ignore_ascii_case("value")
                    && matches!(stack.last(), Some(Frame::BareValue(_)))
                    && let Some(Frame::BareValue(acc)) = stack.pop()
                {
                    push_completed(XmlVal::Str(acc), &mut stack, &mut top_value);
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

async fn xmlrpc_call_inner(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: Option<&HttpResilience>,
    method: &str,
    params: &[XmlParam<'_>],
) -> Result<XmlVal> {
    let url = conn.base_url.trim().to_string();
    let cb_key = format!("rtorrent:{url}");
    if let Some(r) = resilience {
        r.check_circuit(&cb_key).await?;
    }
    let payload = build_xmlrpc_call_typed(method, params);

    let mut req = http
        .post(&url)
        .header("Content-Type", "text/xml")
        .body(payload);
    if let Some(user) = conn.username.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        req = req.basic_auth(user, conn.secret.as_deref());
    }

    let res = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            if let Some(r) = resilience {
                r.record_circuit_failure(&cb_key).await;
            }
            return Err(e.without_url()).with_context(|| {
                format!(
                    "rTorrent XML-RPC request '{method}' failed at {}",
                    redact_url_secrets(&url)
                )
            });
        }
    };

    if !res.status().is_success() {
        if let Some(r) = resilience
            && (res.status().is_server_error() || res.status() == StatusCode::TOO_MANY_REQUESTS)
        {
            r.record_circuit_failure(&cb_key).await;
        }
        bail!("rTorrent XML-RPC returned HTTP {}", res.status());
    }
    if let Some(r) = resilience {
        r.record_circuit_success(&cb_key).await;
    }

    let body = read_limited_text(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Failed to read rTorrent XML-RPC response")?;

    match parse_xmlrpc_response(&body)
        .with_context(|| format!("Failed to parse rTorrent XML-RPC response for '{method}'"))?
    {
        Ok(val) => Ok(val),
        Err(fault) => bail!(
            "rTorrent XML-RPC fault on '{method}': {}",
            redact_secrets_in_text(&fault)
        ),
    }
}

pub(super) async fn xmlrpc_call_typed(
    http: &reqwest::Client,
    conn: &ClientConnection,
    method: &str,
    params: &[XmlParam<'_>],
) -> Result<XmlVal> {
    xmlrpc_call_inner(http, conn, None, method, params).await
}

pub(super) async fn xmlrpc_call(
    http: &reqwest::Client,
    conn: &ClientConnection,
    method: &str,
    params: &[&str],
) -> Result<XmlVal> {
    let typed: Vec<XmlParam<'_>> = params.iter().copied().map(XmlParam::Str).collect();
    xmlrpc_call_inner(http, conn, None, method, &typed).await
}

pub(super) async fn xmlrpc_call_read(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    method: &str,
    params: &[&str],
) -> Result<XmlVal> {
    let typed: Vec<XmlParam<'_>> = params.iter().copied().map(XmlParam::Str).collect();
    xmlrpc_call_inner(http, conn, Some(resilience), method, &typed).await
}

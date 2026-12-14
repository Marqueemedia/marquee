use anyhow::{Context, Result};
use serde_json::{Value, json};
use url::Url;

use marquee_domain::NotificationChannelType;

use crate::http::{
    HttpClientFactory, read_limited_text, redact_urls_in_text, reject_cloud_metadata_url,
};
use crate::resilience::{ClassifiedHttpError, parse_rate_limit_retry_after};

use super::{ChannelPublicConfig, ChannelSecretConfig, NotificationPayload, hmac_sha256_hex};

const DEFAULT_PUSHOVER_URL: &str = "https://api.pushover.net/1/messages.json";
const DEFAULT_TELEGRAM_API_BASE: &str = "https://api.telegram.org";

/// Deliver a single notification to the configured channel.
/// Always validates outbound URLs against cloud metadata SSRF and strips URLs from `reqwest::Error`.
pub async fn send_notification(
    http: &HttpClientFactory,
    channel_type: NotificationChannelType,
    pub_cfg: &ChannelPublicConfig,
    sec_cfg: &ChannelSecretConfig,
    allow_insecure_tls: bool,
    payload: &NotificationPayload,
) -> Result<()> {
    let client = http.get_or_build_no_redirects(allow_insecure_tls, None).await?;

    match channel_type {
        NotificationChannelType::Discord => send_discord(&client, pub_cfg, sec_cfg, payload).await,
        NotificationChannelType::Ntfy => send_ntfy(&client, pub_cfg, sec_cfg, payload).await,
        NotificationChannelType::Gotify => send_gotify(&client, pub_cfg, sec_cfg, payload).await,
        NotificationChannelType::Pushover => {
            send_pushover(&client, pub_cfg, sec_cfg, payload).await
        }
        NotificationChannelType::Telegram => {
            send_telegram(&client, pub_cfg, sec_cfg, payload).await
        }
        NotificationChannelType::Webhook => send_webhook(&client, pub_cfg, sec_cfg, payload).await,
    }
}

async fn send_discord(
    client: &reqwest::Client,
    pub_cfg: &ChannelPublicConfig,
    sec_cfg: &ChannelSecretConfig,
    payload: &NotificationPayload,
) -> Result<()> {
    let url = sec_cfg
        .webhook_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::Error::new(ClassifiedHttpError::permanent("Discord webhook URL is required")))?;
    reject_cloud_metadata_url(url)
        .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;

    let detail_fields = extract_detail_fields(payload.details.as_ref());
    let discord_title: String = payload.title.chars().take(256).collect();
    let footer_text = format!("Marquee · {}", payload.event.as_str());
    let base_chars = discord_title.chars().count() + footer_text.chars().count();
    let mut fields_json = Vec::new();
    let mut field_chars = 0usize;
    for (name, value) in detail_fields {
        let name_trunc: String = name.chars().take(256).collect();
        let val_trunc: String = value.chars().take(1024).collect();
        let entry_chars = name_trunc.chars().count() + val_trunc.chars().count();
        if base_chars + field_chars + entry_chars > 5800 {
            break;
        }
        field_chars += entry_chars;
        fields_json.push(json!({
            "name": name_trunc,
            "value": val_trunc,
            "inline": val_trunc.chars().count() <= 40,
        }));
    }
    let desc_budget = 6000usize
        .saturating_sub(base_chars)
        .saturating_sub(field_chars)
        .min(4096);
    let discord_desc: String = payload.message.chars().take(desc_budget).collect();
    let mut embed = json!({
        "title": discord_title,
        "description": discord_desc,
        "color": payload.event.discord_color(),
        "footer": { "text": footer_text },
        "timestamp": payload.timestamp.to_rfc3339(),
    });
    if !fields_json.is_empty() {
        embed["fields"] = Value::Array(fields_json);
    }

    let mut body = json!({ "embeds": [embed] });
    if let Some(username) = pub_cfg
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let truncated_user: String = username.chars().take(80).collect();
        body["username"] = json!(truncated_user);
    }

    let res = client
        .post(url)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to deliver Discord webhook")?;

    if !res.status().is_success() {
        let token_seg = Url::parse(url)
            .ok()
            .and_then(|u| {
                u.path_segments()
                    .and_then(|mut s| s.rfind(|seg| !seg.is_empty()).map(str::to_string))
            })
            .unwrap_or_default();
        let err = if token_seg.is_empty() {
            classified_http_error("Discord", res, &[url]).await
        } else {
            classified_http_error("Discord", res, &[url, &token_seg]).await
        };
        return Err(err.into());
    }
    Ok(())
}

async fn send_ntfy(
    client: &reqwest::Client,
    pub_cfg: &ChannelPublicConfig,
    sec_cfg: &ChannelSecretConfig,
    payload: &NotificationPayload,
) -> Result<()> {
    let raw_url = pub_cfg
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::Error::new(ClassifiedHttpError::permanent("ntfy topic URL is required")))?;
    reject_cloud_metadata_url(raw_url)
        .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;

    let parsed = Url::parse(raw_url)
        .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(format!("Invalid ntfy topic URL: {e}"))))?;
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|seg| !seg.is_empty()).collect())
        .unwrap_or_default();
    let Some(raw_topic) = segments.last().copied() else {
        return Err(ClassifiedHttpError::permanent(
            "ntfy URL must include a topic path segment (e.g. https://ntfy.sh/my-topic)",
        )
        .into());
    };
    let topic_name = percent_decode_segment(raw_topic);

    // Use ntfy's JSON publish endpoint so non-ASCII UTF-8 / emoji titles work reliably
    // without violating HTTP header ASCII restrictions, preserving any reverse-proxy subpath.
    let prefix_segments = &segments[..segments.len() - 1];
    let mut root = parsed.clone();
    if prefix_segments.is_empty() {
        root.set_path("/");
    } else {
        root.set_path(&format!("/{}/", prefix_segments.join("/")));
    }
    root.set_query(None);
    root.set_fragment(None);
    let full_message = format_plain_message(&payload.message, payload.details.as_ref());
    let mut body = json!({
        "topic": topic_name,
        "title": payload.title.replace(['\r', '\n'], " "),
        "message": full_message,
        "tags": ["marquee", payload.event.as_str()],
    });
    if let Some(prio) = pub_cfg.priority {
        body["priority"] = json!(prio.clamp(1, 5));
    }
    let mut req = client.post(root.as_str()).json(&body);

    let token = sec_cfg
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(tok) = token {
        req = req.bearer_auth(tok);
    }

    let res = req
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to deliver ntfy notification")?;

    if !res.status().is_success() {
        let mut secrets = vec![raw_url];
        if let Some(tok) = token {
            secrets.push(tok);
        }
        return Err(classified_http_error("ntfy", res, &secrets).await.into());
    }
    Ok(())
}

async fn send_gotify(
    client: &reqwest::Client,
    pub_cfg: &ChannelPublicConfig,
    sec_cfg: &ChannelSecretConfig,
    payload: &NotificationPayload,
) -> Result<()> {
    let raw_base = pub_cfg
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::Error::new(ClassifiedHttpError::permanent("Gotify server URL is required")))?;
    reject_cloud_metadata_url(raw_base)
        .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;
    let mut parsed = Url::parse(raw_base)
        .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(format!("Invalid Gotify server URL: {e}"))))?;
    let trimmed_path = parsed.path().trim_end_matches('/').to_string();
    if !trimmed_path.ends_with("/message") {
        let next_path = if trimmed_path.is_empty() {
            "/message".to_string()
        } else {
            format!("{trimmed_path}/message")
        };
        parsed.set_path(&next_path);
    }
    let url = parsed.as_str();

    let token = sec_cfg
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::Error::new(ClassifiedHttpError::permanent("Gotify app token is required")))?;

    let body = json!({
        "title": payload.title,
        "message": format_plain_message(&payload.message, payload.details.as_ref()),
        "priority": pub_cfg.priority.unwrap_or(5).clamp(0, 10),
    });

    let res = client
        .post(url)
        .header("X-Gotify-Key", token)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to deliver Gotify notification")?;

    if !res.status().is_success() {
        return Err(classified_http_error("Gotify", res, &[token, url]).await.into());
    }
    Ok(())
}

async fn send_pushover(
    client: &reqwest::Client,
    pub_cfg: &ChannelPublicConfig,
    sec_cfg: &ChannelSecretConfig,
    payload: &NotificationPayload,
) -> Result<()> {
    let url = pub_cfg
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_PUSHOVER_URL);
    reject_cloud_metadata_url(url)
        .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;

    let token = sec_cfg
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::Error::new(ClassifiedHttpError::permanent("Pushover API token is required")))?;
    let user_key = sec_cfg
        .user_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::Error::new(ClassifiedHttpError::permanent("Pushover user key is required")))?;

    let pushover_title: String = payload.title.chars().take(250).collect();
    let pushover_msg: String = format_plain_message(&payload.message, payload.details.as_ref())
        .chars()
        .take(1024)
        .collect();
    let body = json!({
        "token": token,
        "user": user_key,
        "title": pushover_title,
        "message": pushover_msg,
        "priority": pub_cfg.priority.unwrap_or(0).clamp(-2, 1),
    });

    let res = client
        .post(url)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to deliver Pushover notification")?;

    if !res.status().is_success() {
        return Err(classified_http_error("Pushover", res, &[token, user_key, url]).await.into());
    }
    Ok(())
}

async fn send_telegram(
    client: &reqwest::Client,
    pub_cfg: &ChannelPublicConfig,
    sec_cfg: &ChannelSecretConfig,
    payload: &NotificationPayload,
) -> Result<()> {
    let raw_base = pub_cfg
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TELEGRAM_API_BASE);
    reject_cloud_metadata_url(raw_base)
        .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;
    let mut parsed_base = Url::parse(raw_base)
        .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(format!("Invalid Telegram API base URL: {e}"))))?;
    parsed_base.set_query(None);
    parsed_base.set_fragment(None);

    let token = sec_cfg
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::Error::new(ClassifiedHttpError::permanent("Telegram bot token is required")))?;
    if token.contains("..")
        || token
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '/' | '\\'))
    {
        return Err(ClassifiedHttpError::permanent(
            "Telegram bot token contains invalid URL characters",
        )
        .into());
    }
    let chat_id = pub_cfg
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::Error::new(ClassifiedHttpError::permanent("Telegram chat ID is required")))?;

    let text = format_telegram_html(&payload.title, &payload.message, payload.details.as_ref());
    let bot_seg = format!("bot{token}");
    parsed_base
        .path_segments_mut()
        .map_err(|_| anyhow::anyhow!("Telegram API base URL must be hierarchical"))?
        .pop_if_empty()
        .push(&bot_seg)
        .push("sendMessage");

    let body = json!({
        "chat_id": chat_id,
        "text": text,
        "parse_mode": "HTML",
    });

    let res = client
        .post(parsed_base.as_str())
        .json(&body)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to deliver Telegram notification")?;

    if !res.status().is_success() {
        return Err(classified_http_error("Telegram", res, &[token]).await.into());
    }
    Ok(())
}

async fn send_webhook(
    client: &reqwest::Client,
    pub_cfg: &ChannelPublicConfig,
    sec_cfg: &ChannelSecretConfig,
    payload: &NotificationPayload,
) -> Result<()> {
    let url = pub_cfg
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::Error::new(ClassifiedHttpError::permanent("Webhook URL is required")))?;
    reject_cloud_metadata_url(url)
        .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;

    let body_bytes = serde_json::to_vec(payload).context("Failed to serialize webhook payload")?;
    let sig_header = sec_cfg
        .signing_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|secret| format!("sha256={}", hmac_sha256_hex(secret.as_bytes(), &body_bytes)));

    let mut req = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("X-Marquee-Event", payload.event.as_str())
        .body(body_bytes);

    if let Some(sig_val) = sig_header {
        req = req.header("X-Marquee-Signature-256", sig_val);
    }

    let res = req
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to deliver outbound webhook")?;

    if !res.status().is_success() {
        let mut secrets = vec![url];
        if let Some(sec) = sec_cfg
            .signing_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            secrets.push(sec);
        }
        return Err(classified_http_error("Webhook", res, &secrets).await.into());
    }
    Ok(())
}

fn extract_detail_fields(details: Option<&Value>) -> Vec<(String, String)> {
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
        out.push((label, formatted_val));
        if out.len() >= 10 {
            break;
        }
    }
    out
}

fn format_plain_message(message: &str, details: Option<&Value>) -> String {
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

async fn classified_http_error(
    provider: &str,
    res: reqwest::Response,
    secrets: &[&str],
) -> ClassifiedHttpError {
    let status = res.status();
    let retry_after = matches!(
        status,
        reqwest::StatusCode::TOO_MANY_REQUESTS | reqwest::StatusCode::SERVICE_UNAVAILABLE
    )
    .then(|| parse_rate_limit_retry_after(res.headers()))
    .flatten();
    let msg = format_http_error(provider, res, secrets).await;
    ClassifiedHttpError::from_status_and_retry(status, retry_after, msg)
}

async fn format_http_error(provider: &str, res: reqwest::Response, secrets: &[&str]) -> String {
    let status = res.status();
    let snippet = read_limited_text(res, 64 * 1024)
        .await
        .ok()
        .map(|body| {
            let trimmed = body.trim();
            // Prefer structured `message` / `error` / `description` / `errors` fields if JSON.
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
                        json_val.get("errors").and_then(Value::as_array).and_then(|arr| {
                            let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                            (!joined.is_empty()).then(|| joined.join("; "))
                        })
                    })
                    .unwrap_or_else(|| trimmed.replace(['\r', '\n'], " "))
            } else {
                trimmed.replace(['\r', '\n'], " ")
            };
            let mut scrubbed = redact_urls_in_text(&raw);
            for secret in secrets {
                let s = secret.trim();
                if !s.is_empty() {
                    scrubbed = scrubbed.replace(s, "[REDACTED]");
                }
            }
            scrubbed.chars().take(180).collect::<String>()
        })
        .filter(|s| !s.is_empty());

    match snippet {
        Some(detail) => format!("{provider} returned HTTP {status}: {detail}"),
        None => format!("{provider} returned HTTP {status}"),
    }
}

fn percent_decode_segment(raw: &str) -> String {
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

fn format_telegram_html(title: &str, message: &str, details: Option<&Value>) -> String {
    const TELEGRAM_MAX_CHARS: usize = 4096;
    let esc_title = escape_html(title);
    let esc_msg = escape_html(message);
    let mut text = format!("<b>{esc_title}</b>\n{esc_msg}");
    let detail_fields = extract_detail_fields(details);
    if !detail_fields.is_empty() {
        let mut details_added = false;
        for (k, v) in detail_fields {
            let line = format!("\n<b>{}:</b> {}", escape_html(&k), escape_html(&v));
            let extra = if details_added { 0 } else { 1 } + line.chars().count();
            if text.chars().count() + extra > TELEGRAM_MAX_CHARS {
                break;
            }
            if !details_added {
                text.push('\n');
                details_added = true;
            }
            text.push_str(&line);
        }
    }
    if text.chars().count() <= TELEGRAM_MAX_CHARS {
        return text;
    }

    // Truncate plain title/message before HTML-escaping so entities/tags can never be split.
    let safe_title_raw: String = title.chars().take(200).collect();
    let esc_title = escape_html(&safe_title_raw);
    let overhead = "<b></b>\n".len() + esc_title.chars().count() + 1;
    let budget = TELEGRAM_MAX_CHARS.saturating_sub(overhead);
    let mut msg_limit = budget.min(message.chars().count());
    loop {
        let slice: String = message.chars().take(msg_limit).collect();
        let candidate = if msg_limit < message.chars().count() {
            format!("<b>{esc_title}</b>\n{}…", escape_html(&slice))
        } else {
            format!("<b>{esc_title}</b>\n{}", escape_html(&slice))
        };
        if candidate.chars().count() <= TELEGRAM_MAX_CHARS || msg_limit == 0 {
            return candidate;
        }
        msg_limit = msg_limit.saturating_sub(32);
    }
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

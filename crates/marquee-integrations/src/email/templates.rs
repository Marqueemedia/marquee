//! Responsive HTML + plain-text email templates and sanitization helpers.
//!
//! Owns safe HTML escaping, header CR/LF sanitization, and rendering for test emails,
//! system/request notifications, and user invitations. Does *not* own SMTP transport
//! (`email::mod`) or DB persistence (`marquee-core`).
//! Invariant: all dynamic user/media strings are HTML-escaped before interpolation.

use crate::notifications::NotificationPayload;

/// Rendered email subject plus plain-text and HTML bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedEmail {
    pub subject: String,
    pub text_body: String,
    pub html_body: String,
}

/// Strips CR, LF, and NUL bytes from single-line email headers (subjects, display names)
/// to prevent SMTP header injection.
pub fn sanitize_header_value(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0')
        .collect::<String>()
        .trim()
        .to_string()
}

/// Escapes special HTML characters so untrusted strings render safely inside HTML email bodies.
pub fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn wrap_html_layout(instance_name: &str, badge: &str, heading: &str, body_html: &str) -> String {
    let safe_instance = escape_html(instance_name);
    let safe_badge = escape_html(badge);
    let safe_heading = escape_html(heading);
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<title>{safe_heading}</title>
</head>
<body style="margin:0;padding:24px;background-color:#0f172a;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif;color:#e2e8f0;">
  <table role="presentation" cellpadding="0" cellspacing="0" width="100%" style="max-width:560px;margin:0 auto;background-color:#1e293b;border-radius:12px;border:1px solid #334155;overflow:hidden;">
    <tr>
      <td style="padding:24px 28px 16px 28px;border-bottom:1px solid #334155;">
        <div style="font-size:12px;font-weight:600;letter-spacing:0.08em;text-transform:uppercase;color:#94a3b8;">{safe_instance} &middot; {safe_badge}</div>
        <h1 style="margin:8px 0 0 0;font-size:20px;line-height:1.3;color:#f8fafc;">{safe_heading}</h1>
      </td>
    </tr>
    <tr>
      <td style="padding:24px 28px;font-size:15px;line-height:1.6;color:#cbd5e1;">
        {body_html}
      </td>
    </tr>
    <tr>
      <td style="padding:16px 28px;background-color:#0f172a;font-size:12px;color:#64748b;text-align:center;">
        Sent by {safe_instance}
      </td>
    </tr>
  </table>
</body>
</html>"#
    )
}

/// Renders a connectivity test email for verifying SMTP settings.
pub fn render_test_email(instance_name: &str) -> RenderedEmail {
    let brand = if instance_name.trim().is_empty() {
        "Marquee"
    } else {
        instance_name.trim()
    };
    let subject = sanitize_header_value(&format!("[{brand}] SMTP Test Email"));
    let text_body = format!(
        "This is a test email from {brand}.\n\nYour SMTP settings are configured correctly and ready to deliver notifications and invitations."
    );
    let body_html = r#"<p style="margin:0 0 12px 0;">This is a test email to confirm your outbound SMTP configuration.</p><p style="margin:0;color:#94a3b8;">Your server is ready to deliver notifications and user invitations.</p>"#;
    let html_body = wrap_html_layout(brand, "SMTP Test", "Test Email Successful", body_html);

    RenderedEmail {
        subject,
        text_body,
        html_body,
    }
}

/// Renders a notification channel payload as an email.
pub fn render_notification_email(
    instance_name: &str,
    payload: &NotificationPayload,
) -> RenderedEmail {
    let brand = if instance_name.trim().is_empty() {
        "Marquee"
    } else {
        instance_name.trim()
    };
    let subject = sanitize_header_value(&format!("[{brand}] {}", payload.title));
    let event_label = payload.event.as_str().replace('_', " ");
    let text_body = format!(
        "{}\n\n{}\n\nEvent: {}\nTime: {}",
        payload.title,
        payload.message,
        event_label,
        payload.timestamp.to_rfc3339()
    );
    let safe_message = escape_html(&payload.message).replace('\n', "<br />");
    let safe_time = escape_html(&payload.timestamp.format("%Y-%m-%d %H:%M UTC").to_string());
    let body_html = format!(
        r#"<p style="margin:0 0 16px 0;">{safe_message}</p><div style="font-size:12px;color:#94a3b8;">Event: <strong>{}</strong> &middot; {safe_time}</div>"#,
        escape_html(&event_label)
    );
    let html_body = wrap_html_layout(brand, "Notification", &payload.title, &body_html);

    RenderedEmail {
        subject,
        text_body,
        html_body,
    }
}

/// Parameters for rendering a user invitation email.
#[derive(Debug, Clone)]
pub struct InviteEmailParams<'a> {
    pub instance_name: &'a str,
    pub invite_url: &'a str,
    pub role_name: &'a str,
    pub invited_by: Option<&'a str>,
    pub expires_label: Option<&'a str>,
}

/// Renders a user invitation email containing a CTA button and copyable fallback URL.
pub fn render_invite_email(params: &InviteEmailParams<'_>) -> RenderedEmail {
    let brand = if params.instance_name.trim().is_empty() {
        "Marquee"
    } else {
        params.instance_name.trim()
    };
    let subject = sanitize_header_value(&format!("You're invited to join {brand}"));
    let inviter_line = match params.invited_by.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => format!("{name} has invited you to join {brand}."),
        None => format!("You have been invited to join {brand}."),
    };
    let expiry_text = params
        .expires_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|e| format!("\nExpires: {e}"))
        .unwrap_or_default();

    let text_body = format!(
        "{inviter_line}\nRole: {}{expiry_text}\n\nAccept your invitation:\n{}\n",
        params.role_name, params.invite_url
    );

    let safe_inviter = escape_html(&inviter_line);
    let safe_role = escape_html(params.role_name);
    let trimmed_url = params.invite_url.trim();
    let has_safe_http_scheme = url::Url::parse(trimmed_url)
        .ok()
        .is_some_and(|u| matches!(u.scheme(), "https" | "http"));
    let safe_url = escape_html(trimmed_url);
    let expiry_html = params
        .expires_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|e| {
            format!(
                r#"<div style="margin-top:4px;font-size:13px;color:#94a3b8;">Expires: {}</div>"#,
                escape_html(e)
            )
        })
        .unwrap_or_default();

    let cta_html = if has_safe_http_scheme {
        format!(
            r#"<div style="margin:24px 0;">
  <a href="{safe_url}" style="display:inline-block;padding:12px 24px;background-color:#3b82f6;color:#ffffff;text-decoration:none;border-radius:8px;font-weight:600;font-size:15px;">Accept Invitation</a>
</div>
<p style="margin:0;font-size:12px;color:#94a3b8;word-break:break-all;">If the button doesn't work, copy and paste this link into your browser:<br />{safe_url}</p>"#
        )
    } else {
        String::new()
    };

    let body_html = format!(
        r#"<p style="margin:0 0 12px 0;">{safe_inviter}</p>
<div style="margin:0 0 20px 0;padding:12px 14px;background-color:#0f172a;border-radius:8px;border:1px solid #334155;">
  <div style="font-size:13px;color:#cbd5e1;">Assigned role: <strong>{safe_role}</strong></div>
  {expiry_html}
</div>
{cta_html}"#
    );

    let html_body = wrap_html_layout(
        brand,
        "Invitation",
        &format!("Join {brand}"),
        &body_html,
    );

    RenderedEmail {
        subject,
        text_body,
        html_body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_header_strips_crlf_and_nul() {
        assert_eq!(
            sanitize_header_value("Hello\r\nBcc: evil@example.com\0 "),
            "HelloBcc: evil@example.com"
        );
    }

    #[test]
    fn escape_html_neutralizes_tags_and_quotes() {
        assert_eq!(
            escape_html(r#"<script>alert("x" & 'y')</script>"#),
            "&lt;script&gt;alert(&quot;x&quot; &amp; &#39;y&#39;)&lt;/script&gt;"
        );
    }

    #[test]
    fn render_invite_email_escapes_untrusted_fields() {
        let rendered = render_invite_email(&InviteEmailParams {
            instance_name: "My <Marquee>",
            invite_url: "https://example.com/invite/abc",
            role_name: "Requester",
            invited_by: Some("<b>Admin</b>"),
            expires_label: Some("2026-12-31 00:00 UTC"),
        });
        assert_eq!(rendered.subject, "You're invited to join My <Marquee>");
        assert!(rendered.html_body.contains("&lt;b&gt;Admin&lt;/b&gt;"));
        assert!(rendered.html_body.contains("https://example.com/invite/abc"));
        assert!(rendered.text_body.contains("https://example.com/invite/abc"));
    }

    #[test]
    fn render_invite_email_omits_non_http_href_schemes() {
        let rendered = render_invite_email(&InviteEmailParams {
            instance_name: "Marquee",
            invite_url: "javascript:alert(1)",
            role_name: "Requester",
            invited_by: None,
            expires_label: None,
        });
        assert!(!rendered.html_body.contains("href="));
        assert!(!rendered.html_body.contains("javascript:"));
    }
}

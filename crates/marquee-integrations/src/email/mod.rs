//! Outbound SMTP transport client (100% `rustls`) and shared email primitives.
//!
//! Owns [`SmtpEncryption`], [`SmtpConfig`], [`SmtpSecrets`], [`EmailMessage`], [`SmtpError`],
//! [`SmtpClient`], SSRF cloud-metadata host/IP checks, and responsive HTML/text templates
//! (`templates`). Does *not* own settings persistence (`marquee-core::settings`) or outbox
//! scheduling (`marquee-core::outbox`).
//! Invariants: zero OpenSSL (`rustls` + `aws-lc-rs`), credentials zeroized on drop and redacted
//! from `Debug`/errors, and cloud-metadata IPs blocked prior to connecting.

pub mod templates;

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use lettre::message::{Mailbox, MultiPart, SinglePart, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use zeroize::Zeroize;

use crate::http::{
    SsrfBlockedError, is_blocked_metadata_hostname, is_blocked_metadata_ip,
    redact_secrets_in_text,
};

pub use templates::{
    InviteEmailParams, RenderedEmail, escape_html, render_invite_email, render_notification_email,
    render_test_email, sanitize_header_value,
};

const DEFAULT_SMTP_TIMEOUT_SECS: u64 = 15;

/// Outbound SMTP TLS mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SmtpEncryption {
    /// Opportunistic/required STARTTLS upgrade (typically port 587).
    #[default]
    StartTls,
    /// Implicit TLS wrapper from connection start (SMTPS, typically port 465).
    ImplicitTls,
    /// Unencrypted plaintext SMTP (typically local relays / Mailpit on port 25 or 1025).
    None,
}

impl SmtpEncryption {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StartTls => "start_tls",
            Self::ImplicitTls => "implicit_tls",
            Self::None => "none",
        }
    }
}

/// Non-sensitive SMTP transport configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub encryption: SmtpEncryption,
    pub from_address: String,
    pub from_name: String,
    pub reply_to: Option<String>,
    pub allow_insecure_tls: bool,
}

impl Default for SmtpConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 587,
            encryption: SmtpEncryption::StartTls,
            from_address: String::new(),
            from_name: "Marquee".to_string(),
            reply_to: None,
            allow_insecure_tls: false,
        }
    }
}

/// Sensitive SMTP authentication credentials. Zeroized on drop and redacted in `Debug`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, Zeroize)]
#[zeroize(drop)]
pub struct SmtpSecrets {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

impl fmt::Debug for SmtpSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpSecrets")
            .field("username", &self.username.as_ref().map(|_| "[REDACTED]"))
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// Outbound email message to deliver through [`SmtpClient`].
#[derive(Debug, Clone)]
pub struct EmailMessage {
    pub to: Vec<String>,
    pub subject: String,
    pub text_body: String,
    pub html_body: Option<String>,
}

/// Typed SMTP delivery error distinguishing permanent configuration/5xx failures
/// from transient 4xx/network errors for outbox retry classification.
#[derive(Debug, thiserror::Error)]
pub enum SmtpError {
    #[error("Invalid email configuration: {0}")]
    InvalidConfig(String),
    #[error("SSRF blocked: {0}")]
    SsrfBlocked(#[from] SsrfBlockedError),
    #[error("SMTP permanent error: {0}")]
    Permanent(String),
    #[error("SMTP transient error: {0}")]
    Transient(String),
}

impl SmtpError {
    /// Returns `true` when retrying the same message will not succeed (bad config, SSRF, or SMTP 5xx).
    pub fn is_permanent(&self) -> bool {
        matches!(
            self,
            Self::InvalidConfig(_) | Self::SsrfBlocked(_) | Self::Permanent(_)
        )
    }
}

/// Validates a single RFC 5322 email address (e.g. `user@example.com`).
pub fn validate_email_address(raw: &str) -> Result<String, SmtpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SmtpError::InvalidConfig(
            "Email address must not be empty".to_string(),
        ));
    }
    if trimmed.len() > 254 {
        return Err(SmtpError::InvalidConfig(
            "Email address must be at most 254 characters".to_string(),
        ));
    }
    if trimmed.contains('\r') || trimmed.contains('\n') || trimmed.contains('\0') {
        return Err(SmtpError::InvalidConfig(
            "Email address contains invalid control characters".to_string(),
        ));
    }
    let parsed: lettre::Address = trimmed.parse().map_err(|_| {
        SmtpError::InvalidConfig(format!("Invalid email address '{trimmed}'"))
    })?;
    Ok(parsed.to_string())
}

fn is_alternate_ipv4_literal(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.is_empty() {
        return false;
    }
    // Any single-label numeric/hex literal or all-numeric last label (e.g. `2852039166`,
    // `0xa9fea9fe`, `169.254.43518`, `0251.0376.0251.0376`) is an alternate IPv4 form.
    let last = labels[labels.len() - 1];
    if last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(hex_body) = last
        .strip_prefix("0x")
        .or_else(|| last.strip_prefix("0X"))
        && !hex_body.is_empty()
        && hex_body.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return true;
    }
    false
}

/// Validates an SMTP host string (hostname or IP literal, no scheme/path/control chars)
/// and blocks known cloud-metadata hostnames and literal metadata/link-local IPs immediately.
pub fn validate_smtp_host(raw: &str) -> Result<String, SmtpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SmtpError::InvalidConfig(
            "SMTP host is required".to_string(),
        ));
    }
    if trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains('@')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(SmtpError::InvalidConfig(
            "SMTP host must be a hostname or IP address without scheme or path".to_string(),
        ));
    }
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if is_blocked_metadata_hostname(unbracketed) {
        return Err(SmtpError::SsrfBlocked(SsrfBlockedError(format!(
            "Blocked cloud metadata SMTP host '{unbracketed}'"
        ))));
    }
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if is_blocked_metadata_ip(ip) {
            return Err(SmtpError::SsrfBlocked(SsrfBlockedError(format!(
                "Blocked metadata/link-local SMTP IP '{ip}'"
            ))));
        }
        return Ok(unbracketed.to_string());
    }
    if unbracketed.len() > 253 {
        return Err(SmtpError::InvalidConfig(
            "SMTP host must be at most 253 characters".to_string(),
        ));
    }
    let valid_hostname = !unbracketed.starts_with('.')
        && !unbracketed.ends_with('.')
        && unbracketed.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if !valid_hostname || is_alternate_ipv4_literal(unbracketed) {
        return Err(SmtpError::InvalidConfig(
            "SMTP host must be a valid hostname or IP address".to_string(),
        ));
    }
    Ok(unbracketed.to_string())
}

/// Resolves `host` and verifies EVERY returned address is outside blocked cloud-metadata/link-local
/// ranges, returning all validated [`IpAddr`]s so dual-stack callers can fall back if the first
/// address family is unreachable (preventing DNS-rebinding TOCTOU).
async fn resolve_and_check_ssrf(
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<Vec<IpAddr>, SmtpError> {
    if is_blocked_metadata_hostname(host) {
        return Err(SmtpError::SsrfBlocked(SsrfBlockedError(format!(
            "Blocked cloud metadata SMTP host '{host}'"
        ))));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_metadata_ip(ip) {
            return Err(SmtpError::SsrfBlocked(SsrfBlockedError(format!(
                "Blocked metadata/link-local SMTP IP '{ip}'"
            ))));
        }
        return Ok(vec![ip]);
    }

    let lookup_res = tokio::time::timeout(timeout, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| {
            SmtpError::Transient(format!("DNS lookup timed out for SMTP host '{host}'"))
        })?
        .map_err(|e| {
            SmtpError::Transient(format!("DNS lookup failed for SMTP host '{host}': {e}"))
        })?;
    let mut validated = Vec::new();
    for addr in lookup_res {
        if is_blocked_metadata_ip(addr.ip()) {
            return Err(SmtpError::SsrfBlocked(SsrfBlockedError(format!(
                "SMTP host '{host}' resolved to blocked metadata/link-local IP '{}'",
                addr.ip()
            ))));
        }
        if !validated.contains(&addr.ip()) {
            validated.push(addr.ip());
        }
    }
    if validated.is_empty() {
        return Err(SmtpError::Transient(format!(
            "DNS lookup returned no addresses for SMTP host '{host}'"
        )));
    }
    Ok(validated)
}

/// Stateless outbound SMTP client built per config/secret pair.
#[derive(Debug, Clone)]
pub struct SmtpClient {
    config: SmtpConfig,
    secrets: SmtpSecrets,
    timeout: Duration,
}

impl SmtpClient {
    pub fn new(config: SmtpConfig, secrets: SmtpSecrets) -> Self {
        Self {
            config,
            secrets,
            timeout: Duration::from_secs(DEFAULT_SMTP_TIMEOUT_SECS),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn build_transport(
        &self,
        tls_domain: &str,
        connect_ip: IpAddr,
    ) -> Result<AsyncSmtpTransport<Tokio1Executor>, SmtpError> {
        if self.config.port == 0 {
            return Err(SmtpError::InvalidConfig(
                "SMTP port must be between 1 and 65535".to_string(),
            ));
        }

        // Connect directly to the pre-validated IP to prevent DNS-rebinding TOCTOU while keeping
        // the original hostname as `TlsParameters` domain for TLS SNI and certificate verification.
        let mut builder =
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(connect_ip.to_string())
                .port(self.config.port)
                .timeout(Some(self.timeout));

        match self.config.encryption {
            SmtpEncryption::StartTls => {
                let tls_params = TlsParameters::builder(tls_domain.to_string())
                    .dangerous_accept_invalid_certs(self.config.allow_insecure_tls)
                    .build_rustls()
                    .map_err(|e| {
                        SmtpError::InvalidConfig(format!("Failed to initialize SMTP TLS: {e}"))
                    })?;
                builder = builder.tls(Tls::Required(tls_params));
            }
            SmtpEncryption::ImplicitTls => {
                let tls_params = TlsParameters::builder(tls_domain.to_string())
                    .dangerous_accept_invalid_certs(self.config.allow_insecure_tls)
                    .build_rustls()
                    .map_err(|e| {
                        SmtpError::InvalidConfig(format!("Failed to initialize SMTP TLS: {e}"))
                    })?;
                builder = builder.tls(Tls::Wrapper(tls_params));
            }
            SmtpEncryption::None => {
                builder = builder.tls(Tls::None);
            }
        }

        let username = self
            .secrets
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let password = self
            .secrets
            .password
            .as_deref()
            .filter(|s| !s.is_empty());
        if let (Some(u), Some(p)) = (username, password) {
            builder = builder.credentials(Credentials::new(u.to_string(), p.to_string()));
        }

        Ok(builder.build())
    }

    fn build_message(&self, msg: &EmailMessage) -> Result<Message, SmtpError> {
        if msg.to.is_empty() {
            return Err(SmtpError::InvalidConfig(
                "At least one recipient email address is required".to_string(),
            ));
        }
        let from_addr = validate_email_address(&self.config.from_address)?;
        let from_name = sanitize_header_value(&self.config.from_name);
        let from_mailbox = Mailbox::new(
            (!from_name.is_empty()).then_some(from_name),
            from_addr
                .parse()
                .map_err(|_| SmtpError::InvalidConfig("Invalid from_address".to_string()))?,
        );

        let mut builder = Message::builder()
            .from(from_mailbox)
            .subject(sanitize_header_value(&msg.subject));

        if let Some(reply_to) = self
            .config
            .reply_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let valid_reply = validate_email_address(reply_to)?;
            builder = builder.reply_to(Mailbox::new(
                None,
                valid_reply
                    .parse()
                    .map_err(|_| SmtpError::InvalidConfig("Invalid reply_to address".to_string()))?,
            ));
        }

        for recipient in &msg.to {
            let valid_to = validate_email_address(recipient)?;
            builder = builder.to(Mailbox::new(
                None,
                valid_to.parse().map_err(|_| {
                    SmtpError::InvalidConfig(format!("Invalid recipient '{recipient}'"))
                })?,
            ));
        }

        let built = match &msg.html_body {
            Some(html) => builder.multipart(
                MultiPart::alternative()
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_PLAIN)
                            .body(msg.text_body.clone()),
                    )
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_HTML)
                            .body(html.clone()),
                    ),
            ),
            None => builder
                .header(ContentType::TEXT_PLAIN)
                .body(msg.text_body.clone()),
        };

        built.map_err(|e| SmtpError::InvalidConfig(format!("Failed to build email message: {e}")))
    }

    fn classify_smtp_error(&self, err: lettre::transport::smtp::Error) -> SmtpError {
        use base64::Engine as _;
        let mut msg = redact_secrets_in_text(&err.to_string());
        let user_opt = self
            .secrets
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let pw_opt = self.secrets.password.as_deref().filter(|s| !s.is_empty());

        let mut secrets_to_scrub: Vec<String> = Vec::new();
        if let Some(user) = user_opt {
            secrets_to_scrub.push(user.to_string());
            secrets_to_scrub.push(base64::engine::general_purpose::STANDARD.encode(user.as_bytes()));
        }
        if let Some(pw) = pw_opt {
            secrets_to_scrub.push(pw.to_string());
            secrets_to_scrub.push(base64::engine::general_purpose::STANDARD.encode(pw.as_bytes()));
        }
        if let (Some(user), Some(pw)) = (user_opt, pw_opt) {
            let plain_auth = format!("\0{user}\0{pw}");
            secrets_to_scrub
                .push(base64::engine::general_purpose::STANDARD.encode(plain_auth.as_bytes()));
            let colon_auth = format!("{user}:{pw}");
            secrets_to_scrub
                .push(base64::engine::general_purpose::STANDARD.encode(colon_auth.as_bytes()));
        }
        secrets_to_scrub.sort_by_key(|s| std::cmp::Reverse(s.len()));
        secrets_to_scrub.dedup();
        for secret in secrets_to_scrub {
            if !secret.is_empty() {
                msg = msg.replace(&secret, "[REDACTED]");
            }
        }
        if err.is_permanent() {
            SmtpError::Permanent(msg)
        } else {
            SmtpError::Transient(msg)
        }
    }

    fn session_timeout(&self) -> Duration {
        self.timeout.saturating_mul(2)
    }

    fn is_retryable_connect_error(err: &lettre::transport::smtp::Error) -> bool {
        if err.is_response() || err.is_permanent() || err.is_client() {
            return false;
        }
        if err.is_timeout() {
            return true;
        }
        let lower = err.to_string().to_ascii_lowercase();
        if lower.contains("certificate") || lower.contains("tls") {
            return false;
        }
        let mut cur: Option<&(dyn std::error::Error + 'static)> =
            std::error::Error::source(err);
        while let Some(source) = cur {
            if source.is::<std::io::Error>() {
                return true;
            }
            cur = source.source();
        }
        false
    }

    /// Verifies TCP/TLS connectivity and SMTP authentication against the configured server.
    pub async fn test_connection(&self) -> Result<(), SmtpError> {
        let host = validate_smtp_host(&self.config.host)?;
        let connect_ips = resolve_and_check_ssrf(&host, self.config.port, self.timeout).await?;
        let mut last_err: Option<SmtpError> = None;
        for connect_ip in connect_ips {
            let transport = self.build_transport(&host, connect_ip)?;
            match tokio::time::timeout(self.session_timeout(), transport.test_connection()).await {
                Ok(Ok(true)) => return Ok(()),
                Ok(Ok(false)) => {
                    return Err(SmtpError::Transient(
                        "SMTP server rejected NOOP connectivity check".to_string(),
                    ));
                }
                Ok(Err(e)) => {
                    let retryable = Self::is_retryable_connect_error(&e);
                    let classified = self.classify_smtp_error(e);
                    if !retryable || classified.is_permanent() {
                        return Err(classified);
                    }
                    last_err = Some(classified);
                }
                Err(_) => {
                    last_err = Some(SmtpError::Transient(format!(
                        "SMTP connection timed out after {}s",
                        self.session_timeout().as_secs()
                    )));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            SmtpError::Transient(format!("Failed connecting to SMTP host '{host}'"))
        }))
    }

    /// Sends an email message through the configured SMTP server.
    pub async fn send_email(&self, msg: &EmailMessage) -> Result<(), SmtpError> {
        let host = validate_smtp_host(&self.config.host)?;
        let built = self.build_message(msg)?;
        let connect_ips = resolve_and_check_ssrf(&host, self.config.port, self.timeout).await?;
        let mut last_err: Option<SmtpError> = None;
        for connect_ip in connect_ips {
            let transport = self.build_transport(&host, connect_ip)?;
            match tokio::time::timeout(self.session_timeout(), transport.send(built.clone())).await
            {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(e)) => {
                    let retryable = Self::is_retryable_connect_error(&e);
                    let classified = self.classify_smtp_error(e);
                    if !retryable || classified.is_permanent() {
                        return Err(classified);
                    }
                    last_err = Some(classified);
                }
                Err(_) => {
                    last_err = Some(SmtpError::Transient(format!(
                        "SMTP delivery timed out after {}s",
                        self.session_timeout().as_secs()
                    )));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            SmtpError::Transient(format!("Failed sending email via SMTP host '{host}'"))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_debug_redacts_username_and_password() {
        let s = SmtpSecrets {
            username: Some("smtp-user".to_string()),
            password: Some("super-secret-pass".to_string()),
        };
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("smtp-user"));
        assert!(!dbg.contains("super-secret-pass"));
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn validate_smtp_host_blocks_metadata_ip_and_schemes() {
        assert!(validate_smtp_host("smtp.example.com").is_ok());
        assert!(validate_smtp_host("127.0.0.1").is_ok());
        assert!(validate_smtp_host("192.168.1.10").is_ok());
        assert!(matches!(
            validate_smtp_host("metadata.google.internal"),
            Err(SmtpError::SsrfBlocked(_))
        ));
        assert!(matches!(
            validate_smtp_host("metadata.goog."),
            Err(SmtpError::SsrfBlocked(_))
        ));
        assert!(matches!(
            validate_smtp_host("instance-data.ec2.internal"),
            Err(SmtpError::SsrfBlocked(_))
        ));
        assert!(matches!(
            validate_smtp_host("metadata"),
            Err(SmtpError::SsrfBlocked(_))
        ));
        assert!(matches!(
            validate_smtp_host("[fd00:ec2::254]"),
            Err(SmtpError::SsrfBlocked(_))
        ));
        assert!(matches!(
            validate_smtp_host("169.254.169.254"),
            Err(SmtpError::SsrfBlocked(_))
        ));
        assert!(matches!(
            validate_smtp_host("https://smtp.example.com"),
            Err(SmtpError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_smtp_host("smtp.example.com:587"),
            Err(SmtpError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_smtp_host("-bad.example.com"),
            Err(SmtpError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_smtp_host(&"a".repeat(254)),
            Err(SmtpError::InvalidConfig(_))
        ));
    }

    #[test]
    fn validate_email_address_rejects_crlf_and_malformed() {
        assert_eq!(
            validate_email_address("  alice@example.com ").unwrap(),
            "alice@example.com"
        );
        assert!(validate_email_address("not-an-email").is_err());
        assert!(validate_email_address("a@b.com\r\nBcc: c@d.com").is_err());
    }

    #[test]
    fn build_message_constructs_multipart_email() {
        let client = SmtpClient::new(
            SmtpConfig {
                host: "127.0.0.1".to_string(),
                port: 1025,
                encryption: SmtpEncryption::None,
                from_address: "noreply@example.com".to_string(),
                from_name: "Marquee".to_string(),
                reply_to: Some("admin@example.com".to_string()),
                allow_insecure_tls: false,
            },
            SmtpSecrets::default(),
        );
        let msg = client
            .build_message(&EmailMessage {
                to: vec!["user@example.com".to_string()],
                subject: "Hello\r\nWorld".to_string(),
                text_body: "Plain text".to_string(),
                html_body: Some("<p>HTML</p>".to_string()),
            })
            .unwrap();
        let formatted = String::from_utf8(msg.formatted()).unwrap();
        assert!(formatted.contains("Subject: Hello World"));
        assert!(formatted.contains("Reply-To: admin@example.com"));
        assert!(formatted.contains("Plain text"));
        assert!(formatted.contains("<p>HTML</p>"));
    }
}

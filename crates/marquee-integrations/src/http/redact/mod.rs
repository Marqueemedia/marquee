//! URL, header, cookie, JSON, and free-text secret redaction subsystem.
//!
//! Owns shared sensitive-key definitions and re-exports `redact::{url, text}`.
//! Does *not* own SSRF checks (`http::ssrf`), body readers (`http::body`), or HTTP client pooling
//! (`http::client`).
//! Invariant: strict O(N) scanning, UTF-8 char-boundary safety, and unified sensitive-key
//! redaction across URLs, headers, cookies, JSON, and prose.

mod text;
mod url;

pub use self::text::redact_secrets_in_text;
pub use self::url::{
    redact_additional_params, redact_http_path_secrets, redact_url_secrets, redact_urls_in_text,
};

pub(super) const SENSITIVE_KEYS: &[&str] = &[
    "apikey",
    "api_key",
    "api-key",
    "api_token",
    "x-plex-token",
    "x-emby-token",
    "x-mediabrowser-token",
    "x-api-key",
    "x-gotify-key",
    "x-auth-token",
    "x-marquee-signature-256",
    "trakt-api-key",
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
    "token",
    "access_token",
    "refresh_token",
    "request_token",
    "id_token",
    "auth_token",
    "session_token",
    "client_secret",
    "webhook_secret",
    "authorization",
    "cookie",
    "set-cookie",
    "code",
    "sig",
    "key",
    "secret",
    "password",
    "pwd",
    "pass",
    "auth",
];

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

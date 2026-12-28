//! Unit and linear-time DoS regression tests for URL, header, cookie, and JSON secret redaction.
//!
//! Covers unified sensitive-key scrubbing, percent-encoded params, SPA fragments, nested URLs,
//! Telegram path tokens, pretty-printed/array JSON, comma-folded cookies, and O(N) performance.

use super::*;
use std::time::Instant;

#[test]
fn redacts_url_and_param_secrets() {
    assert_eq!(
        redact_url_secrets(
            "https://user:secret@indexer.example/api?t=search&apikey=abc123&q=dune"
        ),
        "https://indexer.example/api?t=search&apikey=REDACTED&q=dune"
    );
    assert_eq!(
        redact_url_secrets("https://discord.com/api/webhooks/12345/secret-token-xyz"),
        "https://discord.com/api/webhooks/12345/REDACTED"
    );
    assert_eq!(
        redact_url_secrets("https://discord.com/api/v10/webhooks/12345/secret-token-xyz"),
        "https://discord.com/api/v10/webhooks/12345/REDACTED"
    );
    assert_eq!(
        redact_url_secrets("https://api.telegram.org/bot12345:AAZZ/sendMessage"),
        "https://api.telegram.org/botREDACTED/sendMessage"
    );
    assert_eq!(
        redact_url_secrets("https://api.telegram.org/Bot12345%3AAAZZ/sendMessage"),
        "https://api.telegram.org/botREDACTED/sendMessage"
    );
    let slack_url = format!(
        "https://hooks.slack.com/services/{}/{}/{}",
        "T00000000", "B00000000", "placeholder_token_value"
    );
    assert_eq!(
        redact_url_secrets(&slack_url),
        "https://hooks.slack.com/services/T00000000/B00000000/REDACTED"
    );
    assert_eq!(
        redact_url_secrets("not a valid url with secret=1"),
        "[unparseable URL redacted]"
    );
    assert_eq!(
        redact_additional_params("&passkey=supersecret&freeleech=1"),
        "passkey=REDACTED&freeleech=1"
    );
    assert_eq!(
        redact_additional_params("%61pikey=supersecret&api%5Fkey=secret2&ok=1"),
        "%61pikey=REDACTED&api%5Fkey=REDACTED&ok=1"
    );
    assert_eq!(
        redact_additional_params("?passkey=my_secret&freeleech=1"),
        "passkey=REDACTED&freeleech=1"
    );
    assert_eq!(
        redact_additional_params("passkey+=my_secret&token%20=tok_secret&ok=1"),
        "passkey+=REDACTED&token%20=REDACTED&ok=1"
    );
    let padded_url = redact_url_secrets("https://tracker.example/dl?passkey+=s1&token%20=s2&ok=1");
    assert!(!padded_url.contains("s1") && !padded_url.contains("s2"), "{padded_url}");
    assert!(padded_url.contains("ok=1"), "{padded_url}");
    assert_eq!(
        redact_urls_in_text("Invalid token for https://discord.com/api/v10/webhooks/1/SECRET!"),
        "Invalid token for https://discord.com/api/v10/webhooks/1/REDACTED!"
    );
    assert_eq!(
        redact_secrets_in_text(
            "Authorization: Bearer tok_secret_123, X-Api-Key: key_abc, Cookie: marquee_v2_session=sess_xyz; theme=dark"
        ),
        "Authorization: Bearer REDACTED, X-Api-Key: REDACTED, Cookie: marquee_v2_session=REDACTED; theme=REDACTED"
    );
    assert_eq!(
        redact_secrets_in_text(
            "failed calling https://idx.local/api?apikey=123 with Basic dXNlcjpwYXNz"
        ),
        "failed calling https://idx.local/api?apikey=REDACTED with Basic REDACTED"
    );
    assert_eq!(
        redact_url_secrets("https://app.example/callback#access_token=secret123&state=abc"),
        "https://app.example/callback#access_token=REDACTED&state=abc"
    );
    assert_eq!(
        redact_url_secrets(
            "https://app.example/#/callback?access_token=secret123&id_token=idt99&state=abc"
        ),
        "https://app.example/#/callback?access_token=REDACTED&id_token=REDACTED&state=abc"
    );
    let nested = redact_url_secrets(
        "https://prowlarr.local/dl?link=https%3A%2F%2Ftracker.example%2Fdl%3Fpasskey%3Dmysecret",
    );
    assert!(!nested.contains("mysecret"), "nested URL leaked: {nested}");
    assert!(nested.contains("REDACTED"), "{nested}");

    let redacted_magnet = redact_url_secrets(
        "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=https%3A%2F%2Ftracker.example%2Fannounce%3Fpasskey%3Dmysecret",
    );
    assert!(!redacted_magnet.contains("mysecret"));
    assert!(redacted_magnet.contains("REDACTED"));

    let tracker_url = "https://tracker.example/dl?dlkey=d1&rss_key=r2&download_key=k3&signature=s4&hmac=h5&pid=p6&id_token=i7&cookie=c8&pass=p9&code=o10&ok=1";
    let redacted_tracker = redact_url_secrets(tracker_url);
    for leaked in ["d1", "r2", "k3", "s4", "h5", "p6", "i7", "c8", "p9", "o10"] {
        assert!(
            !redacted_tracker.contains(leaked),
            "leaked {leaked} in {redacted_tracker}"
        );
    }
    assert!(redacted_tracker.contains("ok=1"));

    let prose = "connect error postgres://pguser:pgpass@db.local:5432/marquee and ftp://fu:fp@ftp.local/a via socks5h://pxu:pxp@gluetun:1080";
    let redacted_prose = redact_urls_in_text(prose);
    for leaked in ["pguser", "pgpass", "fu", "fp", "pxu", "pxp"] {
        assert!(
            !redacted_prose.contains(leaked),
            "leaked {leaked} in {redacted_prose}"
        );
    }

    assert_eq!(
        redact_url_secrets("https://rss.plex.tv/01234567-89ab-cdef-0123-456789abcdef"),
        "https://rss.plex.tv/REDACTED"
    );
}

#[test]
fn redact_secrets_scrubs_json_pretty_arrays_comma_cookies_and_unified_keys() {
    let json_line = r#"{"level":"ERROR","access_token":"tok_abc","password":"pw\"quoted","api_key":"k123","torrent_pass":"tp9","msg":"ok"}"#;
    let out = redact_secrets_in_text(json_line);
    for leaked in ["tok_abc", "quoted", "k123", "tp9"] {
        assert!(!out.contains(leaked), "{out}");
    }
    assert!(out.contains(r#""access_token":"REDACTED""#), "{out}");
    assert!(out.contains(r#""msg":"ok""#), "{out}");

    let pretty = "{\n  \"access_token\":\n    \"pretty_secret\",\n  \"set-cookie\": [\n    \"sid=arr_s1\",\n    \"csrf=arr_s2\"\n  ]\n}";
    let pretty_out = redact_secrets_in_text(pretty);
    for leaked in ["pretty_secret", "arr_s1", "arr_s2"] {
        assert!(!pretty_out.contains(leaked), "leaked {leaked}: {pretty_out}");
    }

    let folded = "Set-Cookie: a=secret1, b=secret2; Path=/; HttpOnly";
    let folded_out = redact_secrets_in_text(folded);
    assert!(!folded_out.contains("secret1"), "{folded_out}");
    assert!(!folded_out.contains("secret2"), "{folded_out}");
    assert!(folded_out.contains("Path=/; HttpOnly"), "{folded_out}");

    let jellyfin =
        r#"Authorization: MediaBrowser Client="Marquee", Device="Server", Token="jf_secret_token""#;
    let jf_out = redact_secrets_in_text(jellyfin);
    assert!(!jf_out.contains("jf_secret_token"), "{jf_out}");
    assert!(jf_out.contains("Authorization: REDACTED"), "{jf_out}");
}

#[test]
fn redaction_is_linear_time_on_adversarial_inputs() {
    let brackets = format!("https://a{}", "]".repeat(64 * 1024));
    let start = Instant::now();
    let _ = redact_urls_in_text(&brackets);
    assert!(
        start.elapsed().as_millis() < 500,
        "redact_urls_in_text took {:?} on 64KiB trailing brackets",
        start.elapsed()
    );

    let quotes = format!(":{}", r#"\""#.repeat(32 * 1024));
    let start = Instant::now();
    let _ = redact_secrets_in_text(&quotes);
    assert!(
        start.elapsed().as_millis() < 500,
        "redact_secrets_in_text took {:?} on 64KiB escaped quotes",
        start.elapsed()
    );
}

#[test]
fn redacts_invite_paths_in_paths_urls_and_free_text() {
    assert_eq!(
        redact_http_path_secrets("/api/v1/auth/invites/secretCode123"),
        "/api/v1/auth/invites/REDACTED"
    );
    assert_eq!(
        redact_http_path_secrets("/subpath/api/v1/auth/invites/secretCode123/accept-local"),
        "/subpath/api/v1/auth/invites/REDACTED/accept-local"
    );
    assert_eq!(
        redact_http_path_secrets("/marquee/invite/secretCode123"),
        "/marquee/invite/REDACTED"
    );
    assert_eq!(
        redact_http_path_secrets("/invite/invite/secretCode123"),
        "/invite/REDACTED/REDACTED"
    );
    assert_eq!(
        redact_http_path_secrets("/%69nvite/secretCode123"),
        "/%69nvite/REDACTED"
    );
    assert_eq!(
        redact_http_path_secrets("/auth/%69nvites/secretCode123"),
        "/auth/%69nvites/REDACTED"
    );
    assert_eq!(
        redact_http_path_secrets("/api/v1/invites/email-status"),
        "/api/v1/invites/email-status"
    );
    assert_eq!(
        redact_url_secrets("https://media.example.com/invite/secretCode123?foo=bar"),
        "https://media.example.com/invite/REDACTED?foo=bar"
    );
    let scrubbed = redact_secrets_in_text(
        "GET /api/v1/auth/invites/secretCode123/plex/poll 429 and https://example.com/invite/abc999",
    );
    assert!(!scrubbed.contains("secretCode123"), "{scrubbed}");
    assert!(!scrubbed.contains("abc999"), "{scrubbed}");
}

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

#[test]
fn handles_multibyte_unicode_paths_and_bounded_nested_url_recursion() {
    // H1: byte index 3 inside multi-byte UTF-8 path segments must never panic.
    for path_url in [
        "https://example.com/\u{1f980}",
        "https://example.com/\u{00e9}\u{00e9}",
        "https://example.com/a\u{65e5}",
    ] {
        let out = redact_url_secrets(path_url);
        assert!(out.starts_with("https://example.com/"), "{out}");
    }

    // H2: deeply nested URL payload must terminate quickly without stack overflow or O(D^2) blowup.
    let nested = format!("{}x", "http://a?b=".repeat(2000));
    let out = redact_url_secrets(&nested);
    assert!(
        out.contains("nested") && out.contains("redacted"),
        "expected nested URL cap sentinel, got: {out}"
    );
    assert!(out.len() < 4096, "expected bounded output length, got {}", out.len());
}

#[test]
fn redacts_webhook_offsets_mixed_nested_urls_and_adjacent_delimiters() {
    // Offset & percent-encoded Discord / Slack webhooks
    for url in [
        "https://discord.com//api/webhooks/12345/SECRET_TOK",
        "https://proxy.example/discord/api/webhooks/12345/SECRET_TOK",
        "https://discord.com/api/%77ebhooks/12345/SECRET_TOK",
        "https://hooks.slack.com//services/T00/B00/SLACK_SECRET",
    ] {
        let out = redact_url_secrets(url);
        assert!(!out.contains("SECRET_TOK"), "{url} -> {out}");
        assert!(!out.contains("SLACK_SECRET"), "{url} -> {out}");
        assert!(out.contains("REDACTED"), "{url} -> {out}");
    }

    // Mixed-encoding nested URL query param
    let mixed = "https://proxy.example/dl?next=https%3A%2F%2Fuser:PASS_MIX@tracker.example%2Fdl?a=1";
    let out_mixed = redact_url_secrets(mixed);
    assert!(!out_mixed.contains("PASS_MIX"), "{out_mixed}");

    // Adjacent comma/semicolon-separated URLs
    let adj_comma = redact_urls_in_text("https://a.test?x=1,https://user:PASS_C@b.test");
    assert!(!adj_comma.contains("PASS_C"), "{adj_comma}");
    let adj_semi = redact_urls_in_text("https://a.test?x=1;https://user:PASS_S@b.test");
    assert!(!adj_semi.contains("PASS_S"), "{adj_semi}");
}

#[test]
fn redacts_truncated_escaped_and_odd_quote_json_cookies_auth_and_invite_text() {
    // Truncated JSON secret at EOF
    let trunc = redact_secrets_in_text(r#"{"access_token":"eyJhbGciOiTRUNCATED_SECRET"#);
    assert!(!trunc.contains("TRUNCATED_SECRET"), "{trunc}");
    assert!(trunc.contains("REDACTED"), "{trunc}");

    // Escaped JSON (e.g. Rust Debug error wrapping JSON), including escaped quotes/backslashes
    let escaped = redact_secrets_in_text(r#"Error("{\"access_token\":\"ESC_TOK\",\"client_secret\":\"ESC_CS\"}")"#);
    assert!(!escaped.contains("ESC_TOK"), "{escaped}");
    assert!(!escaped.contains("ESC_CS"), "{escaped}");
    let escaped_inner_q = redact_secrets_in_text(r#"Error("{\"password\":\"pw\\\"INNER_SECRET\",\"ok\":1}")"#);
    assert!(!escaped_inner_q.contains("INNER_SECRET"), "{escaped_inner_q}");
    let escaped_bs = redact_secrets_in_text(r#"Error("{\"password\":\"abc\\\\\"}")"#);
    assert!(!escaped_bs.contains("abc"), "{escaped_bs}");

    // Odd stray quote before JSON must not desync key matching
    let odd_q = redact_secrets_in_text(r#"Failed parsing "foo: {"access_token":"ODD_SECRET","api_key":"ODD_KEY"}"#);
    assert!(!odd_q.contains("ODD_SECRET"), "{odd_q}");
    assert!(!odd_q.contains("ODD_KEY"), "{odd_q}");

    // Comma-folded Set-Cookie with attributes (and Expires comma that is NOT a new cookie) + DQUOTE values
    let set_cookie = redact_secrets_in_text(
        "Set-Cookie: sid=S1_SECRET; Path=/; Expires=Wed, 21 Oct 2026 07:28:00 GMT; HttpOnly, csrf=S2_SECRET; Path=/",
    );
    assert!(!set_cookie.contains("S1_SECRET"), "{set_cookie}");
    assert!(!set_cookie.contains("S2_SECRET"), "{set_cookie}");
    assert!(set_cookie.contains("sid=REDACTED"), "{set_cookie}");
    assert!(set_cookie.contains("csrf=REDACTED"), "{set_cookie}");
    let set_cookie_dq = redact_secrets_in_text(r#"Set-Cookie: sid="DQ_S1"; Path=/, csrf="DQ_S2""#);
    assert!(!set_cookie_dq.contains("DQ_S1"), "{set_cookie_dq}");
    assert!(!set_cookie_dq.contains("DQ_S2"), "{set_cookie_dq}");

    // Authorization Digest, OAuth, escaped quoted MediaBrowser, and escaped-quote prefix MediaBrowser
    let digest = redact_secrets_in_text(r#"Authorization: Digest username="u", response="DIG_SECRET""#);
    assert!(!digest.contains("DIG_SECRET"), "{digest}");
    let oauth = redact_secrets_in_text(r#"Authorization: OAuth oauth_token="OAUTH_SECRET""#);
    assert!(!oauth.contains("OAUTH_SECRET"), "{oauth}");
    let mb_quoted = redact_secrets_in_text(r#"Authorization: "MediaBrowser Client=\"Marquee\", Token=\"JF_SECRET\"""#);
    assert!(!mb_quoted.contains("JF_SECRET"), "{mb_quoted}");
    let mb_esc_prefix = redact_secrets_in_text(r#"Authorization: \"MediaBrowser Client=\"Marquee\", Token=\"JF_ESC_SECRET\"\""#);
    assert!(!mb_esc_prefix.contains("JF_ESC_SECRET"), "{mb_esc_prefix}");

    // RFC 6265 DQUOTE Cookie value
    let dquote_cookie = redact_secrets_in_text(r#"Cookie: session="CK_S1"; other=CK_S2"#);
    assert!(!dquote_cookie.contains("CK_S1"), "{dquote_cookie}");
    assert!(!dquote_cookie.contains("CK_S2"), "{dquote_cookie}");

    // Invite path parity in free text
    let inv_dup = redact_secrets_in_text("GET /invite/invite/INV_SECRET_1 404");
    assert!(!inv_dup.contains("INV_SECRET_1"), "{inv_dup}");
    let inv_enc = redact_secrets_in_text("GET /%69nvite/INV_SECRET_2 404");
    assert!(!inv_enc.contains("INV_SECRET_2"), "{inv_enc}");
}

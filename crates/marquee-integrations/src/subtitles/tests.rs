//! Unit and `wiremock` integration tests for `marquee-integrations::subtitles` (Wave S2b-1).
//!
//! Covers bounded archive extraction (`.zip`, `.xz`, `.rar`/`.7z`, `>64` entries),
//! `ffmpeg silencedetect` parsing, and OpenSubtitles.com REST v1 (`parent_*` TV IDs, JWT login,
//! `406` quota exhaustion). Remaining 5 provider tests arrive in Wave S2b-2.

use std::io::{Cursor, Write};

use secrecy::SecretString;
use serde_json::json;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use marquee_domain::enums::{
    HearingImpairedPolicy, MediaType, SubtitleFormat, SubtitleProviderType,
};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

use super::{
    MAX_ARCHIVE_ENTRIES, SubtitleProviderConfig, SubtitleProviderError, SubtitleSearchQuery,
    build_subtitle_provider, extract_subtitle_payload, parse_silencedetect_to_speech_spans,
};

fn test_cfg(
    provider_type: SubtitleProviderType,
    base_url: String,
    api_key: Option<&str>,
) -> SubtitleProviderConfig {
    SubtitleProviderConfig {
        provider_type,
        base_url,
        api_key: api_key.map(|k| SecretString::from(k.to_string())),
        username: None,
        password: None,
        allow_insecure_tls: false,
        explicit_proxy: None,
        user_agent: "Marquee-Test v2.1".to_string(),
        allow_loopback_for_tests: true,
    }
}

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buf.into_inner()
}

fn make_xz(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut writer =
            lzma_rust2::XzWriter::new(&mut out, lzma_rust2::XzOptions::default()).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap();
    }
    out
}

#[test]
fn unpack_handles_zip_season_pack_xz_and_rejects_rar_7z_and_entry_overflow() {
    let zip_bytes = make_zip(&[
        ("__MACOSX/._ep1.srt", b"junk"),
        ("Show.S01E01.WEB-DL.srt", b"1\n00:00:01,000 --> 00:00:02,000\nEp1\n"),
        ("Show.S01E02.WEB-DL.srt", b"1\n00:00:01,000 --> 00:00:02,000\nEp2\n"),
    ]);
    let (data, fmt, fname) = extract_subtitle_payload(&zip_bytes, None, Some(1), Some(2)).unwrap();
    assert_eq!(fmt, SubtitleFormat::Srt);
    assert_eq!(fname.as_deref(), Some("Show.S01E02.WEB-DL.srt"));
    assert!(String::from_utf8(data).unwrap().contains("Ep2"));

    let ass = b"[Script Info]\nTitle: Anime\n\n[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Hi\n";
    let xz_bytes = make_xz(ass);
    let (unpacked, xfmt, xname) =
        extract_subtitle_payload(&xz_bytes, Some("ep01.ass.xz"), None, None).unwrap();
    assert_eq!(xfmt, SubtitleFormat::Ass);
    assert_eq!(xname.as_deref(), Some("ep01.ass"));
    assert!(String::from_utf8(unpacked).unwrap().contains("[Script Info]"));

    assert!(matches!(
        extract_subtitle_payload(b"Rar!\x1a\x07\x00dummy", None, None, None),
        Err(SubtitleProviderError::UnsupportedArchive(_))
    ));
    assert!(matches!(
        extract_subtitle_payload(b"7z\xbc\xaf\x27\x1c\x00\x04dummy", None, None, None),
        Err(SubtitleProviderError::UnsupportedArchive(_))
    ));

    let many_entries: Vec<(String, &'static [u8])> = (0..=MAX_ARCHIVE_ENTRIES)
        .map(|i| (format!("f{i}.srt"), b"x".as_slice()))
        .collect();
    let refs: Vec<(&str, &[u8])> = many_entries.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    let bomb = make_zip(&refs);
    assert!(matches!(
        extract_subtitle_payload(&bomb, None, None, None),
        Err(SubtitleProviderError::ArchiveTooLarge(_))
    ));
}

#[test]
fn silencedetect_parser_inverts_silence_intervals_into_speech_spans() {
    let stderr = "\
        [silencedetect @ 0x1] silence_start: 0.0\n\
        [silencedetect @ 0x1] silence_end: 2.5 | silence_duration: 2.5\n\
        [silencedetect @ 0x1] silence_start: 6.0\n\
        [silencedetect @ 0x1] silence_end: 8.0 | silence_duration: 2.0\n\
        [silencedetect @ 0x1] silence_start: 12.0\n";
    let spans = parse_silencedetect_to_speech_spans(stderr, Some(15_000));
    assert_eq!(spans.len(), 2);
    assert_eq!((spans[0].start_ms, spans[0].end_ms), (2_500, 6_000));
    assert_eq!((spans[1].start_ms, spans[1].end_ms), (8_000, 12_000));
}

#[tokio::test]
async fn opensubtitles_uses_parent_tv_ids_jwt_login_and_maps_406_to_quota_exhausted() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/subtitles"))
        .and(query_param("parent_tmdb_id", "1396"))
        .and(query_param("season_number", "1"))
        .and(query_param("episode_number", "1"))
        .and(header("api-key", "os-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "attributes": {
                    "language": "en",
                    "release": "Breaking.Bad.S01E01.1080p.WEB-DL",
                    "foreign_parts_only": false,
                    "hearing_impaired": false,
                    "moviehash_match": true,
                    "files": [{ "file_id": 777, "file_name": "bb.s01e01.srt" }]
                }
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "token": "jwt-123",
            "base_url": server.uri()
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/download"))
        .and(header("authorization", "Bearer jwt-123"))
        .respond_with(ResponseTemplate::new(406).set_body_json(json!({
            "remaining": 0,
            "reset_time_utc": "2027-01-01T00:00:00Z"
        })))
        .mount(&server)
        .await;

    let mut cfg = test_cfg(SubtitleProviderType::OpenSubtitles, server.uri(), Some("os-key"));
    cfg.username = Some("alice".to_string());
    cfg.password = Some(SecretString::from("secret".to_string()));
    let provider = build_subtitle_provider(cfg, HttpClientFactory::new_default(), HttpResilience::default()).unwrap();

    let hits = provider
        .search(&SubtitleSearchQuery {
            media_type: Some(MediaType::Series),
            tmdb_id: Some(1396),
            season: Some(1),
            episode: Some(1),
            languages: vec!["en".to_string()],
            hearing_impaired: HearingImpairedPolicy::Exclude,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].moviehash_match);

    let err = provider.download(&hits[0], Some(1), Some(1)).await.unwrap_err();
    assert!(matches!(err, SubtitleProviderError::QuotaExhausted { remaining: Some(0), .. }));
}

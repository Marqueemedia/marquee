//! Unit and `wiremock` integration tests for `marquee-integrations::subtitles`.
//!
//! Covers all 6 REST providers (OpenSubtitles `parent_*` IDs + JWT + `406` quota, SubDL
//! `x-api-key` download + season-pack `.zip`, SubSource `X-API-Key`, Subvault `tvdb_id` + `423`,
//! AnimeTosho `?aid=` + `.xz` decompression, Jimaku `ja`-only short-circuit + `.rar` skip),
//! bounded archive guards (`.rar`/`.7z`, `>64` entries), and `silencedetect` parsing.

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
    MAX_ARCHIVE_ENTRIES, ProviderSubtitleHit, SubtitleProviderConfig, SubtitleProviderError,
    SubtitleSearchQuery, build_subtitle_provider, extract_subtitle_payload,
    parse_silencedetect_to_speech_spans,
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
fn unpack_rejects_oversized_xz_lzma2_dictionary() {
    fn ieee_crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
            }
        }
        !crc
    }

    // Minimal valid XZ stream header (CRC32 verified) with LZMA2 filter requesting a 1 GiB
    // dictionary (prop byte 0x24 -> well above MAX_XZ_DICT_MEMORY_KIB = 32 MiB).
    let header_flags = [0x00u8, 0x01u8]; // CRC32 check
    let mut header = Vec::from([0xFD, b'7', b'z', b'X', b'Z', 0x00]);
    header.extend_from_slice(&header_flags);
    header.extend_from_slice(&ieee_crc32(&header_flags).to_le_bytes());

    // Block header: total size = 12 bytes (8-byte body + 4-byte CRC32), encoded as (12/4)-1 = 2.
    // flags = 0x00 (1 filter, no compressed/uncompressed sizes),
    // filter id = 0x21 (LZMA2), props len = 0x01, dict prop = 0x24 (1 GiB), 3 pad bytes, CRC32.
    let bh_body = [0x02u8, 0x00, 0x21, 0x01, 0x24, 0x00, 0x00, 0x00];
    let mut payload = header;
    payload.extend_from_slice(&bh_body);
    payload.extend_from_slice(&ieee_crc32(&bh_body).to_le_bytes());
    payload.push(0x00);

    let err = extract_subtitle_payload(&payload, Some("bomb.ass.xz"), None, None)
        .expect_err("oversized LZMA2 dict must be rejected without allocating");
    assert!(
        matches!(err, SubtitleProviderError::ArchiveTooLarge(_)),
        "expected ArchiveTooLarge, got {err:?}"
    );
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

#[tokio::test]
async fn subdl_subsource_subvault_animetosho_and_jimaku_contracts_work_end_to_end() {
    let server = MockServer::start().await;
    let factory = HttpClientFactory::new_default();
    let resilience = HttpResilience::default();

    // 1. SubDL search + authenticated zip download
    let subdl_zip = make_zip(&[("Movie.S01E03.srt", b"1\n00:00:01,000 --> 00:00:02,000\nSubDL\n")]);
    Mock::given(method("GET"))
        .and(path("/subtitles"))
        .and(query_param("unpack", "1"))
        .and(query_param("api_key", "sdl-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "subtitles": [{
                "release_name": "Movie.S01E03.1080p.WEB-DL",
                "lang": "EN",
                "url": "/dl/movie.zip",
                "n_id": 55
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/movie.zip"))
        .and(header("x-api-key", "sdl-key"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(subdl_zip))
        .mount(&server)
        .await;
    let subdl = build_subtitle_provider(
        test_cfg(SubtitleProviderType::SubDl, server.uri(), Some("sdl-key")),
        factory.clone(),
        resilience.clone(),
    )
    .unwrap();
    let sh = subdl
        .search(&SubtitleSearchQuery {
            media_type: Some(MediaType::Series),
            imdb_id: Some("tt1234567".to_string()),
            season: Some(1),
            episode: Some(3),
            languages: vec!["en".to_string()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(sh.len(), 1);
    let sdl_dl = subdl.download(&sh[0], Some(1), Some(3)).await.unwrap();
    assert!(String::from_utf8(sdl_dl.raw_bytes).unwrap().contains("SubDL"));

    // SubDL must reject unrelated third-party download origins with SsrfBlocked (0 requests sent).
    let third_party = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ext.srt"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"1\n00:00:01,000 --> 00:00:02,000\nExt\n".as_slice()))
        .mount(&third_party)
        .await;
    let mut ext_hit = sh[0].clone();
    ext_hit.download_token = format!("{}/ext.srt", third_party.uri());
    let ext_err = subdl.download(&ext_hit, Some(1), Some(3)).await.unwrap_err();
    assert!(
        matches!(ext_err, SubtitleProviderError::SsrfBlocked(_)),
        "expected SsrfBlocked, got {ext_err:?}"
    );
    let ext_reqs = third_party.received_requests().await.unwrap();
    assert!(ext_reqs.is_empty(), "unrelated download host must never be contacted");

    // 2. SubSource X-API-Key movie lookup + list
    Mock::given(method("GET"))
        .and(path("/movies/search"))
        .and(header("x-api-key", "ss-key"))
        .and(query_param("searchType", "imdb"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "id": 99, "title": "Dune", "releaseYear": 2021 }]
        })))
        .mount(&server)
        .await;
    let ss_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/movies/search"))
        .and(header("x-api-key", "ss-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "id": 99, "title": "Dune", "releaseYear": 2021 }]
        })))
        .mount(&ss_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/subtitles"))
        .and(query_param("movieId", "99"))
        .and(header("x-api-key", "ss-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "subtitleId": 404, "language": "english", "releaseInfo": ["Dune.2021.1080p.WEB-DL"] }]
        })))
        .mount(&ss_server)
        .await;
    let subsource = build_subtitle_provider(
        test_cfg(SubtitleProviderType::SubSource, ss_server.uri(), Some("ss-key")),
        factory.clone(),
        resilience.clone(),
    )
    .unwrap();
    let ss_hits = subsource
        .search(&SubtitleSearchQuery {
            media_type: Some(MediaType::Movie),
            imdb_id: Some("tt1160419".to_string()),
            languages: vec!["en".to_string()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(ss_hits.len(), 1);

    // 3. Subvault 423 Locked -> transient RateLimited(15s)
    let sv_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/shows/external/tvdb/81189"))
        .respond_with(ResponseTemplate::new(423))
        .mount(&sv_server)
        .await;
    let subvault = build_subtitle_provider(
        test_cfg(SubtitleProviderType::Subvault, sv_server.uri(), None),
        factory.clone(),
        resilience.clone(),
    )
    .unwrap();
    let sv_err = subvault
        .search(&SubtitleSearchQuery {
            media_type: Some(MediaType::Series),
            tvdb_id: Some(81189),
            season: Some(1),
            episode: Some(1),
            languages: vec!["en".to_string()],
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(sv_err, SubtitleProviderError::RateLimited { retry_after_secs: 15 }));

    // 4. AnimeTosho ?aid= + real .xz attachment decompression
    let at_server = MockServer::start().await;
    let xz_ass = make_xz(b"[Script Info]\nTitle: Tosho\n");
    Mock::given(method("GET"))
        .and(path("/json"))
        .and(query_param("aid", "1234"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "title": "[SubsPlease] Frieren - 05 (1080p)",
                "attachments": [{
                    "id": 88,
                    "name": "Frieren.05.ass.xz",
                    "type": "subtitle",
                    "lang": "en",
                    "url": format!("{}/att/88.ass.xz", at_server.uri())
                }]
            }
        ])))
        .mount(&at_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/att/88.ass.xz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(xz_ass))
        .mount(&at_server)
        .await;
    let tosho = build_subtitle_provider(
        test_cfg(
            SubtitleProviderType::AnimeTosho,
            format!("{}/json", at_server.uri()),
            None,
        ),
        factory.clone(),
        resilience.clone(),
    )
    .unwrap();
    let at_hits = tosho
        .search(&SubtitleSearchQuery {
            media_type: Some(MediaType::Anime),
            anidb_id: Some(1234),
            episode: Some(5),
            languages: vec!["en".to_string()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(at_hits.len(), 1);
    let at_dl = tosho.download(&at_hits[0], None, Some(5)).await.unwrap();
    assert_eq!(at_dl.format, SubtitleFormat::Ass);
    assert!(String::from_utf8(at_dl.raw_bytes).unwrap().contains("Tosho"));

    // 5. Jimaku short-circuits English queries with ZERO HTTP calls, and skips .rar files on `ja`.
    let jm_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/entries/search"))
        .and(query_param("anilist_id", "154587"))
        .and(header("authorization", "jm-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{ "id": 7 }])))
        .mount(&jm_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/entries/7/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "name": "pack.rar", "url": format!("{}/pack.rar", jm_server.uri()) },
            { "name": "ep01.ass", "url": format!("{}/ep01.ass", jm_server.uri()) }
        ])))
        .mount(&jm_server)
        .await;
    let jimaku = build_subtitle_provider(
        test_cfg(SubtitleProviderType::Jimaku, jm_server.uri(), Some("jm-key")),
        factory,
        resilience,
    )
    .unwrap();
    let en_skip = jimaku
        .search(&SubtitleSearchQuery {
            media_type: Some(MediaType::Anime),
            anilist_id: Some(154587),
            episode: Some(1),
            languages: vec!["en".to_string()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(en_skip.is_empty());
    assert!(jm_server.received_requests().await.unwrap().is_empty());

    let ja_hits = jimaku
        .search(&SubtitleSearchQuery {
            media_type: Some(MediaType::Anime),
            anilist_id: Some(154587),
            episode: Some(1),
            languages: vec!["ja".to_string()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(ja_hits.len(), 1);
    assert_eq!(ja_hits[0].release_name, "ep01.ass");

    // Arbitrary public HTTPS download_token must be blocked across URL-based providers.
    let mut evil_sv = ja_hits[0].clone();
    evil_sv.download_token = "https://evil.example/sub.srt".to_string();
    assert!(matches!(
        subvault.download(&evil_sv, Some(1), Some(1)).await.unwrap_err(),
        SubtitleProviderError::SsrfBlocked(_)
    ));
    assert!(matches!(
        tosho.download(&evil_sv, None, Some(5)).await.unwrap_err(),
        SubtitleProviderError::SsrfBlocked(_)
    ));
    assert!(matches!(
        jimaku.download(&evil_sv, None, Some(1)).await.unwrap_err(),
        SubtitleProviderError::SsrfBlocked(_)
    ));
}

#[tokio::test]
async fn opensubtitles_retries_once_on_401_and_parses_406_reset_time() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "token": "jwt-fresh",
            "base_url": server.uri()
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/subtitles"))
        .respond_with(ResponseTemplate::new(406).set_body_json(json!({
            "remaining": 0,
            "reset_time_utc": "2027-01-01T00:00:00Z"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/download"))
        .and(header("authorization", "Bearer jwt-fresh"))
        .respond_with(ResponseTemplate::new(401))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/download"))
        .and(header("authorization", "Bearer jwt-fresh"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "link": format!("{}/file.srt", server.uri()),
            "remaining": 19,
            "reset_time_utc": "2027-01-01T00:00:00Z"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/file.srt"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(
            b"1\n00:00:01,000 --> 00:00:02,000\nRetried\n".as_slice(),
        ))
        .mount(&server)
        .await;

    let mut cfg = test_cfg(SubtitleProviderType::OpenSubtitles, server.uri(), Some("os-key"));
    cfg.username = Some("user".to_string());
    cfg.password = Some("pass".to_string().into());
    let os = build_subtitle_provider(cfg, HttpClientFactory::new_default(), HttpResilience::new())
        .unwrap();

    let s_err = os
        .search(&SubtitleSearchQuery {
            imdb_id: Some("tt1234567".to_string()),
            languages: vec!["en".to_string()],
            ..Default::default()
        })
        .await
        .unwrap_err();
    match s_err {
        SubtitleProviderError::QuotaExhausted { reset_at, remaining } => {
            assert_eq!(remaining, Some(0));
            assert!(reset_at.is_some(), "expected reset_time_utc parsed on 406 search");
        }
        other => panic!("expected QuotaExhausted, got {other:?}"),
    }

    let hit = ProviderSubtitleHit {
        provider_type: SubtitleProviderType::OpenSubtitles,
        provider_sub_id: "123".to_string(),
        language: "en".to_string(),
        format: SubtitleFormat::Srt,
        release_name: "Test".to_string(),
        forced: false,
        hearing_impaired: false,
        moviehash_match: false,
        matched_by_id: true,
        season: None,
        episode: None,
        download_token: "123".to_string(),
        uploader: None,
        download_count: None,
    };
    let dl = os.download(&hit, None, None).await.unwrap();
    assert_eq!(dl.quota_remaining, Some(19));
    assert!(String::from_utf8(dl.raw_bytes).unwrap().contains("Retried"));
}

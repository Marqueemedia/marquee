//! Unit and subprocess safety tests for `mediainfo::{prober, parser}`.
//!
//! Verifies HDR/DV/HDR10+ classification, audio scoring, `-protocol_whitelist file` enforcement,
//! signal-kill transient classification, and extreme duration clamping.

use std::path::Path;

use super::parser::{classify_audio_channels, frame_json_has_hdr10_plus, parse_ffprobe_json};
use super::prober::{MediaInfoProber, build_ffprobe_args, classify_ffprobe_exit_status};
use super::ProbeError;

#[test]
fn parses_ffprobe_4k_dv_atmos_payload() {
    let json = r#"{
        "format": { "duration": "9960.4" },
        "streams": [
            {
                "codec_type": "video",
                "codec_name": "hevc",
                "width": 3840,
                "height": 1600,
                "color_transfer": "smpte2084",
                "color_primaries": "bt2020",
                "side_data_list": [{ "side_data_type": "DOVI configuration record" }]
            },
            {
                "codec_type": "audio",
                "codec_name": "truehd",
                "profile": "Dolby TrueHD + Dolby Atmos",
                "channels": 8,
                "channel_layout": "7.1"
            },
            {
                "codec_type": "subtitle",
                "tags": { "language": "eng" }
            }
        ]
    }"#;

    let info = parse_ffprobe_json(json.as_bytes()).expect("should parse");
    assert_eq!(info.resolution.as_deref(), Some("2160p"));
    assert_eq!(info.video_codec.as_deref(), Some("HEVC"));
    assert_eq!(info.hdr_format.as_deref(), Some("DV HDR10"));
    assert_eq!(info.audio_codec.as_deref(), Some("TrueHD Atmos"));
    assert_eq!(info.audio_channels.as_deref(), Some("7.1"));
    assert_eq!(info.runtime_secs, Some(9960));
    assert_eq!(info.subtitle_languages, vec!["eng"]);
}

#[test]
fn prefers_best_non_commentary_audio_track_and_extracts_bit_depth() {
    let json = r#"{
        "format": { "duration": "7200.0" },
        "streams": [
            {
                "codec_type": "video",
                "codec_name": "hevc",
                "width": 1920,
                "height": 1080,
                "pix_fmt": "yuv420p10le"
            },
            {
                "codec_type": "audio",
                "codec_name": "ac3",
                "channels": 2,
                "channel_layout": "stereo",
                "disposition": { "comment": 1 },
                "tags": { "language": "eng", "title": "Director Commentary" }
            },
            {
                "codec_type": "audio",
                "codec_name": "truehd",
                "profile": "Dolby TrueHD + Dolby Atmos",
                "channels": 8,
                "channel_layout": "7.1",
                "disposition": { "default": 1 },
                "tags": { "language": "eng" }
            },
            {
                "codec_type": "audio",
                "codec_name": "eac3",
                "channels": 6,
                "channel_layout": "5.1",
                "tags": { "language": "jpn" }
            }
        ]
    }"#;

    let info = parse_ffprobe_json(json.as_bytes()).expect("should parse");
    assert_eq!(info.video_bit_depth, Some(10));
    assert_eq!(info.audio_codec.as_deref(), Some("TrueHD Atmos"));
    assert_eq!(info.audio_channels.as_deref(), Some("7.1"));
    assert_eq!(info.audio_languages, vec!["eng", "jpn"]);
}

#[test]
fn ffprobe_args_enforce_file_protocol_and_never_start_with_flag_dash() {
    for tricky in [
        "-help.mkv",
        "-version.mkv",
        "--show-license.mkv",
        "a;b.mkv",
        "$(id).mkv",
        "'quotes'.mkv",
        "concat:evil.mkv",
        "http://169.254.169.254/a.mkv",
    ] {
        let p = Path::new("/media/movies").join(tricky);
        let args = build_ffprobe_args(&p);
        let wl_idx = args
            .iter()
            .position(|a| a == "-protocol_whitelist")
            .expect("must pass -protocol_whitelist");
        assert_eq!(args[wl_idx + 1], "file");
        let input_arg = args.last().unwrap().to_string_lossy();
        assert!(
            input_arg.starts_with("file:"),
            "input arg must start with file: prefix, got {input_arg}"
        );
        assert!(
            !input_arg.starts_with('-'),
            "input arg must never start with '-': {input_arg}"
        );
    }
}

#[tokio::test]
async fn probe_file_handles_tricky_filenames_and_non_files_safely() {
    let dir = tempfile::TempDir::new().unwrap();
    let prober = MediaInfoProber::new(2);

    for name in [
        "-help.mkv",
        "-version.mkv",
        "a;b.mkv",
        "$(id).mkv",
        "'quotes'.mkv",
        "concat:evil.mkv",
    ] {
        let file_path = dir.path().join(name);
        std::fs::write(&file_path, b"not a real video file").unwrap();
        assert!(
            prober.probe_file(&file_path).await.is_none(),
            "dummy file '{name}' should safely return None"
        );
    }

    assert!(prober.probe_file(dir.path()).await.is_none());
    #[cfg(unix)]
    {
        let broken_link = dir.path().join("broken.mkv");
        std::os::unix::fs::symlink(dir.path().join("does-not-exist.mkv"), &broken_link).unwrap();
        assert!(prober.probe_file(&broken_link).await.is_none());
        assert!(matches!(
            prober.probe_file_detailed(&broken_link).await,
            Err(ProbeError::Io(_))
        ));
    }
    assert!(matches!(
        prober.probe_file_detailed(dir.path()).await,
        Err(ProbeError::NotARegularFile)
    ));
}

#[test]
fn classifies_dv_profiles_hdr10_plus_dual_layer_tags_und_and_channel_layouts() {
    let dv5 = r#"{
        "streams": [{
            "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160,
            "color_transfer": "smpte2084", "color_primaries": "bt2020",
            "side_data_list": [{
                "side_data_type": "DOVI configuration record",
                "dv_profile": 5, "dv_bl_signal_compatibility_id": 0
            }]
        }]
    }"#;
    assert_eq!(
        parse_ffprobe_json(dv5.as_bytes()).unwrap().hdr_format.as_deref(),
        Some("DV")
    );

    let dv81 = r#"{
        "streams": [{
            "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160,
            "side_data_list": [{
                "side_data_type": "DOVI configuration record",
                "dv_profile": 8, "dv_bl_signal_compatibility_id": 1
            }]
        }]
    }"#;
    assert_eq!(
        parse_ffprobe_json(dv81.as_bytes()).unwrap().hdr_format.as_deref(),
        Some("DV HDR10")
    );

    let dv7 = r#"{
        "streams": [
            { "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160, "color_transfer": "smpte2084", "color_primaries": "bt2020" },
            { "codec_type": "video", "codec_name": "hevc", "width": 1920, "height": 1080, "side_data_list": [{ "side_data_type": "DOVI configuration record", "dv_profile": 7, "dv_bl_signal_compatibility_id": 6 }] }
        ]
    }"#;
    assert_eq!(
        parse_ffprobe_json(dv7.as_bytes()).unwrap().hdr_format.as_deref(),
        Some("DV HDR10")
    );

    let vivid = r#"{
        "streams": [{
            "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160,
            "color_transfer": "smpte2084", "color_primaries": "bt2020",
            "side_data_list": [{ "side_data_type": "HDR Dynamic Metadata CUVA" }]
        }]
    }"#;
    assert_eq!(
        parse_ffprobe_json(vivid.as_bytes()).unwrap().hdr_format.as_deref(),
        Some("HDR10")
    );

    let frame_hdr10p = r#"{"frames":[{"side_data_list":[{"side_data_type":"HDR Dynamic Metadata SMPTE2094-40 (HDR10+)"}]}]}"#;
    assert!(frame_json_has_hdr10_plus(frame_hdr10p.as_bytes()));

    let mkv_tags = r#"{
        "streams": [
            { "codec_type": "audio", "codec_name": "ac3", "channels": 2, "channel_layout": "stereo", "tags": { "LANGUAGE": "und", "TITLE": "Director Commentary" } },
            { "codec_type": "audio", "codec_name": "flac", "channels": 3, "channel_layout": "3.0", "tags": { "LANGUAGE-IETF": "jpn" } },
            { "codec_type": "subtitle", "tags": { "LANGUAGE": "und" } },
            { "codec_type": "subtitle", "tags": { "LANGUAGE": "ENG" } }
        ]
    }"#;
    let info = parse_ffprobe_json(mkv_tags.as_bytes()).unwrap();
    assert_eq!(info.audio_codec.as_deref(), Some("FLAC"));
    assert_eq!(info.audio_channels.as_deref(), Some("3.0"));
    assert_eq!(info.audio_languages, vec!["jpn"]);
    assert_eq!(info.subtitle_languages, vec!["eng"]);

    assert_eq!(classify_audio_channels(Some(6), Some("6.0")).as_deref(), Some("6.0"));
    assert_eq!(classify_audio_channels(Some(6), Some("hexagonal")).as_deref(), Some("6.0"));
    assert_eq!(classify_audio_channels(Some(7), Some("7.0")).as_deref(), Some("7.0"));
    assert_eq!(classify_audio_channels(Some(4), Some("3.1")).as_deref(), Some("3.1"));
    assert_eq!(classify_audio_channels(Some(5), Some("4.1")).as_deref(), Some("4.1"));
    assert_eq!(classify_audio_channels(Some(8), Some("octagonal")).as_deref(), Some("8.0"));
}

#[test]
fn clamps_extreme_duration_and_classifies_signal_kill_as_io() {
    let json = r#"{"format": {"duration": "1e30"}, "streams": []}"#;
    let info = parse_ffprobe_json(json.as_bytes()).unwrap();
    assert_eq!(info.runtime_secs, Some(86_400 * 365));

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        let killed = std::process::ExitStatus::from_raw(9); // SIGKILL
        assert!(matches!(
            classify_ffprobe_exit_status(killed),
            ProbeError::Io(ref msg) if msg.contains("signal")
        ));
        let bad_exit = std::process::ExitStatus::from_raw(1 << 8); // exit code 1
        assert!(matches!(
            classify_ffprobe_exit_status(bad_exit),
            ProbeError::CorruptOrUnplayable { exit_code: Some(1), .. }
        ));
    }
}

#[test]
fn parses_rich_audio_and_subtitle_streams_with_mkv_stats_and_legacy_json_compat() {
    use super::forced_extract::{
        count_srt_cues, detect_unflagged_forced_subtitle_candidates,
        select_sparse_forced_by_cue_counts,
    };
    use super::ProbedMediaInfo;

    // Legacy JSON without `audio_streams` / `subtitle_streams` must still deserialize cleanly.
    let legacy = r#"{"resolution":"1080p","video_codec":"HEVC","hdr_format":null,"audio_codec":"AC3","audio_channels":"5.1","runtime_secs":3600,"audio_languages":["eng"],"subtitle_languages":["eng"]}"#;
    let legacy_info: ProbedMediaInfo = serde_json::from_str(legacy).expect("legacy json");
    assert!(legacy_info.audio_streams.is_empty());
    assert!(legacy_info.subtitle_streams.is_empty());

    let rich = r#"{
        "format": { "duration": "7200.0" },
        "streams": [
            { "index": 0, "codec_type": "video", "codec_name": "hevc", "width": 1920, "height": 1080 },
            {
                "index": 1, "codec_type": "audio", "codec_name": "ac3", "channels": 2, "channel_layout": "stereo",
                "disposition": { "comment": 1 },
                "tags": { "language": "eng", "title": "Director Commentary" }
            },
            {
                "index": 2, "codec_type": "audio", "codec_name": "eac3", "channels": 6, "channel_layout": "5.1",
                "disposition": { "default": 1 },
                "tags": { "language": "eng", "title": "Main 5.1" }
            },
            {
                "index": 3, "codec_type": "subtitle", "codec_name": "subrip",
                "disposition": { "default": 1 },
                "tags": { "language": "eng", "title": "English Full", "NUMBER_OF_FRAMES-eng": "1000", "NUMBER_OF_BYTES-eng": "50000" }
            },
            {
                "index": 4, "codec_type": "subtitle", "codec_name": "subrip",
                "tags": { "language": "eng", "title": "English", "NUMBER_OF_FRAMES-eng": "45", "NUMBER_OF_BYTES-eng": "1800" }
            },
            {
                "index": 5, "codec_type": "subtitle", "codec_name": "ass",
                "tags": { "language": "eng", "title": "Signs & Songs", "NUMBER_OF_FRAMES-eng": "30" }
            },
            {
                "index": 6, "codec_type": "subtitle", "codec_name": "hdmv_pgs_subtitle",
                "disposition": { "hearing_impaired": 1 },
                "tags": { "language": "eng", "title": "SDH" }
            },
            {
                "index": 7, "codec_type": "subtitle", "codec_name": "subrip",
                "disposition": { "forced": 1 },
                "tags": { "language": "fra", "NUMBER_OF_FRAMES": "20" }
            },
            {
                "index": 8, "codec_type": "subtitle", "codec_name": "subrip",
                "tags": { "language": "fra", "NUMBER_OF_FRAMES": "900" }
            }
        ]
    }"#;
    let info = parse_ffprobe_json(rich.as_bytes()).expect("rich json");
    assert_eq!(info.audio_streams.len(), 2);
    assert!(info.audio_streams[0].is_commentary);
    assert!(!info.audio_streams[0].is_primary);
    assert!(info.audio_streams[1].is_primary);
    assert_eq!(info.audio_streams[1].audio_index, 1);

    assert_eq!(info.subtitle_streams.len(), 6);
    assert_eq!(info.subtitle_streams[0].subtitle_index, 0);
    assert_eq!(info.subtitle_streams[0].mkv_frame_count, Some(1000));
    assert_eq!(info.subtitle_streams[0].mkv_byte_count, Some(50000));
    assert!(info.subtitle_streams[0].is_text);
    assert!(!info.subtitle_streams[3].is_text);
    assert_eq!(info.subtitle_streams[3].format, "pgs");
    assert!(info.subtitle_streams[3].is_hearing_impaired);
    assert!(info.subtitle_streams[4].is_forced);

    // Sparse forced detector selects ONLY stream 4 (45/1000 = 4.5%), skipping Signs & Songs (5)
    // and skipping French (7/8) because stream 7 is already flagged forced.
    let cands = detect_unflagged_forced_subtitle_candidates(&info.subtitle_streams);
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].stream_index, 4);
    assert_eq!(cands[0].subtitle_index, 1);
    assert!(!cands[0].needs_content_verify);

    // Cue-count fallback selects sparse stream when MKV stats tags are absent.
    let full_srt: String = (1..=200)
        .map(|i| format!("{i}\n00:00:01,000 --> 00:00:02,000\nHello {i}\n\n"))
        .collect();
    let forced_srt: String = (1..=10)
        .map(|i| format!("{i}\n00:00:01,000 --> 00:00:02,000\nBonjour {i}\n\n"))
        .collect();
    assert_eq!(count_srt_cues(&full_srt), 200);
    assert_eq!(count_srt_cues(&forced_srt), 10);
    let mut s_full = info.subtitle_streams[0].clone();
    s_full.mkv_frame_count = None;
    s_full.mkv_byte_count = None;
    let mut s_forced = info.subtitle_streams[1].clone();
    s_forced.mkv_frame_count = None;
    s_forced.mkv_byte_count = None;
    let verify_cands = detect_unflagged_forced_subtitle_candidates(&[s_full.clone(), s_forced.clone()]);
    assert_eq!(verify_cands.len(), 2);
    assert!(verify_cands.iter().all(|c| c.needs_content_verify));
    let (winner, _srt, ratio) =
        select_sparse_forced_by_cue_counts(&[(s_full, full_srt), (s_forced, forced_srt)])
            .expect("should detect sparse forced via cues");
    assert_eq!(winner.stream_index, 4);
    assert!((ratio - 0.05).abs() < 1e-6);
}

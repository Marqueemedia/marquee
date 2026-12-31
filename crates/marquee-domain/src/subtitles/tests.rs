//! Unit tests for `marquee-domain::subtitles` (`lang`, `moviehash`, `scorer`, `scrubber`, `align`).

use std::io::Cursor;

use crate::enums::{HearingImpairedPolicy, HiTagStyle, MediaType, SubtitleFormat};

use super::*;

#[test]
fn canonicalizes_languages_keeps_regional_variants_distinct_and_maps_provider_codes() {
    assert_eq!(canonicalize_subtitle_language("pb").as_deref(), Some("pt-BR"));
    assert_eq!(canonicalize_subtitle_language("chs").as_deref(), Some("zh-Hans"));
    assert_eq!(canonicalize_subtitle_language("cht").as_deref(), Some("zh-Hant"));
    assert_eq!(canonicalize_subtitle_language("fre").as_deref(), Some("fr"));
    assert_eq!(canonicalize_subtitle_language("eng").as_deref(), Some("en"));
    assert_eq!(canonicalize_subtitle_language("es_mx").as_deref(), Some("es-419"));

    assert!(subtitle_languages_match("en", "en-US"));
    assert!(subtitle_languages_match("pt", "pt-BR"));
    assert!(!subtitle_languages_match("pt-BR", "pt-PT"));
    assert!(!subtitle_languages_match("zh-Hans", "zh-Hant"));
    assert!(!subtitle_languages_match("en", "und"));

    assert_eq!(to_opensubtitles_lang_code("pt-BR"), "pt-br");
    assert_eq!(to_opensubtitles_lang_code("zh-Hans"), "zh-cn");
    assert_eq!(to_subdl_lang_code("pt-BR"), "BR_PT");
    assert_eq!(to_subsource_lang_name("pt-BR"), "brazilian_portuguese");
    assert_eq!(to_subsource_lang_name("es-419"), "spanish_latin_america");
    assert_eq!(to_subvault_iso639_2b("fr-CA"), "fre");
    assert_eq!(to_subvault_iso639_2b("de"), "ger");

    assert_eq!(
        format_subtitle_sidecar_filename(
            "Movie.2024",
            "eng",
            true,
            true,
            HiTagStyle::Sdh,
            true,
            SubtitleFormat::Srt
        ),
        "Movie.2024.en.forced.sdh.default.srt"
    );
}

#[test]
fn computes_osdb_moviehash_deterministically_and_rejects_tiny_files() {
    assert!(compute_osdb_moviehash_from_chunks(&[0u8; 1024], &[0u8; 1024], 2048).is_none());

    let mut data = vec![0u8; OSDB_MIN_FILE_BYTES as usize];
    data[0..8].copy_from_slice(&1u64.to_le_bytes());
    let last_start = data.len() - 8;
    data[last_start..].copy_from_slice(&2u64.to_le_bytes());

    let expected = format!("{:016x}", OSDB_MIN_FILE_BYTES + 1 + 2);
    let mut cursor = Cursor::new(&data);
    let got = compute_osdb_moviehash_reader(&mut cursor, OSDB_MIN_FILE_BYTES)
        .unwrap()
        .unwrap();
    assert_eq!(got, expected);
}

#[test]
fn scores_candidates_with_hash_autowin_edition_penalty_audio_skip_and_hi_policy() {
    let target = SubtitleTargetContext {
        media_type: MediaType::Movie,
        file_name: "Dune.2021.2160p.BluRay.REMUX.Extended.HEVC-FLUX.mkv".to_string(),
        season: None,
        episode: None,
        primary_audio_language: Some("eng".to_string()),
        edition: Some("Extended".to_string()),
        quality_source: Some("BluRay".to_string()),
        release_group: Some("FLUX".to_string()),
        resolution: Some("2160p".to_string()),
        video_codec: Some("HEVC".to_string()),
    };
    let rule_std = SubtitleProfileItemRule {
        language: "en".to_string(),
        forced: false,
        hearing_impaired: HearingImpairedPolicy::Exclude,
        only_when_audio_mismatch: true,
        min_score: 70,
    };
    assert!(should_skip_slot_for_audio(&rule_std, Some("eng")));
    let rule_forced = SubtitleProfileItemRule {
        forced: true,
        ..rule_std.clone()
    };
    assert!(!should_skip_slot_for_audio(&rule_forced, Some("eng")));

    // Exact moviehash auto-wins with 120.
    let hash_hit = SubtitleCandidateMeta {
        language: "en".to_string(),
        release_name: "unrelated.name.srt".to_string(),
        forced: true,
        hearing_impaired: false,
        moviehash_match: true,
        matched_by_id: false,
        season: None,
        episode: None,
    };
    let hash_res = score_subtitle_candidate(&target, &rule_forced, &hash_hit, false).unwrap();
    assert_eq!(hash_res.score, 120);
    assert!(hash_res.exact_hash_match);
    assert!(!is_subtitle_upgradeable(Some(120), true, 100));
    assert!(is_subtitle_upgradeable(Some(85), false, 100));

    // Edition mismatch penalizes theatrical subs (-40) so they miss threshold.
    let theatrical = SubtitleCandidateMeta {
        language: "en".to_string(),
        release_name: "Dune.2021.2160p.BluRay.HEVC-FLUX".to_string(),
        forced: false,
        hearing_impaired: false,
        moviehash_match: false,
        matched_by_id: true,
        season: None,
        episode: None,
    };
    let th_res = score_subtitle_candidate(&target, &rule_std, &theatrical, false).unwrap();
    assert!(!th_res.meets_threshold);

    // Exclude HI rejects unless `allow_sdh_strip = true`.
    let hi_cand = SubtitleCandidateMeta {
        hearing_impaired: true,
        release_name: "Dune.2021.2160p.BluRay.Extended.HEVC-FLUX".to_string(),
        ..theatrical
    };
    assert!(score_subtitle_candidate(&target, &rule_std, &hi_cand, false).is_none());
    let strip_res = score_subtitle_candidate(&target, &rule_std, &hi_cand, true).unwrap();
    assert!(strip_res.needs_sdh_strip);
    assert!(strip_res.meets_threshold);
}

#[test]
fn decodes_encodings_strips_ads_xss_and_sdh_and_preserves_ass_styles() {
    // Windows-1252 "café"
    let win1252 = b"1\n00:00:01,000 --> 00:00:02,000\ncaf\xe9\n";
    let decoded = decode_subtitle_to_utf8(win1252);
    assert!(decoded.contains("café"));

    // UTF-16LE BOM
    let mut utf16 = vec![0xFF, 0xFE];
    for unit in "1\n00:00:01,000 --> 00:00:02,000\nHello\n".encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    assert!(decode_subtitle_to_utf8(&utf16).contains("Hello"));

    // Ad cue + script block + SDH removal
    let dirty = "1\n00:00:01,000 --> 00:00:02,000\nSupport us and become VIP member\n\n\
                 2\n00:00:03,000 --> 00:00:05,000\n[door creaks]\n<script>alert(1)</script>JOHN: Hello there!\n\n\
                 3\n00:00:06,000 --> 00:00:08,000\n♪ music playing ♪\n";
    let clean = sanitize_subtitle_text(SubtitleFormat::Srt, dirty, true, false);
    assert!(!clean.contains("VIP member"));
    assert!(!clean.contains("script"));
    assert!(!clean.contains("[door creaks]"));
    assert!(!clean.contains("JOHN:"));
    assert!(clean.contains("Hello there!"));
    assert!(validate_subtitle_text(SubtitleFormat::Srt, &clean));

    // BOM output
    let with_bom = sanitize_subtitle_text(SubtitleFormat::Srt, dirty, false, true);
    assert!(with_bom.starts_with('\u{feff}'));

    // ASS style & override preservation during shift
    let ass = "[Script Info]\nTitle: Test\n\n[Events]\n\
               Dialogue: 0,0:00:01.00,0:00:03.50,Default,,0,0,0,,{\\i1}Hello{\\i0}\n";
    let spans = parse_ass_dialogue_spans(ass);
    assert_eq!(spans, vec![TimeSpan { start_ms: 1000, end_ms: 3500 }]);
    let shifted = shift_ass_timestamps(ass, |_, s, e| (s + 2000, e + 2000));
    assert!(shifted.contains("[Script Info]"));
    assert!(shifted.contains("0:00:03.00,0:00:05.50"));
    assert!(shifted.contains("{\\i1}Hello{\\i0}"));
}

fn build_spans(count: i64, break_at: Option<(i64, i64)>) -> Vec<TimeSpan> {
    let mut t = 10_000i64;
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        if let Some((b_idx, jump)) = break_at
            && i == b_idx
        {
            t += jump;
        }
        let dur = 1_100 + ((i * 733) % 2_400);
        let gap = 1_800 + ((i * 1_913 + i * i * 97) % 6_500);
        out.push(TimeSpan { start_ms: t, end_ms: t + dur });
        t += dur + gap;
    }
    out
}

#[test]
fn dp_aligner_fixes_constant_offset_fps_drift_and_mid_episode_split() {
    // Non-periodic speech-like spans so offsets are uniquely identifiable (avoiding modulo aliasing).
    // 1. Constant +3500 ms shift
    let reference = build_spans(60, None);
    let shifted_tgt: Vec<TimeSpan> = reference
        .iter()
        .map(|s| TimeSpan { start_ms: s.start_ms - 3_500, end_ms: s.end_ms - 3_500 })
        .collect();
    let res = align_spans(&reference, &shifted_tgt, &AlignOptions::default()).unwrap();
    assert!((res.global_offset_ms - 3_500).abs() <= 100, "got {}", res.global_offset_ms);
    assert!((res.fps_ratio - 1.0).abs() < 1e-4);
    assert!(res.confidence > 0.9);

    // 2. 25fps -> 23.976fps drift
    let pal_ratio = 25.0 / 23.976;
    let drift_tgt: Vec<TimeSpan> = reference
        .iter()
        .map(|s| TimeSpan {
            start_ms: ((s.start_ms as f64) * pal_ratio).round() as i64,
            end_ms: ((s.end_ms as f64) * pal_ratio).round() as i64,
        })
        .collect();
    let drift_res = align_spans(&reference, &drift_tgt, &AlignOptions::default()).unwrap();
    assert!((drift_res.fps_ratio - (23.976 / 25.0)).abs() < 1e-3, "got {}", drift_res.fps_ratio);

    // 3. Mid-episode commercial-break split (+4000 ms jump halfway through 80 cues)
    let split_ref = build_spans(80, Some((50, 4_000)));
    let split_tgt = build_spans(80, None);
    let opts = AlignOptions { try_fps_ratios: false, ..Default::default() };
    let split_res = align_spans(&split_ref, &split_tgt, &opts).unwrap();
    assert!(split_res.segments.len() >= 2, "expected commercial-break split, got {:?}", split_res.segments);
    assert!((split_res.map_cue(5, split_tgt[5].start_ms, split_tgt[5].end_ms).0 - split_ref[5].start_ms).abs() <= 150);
    assert!((split_res.map_cue(70, split_tgt[70].start_ms, split_tgt[70].end_ms).0 - split_ref[70].start_ms).abs() <= 150);

    // Ensure apply_alignment_to_cues clamps >= 0 and avoids overlaps.
    let cues = vec![
        SubtitleCue { start_ms: 1_000, end_ms: 4_000, text: "A".into() },
        SubtitleCue { start_ms: 3_500, end_ms: 6_000, text: "B".into() },
    ];
    let aligned_cues = apply_alignment_to_cues(&cues, &AlignmentResult {
        fps_ratio: 1.0,
        global_offset_ms: -2_000,
        segments: vec![],
        cue_offsets_ms: vec![],
        split_count: 0,
        overlap_score: 1.0,
        confidence: 1.0,
    });
    assert_eq!(aligned_cues[0].start_ms, 0);
    assert!(aligned_cues[1].start_ms >= aligned_cues[0].end_ms);
}

#[test]
fn scrubber_handles_utf8_fractional_overflow_and_whitespace_blank_lines() {
    let bad = "1\n00:00:01,éé --> 00:00:03,000\nMust skip\n   \n2\n99999999999999:00:00,000 --> 99999999999999:00:02,000\nOverflow\n\t\n3\n00:00:05,123 --> 00:00:07,456\nValid line A\n   \n4\n00:00:08,000 --> 00:00:10,000\nValid line B\n";
    let cues = parse_srt(bad);
    assert_eq!(cues.len(), 2);
    assert_eq!(cues[0].text, "Valid line A");
    assert_eq!(cues[0].start_ms, 5_123);
    assert_eq!(cues[1].text, "Valid line B");
    assert_eq!(cues[1].start_ms, 8_000);
}

#[test]
fn aligner_sorts_unsorted_ass_cues_and_keeps_unsplit_global_segment() {
    let reference = build_spans(60, None);
    let shift = 2_500i64;
    let mut unsorted_tgt: Vec<TimeSpan> = reference
        .iter()
        .map(|s| TimeSpan {
            start_ms: s.start_ms + shift,
            end_ms: s.end_ms + shift,
        })
        .collect();
    // Move a late ED/sign cue to index 0, mimicking style-grouped `.ass` files.
    let late = unsorted_tgt.pop().unwrap();
    unsorted_tgt.insert(0, late);

    let opts = AlignOptions {
        try_fps_ratios: false,
        ..Default::default()
    };
    let res = align_spans(&reference, &unsorted_tgt, &opts).unwrap();
    assert_eq!(res.split_count, 0, "expected single global segment, got {:?}", res.segments);
    assert_eq!(res.segments.len(), 1);
    assert!((res.global_offset_ms - (-shift)).abs() <= 100, "got {}", res.global_offset_ms);
    let mapped_late = res.map_cue(0, unsorted_tgt[0].start_ms, unsorted_tgt[0].end_ms);
    assert!((mapped_late.0 - reference.last().unwrap().start_ms).abs() <= 150);
}

#[test]
fn hardcoded_subtitle_tag_detector_true_positives_and_negatives() {
    use super::has_hardcoded_subtitle_tag;

    for sample in [
        "Parasite.2019.KORSUB.1080p.HDRip.mkv",
        "Film.2024.KORSUBS.1080p.mkv",
        "Film.2024.CHISUB.1080p.mkv",
        "Film.2024.CHNSUBS.720p.mkv",
        "Dune.2024.1080p.HC.WEB-DL.mkv",
        "Movie.Name.HC.HDRip.XviD.mkv",
        "Show.S01E02.HC.1080p.mkv",
        "Movie (2024) [HC].mkv",
        "Anime - 01 [Hardsub].mkv",
        "Film.2024.Hard-Sub.1080p.mkv",
        "Film.2024.HC-Subs.720p.mkv",
        "Film.2024.1080p.Hardcoded.Subs.mkv",
        "Film.2024.1080p.Burned-In.mkv",
        "Movie.Hardcoded.Sub.mkv",
    ] {
        assert!(
            has_hardcoded_subtitle_tag(sample),
            "expected hardcoded-sub tag match for {sample:?}"
        );
    }

    for clean in [
        "Dune.2024.1080p.WEB-DL.DDP5.1.H264-GRP.mkv",
        "The.HC.Story.2024.1080p.WEB-DL.mkv",
        "HC.2024.1080p.WEB-DL.mkv",
        "Hardcoded (2024) 1080p WEB-DL.mkv",
        "Burned in Hell (2020) 1080p.mkv",
        "HC/Dune (2024).mkv",
        r"Hardsub Archive\Dune (2024).mkv",
        "",
    ] {
        assert!(
            !has_hardcoded_subtitle_tag(clean),
            "unexpected hardcoded-sub tag false positive for {clean:?}"
        );
    }
}

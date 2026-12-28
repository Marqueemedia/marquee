//! Unit test suite for the `marquee-domain::parser` release and filename parser.
//!
//! Covers editions, false-positive title guards, season packs vs. single episodes, years/CRC32,
//! anime batches, target language/edition matching, and release groups. Does *not* contain
//! production parser logic (`parser/{mod,episodes,metadata,release_group,title,target_match}.rs`).
//! Invariant: pure deterministic tests with zero external I/O or global state.

use std::path::Path;

use super::*;

#[test]
fn extracts_common_and_scene_editions() {
    assert_eq!(
        parse_release_name("Blade.Runner.1982.Final.Cut.2160p.UHD.BluRay.REMUX-FraMeSToR.mkv")
            .edition
            .as_deref(),
        Some("Final Cut")
    );
    assert_eq!(
        parse_release_name("Kingdom.of.Heaven.2005.Directors.Cut.1080p.BluRay.x264-GROUP.mkv")
            .edition
            .as_deref(),
        Some("Director's Cut")
    );
    assert_eq!(
        parse_release_name("Dune.Part.Two.2024.IMAX.Enhanced.2160p.WEB-DL.mkv")
            .edition
            .as_deref(),
        Some("IMAX Enhanced")
    );
    assert_eq!(
        parse_release_name("Dune.Part.Two.2024.IMAX.2160p.REMUX.mkv")
            .edition
            .as_deref(),
        Some("IMAX")
    );
    assert_eq!(
        parse_release_name("Spider-Man.2002.Open.Matte.1080p.WEB-DL.mkv")
            .edition
            .as_deref(),
        Some("Open Matte")
    );
    assert_eq!(
        parse_release_name("The.Lord.of.the.Rings.2001.Extended.Edition.2160p.mkv")
            .edition
            .as_deref(),
        Some("Extended Edition")
    );
    assert_eq!(
        parse_release_name("Movie (2024) {edition-Custom Super Cut} [Remux-2160p].mkv")
            .edition
            .as_deref(),
        Some("Custom Super Cut")
    );
}

#[test]
fn avoids_substring_and_title_word_false_positives() {
    assert_eq!(
        parse_release_name("Climax.2018.1080p.BluRay.x264-GROUP.mkv").edition,
        None
    );
    // Title words before year/metadata must not trigger edition, revision, audio, or HDR.
    assert_eq!(
        parse_release_name("Uncut.Gems.2019.1080p.BluRay.x264-GRP.mkv").edition,
        None
    );
    assert_eq!(
        parse_release_name("The.Final.Cut.2004.1080p.BluRay.x264-GRP.mkv").edition,
        None
    );
    assert_eq!(
        parse_release_name("Super.Hybrid.2010.1080p.BluRay.x264-GRP.mkv").edition,
        None
    );
    let proper_title = parse_release_name("A.Proper.Send.Off.2020.1080p.WEB-DL.x264-GRP.mkv");
    assert!(!proper_title.revision.is_proper());

    let opus_title = parse_release_name("Opus.2025.1080p.WEB-DL.x264-GRP.mkv");
    assert_eq!(opus_title.audio_codec, None);

    let mini_dv = parse_release_name("Mini.DV.1999.1080p.WEB-DL.x264-GRP.mkv");
    assert_eq!(mini_dv.hdr_format, None);

    let dv_grp = parse_release_name("Movie.2024.1080p.WEB-DL.x264-DV.mkv");
    assert_eq!(dv_grp.hdr_format, None);
}

#[test]
fn parses_season_packs_separately_from_single_episodes() {
    let pack_s = parse_release_name("1883.S01.1080p.WEB-DL.DDP5.1.H.264-GROUP");
    assert_eq!(pack_s.season, Some(1));
    assert_eq!(pack_s.episode, None);
    assert!(pack_s.is_batch);
    assert_eq!(pack_s.title, "1883");

    let pack_word = parse_release_name("1883.Season.1.Complete.2160p.WEB-DL-GROUP");
    assert_eq!(pack_word.season, Some(1));
    assert_eq!(pack_word.episode, None);
    assert!(pack_word.is_batch);
    assert_eq!(pack_word.title, "1883");

    let single_ep = parse_release_name("1883.S01E01.1080p.WEB-DL.DDP5.1.H.264-GROUP");
    assert_eq!(single_ep.season, Some(1));
    assert_eq!(single_ep.episode, Some(1));
    assert_eq!(single_ep.episodes, vec![1]);
    assert!(!single_ep.is_batch);
    assert_eq!(single_ep.title, "1883");

    // Product model `S24` immediately followed by movie year `2024` must not become Season 24.
    let s24 = parse_release_name("Samsung.Galaxy.S24.2024.1080p.WEB-DL.x264-GRP.mkv");
    assert_eq!(s24.season, None);
    assert!(!s24.is_batch);
    assert_eq!(s24.year, Some(2024));
}

#[test]
fn handles_years_in_titles_crc32_bitrates_and_yearless_titles() {
    assert!(is_video_file(Path::new("Free Samples (2012).mkv")));
    assert!(is_video_file(Path::new("Sample People (2000).mkv")));
    assert!(is_video_file(Path::new("Show - S01E05 - The Sample.mkv")));
    assert!(is_video_file(Path::new("The.Trailer.Park.Boys.S01E01.1080p.mkv")));
    assert!(is_video_file(Path::new("Show.S01E03.Trailer.Trash.1080p.mkv")));
    assert!(is_video_file(Path::new("Movie.Trailerpark.2024.mkv")));
    assert!(is_video_file(Path::new("Show - S01E05 - The Trailer.mkv")));
    assert!(is_video_file(Path::new("Movie.2024.1080p.WEB-DL-TRAILER.mkv")));
    assert!(!is_video_file(Path::new("Inception.2010-sample.mkv")));
    assert!(!is_video_file(Path::new("Movie.2024.1080p.SAMPLE-GROUP.mkv")));
    assert!(!is_video_file(Path::new("Movie.2024.Sample.1080p-GRP.mkv")));
    assert!(!is_video_file(Path::new("sample 01.mkv")));
    assert!(!is_video_file(Path::new("sample.mkv")));
    assert!(!is_video_file(Path::new("Movie.2024.trailer.mkv")));
    assert!(!is_video_file(Path::new("Movie.2024-trailer.mkv")));
    assert!(!is_video_file(Path::new("Show - DVDMenu.mkv")));
    assert!(!is_video_file(Path::new("Show - Textless OP.mkv")));
    assert!(!is_anime_extra_filename("[Coalgirls] 5 cm per Second (1080p).mkv"));
    assert!(!is_anime_extra_filename("The Menu 2 (2025).mkv"));
    assert!(is_anime_extra_filename("BD Menu 1.mkv"));
    assert!(is_anime_extra_filename("[Sub] Show Menu 01.mkv"));

    let res_year = parse_release_name("Movie (2020) [1920x1080].mkv");
    assert_eq!(res_year.year, Some(2020));
    assert_eq!(res_year.title, "Movie");

    let no_paren_res = parse_release_name("Movie.2020.1920x1080.x264.mkv");
    assert_eq!(no_paren_res.year, Some(2020));

    let yearless = parse_release_name("Inception.1080p.BluRay.x264-GROUP.mkv");
    assert_eq!(yearless.year, None);
    assert_eq!(yearless.title, "Inception");

    // Year extraction must ignore CRC32 hex, bitrates, decade nouns, and group numbers.
    let crc_year = parse_release_name("[SubsPlease] Show - 01 [1080p][2024ABCD].mkv");
    assert_eq!(crc_year.year, None);
    assert_eq!(crc_year.crc32.as_deref(), Some("2024ABCD"));

    let decade = parse_release_name("The.1990s.1080p.WEB-DL.x264-GRP.mkv");
    assert_eq!(decade.year, None);
    assert_eq!(decade.title, "The 1990s");

    let bitrate = parse_release_name("Movie.2020.1080p.2000kbps.x264.mkv");
    assert_eq!(bitrate.year, Some(2020));
    assert_eq!(bitrate.title, "Movie");

    let grp_year = parse_release_name("Movie.2020.1080p.BluRay.x264-GRP2024.mkv");
    assert_eq!(grp_year.year, Some(2020));
    assert_eq!(grp_year.title, "Movie");

    let same_grp_year = parse_release_name("Movie.2020.1080p.x264-2020.mkv");
    assert_eq!(same_grp_year.year, Some(2020));
    assert_eq!(same_grp_year.title, "Movie");

    let br2049 = parse_release_name("Blade.Runner.2049.2017.2160p.UHD.BluRay.x265-GRP.mkv");
    assert_eq!(br2049.title, "Blade Runner 2049");
    assert_eq!(br2049.year, Some(2017));

    let m1917 = parse_release_name("1917.2019.2160p.BluRay.REMUX-GRP.mkv");
    assert_eq!(m1917.title, "1917");
    assert_eq!(m1917.year, Some(2019));

    let odyssey = parse_release_name("2001.A.Space.Odyssey.1968.2160p.BluRay.mkv");
    assert_eq!(odyssey.title, "2001 A Space Odyssey");
    assert_eq!(odyssey.year, Some(1968));

    let one_char = parse_release_name("X[1080p].mkv");
    assert_eq!(one_char.title, "X");
}

#[test]
fn parses_anime_season_episodes_half_eps_underscores_and_multi_dash() {
    // H9: Anime `S2 - 05` & `Season 2 - 03` are single episodes, NOT full-season batches.
    let jjk = parse_release_name("[SubsPlease] Jujutsu Kaisen S2 - 05 (1080p) [A1B2C3D4].mkv");
    assert_eq!(jjk.season, Some(2));
    assert_eq!(jjk.episode, Some(5));
    assert_eq!(jjk.episodes, vec![5]);
    assert!(!jjk.is_batch);
    assert_eq!(jjk.title, "Jujutsu Kaisen");

    let ds = parse_release_name("[Erai-raws] Demon Slayer Season 2 - 03 [1080p].mkv");
    assert_eq!(ds.season, Some(2));
    assert_eq!(ds.episode, Some(3));
    assert!(!ds.is_batch);

    // Leading `[S2]` group tag must not trigger Season 2.
    let s2_grp = parse_release_name("[S2] Frieren - 01 (1080p).mkv");
    assert_eq!(s2_grp.season, None);
    assert_eq!(s2_grp.absolute_episode, Some(1));

    // Multi-dash with numeric episode title picks episode 5, not 100.
    let multi_dash = parse_release_name("[SubsPlease] Show - 05 - 100 Years Ago (1080p).mkv");
    assert_eq!(multi_dash.absolute_episode, Some(5));

    // Half-episode `05.5` is NOT misparsed as Episode 5.
    let half_ep = parse_release_name("[SubsPlease] Show - 05.5 (1080p).mkv");
    assert_eq!(half_ep.absolute_episode, None);

    // Underscore-delimited fansub release
    let under = parse_release_name("[HorribleSubs]_One_Piece_-_1000_[1080p].mkv");
    assert_eq!(under.release_group.as_deref(), Some("HorribleSubs"));
    assert_eq!(under.absolute_episode, Some(1000));
    assert_eq!(under.title, "One Piece");

    // Standalone `v2` revision in metadata region
    let standalone_v2 = parse_release_name("Show.S01E01.v2.1080p.WEB-DL-GRP.mkv");
    assert_eq!(standalone_v2.revision.version, 2);
}

#[test]
fn parses_multi_episodes_and_season_folder_fallbacks() {
    let multi = parse_release_name("Show.S01E01E02.1080p.WEB-DL.mkv");
    assert_eq!(multi.season, Some(1));
    assert_eq!(multi.episode, Some(1));
    assert_eq!(multi.episodes, vec![1, 2]);

    let ranged = parse_release_name("Show.S02E03-E05.720p.mkv");
    assert_eq!(ranged.season, Some(2));
    assert_eq!(ranged.episodes, vec![3, 4, 5]);

    let spaced_range = parse_release_name("Show.S02E03 - E05.720p.mkv");
    assert_eq!(spaced_range.episodes, vec![3, 4, 5]);

    // Bad trailing suffix on SxxExx rejected
    let bad_ep = parse_release_name("Show.S01E01ABC.1080p.mkv");
    assert_eq!(bad_ep.season, None);

    assert_eq!(extract_season_from_folder("Season 01"), Some(1));
    assert_eq!(extract_season_from_folder("Specials"), Some(0));
    assert_eq!(extract_bare_episode_number("01 - Pilot.mkv"), Some(1));
    assert_eq!(extract_bare_episode_number("Ep 04 - Finale.mkv"), Some(4));
}

#[test]
fn parses_multibyte_utf8_titles_and_hardened_release_groups() {
    let movie = parse_release_name(
        "Marvel’s.What.If.2024.2160p.WEB-DL.DDP5.1.Atmos.H.265-GROUP.mkv",
    );
    assert_eq!(movie.year, Some(2024));
    assert_eq!(movie.resolution.as_deref(), Some("2160p"));

    let season_pack = parse_release_name("Schitt’s.Creek.Season.01.1080p.BluRay.x264-GROUP");
    assert_eq!(season_pack.season, Some(1));
    assert!(season_pack.episodes.is_empty());

    let intl =
        parse_release_name("Amélie – Le Fabuleux Destin (2001) 1080p BluRay x265-GRP.mkv");
    assert_eq!(intl.year, Some(2001));
    assert_eq!(intl.resolution.as_deref(), Some("1080p"));

    let cjk = parse_release_name("鬼滅の刃.S01E01.1080p.WEB-DL.mkv");
    assert_eq!(cjk.season, Some(1));
    assert_eq!(cjk.episode, Some(1));

    // Single-word and hyphenated episode titles (including `Isaac` / `Withdrawal` containing `aac`/`hdr`)
    // must NEVER be parsed as a release group.
    for no_grp in [
        "House (2004) - S01E01 - Pilot.mkv",
        "1883 - S01E03 - River [1080p][AAC 2.0][HEVC].mp4",
        "House (2004) - S03E08 - Whac-A-Mole.mkv",
        "Isaac - S01E01 - Half-Wit.mkv",
        "The.Withdrawal - S01E01 - Spider-Man.mkv",
        "Movie.2024.1080p.BluRay.VC-1.mkv",
        "Movie.2024.1080p.BluRay.MPEG-2.mkv",
        "Movie.2024.1080p.WEB-DL.E-AC-3.mkv",
        "Movie.2024.1080p.BluRay.10-bit.mkv",
        "Movie.2024.1080p.BluRay.Dual-Audio.mkv",
    ] {
        assert_eq!(
            parse_release_name(no_grp).release_group,
            None,
            "unexpected release_group for {no_grp}"
        );
    }

    // Legitimate tight, hyphenated, dotted, and bracketed release groups ARE extracted.
    assert_eq!(
        parse_release_name(
            "Happy's Place - S03E06 - Not So Secret Santa [1080p][AC3 5.1][HEVC]-ELiTE.mkv"
        )
        .release_group
        .as_deref(),
        Some("ELiTE")
    );
    assert_eq!(
        parse_release_name("Movie.2024.1080p.BluRay.x264-D-Z0N3.mkv")
            .release_group
            .as_deref(),
        Some("D-Z0N3")
    );
    assert_eq!(
        parse_release_name("Movie.2024.1080p.WEBRip.x264-YTS.MX.mkv")
            .release_group
            .as_deref(),
        Some("YTS.MX")
    );
    assert_eq!(
        parse_release_name("Movie.2024.1080p.BluRay.x265 [QxR].mkv")
            .release_group
            .as_deref(),
        Some("QxR")
    );
}

#[test]
fn parses_revisions_daily_air_dates_unprefixed_ranges_and_anime_subgroups() {
    let repack = parse_release_name("Show.S01E01.1080p.WEB-DL.H.264-NTb.REPACK");
    assert_eq!(repack.release_group.as_deref(), Some("NTb"));
    assert!(repack.revision.is_repack);
    assert_eq!(repack.revision.version, 2);
    assert_eq!(repack.revision.label(), Some("REPACK"));

    let real_proper = parse_release_name("Show.S01E01.REAL.PROPER.1080p.WEB-DL-FLUX[rartv]");
    assert_eq!(real_proper.release_group.as_deref(), Some("FLUX"));
    assert_eq!(real_proper.revision.real, 1);
    assert_eq!(real_proper.revision.version, 2);
    assert!(real_proper.revision.outranks(&repack.revision));

    // Daily show air date
    let daily = parse_release_name("The.Daily.Show.2026.03.15.1080p.WEB-DL-NTb");
    assert_eq!(daily.air_date.as_deref(), Some("2026-03-15"));
    assert_eq!(daily.title, "The Daily Show");
    assert_eq!(daily.release_group.as_deref(), Some("NTb"));

    // Unprefixed multi-episode ranges
    let s_range = parse_release_name("Show.S01E01-03.1080p.WEB-DL-GRP");
    assert_eq!(s_range.season, Some(1));
    assert_eq!(s_range.episodes, vec![1, 2, 3]);

    let nx_range = parse_release_name("Show.1x01-02.720p.HDTV-GRP");
    assert_eq!(nx_range.season, Some(1));
    assert_eq!(nx_range.episodes, vec![1, 2]);

    // Anime without ` - ` separator + v2 revision
    let anime = parse_release_name("[Judas] One Piece 1071v2 [1080p][DEADBEEF].mkv");
    assert_eq!(anime.release_group.as_deref(), Some("Judas"));
    assert_eq!(anime.absolute_episode, Some(1071));
    assert_eq!(anime.revision.version, 2);
}

#[test]
fn avoids_false_anime_extra_and_handles_empty_parens_and_replacement_chars() {
    let the_menu = parse_release_name("The Menu (2022).mkv");
    assert!(!the_menu.is_extra);
    assert_eq!(the_menu.title, "The Menu");
    assert_eq!(the_menu.year, Some(2022));

    let cm_group = parse_release_name("The.Son.2022.1080p.WEBRip.DD5.1.x264-CM.mkv");
    assert!(!cm_group.is_extra);
    assert_eq!(cm_group.release_group.as_deref(), Some("CM"));

    let cm_punk = parse_release_name("CM.Punk.2024.1080p.WEB-DL.mkv");
    assert!(!cm_punk.is_extra);

    // Genuine anime extras still detected
    assert!(is_anime_extra_filename("[Group] Frieren - NCOP01 (BD 1080p).mkv"));
    assert!(is_anime_extra_filename("BD Menu.mkv"));
    assert!(is_anime_extra_filename("[Group] Show - Menu 01.mkv"));
    assert!(is_anime_extra_filename("PV01.mkv"));
    assert!(is_anime_extra_filename("CM01.mkv"));

    let empty_parens = parse_release_name("Greenland Migration ()");
    assert_eq!(empty_parens.title, "Greenland Migration");
    assert_eq!(empty_parens.year, None);

    for s in [
        "Alien\u{FFFD} (1992)",
        "D\u{FFFD}j\u{FFFD} Vu (2006)",
        "L\u{FFFD}on The Professional (1994)",
    ] {
        let parsed = parse_release_name(s);
        assert!(!parsed.title.is_empty());
    }
}

#[test]
fn hardens_audio_hdr_video_codec_remux_languages_dates_and_episodes() {
    let aac = parse_release_name("Flack.S01E01.1080p.BluRay.x265.AAC5.1-QxR");
    assert_eq!(aac.audio_codec.as_deref(), Some("AAC"));
    assert_eq!(aac.audio_channels.as_deref(), Some("5.1"));

    let dd = parse_release_name("Show.2024.1080p.WEB-DL.DD5.1.H.264-GRP");
    assert_eq!(dd.audio_codec.as_deref(), Some("AC3"));
    assert_eq!(dd.audio_channels.as_deref(), Some("5.1"));

    // Dot-separated DTS.HD.MA, Croatian HR tag not hijacking DTS-HD MA, DTS.X, DDP51, DOLBY-VISION, H-265
    let dts_dot = parse_release_name("Movie.2024.HR.2160p.BluRay.DTS.HD.MA.7.1.H-265-GRP.mkv");
    assert_eq!(dts_dot.audio_codec.as_deref(), Some("DTS-HD MA"));
    assert_eq!(dts_dot.audio_channels.as_deref(), Some("7.1"));
    assert_eq!(dts_dot.video_codec.as_deref(), Some("HEVC"));

    let dts_x = parse_release_name("Movie.2024.2160p.BluRay.DTS.X.7.1.4.DOLBY-VISION-GRP.mkv");
    assert_eq!(dts_x.audio_codec.as_deref(), Some("DTS:X"));
    assert_eq!(dts_x.audio_channels.as_deref(), Some("7.1.4"));
    assert_eq!(dts_x.hdr_format.as_deref(), Some("DV"));

    let ddp51 = parse_release_name("Show.S01E01.1080p.WEB-DL.DDP51.H-264-GRP.mkv");
    assert_eq!(ddp51.audio_codec.as_deref(), Some("DDP"));
    assert_eq!(ddp51.audio_channels.as_deref(), Some("5.1"));
    assert_eq!(ddp51.video_codec.as_deref(), Some("H.264"));

    // Yearless title with H.264 / HDCAM truncates title cleanly via expanded TECH_TOKENS
    let h264_yearless = parse_release_name("Inception.H.264-GRP.mkv");
    assert_eq!(h264_yearless.title, "Inception");
    assert_eq!(h264_yearless.video_codec.as_deref(), Some("H.264"));

    let remux = parse_release_name(
        "Movie.2024.2160p.UHD.BluRay.REMUX.DV.HDR10+.TrueHD.Atmos.HEVC-FraMeSToR",
    );
    assert_eq!(remux.quality_source.as_deref(), Some("BluRay"));
    assert_eq!(remux.quality_modifier.as_deref(), Some("REMUX"));
    assert_eq!(remux.hdr_format.as_deref(), Some("DV HDR10+"));

    let chi = parse_release_name("The.Chi.S01E01.1080p.WEB-DL.x264-GRP");
    assert_eq!(chi.languages, vec!["English"]);

    let cam_movie = parse_release_name("Cam.2018.1080p.BluRay.x264-GRP");
    assert_eq!(cam_movie.quality_source.as_deref(), Some("BluRay"));

    let real_steel = parse_release_name("Real.Steel.2011.1080p.BluRay.x264-GRP");
    assert_eq!(real_steel.revision.real, 0);

    let m1984 = parse_release_name("1984.1984.1080p.BluRay.x264-GRP");
    assert_eq!(m1984.title, "1984");
    assert_eq!(m1984.year, Some(1984));

    let anime = parse_release_name("[Judas] One Piece 1071v2 [1080p][DEADBEEF].mkv");
    assert_eq!(anime.title, "One Piece");
}

#[test]
fn yearless_titles_do_not_false_match_ambiguous_metadata_tokens() {
    let chi = parse_release_name("The Chi.mkv");
    assert_eq!(chi.languages, vec!["English"]);

    let real_steel = parse_release_name("Real Steel.mkv");
    assert_eq!(real_steel.revision.real, 0);
    assert!(!real_steel.revision.is_proper());

    let cam = parse_release_name("The Cam.mkv");
    assert_eq!(cam.quality_source, None);

    let web = parse_release_name("Web of Lies.mkv");
    assert_eq!(web.quality_source, None);
}

#[test]
fn parses_pre_1920_years_and_rejects_impossible_air_dates() {
    let moon = parse_release_name("A Trip to the Moon (1902).mkv");
    assert_eq!(moon.year, Some(1902));
    assert_eq!(moon.title, "A Trip to the Moon");

    let intolerance = parse_release_name("Intolerance.1916.1080p.BluRay.x264-GRP.mkv");
    assert_eq!(intolerance.year, Some(1916));
    assert_eq!(intolerance.title, "Intolerance");

    assert_eq!(
        parse_release_name("Show.2024-02-31.1080p.WEB-DL.mkv").air_date,
        None
    );
    assert_eq!(
        parse_release_name("Show.2024-04-31.1080p.WEB-DL.mkv").air_date,
        None
    );
    assert_eq!(
        parse_release_name("Show.2023-02-29.1080p.WEB-DL.mkv").air_date,
        None
    );
    assert_eq!(
        parse_release_name("Show.2024-02-29.1080p.WEB-DL.mkv")
            .air_date
            .as_deref(),
        Some("2024-02-29")
    );
}

#[test]
fn audit_phase1_slash_titles_ts_and_compound_groups() {
    let dv = parse_release_name("Dune.2021.2160p.WEB-DL.DV/HDR10.HEVC-GRP");
    assert_eq!(dv.title, "Dune");
    assert_eq!(dv.hdr_format.as_deref(), Some("DV HDR10"));
    assert_eq!(dv.release_group.as_deref(), Some("GRP"));

    let fate = parse_release_name("[SubsPlease] Fate/Zero - 01 (1080p) [ABCDEF01].mkv");
    assert_eq!(fate.title, "Fate/Zero");
    assert_eq!(fate.absolute_episode, Some(1));

    let face_off = parse_release_name("Face/Off (1997) 1080p BluRay x264-GRP");
    assert_eq!(face_off.title, "Face/Off");
    assert_eq!(face_off.year, Some(1997));

    let ts = parse_release_name("Movie.2024.1080p.TS.x264-GRP");
    assert_eq!(ts.quality_source.as_deref(), Some("Telesync"));
    assert_eq!(ts.release_group.as_deref(), Some("GRP"));

    let no_group = parse_release_name("Movie.2024.1080p.WEB-DL");
    assert_eq!(no_group.release_group, None);
    assert_eq!(no_group.quality_source.as_deref(), Some("WEB-DL"));

    let obf = parse_release_name("Movie.2024.1080p.WEB-DL.H.264-FLUX-Obfuscated");
    assert_eq!(obf.release_group.as_deref(), Some("FLUX"));

    let remaster_4k = parse_release_name("Movie.2024.4K.Remastered.1080p.BluRay.x264-GRP");
    assert_eq!(remaster_4k.resolution.as_deref(), Some("1080p"));
    assert!(remaster_4k.edition.as_deref().is_some_and(|e| e.contains("Remaster")));
}

#[test]
fn audit_phase1_tech_languages_revisions_and_episodes() {
    let hdr10p = parse_release_name("Movie.2024.2160p.WEB-DL.HDR10P.FLAC2.0.HEVC-HONE-HDR");
    assert_eq!(hdr10p.hdr_format.as_deref(), Some("HDR10+"));
    assert_eq!(hdr10p.audio_codec.as_deref(), Some("FLAC"));
    assert_eq!(hdr10p.audio_channels.as_deref(), Some("2.0"));

    let mob = parse_release_name("Mob Psycho 100 - 01 (1080p).mkv");
    assert_eq!(mob.title, "Mob Psycho 100");
    assert_eq!(mob.absolute_episode, Some(1));

    let m1917 = parse_release_name("1917.2019.1080p.BluRay.x264-GRP");
    assert_eq!(m1917.title, "1917");
    assert_eq!(m1917.year, Some(2019));

    let pack = parse_release_name("Show.S01-S05.1080p.BluRay.x264-GRP");
    assert_eq!(pack.season, Some(1));
    assert!(pack.is_batch);

    let dot_ep = parse_release_name("Show.S01.E05.1080p.WEB-DL.x264-GRP");
    assert_eq!(dot_ep.season, Some(1));
    assert_eq!(dot_ep.episodes, vec![5]);

    let word_ep = parse_release_name("Show Season 1 Episode 05 1080p WEB-DL x264-GRP");
    assert_eq!(word_ep.season, Some(1));
    assert_eq!(word_ep.episodes, vec![5]);

    let friends_fr = parse_release_name("Friends.S01E01.French.1080p.WEB-DL.x264-GRP");
    assert_eq!(friends_fr.title, "Friends");
    assert!(friends_fr.languages.iter().any(|l| l == "French"));

    let dual = parse_release_name("Anime.01.1080p.DUAL_AUDIO.x265-GRP.mkv");
    assert!(dual.dual_audio);
    let indiv = parse_release_name("Show.S01E01.Individual.Audio.1080p.WEB-DL.x264-GRP");
    assert!(!indiv.dual_audio);

    let v2 = parse_release_name("Show - 01 v2 (1080p).mkv");
    assert_eq!(v2.absolute_episode, Some(1));
    assert_eq!(v2.revision.version, 2);

    let dd51 = parse_release_name("Show.S01E01-5.1.1080p.WEB-DL.x264-GRP");
    assert_eq!(dd51.episodes, vec![1]);

    let terms = build_target_search_terms(Some("Portuguese (Brazil)"), None);
    assert_eq!(terms.as_deref(), Some("Dublado"));
    let es_terms = build_target_search_terms(Some("Spanish (Latino)"), None);
    assert_eq!(es_terms.as_deref(), Some("Latino"));

    // Pathological unclosed delimiter input completes without O(N^2) slowdown.
    let pathological = format!("{} (1080p)", "[a".repeat(2000));
    let _ = parse_release_name(&pathological);

    // Form 2 (`SEASON 1`) rejects partial packs and extracts season ranges.
    let part_pack = parse_release_name("Show.Season.1.Part.1.1080p.WEB-DL-GRP");
    assert!(
        !part_pack.is_batch,
        "partial pack 'Season 1 Part 1' must not be treated as a full season pack"
    );
    let vol_pack = parse_release_name("Show.Season.2.Vol.1.1080p.BluRay-GRP");
    assert!(!vol_pack.is_batch);
    let range_pack = parse_release_name("Show.Season.1-5.1080p.BluRay-GRP");
    assert_eq!(range_pack.season, Some(1));
    assert!(range_pack.is_batch);
    assert_eq!(range_pack.season_end, Some(5));
}

#[test]
fn bracketed_mediainfo_codecs_and_chained_brackets_never_become_release_group() {
    let gmd = parse_release_name("The Great Mouse Detective (1986) [480p][MP3 2.0][MPEG4].avi");
    assert_eq!(gmd.title, "The Great Mouse Detective");
    assert_eq!(gmd.year, Some(1986));
    assert_eq!(gmd.resolution.as_deref(), Some("480p"));
    assert_eq!(gmd.audio_codec.as_deref(), Some("MP3"));
    assert_eq!(gmd.audio_channels.as_deref(), Some("2.0"));
    assert_eq!(gmd.video_codec.as_deref(), Some("MPEG4"));
    assert_eq!(gmd.release_group, None);

    for no_grp in [
        "Movie (2024) [1080p][Opus].mkv",
        "Movie (2024) [1080p][PCM].mkv",
        "Movie (2024) [480p][MP3].avi",
        "Movie (2024) [720p][VP8].webm",
        "Movie (2024) [480p][WMV3].wmv",
        "Movie (2024) [480p][MPEG1VIDEO].mpg",
        "Movie (2024) [480p][MSMPEG4V3].avi",
        "Movie.2024.480p.MPEG-4.avi",
    ] {
        assert_eq!(
            parse_release_name(no_grp).release_group,
            None,
            "unexpected release_group for {no_grp}"
        );
    }

    let remux =
        parse_release_name("Movie (2024) [Remux-2160p][IMAX][DV HDR10][TrueHD Atmos 7.1][HEVC].mkv");
    assert_eq!(remux.release_group, None);
    assert_eq!(remux.edition.as_deref(), Some("IMAX"));
    assert_eq!(remux.video_codec.as_deref(), Some("HEVC"));

    let tmdb = parse_release_name("Movie (2024) [tmdbid-12345] [1080p][AAC 2.0][HEVC].mkv");
    assert_eq!(tmdb.release_group, None);
    assert_eq!(tmdb.resolution.as_deref(), Some("1080p"));
    assert_eq!(tmdb.video_codec.as_deref(), Some("HEVC"));

    let custom_cf = parse_release_name("Movie (2024) [1080p][MyCustomCF][AAC 2.0][HEVC].mkv");
    assert_eq!(custom_cf.release_group, None);
    assert_eq!(custom_cf.video_codec.as_deref(), Some("HEVC"));

    let ch51 = parse_release_name("Movie (2024) [1080p][5.1].mkv");
    assert_eq!(ch51.release_group, None);
    assert_eq!(ch51.audio_channels.as_deref(), Some("5.1"));

    let ch20 = parse_release_name("Movie (2024) [480p][2.0].avi");
    assert_eq!(ch20.release_group, None);
    assert_eq!(ch20.audio_channels.as_deref(), Some("2.0"));

    // Positive regressions for legitimate bracketed and hyphenated release groups
    for (input, expected) in [
        ("Movie.2024.1080p.BluRay.x265 [QxR].mkv", Some("QxR")),
        ("Movie.2024.1080p.BluRay.x265 [QxR][A1B2C3D4].mkv", Some("QxR")),
        ("Movie.2024.1080p.BluRay.x265 [QxR][rartv].mkv", Some("QxR")),
        ("Movie (2024) [1080p][x265][QxR].mkv", Some("QxR")),
        ("Movie (2024) [2160p][HEVC][HONE-HDR].mkv", Some("HONE-HDR")),
        ("Movie.2024.2160p.BluRay.x265-HONE-HDR.mkv", Some("HONE-HDR")),
        ("Opus.2025.1080p.WEB-DL.x264-GRP.mkv", Some("GRP")),
        ("Movie.2024.1080p.WEB-DL.x264-DV.mkv", Some("DV")),
    ] {
        assert_eq!(
            parse_release_name(input).release_group.as_deref(),
            expected,
            "release_group mismatch for {input}"
        );
    }

    assert!(is_suspect_release_group("MPEG4", None, None, None));
    assert!(is_suspect_release_group("MP3", None, None, None));
    assert!(is_suspect_release_group("Opus", None, None, None));
    assert!(is_suspect_release_group("SVQ3", Some("SVQ3"), None, None));
    assert!(is_suspect_release_group("COOK", None, Some("COOK"), None));
    assert!(is_suspect_release_group("1080p", None, None, Some("1080p")));
    assert!(!is_suspect_release_group("FraMeSToR", Some("HEVC"), Some("TrueHD Atmos"), Some("2160p")));
    assert!(!is_suspect_release_group("HONE-HDR", Some("HEVC"), Some("DDP"), Some("2160p")));
    assert!(!is_suspect_release_group("DV", Some("H.264"), None, Some("1080p")));
}

//! Fast, zero-dependency release and media filename parser orchestrating structural analysis.
//!
//! Owns `parse_release_name`, `metadata_start_offset`, and structural layout detection,
//! re-exporting `episodes`, `metadata`, `target_match`, and `types`. Does *not* own quality-profile
//! scoring (`quality/`) or external catalog matching (`marquee-core::scanner`).
//! Invariant: confines ambiguous metadata/year/edition parsing after title boundaries to prevent title-word false positives.

mod episodes;
mod metadata;
mod release_group;
mod target_match;
mod title;
mod types;

#[cfg(test)]
mod tests;

pub use episodes::{extract_bare_episode_number, extract_season_from_folder};
pub use metadata::{
    extract_languages, find_first_technical_token, is_anime_extra_filename, is_video_file,
};
pub use release_group::{is_non_release_group_token, is_suspect_release_group};
pub use target_match::{
    SUPPORTED_TARGET_LANGUAGES, build_target_search_terms, normalize_target_language,
    release_matches_target_edition, release_matches_target_language,
};
pub use types::{ParsedRelease, ReleaseRevision, make_sort_title, strip_known_extension};

use episodes::{
    extract_air_date_with_pos, extract_anime_episode_or_range, extract_season_episodes_with_pos,
};
use metadata::{
    extract_audio_channels, extract_audio_codec, extract_bit_depth_with_tokens, extract_crc32,
    extract_edition, extract_hdr_format, extract_languages_with_tokens, extract_quality_modifier,
    extract_quality_source, extract_resolution, extract_revision_with_tokens, extract_video_codec,
    extract_year_with_pos, is_anime_extra_with_group,
};
use release_group::extract_release_group_with_span;
use title::extract_clean_title_fast;
use types::{TokenSpan, tokenize_alnum, tokens_has};

struct StructuralLayout {
    first_tech_idx: Option<usize>,
    season: Option<i32>,
    season_end: Option<i32>,
    episodes: Vec<i32>,
    season_idx: Option<usize>,
    air_date: Option<String>,
    air_date_idx: Option<usize>,
    year: Option<i32>,
    year_idx: Option<usize>,
    metadata_start: usize,
}

fn analyze_structure(stem: &str, upper: &str) -> StructuralLayout {
    let post_group_start = if stem.starts_with('[') {
        stem.find(']')
            .map(|i| {
                let mut next = i + 1;
                while next < stem.len() && stem.as_bytes()[next].is_ascii_whitespace() {
                    next += 1;
                }
                next
            })
            .unwrap_or(0)
    } else {
        0
    };

    let first_tech_idx = find_first_technical_token(upper);
    let season_marker = extract_season_episodes_with_pos(upper, post_group_start);
    let (season, season_end, episodes, season_idx) = match season_marker {
        Some((idx, s, s_end, eps)) => (Some(s), s_end, eps, Some(idx)),
        None => (None, None, Vec::new(), None),
    };
    let air_date_scan_end = first_tech_idx.unwrap_or(stem.len());
    let air_date_match = if season.is_none() {
        extract_air_date_with_pos(stem, post_group_start, air_date_scan_end)
    } else {
        None
    };
    let (air_date, air_date_idx) = match air_date_match {
        Some((idx, ad)) => (Some(ad), Some(idx)),
        None => (None, None),
    };

    // Restrict standalone year scanning so CRC32/bitrate/group numbers after technical markers
    // never overwrite the real release year.
    let year_scan_end = [season_idx, first_tech_idx]
        .into_iter()
        .flatten()
        .filter(|&idx| idx > post_group_start)
        .min()
        .unwrap_or(stem.len());

    let year_match = if let Some(ad) = air_date.as_deref() {
        ad.get(..4)
            .and_then(|y| y.parse::<i32>().ok())
            .map(|y| (air_date_idx.unwrap_or(0), y))
    } else {
        extract_year_with_pos(stem, post_group_start, year_scan_end)
    };
    let (year, year_idx) = match year_match {
        Some((idx, y)) => (Some(y), Some(idx)),
        None => (None, None),
    };

    // If `year_idx == post_group_start` (e.g. `2001.A.Space.Odyssey.1080p`), the title itself
    // begins with a year, so don't collapse `metadata_start` to the start of the title.
    let effective_year_meta_idx = year_idx.filter(|&idx| idx > post_group_start);

    // Title ends at the earliest structural or technical marker after any leading `[Group]`.
    // When no structural/technical marker exists, gate ambiguous short metadata tokens off.
    let metadata_start = [season_idx, air_date_idx, effective_year_meta_idx, first_tech_idx]
        .into_iter()
        .flatten()
        .filter(|&idx| idx >= post_group_start)
        .min()
        .unwrap_or(upper.len());

    StructuralLayout {
        first_tech_idx,
        season,
        season_end,
        episodes,
        season_idx,
        air_date,
        air_date_idx,
        year,
        year_idx,
        metadata_start,
    }
}

/// For TV episodes (`Show.S01E01.<Episode.Title>.1080p`), narrow ambiguous metadata scanning past
/// any intervening episode-title words while keeping explicit tags like `Show.S01E01.FRENCH.1080p`.
fn narrow_tv_metadata_start(
    stem: &str,
    tokens: &[TokenSpan<'_>],
    season_idx: Option<usize>,
    first_tech_idx: Option<usize>,
    metadata_start: usize,
) -> usize {
    let (Some(s_idx), Some(t_idx)) = (season_idx, first_tech_idx) else {
        return metadata_start;
    };
    if s_idx >= t_idx {
        return metadata_start;
    }
    let gap_tokens: Vec<TokenSpan<'_>> = tokens
        .iter()
        .copied()
        .filter(|tok| tok.start > s_idx && tok.start < t_idx)
        .collect();
    if gap_tokens.is_empty() {
        return metadata_start;
    }
    let is_meta_tag = |up: &str| {
        matches!(
            up,
            "ENGLISH"
                | "ENG"
                | "FRENCH"
                | "TRUEFRENCH"
                | "VFF"
                | "VFQ"
                | "VFI"
                | "VFB"
                | "VF2"
                | "FRA"
                | "FRE"
                | "GERMAN"
                | "DEUTSCH"
                | "GER"
                | "DEU"
                | "SPANISH"
                | "ESPANOL"
                | "CASTELLANO"
                | "SPA"
                | "ESP"
                | "ITALIAN"
                | "ITALIANO"
                | "ITA"
                | "JAPANESE"
                | "JAP"
                | "JPN"
                | "KOREAN"
                | "KOR"
                | "CHINESE"
                | "MANDARIN"
                | "CANTONESE"
                | "CHI"
                | "ZHO"
                | "RUSSIAN"
                | "RUS"
                | "PORTUGUESE"
                | "POR"
                | "POLISH"
                | "PLDUB"
                | "LEKTOR"
                | "POL"
                | "DUTCH"
                | "FLEMISH"
                | "NLD"
                | "DUT"
                | "SWEDISH"
                | "SWE"
                | "NORWEGIAN"
                | "NOR"
                | "DANISH"
                | "DAN"
                | "FINNISH"
                | "FIN"
                | "HINDI"
                | "HIN"
                | "ARABIC"
                | "ARA"
                | "TURKISH"
                | "TUR"
                | "MULTI"
                | "DUAL"
                | "AUDIO"
                | "DUALAUDIO"
                | "PROPER"
                | "PROPER2"
                | "PROPER3"
                | "REPACK"
                | "REPACK2"
                | "REPACK3"
                | "REAL"
                | "RERIP"
                | "RERIP2"
                | "V2"
                | "V3"
                | "V4"
                | "V5"
                | "V6"
                | "V7"
                | "V8"
                | "V9"
                | "INTERNAL"
                | "EXTENDED"
                | "UNRATED"
                | "UNCUT"
                | "IMAX"
                | "REMUX"
                | "REMASTERED"
                | "REMASTER"
                | "HYBRID"
                | "HDR"
                | "DV"
                | "WEB"
                | "BD"
                | "DVD"
                | "COMPLETE"
                | "NF"
                | "AMZN"
                | "DSNP"
                | "ATVP"
                | "HMAX"
                | "HULU"
                | "PCOK"
                | "PMTP"
                | "MAX"
                | "SUBFRENCH"
                | "VOSTFR"
                | "DUB"
                | "DUBBED"
                | "SUBBED"
        )
    };
    let is_all_caps_in_stem = |tok: TokenSpan<'_>| {
        stem.get(tok.start..tok.start + tok.text.len())
            .is_some_and(|raw| raw.bytes().all(|b| !b.is_ascii_lowercase()))
    };
    // Skip past the season/episode token itself when inspecting the gap.
    let after_ep = if gap_tokens
        .first()
        .is_some_and(|t| t.text.starts_with('E') || t.text.bytes().all(|b| b.is_ascii_digit()))
    {
        &gap_tokens[1..]
    } else {
        &gap_tokens[..]
    };
    if after_ep.is_empty() {
        return t_idx;
    }
    if after_ep.iter().all(|t| is_meta_tag(t.text)) {
        return after_ep[0].start;
    }
    // Otherwise walk backwards from `first_tech_idx` only across contiguous ALL-CAPS scene tags.
    let mut start = t_idx;
    for tok in after_ep.iter().rev() {
        if is_meta_tag(tok.text) && is_all_caps_in_stem(*tok) {
            start = tok.start;
        } else {
            break;
        }
    }
    start
}

/// Returns the byte offset into `raw` where release metadata begins (after the media title and
/// any leading `[Group]` tag). Returns `raw.len()` when no structural or technical metadata marker
/// is present so slicing `&raw[offset..]` safely yields an empty metadata region.
pub fn metadata_start_offset(raw: &str) -> usize {
    let stem = strip_known_extension(raw);
    let upper = stem.to_ascii_uppercase();
    let layout = analyze_structure(stem, &upper);
    if layout.metadata_start >= stem.len() {
        return raw.len();
    }
    let stem_offset = stem.as_ptr() as usize - raw.as_ptr() as usize;
    (stem_offset + layout.metadata_start).min(raw.len())
}

/// Fast, zero-dependency release & media filename parser.
pub fn parse_release_name(raw_name: &str) -> ParsedRelease {
    let stem = strip_known_extension(raw_name);
    let upper = stem.to_ascii_uppercase();
    let tokens = tokenize_alnum(&upper);

    let StructuralLayout {
        first_tech_idx,
        season,
        season_end,
        mut episodes,
        season_idx,
        air_date,
        air_date_idx,
        year,
        year_idx,
        metadata_start,
    } = analyze_structure(stem, &upper);

    let (release_group, trailing_group_start) =
        extract_release_group_with_span(stem, &tokens, first_tech_idx);
    let metadata_end = trailing_group_start.unwrap_or(upper.len()).max(metadata_start);
    let strict_meta_start =
        narrow_tv_metadata_start(stem, &tokens, season_idx, first_tech_idx, metadata_start);
    let tech_meta_start = first_tech_idx
        .map(|t| t.min(metadata_start))
        .unwrap_or(metadata_start)
        .min(metadata_end);

    let resolution = extract_resolution(&upper, &tokens, tech_meta_start, metadata_end);
    let quality_modifier =
        extract_quality_modifier(&upper, &tokens, tech_meta_start, metadata_end);
    let quality_source =
        extract_quality_source(&upper, &tokens, strict_meta_start, metadata_end);
    let video_codec = extract_video_codec(&upper, &tokens, tech_meta_start, metadata_end);
    let hdr_format = extract_hdr_format(&upper, &tokens, strict_meta_start, metadata_end);
    let audio_codec = extract_audio_codec(&upper, &tokens, strict_meta_start, metadata_end);
    let audio_channels = extract_audio_channels(&upper, &tokens, strict_meta_start, metadata_end);
    let edition = extract_edition(stem, &tokens, metadata_start, metadata_end);
    let languages = extract_languages_with_tokens(&upper, &tokens, strict_meta_start, metadata_end);

    // Handle anime episodes before revision extraction so fansub `1071v2` / `01 v2` before
    // `first_tech_idx` are recognized without false-matching title tokens like `32v8.2024`.
    let mut strip_trailing_anime_number = false;
    let (absolute_episode, absolute_episode_end) = if season.is_none() && air_date.is_none() {
        let m = extract_anime_episode_or_range(stem, year);
        strip_trailing_anime_number = m.matched_by_trailing_number;
        (m.start, m.end)
    } else if season.is_some() && episodes.is_empty() {
        let m = extract_anime_episode_or_range(stem, year);
        match (m.start, m.end) {
            (Some(ep_num), None) => {
                episodes.push(ep_num);
                (None, None)
            }
            (Some(start), Some(end)) if end > start => {
                let capped_end = end.min(start.saturating_add(199));
                episodes.extend(start..=capped_end);
                (None, None)
            }
            _ => (None, None),
        }
    } else {
        (None, None)
    };
    let episode = episodes.first().copied();
    let revision = extract_revision_with_tokens(
        &tokens,
        strict_meta_start,
        metadata_start,
        upper.len(),
        release_group.as_deref().zip(trailing_group_start),
        absolute_episode,
    );

    let is_batch = absolute_episode_end.is_some()
        || tokens_has(&tokens, "BATCH")
        || (season.is_some() && episodes.is_empty());
    let dual_audio = languages
        .iter()
        .any(|l| l.eq_ignore_ascii_case("Dual Audio"));
    let bit_depth = extract_bit_depth_with_tokens(&upper, &tokens, tech_meta_start, metadata_end);
    let uncensored = tokens_has(&tokens, "UNCENSORED") || tokens_has(&tokens, "UNCEN");
    let crc32 = extract_crc32(stem);
    let is_extra = is_anime_extra_with_group(stem, release_group.as_deref());
    let title = extract_clean_title_fast(
        stem,
        year_idx,
        season_idx,
        air_date_idx,
        first_tech_idx,
        absolute_episode.is_some() || (season.is_some() && !episodes.is_empty()),
        strip_trailing_anime_number,
    );

    ParsedRelease {
        title,
        year,
        season,
        season_end,
        episode,
        episodes,
        absolute_episode,
        absolute_episode_end,
        air_date,
        resolution,
        quality_source,
        quality_modifier,
        video_codec,
        hdr_format,
        audio_codec,
        audio_channels,
        edition,
        release_group,
        languages,
        revision,
        is_batch,
        dual_audio,
        bit_depth,
        uncensored,
        crc32,
        is_extra,
    }
}

#[cfg(test)]
mod wave3c_tests {
    use super::*;

    #[test]
    fn nationality_words_in_titles_do_not_trigger_false_non_english_languages() {
        for title_release in [
            "The.French.Dispatch.2021.1080p.WEB-DL.DDP5.1.H.264-NTb",
            "The.Italian.Job.2003.1080p.BluRay.x264-GRP",
            "The.Danish.Girl.2015.1080p.BluRay",
            "My.Big.Fat.Greek.Wedding.2002.1080p.BluRay",
            "The.Spanish.Prisoner.1997.1080p.BluRay",
            "The.Russian.House.1990.1080p.BluRay.x264-GRP",
            "The.German.Doctor.2013.1080p.BluRay.x264-GRP",
        ] {
            let parsed = parse_release_name(title_release);
            assert_eq!(
                parsed.languages,
                vec!["English"],
                "unexpected languages for {title_release}: {:?}",
                parsed.languages
            );
        }

        // Real metadata-region language tags still resolve accurately
        assert_eq!(
            parse_release_name("Movie.2024.FRENCH.1080p.BluRay").languages,
            vec!["French"]
        );
        assert_eq!(
            parse_release_name("Movie.2024.TRUEFRENCH.1080p.BluRay").languages,
            vec!["French"]
        );
        assert_eq!(
            parse_release_name("Movie.2024.MULTI.1080p.BluRay").languages,
            vec!["Multi"]
        );
        assert_eq!(
            parse_release_name("Movie.2024.1080p.BluRay.PLDUB-GRP").languages,
            vec!["Polish"]
        );
        assert_eq!(
            parse_release_name("Movie.2024.1080p.BluRay.PTBR-GRP").languages,
            vec!["Portuguese (Brazil)"]
        );
        assert_eq!(
            parse_release_name("Movie.2024.1080p.BluRay.LATINO-GRP").languages,
            vec!["Spanish (Latino)"]
        );
        // Metadata-only `extract_languages` (metadata_start = 0) still works
        assert_eq!(extract_languages("FRENCH.1080P"), vec!["French"]);
        assert_eq!(extract_languages("TRUEFRENCH.VFF"), vec!["French"]);
        assert_eq!(extract_languages("DUAL.AUDIO.JAPANESE"), vec!["Dual Audio", "Japanese"]);
    }

    #[test]
    fn year_in_title_and_scifi_future_years_handled_accurately() {
        let m1917_no_year = parse_release_name("1917.1080p.BluRay-GRP");
        assert_eq!(m1917_no_year.title, "1917");
        assert_eq!(m1917_no_year.year, None);

        let m1917_with_year = parse_release_name("1917.2019.1080p.BluRay-GRP");
        assert_eq!(m1917_with_year.title, "1917");
        assert_eq!(m1917_with_year.year, Some(2019));

        let odyssey_no_year = parse_release_name("2001.A.Space.Odyssey.1080p.BluRay");
        assert_eq!(odyssey_no_year.title, "2001 A Space Odyssey");
        assert_eq!(odyssey_no_year.year, None);

        let br2049_no_year = parse_release_name("Blade.Runner.2049.1080p.BluRay");
        assert_eq!(br2049_no_year.title, "Blade Runner 2049");
        assert_eq!(br2049_no_year.year, None);

        let br2049_with_year = parse_release_name("Blade.Runner.2049.2017.2160p.BluRay");
        assert_eq!(br2049_with_year.title, "Blade Runner 2049");
        assert_eq!(br2049_with_year.year, Some(2017));

        let cp2077 = parse_release_name("Cyberpunk.2077.1080p");
        assert_eq!(cp2077.title, "Cyberpunk 2077");
        assert_eq!(cp2077.year, None);

        // Parenthesized sci-fi future year also rejected (> 2035)
        let paren_future = parse_release_name("Blade Runner (2049) 1080p.mkv");
        assert_eq!(paren_future.year, None);
    }

    #[test]
    fn audio_channels_anime_absolute_episode_and_season_pack_heuristics_avoid_false_positives() {
        // Title version numbers (`2.0`, `1.0`) must not be misread as audio channels
        let gits = parse_release_name("Ghost.in.the.Shell.2.0.2008.1080p.BluRay.DTS-HD.MA");
        assert_eq!(gits.audio_channels, None);
        assert_eq!(gits.audio_codec.as_deref(), Some("DTS-HD MA"));
        assert_eq!(gits.year, Some(2008));

        let gits_51 =
            parse_release_name("Ghost.in.the.Shell.2.0.2008.1080p.BluRay.DTS-HD.MA.5.1");
        assert_eq!(gits_51.audio_channels.as_deref(), Some("5.1"));

        let eva = parse_release_name("Evangelion.1.0.You.Are.Not.Alone");
        assert_eq!(eva.audio_channels, None);

        let eva_bluray = parse_release_name("Evangelion.1.0.You.Are.Not.Alone.1080p.BluRay.FLAC");
        assert_eq!(eva_bluray.audio_channels, None);

        // Hyphenated movie sequels must not set `absolute_episode`
        let mi3 = parse_release_name("Mission Impossible - 3 (2006) 1080p");
        assert_eq!(mi3.absolute_episode, None);
        assert_eq!(mi3.year, Some(2006));
        assert_eq!(mi3.title, "Mission Impossible - 3");

        let dune2 = parse_release_name("Dune - 2 - Part Two.1080p");
        assert_eq!(dune2.absolute_episode, None);
        assert_eq!(dune2.title, "Dune - 2 - Part Two");

        let dune2_bracket = parse_release_name("Dune - 2 - Part Two [1080p]");
        assert_eq!(dune2_bracket.absolute_episode, None);

        // Genuine fansub/anime releases still set `absolute_episode`
        let fansub = parse_release_name("[SubsPlease] Frieren - 01 (1080p) [A1B2C3D4].mkv");
        assert_eq!(fansub.absolute_episode, Some(1));
        assert_eq!(fansub.title, "Frieren");

        let no_grp_fansub = parse_release_name("Frieren - 05 (1080p) [A1B2C3D4].mkv");
        assert_eq!(no_grp_fansub.absolute_episode, Some(5));

        // Vehicle / product models `S4` / `S3` must not trigger season packs
        let audi = parse_release_name("Audi.S4.Documentary.1080p");
        assert_eq!(audi.season, None);
        assert!(!audi.is_batch);

        let tesla = parse_release_name("Tesla.Model.S3.1080p");
        assert_eq!(tesla.season, None);
        assert!(!tesla.is_batch);

        // Legitimate season packs still parse
        let s1_complete = parse_release_name("Show.S1.COMPLETE.1080p.WEB-DL-GRP");
        assert_eq!(s1_complete.season, Some(1));
        assert!(s1_complete.is_batch);

        let year_s2 = parse_release_name("Show.2022.S2.1080p.WEB-DL-GRP");
        assert_eq!(year_s2.season, Some(2));
        assert!(year_s2.is_batch);

        let nf_pack = parse_release_name("Show.S01.NF.1080p.WEB-DL-NTb");
        assert_eq!(nf_pack.season, Some(1));
        assert!(nf_pack.is_batch);

        // Folder season extractor still handles standalone `S01` / `S2`
        assert_eq!(extract_season_from_folder("S01"), Some(1));
        assert_eq!(extract_season_from_folder("S2"), Some(2));
    }

    #[test]
    fn extracts_expanded_hyphenated_release_groups_and_metadata_start_offset() {
        for (input, expected) in [
            ("Movie.2024.1080p.BluRay.x264-Hi-Fi.mkv", Some("Hi-Fi")),
            ("Show.S01E01.1080p.WEB-DL.H.264-Erai-raws.mkv", Some("Erai-raws")),
            ("Show.S01E01.1080p.BluRay.x265-Tsundere-Raws.mkv", Some("Tsundere-Raws")),
            ("Movie.2024.1080p.BluRay.x264-DON-HD.mkv", Some("DON-HD")),
            ("Movie.2024.1080p.BluRay.x264-WiKi-HD.mkv", Some("WiKi-HD")),
            ("Movie.2024.1080p.BluRay.x264-D-Z0N3.mkv", Some("D-Z0N3")),
            ("Movie.2024.1080p.BluRay.x264-E-N-D.mkv", Some("E-N-D")),
            ("Movie.2024.2160p.BluRay.x265-HONE-HDR.mkv", Some("HONE-HDR")),
            ("Movie.2024.1080p.BluRay.x264-BMF-HD.mkv", Some("BMF-HD")),
            ("Show.S01E01.1080p.WEB-DL-SubsPlease.mkv", Some("SubsPlease")),
            ("Movie.2024.1080p.BluRay.x264-Hi-Fi.REPACK.mkv", Some("Hi-Fi")),
            // Without release context, hyphenated title suffix is not a release group
            ("Audio-Hi-Fi.mkv", None),
        ] {
            assert_eq!(
                parse_release_name(input).release_group.as_deref(),
                expected,
                "release_group mismatch for {input}"
            );
        }

        // `metadata_start_offset` helper
        let rel = "The.French.Dispatch.2021.1080p.WEB-DL-NTb";
        let off = metadata_start_offset(rel);
        assert_eq!(&rel[off..], "2021.1080p.WEB-DL-NTb");

        let with_path = "/downloads/Movie.2024.1080p.BluRay.mkv";
        let path_off = metadata_start_offset(with_path);
        assert_eq!(&with_path[path_off..], "2024.1080p.BluRay.mkv");

        let no_meta = "The.Chi.mkv";
        assert_eq!(metadata_start_offset(no_meta), no_meta.len());
    }

    #[test]
    fn parser_handles_space_daily_dates_rejects_partial_packs_and_parses_season_ranges() {
        let daily = parse_release_name("The Late Show 2024 03 15 1080p WEB-DL x264-GRP");
        assert_eq!(daily.air_date.as_deref(), Some("2024-03-15"));
        assert!(!daily.is_batch);

        for partial in [
            "Show.S01.Part.1.1080p.WEB-DL-GRP",
            "Show.S01.Vol.2.1080p.BluRay-GRP",
            "Show.S01.Volume.1.1080p.BluRay-GRP",
            "Show.S01.Disc.2.1080p.BluRay-GRP",
        ] {
            let p = parse_release_name(partial);
            assert!(
                !p.is_batch,
                "partial pack '{partial}' must not be classified as full season batch"
            );
        }

        let range = parse_release_name("Show.S01-S05.1080p.BluRay.x265-GRP");
        assert_eq!(range.season, Some(1));
        assert_eq!(range.season_end, Some(5));
        assert!(range.is_batch);
    }
}

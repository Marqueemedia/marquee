mod episodes;
mod metadata;
mod release_group;
mod title;
mod types;

#[cfg(test)]
mod tests;

pub use episodes::{extract_bare_episode_number, extract_season_from_folder};
pub use metadata::{extract_languages, is_anime_extra_filename, is_video_file};
pub use types::{ParsedRelease, ReleaseRevision, make_sort_title, strip_known_extension};

use episodes::{
    extract_air_date_with_pos, extract_anime_episode_or_range, extract_season_episodes_with_pos,
};
use metadata::{
    extract_audio_channels, extract_audio_codec, extract_bit_depth_with_tokens, extract_crc32,
    extract_edition, extract_hdr_format, extract_languages_with_tokens, extract_quality_modifier,
    extract_quality_source, extract_resolution, extract_revision_with_tokens, extract_video_codec,
    extract_year_with_pos, find_first_technical_token, is_anime_extra_with_group,
};
use release_group::extract_release_group;
use title::extract_clean_title_fast;
use types::{tokenize_alnum, tokens_has};

/// Fast, zero-dependency release & media filename parser.
pub fn parse_release_name(raw_name: &str) -> ParsedRelease {
    let stem = strip_known_extension(raw_name);
    let upper = stem.to_ascii_uppercase();
    let tokens = tokenize_alnum(&upper);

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

    let first_tech_idx = find_first_technical_token(&upper);
    let season_marker = extract_season_episodes_with_pos(&upper, post_group_start);
    let (season, mut episodes, season_idx) = match season_marker {
        Some((idx, s, eps)) => (Some(s), eps, Some(idx)),
        None => (None, Vec::new(), None),
    };
    let air_date_match = if season.is_none() {
        extract_air_date_with_pos(stem)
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

    let release_group = extract_release_group(stem, &tokens, first_tech_idx);
    let resolution = extract_resolution(&upper, &tokens);
    let quality_modifier = extract_quality_modifier(&upper, &tokens);
    let quality_source = extract_quality_source(&upper, &tokens, metadata_start);
    let video_codec = extract_video_codec(&upper, &tokens);
    let hdr_format = extract_hdr_format(&upper, &tokens, metadata_start, release_group.as_deref());
    let audio_codec = extract_audio_codec(&upper, &tokens, metadata_start);
    let audio_channels = extract_audio_channels(&upper, &tokens, metadata_start);
    let edition = extract_edition(stem, metadata_start);
    let languages = extract_languages_with_tokens(&upper, &tokens, metadata_start);
    let revision = extract_revision_with_tokens(&tokens, metadata_start);

    // Handle anime episodes:
    // - When no season/air_date is present, extract absolute episode or batch range (`01`, `01-12`).
    // - When `S2` / `Season 2` matched with NO `E##` (`episodes.is_empty()`), still check for
    //   fansub `S2 - 05` / `Season 2 - 03` single episodes so they aren't misclassified as batches!
    let (absolute_episode, absolute_episode_end) = if season.is_none() && air_date.is_none() {
        extract_anime_episode_or_range(stem)
    } else if season.is_some() && episodes.is_empty() {
        match extract_anime_episode_or_range(stem) {
            (Some(ep_num), None) => {
                episodes.push(ep_num);
                (None, None)
            }
            (Some(start), Some(end)) => (Some(start), Some(end)),
            _ => (None, None),
        }
    } else {
        (None, None)
    };
    let episode = episodes.first().copied();

    let is_batch = absolute_episode_end.is_some()
        || tokens_has(&tokens, "BATCH")
        || (season.is_some() && episodes.is_empty());
    let dual_audio = languages.iter().any(|l| l.eq_ignore_ascii_case("Dual Audio"));
    let bit_depth = extract_bit_depth_with_tokens(&upper, &tokens);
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
    );

    ParsedRelease {
        title,
        year,
        season,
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

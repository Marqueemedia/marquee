//! Pure TMDB title normalization, query variant generation, and search-hit scoring for scanner discovery.
//!
//! Owns `normalize_match_title`, query variant builders, and candidate-vs-TMDB match selection
//! (including year, subtitle, diacritic, and Roman numeral heuristics). Does *not* perform DB
//! mutations or filesystem I/O (`scanner::library_scan`, `scanner::scan_indexing`).
//! Invariant: deterministic, pure matching logic with zero external state.

use std::collections::HashMap;

use marquee_domain::MediaType;
use marquee_integrations::metadata::{TmdbClient, TmdbSearchResult, TvdbClient};

fn restore_time_colon_variant(norm: &str) -> Option<String> {
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    // Pattern A: `"3 10 to yuma"` -> `"3:10 to yuma"`, `"11 14"` -> `"11:14"`
    // (1-2 digit hour 0..=23 + 2 digit minute 00..=59).
    if (1..=2).contains(&tokens[0].len())
        && tokens[0].bytes().all(|b| b.is_ascii_digit())
        && tokens[0].parse::<u8>().is_ok_and(|h| h <= 23)
        && tokens[1].len() == 2
        && tokens[1].bytes().all(|b| b.is_ascii_digit())
        && tokens[1].parse::<u8>().is_ok_and(|m| m < 60)
    {
        return if tokens.len() >= 3 {
            Some(format!(
                "{}:{} {}",
                tokens[0],
                tokens[1],
                tokens[2..].join(" ")
            ))
        } else {
            Some(format!("{}:{}", tokens[0], tokens[1]))
        };
    }
    // Pattern B: `"310 to yuma"` -> `"3:10 to yuma"` (3 digits where last 2 are 00..=59, followed by words)
    if tokens[0].len() == 3
        && tokens[0].bytes().all(|b| b.is_ascii_digit())
        && tokens[0][1..].parse::<u8>().is_ok_and(|m| m < 60)
        && tokens[1].chars().any(|c| c.is_alphabetic())
    {
        return Some(format!(
            "{}:{} {}",
            &tokens[0][..1],
            &tokens[0][1..],
            tokens[1..].join(" ")
        ));
    }
    None
}

fn split_trailing_sequel_digit_variant(norm: &str) -> Option<String> {
    let mut changed = false;
    let mut out = Vec::new();
    for tok in norm.split_whitespace() {
        let bytes = tok.as_bytes();
        if bytes.len() >= 4
            && bytes[bytes.len() - 1].is_ascii_digit()
            && bytes[..bytes.len() - 1]
                .iter()
                .all(|b| b.is_ascii_alphabetic())
        {
            out.push(format!(
                "{} {}",
                &tok[..bytes.len() - 1],
                &tok[bytes.len() - 1..]
            ));
            changed = true;
        } else {
            out.push(tok.to_string());
        }
    }
    changed.then(|| out.join(" "))
}

pub(super) fn build_tmdb_search_queries(title: &str) -> Vec<String> {
    let mut queries: Vec<String> = Vec::new();
    let mut push_unique = |cand: String| {
        let trimmed = cand.trim();
        if !trimmed.is_empty() && !queries.iter().any(|q| q.eq_ignore_ascii_case(trimmed)) {
            queries.push(trimmed.to_string());
        }
    };

    push_unique(title.to_string());

    let folded = normalize_match_title(title);
    if !folded.is_empty() {
        push_unique(folded.clone());
        if let Some(time_variant) = restore_time_colon_variant(&folded) {
            push_unique(time_variant);
        }
        if let Some(sequel_variant) = split_trailing_sequel_digit_variant(&folded) {
            push_unique(sequel_variant);
        }
    }

    queries
}

pub(super) async fn search_tmdb_id(
    client: &TmdbClient,
    media_type: MediaType,
    title: &str,
    year: Option<i32>,
    embedded_id: Option<i32>,
) -> Result<Option<i32>, anyhow::Error> {
    if let Some(tid) = embedded_id {
        return Ok(Some(tid));
    }
    let query_variants = build_tmdb_search_queries(title);

    // Pass 1: Filtered search (`primary_release_year` / `first_air_date_year`) across query variants.
    for q in &query_variants {
        let hits = if media_type == MediaType::Movie {
            client.search_movie(q, year).await?
        } else {
            client.search_tv(q, year).await?
        };
        if let Some(tid) = select_best_tmdb_hit(&hits, title, year) {
            return Ok(Some(tid));
        }
    }

    // Pass 2: When a year was specified and Pass 1 missed (e.g. ±1 year festival vs. wide-release
    // splits or special-character tokenization differences), retry unfiltered while still strictly
    // gating accepted hits on title similarity and |Δyear| <= 1.
    if year.is_some() {
        for q in &query_variants {
            let fallback_hits = if media_type == MediaType::Movie {
                client.search_movie(q, None).await?
            } else {
                client.search_tv(q, None).await?
            };
            if let Some(tid) = select_best_tmdb_hit(&fallback_hits, title, year) {
                return Ok(Some(tid));
            }
        }
    }

    Ok(None)
}

/// Searches TVDB v4 for the best matching series ID using the same title-normalization
/// and year-gating heuristics as TMDB matching.
pub(super) async fn search_tvdb_id(
    client: &TvdbClient,
    title: &str,
    year: Option<i32>,
    embedded_id: Option<i32>,
) -> Result<Option<i32>, anyhow::Error> {
    if let Some(tid) = embedded_id {
        return Ok(Some(tid));
    }
    let query_variants = build_tmdb_search_queries(title);

    let to_scored_hits =
        |raw: Vec<marquee_integrations::metadata::TvdbSearchResult>| -> Vec<TmdbSearchResult> {
            let mut out = Vec::with_capacity(raw.len());
            for h in raw {
                let tvdb_id = h.tvdb_id;
                let year = h.year;
                let primary_name = h.name.clone();
                let aliases = h.aliases;
                out.push(TmdbSearchResult {
                    tmdb_id: tvdb_id,
                    title: h.name,
                    original_title: h.original_name,
                    year,
                    overview: h.overview,
                    poster_url: h.poster_url,
                    backdrop_url: None,
                    vote_average: None,
                });
                // Expand TVDB aliases (romaji anime titles, regional names) as scored candidates
                // pointing to the same `tvdb_id` so folder titles match reliably.
                for alias in aliases.into_iter().take(6) {
                    if alias.trim().is_empty() || alias.eq_ignore_ascii_case(&primary_name) {
                        continue;
                    }
                    out.push(TmdbSearchResult {
                        tmdb_id: tvdb_id,
                        title: alias,
                        original_title: Some(primary_name.clone()),
                        year,
                        overview: None,
                        poster_url: None,
                        backdrop_url: None,
                        vote_average: None,
                    });
                }
            }
            out
        };

    for q in &query_variants {
        let hits = to_scored_hits(client.search_series(q, year).await?);
        if let Some(tid) = select_best_tmdb_hit(&hits, title, year) {
            return Ok(Some(tid));
        }
    }

    if year.is_some() {
        for q in &query_variants {
            let fallback_hits = to_scored_hits(client.search_series(q, None).await?);
            if let Some(tid) = select_best_tmdb_hit(&fallback_hits, title, year) {
                return Ok(Some(tid));
            }
        }
    }

    Ok(None)
}

fn push_folded_latin(out: &mut String, ch: char) {
    match ch {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å'
        | 'ā' | 'ă' | 'ą' => out.push('a'),
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' | 'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ'
        | 'ė' | 'ę' | 'ě' => out.push('e'),
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' | 'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī'
        | 'ĭ' | 'į' | 'ı' => out.push('i'),
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø'
        | 'ō' | 'ŏ' | 'ő' => out.push('o'),
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' | 'ù' | 'ú' | 'û' | 'ü' | 'ũ'
        | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => out.push('u'),
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' | 'ñ' | 'ń' | 'ņ' | 'ň' => out.push('n'),
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' | 'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => out.push('c'),
        'Ý' | 'Ŷ' | 'Ÿ' | 'ý' | 'ÿ' | 'ŷ' => out.push('y'),
        'Ł' | 'ł' => out.push('l'),
        'Đ' | 'Ď' | 'đ' | 'ď' | 'Ð' | 'ð' => out.push('d'),
        'Ź' | 'Ż' | 'Ž' | 'ź' | 'ż' | 'ž' => out.push('z'),
        'Ś' | 'Ŝ' | 'Ş' | 'Š' | 'Ș' | 'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => out.push('s'),
        'Ţ' | 'Ť' | 'Ŧ' | 'Ț' | 'ţ' | 'ť' | 'ŧ' | 'ț' => out.push('t'),
        'Ŕ' | 'Ŗ' | 'Ř' | 'ŕ' | 'ŗ' | 'ř' => out.push('r'),
        'Ğ' | 'Ĝ' | 'Ġ' | 'Ģ' | 'ğ' | 'ĝ' | 'ġ' | 'ģ' => out.push('g'),
        'Þ' | 'þ' => out.push_str("th"),
        'ß' => out.push_str("ss"),
        'Æ' | 'æ' => out.push_str("ae"),
        'Œ' | 'œ' => out.push_str("oe"),
        'ﬁ' => out.push_str("fi"),
        'ﬂ' => out.push_str("fl"),
        '\u{FF10}'..='\u{FF19}' => out.push(char::from(b'0' + (ch as u32 - 0xFF10) as u8)),
        '\u{FF21}'..='\u{FF3A}' => out.push(char::from(b'a' + (ch as u32 - 0xFF21) as u8)),
        '\u{FF41}'..='\u{FF5A}' => out.push(char::from(b'a' + (ch as u32 - 0xFF41) as u8)),
        _ => {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
}

fn superscript_or_fraction_ascii(ch: char) -> Option<&'static str> {
    match ch {
        '⁰' | '₀' => Some("0"),
        '¹' | '₁' => Some("1"),
        '²' | '₂' => Some("2"),
        '³' | '₃' => Some("3"),
        '⁴' | '₄' => Some("4"),
        '⁵' | '₅' => Some("5"),
        '⁶' | '₆' => Some("6"),
        '⁷' | '₇' => Some("7"),
        '⁸' | '₈' => Some("8"),
        '⁹' | '₉' => Some("9"),
        '½' => Some("1 2"),
        '¼' => Some("1 4"),
        '¾' => Some("3 4"),
        '⅓' => Some("1 3"),
        '⅔' => Some("2 3"),
        '⅛' => Some("1 8"),
        _ => None,
    }
}

pub(super) fn normalize_match_title(raw: &str) -> String {
    let mut buf = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        // Drop Unicode combining diacritical marks (macOS/SMB NFD filenames like `De\u{0301}ja\u{0300} Vu`)
        // without injecting spaces between base letters.
        if matches!(
            ch,
            '\u{0300}'..='\u{036F}'
                | '\u{1AB0}'..='\u{1AFF}'
                | '\u{1DC0}'..='\u{1DFF}'
                | '\u{20D0}'..='\u{20FF}'
                | '\u{FE20}'..='\u{FE2F}'
        ) {
            continue;
        }
        if let Some(ascii) = superscript_or_fraction_ascii(ch) {
            if !prev_space {
                buf.push(' ');
            }
            buf.push_str(ascii);
            buf.push(' ');
            prev_space = true;
            continue;
        }
        match ch {
            // Drop apostrophes & Unicode modifier-letter apostrophe lookalikes (which are Category `Lm`
            // and would otherwise be treated as letters by `char::is_alphanumeric`).
            '\'' | '\u{2019}' | '\u{2018}' | '`' | '\u{02BC}' | '\u{02BB}' | '\u{02B9}'
            | '\u{02C8}' | '\u{2032}' | '\u{FF07}' => {}
            // Treat Unicode colon lookalikes (including Radarr/Sonarr/FileBot `꞉` U+A789 and
            // `ː` U+02D0, both Category `Lm` where `is_alphanumeric()` is true) as separators.
            ':' | '\u{A789}' | '\u{02D0}' | '\u{02D1}' | '\u{02F8}' | '\u{2236}' | '\u{FF1A}'
            | '\u{FE30}' | '\u{FE55}' => {
                if !prev_space {
                    buf.push(' ');
                    prev_space = true;
                }
            }
            '&' => {
                if !prev_space {
                    buf.push(' ');
                }
                buf.push_str("and ");
                prev_space = true;
            }
            c if c.is_alphanumeric() => {
                push_folded_latin(&mut buf, c);
                prev_space = false;
            }
            _ => {
                if !prev_space {
                    buf.push(' ');
                    prev_space = true;
                }
            }
        }
    }
    buf.trim().to_string()
}

fn compact_alnum(norm: &str) -> String {
    norm.chars().filter(|c| !c.is_whitespace()).collect()
}

fn strip_leading_article(norm: &str) -> &str {
    for prefix in ["the ", "a ", "an "] {
        if let Some(rest) = norm.strip_prefix(prefix)
            && !rest.is_empty()
        {
            return rest;
        }
    }
    norm
}

fn normalize_roman_tokens(norm: &str) -> String {
    norm.split_whitespace()
        .map(|tok| match tok {
            "ii" => "2",
            "iii" => "3",
            "iv" => "4",
            "v" => "5",
            "vi" => "6",
            "vii" => "7",
            "viii" => "8",
            "ix" => "9",
            "x" => "10",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_title_stopword(tok: &str) -> bool {
    matches!(
        tok,
        "the" | "a" | "an" | "of" | "and" | "in" | "on" | "at" | "to" | "for"
    )
}

fn split_title_segments(raw: &str) -> Option<(&str, &str)> {
    raw.split_once(':')
        .or_else(|| raw.split_once('\u{A789}'))
        .or_else(|| raw.split_once('\u{02D0}'))
        .or_else(|| raw.split_once('\u{FF1A}'))
        .or_else(|| raw.split_once(" - "))
        .map(|(a, b)| (a.trim(), b.trim()))
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
}

fn title_match_tier(
    query_raw: &str,
    query_norm: &str,
    candidate_raw: &str,
    exact_year_matched: bool,
    has_target_year: bool,
) -> u8 {
    let cand_norm = normalize_match_title(candidate_raw);
    if query_norm.is_empty() || cand_norm.is_empty() {
        return 0;
    }
    if query_norm == cand_norm {
        return 4;
    }

    let q_no_art = strip_leading_article(query_norm);
    let c_no_art = strip_leading_article(&cand_norm);
    if q_no_art == c_no_art {
        return 3;
    }

    if normalize_roman_tokens(q_no_art) == normalize_roman_tokens(c_no_art) {
        return 3;
    }

    // Space-collapsed alphanumeric match handles filesystem-sanitized punctuation/spacing
    // (`310 to Yuma` == `3:10 to Yuma`, `Alien3` == `Alien³`, `WALLE` == `WALL·E`, `Spiderman` == `Spider-Man`)
    // without allowing partial matches (`Home` != `Home Alone`).
    if compact_alnum(q_no_art) == compact_alnum(c_no_art) {
        return 3;
    }

    // Subtitle / main-title segment match (only when year matches exactly) so
    // `Borat (2006)` matches `Borat: Cultural Learnings... (2006)` and
    // `The Fellowship of the Ring (2001)` matches `The Lord of the Rings: The Fellowship of the Ring (2001)`,
    // while `The Ring (2002)` never matches `The Lord of the Rings: The Two Towers (2002)`.
    if exact_year_matched {
        if let Some((before, after)) = split_title_segments(candidate_raw) {
            let before_norm = normalize_match_title(before);
            let after_norm = normalize_match_title(after);
            if !before_norm.is_empty() && strip_leading_article(&before_norm) == q_no_art {
                return 2;
            }
            if !after_norm.is_empty()
                && q_no_art.split_whitespace().count() >= 2
                && strip_leading_article(&after_norm) == q_no_art
            {
                return 2;
            }
        }
        if let Some((q_before, _)) = split_title_segments(query_raw) {
            let qb_norm = normalize_match_title(q_before);
            if !qb_norm.is_empty()
                && qb_norm.split_whitespace().count() >= 2
                && strip_leading_article(&qb_norm) == c_no_art
            {
                return 2;
            }
        }
    }

    // Fuzzy token overlap for minor title wording differences:
    // - Never allow single-word queries (`Home`, `Gold`, `Ring`) to fuzzy-match multi-word titles (`Home Alone`).
    // - When a target year was parsed from the filename/folder, require exact year match.
    if has_target_year && !exact_year_matched {
        return 0;
    }
    let q_tokens: Vec<&str> = q_no_art.split_whitespace().collect();
    let c_tokens: Vec<&str> = c_no_art.split_whitespace().collect();
    if q_tokens.len() < 2 || c_tokens.len() < 2 {
        return 0;
    }

    let mut c_counts: HashMap<&str, usize> = HashMap::new();
    for &tok in &c_tokens {
        *c_counts.entry(tok).or_insert(0) += 1;
    }
    let mut common = 0usize;
    let mut meaningful_common = 0usize;
    for &tok in &q_tokens {
        if let Some(rem) = c_counts.get_mut(tok)
            && *rem > 0
        {
            *rem -= 1;
            common += 1;
            if !is_title_stopword(tok) {
                meaningful_common += 1;
            }
        }
    }

    // Dice coefficient >= 0.75 (`2 * common / (len_q + len_c) >= 3/4` => `common * 8 >= (len_q + len_c) * 3`)
    if meaningful_common >= 2 && common.saturating_mul(8) >= (q_tokens.len() + c_tokens.len()) * 3 {
        return 1;
    }

    0
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TmdbHitScore {
    year_rank: u8,
    title_tier: u8,
    order: std::cmp::Reverse<usize>,
}

pub(super) fn select_best_tmdb_hit(
    hits: &[TmdbSearchResult],
    query_title: &str,
    target_year: Option<i32>,
) -> Option<i32> {
    let query_norm = normalize_match_title(query_title);
    if query_norm.is_empty() {
        return None;
    }

    let mut best: Option<(TmdbHitScore, i32)> = None;

    for (idx, hit) in hits.iter().enumerate() {
        // Year gate & rank:
        // - When a release year is known, reject hits more than 1 year away so remakes /
        //   same-name movies (`Gold (2016)` vs `Gold (2022)`) and unrelated popular hits
        //   (`Home (2014)` vs `Home Alone (1990)`) can never collide into versions.
        let (year_rank, exact_year_matched) = match (target_year, hit.year) {
            (Some(want), Some(got)) => {
                let diff = (got - want).abs();
                if diff == 0 {
                    (3u8, true)
                } else if diff == 1 {
                    (2u8, false)
                } else {
                    continue;
                }
            }
            (Some(_), None) => (1u8, false),
            (None, _) => (2u8, false),
        };

        let mut tier = title_match_tier(
            query_title,
            &query_norm,
            &hit.title,
            exact_year_matched,
            target_year.is_some(),
        );
        if let Some(ref orig) = hit.original_title {
            tier = tier.max(title_match_tier(
                query_title,
                &query_norm,
                orig,
                exact_year_matched,
                target_year.is_some(),
            ));
        }

        // If target year is specified and hit has no year, require exact/article-exact title.
        if target_year.is_some() && hit.year.is_none() && tier < 3 {
            continue;
        }
        if tier == 0 {
            continue;
        }

        // Rank by: exact/near year match > title match tier > TMDB result order.
        let score = TmdbHitScore {
            year_rank,
            title_tier: tier,
            order: std::cmp::Reverse(idx),
        };
        if best
            .as_ref()
            .is_none_or(|(best_score, _)| score > *best_score)
        {
            best = Some((score, hit.tmdb_id));
        }
    }

    best.map(|(_, tid)| tid)
}

#[cfg(test)]
mod tmdb_matching_tests {
    use super::select_best_tmdb_hit;
    use marquee_integrations::metadata::TmdbSearchResult;

    fn hit(tmdb_id: i32, title: &str, year: Option<i32>) -> TmdbSearchResult {
        TmdbSearchResult {
            tmdb_id,
            title: title.to_string(),
            original_title: None,
            year,
            overview: None,
            poster_url: None,
            backdrop_url: None,
            vote_average: None,
        }
    }

    #[test]
    fn distinguishes_same_title_different_year_movies() {
        let hits = vec![
            hit(334524, "Gold", Some(2016)),
            hit(760926, "Gold", Some(2022)),
        ];
        assert_eq!(
            select_best_tmdb_hit(&hits, "Gold", Some(2016)),
            Some(334524)
        );
        assert_eq!(
            select_best_tmdb_hit(&hits, "Gold", Some(2022)),
            Some(760926)
        );

        // Never fall back to a movie 6 years away when the requested year is missing.
        let only_2016 = vec![hit(334524, "Gold", Some(2016))];
        assert_eq!(select_best_tmdb_hit(&only_2016, "Gold", Some(2022)), None);
    }

    #[test]
    fn never_groups_home_2014_with_home_alone_1990() {
        let hits = vec![
            hit(771, "Home Alone", Some(1990)),
            hit(772, "Home Alone 2: Lost in New York", Some(1992)),
        ];
        assert_eq!(select_best_tmdb_hit(&hits, "Home", Some(2014)), None);
        // Even if a movie named "Home Alone" came out in 2014, a 1-word query "Home" must not fuzzy-match it.
        let same_year_wrong_title = vec![hit(999999, "Home Alone", Some(2014))];
        assert_eq!(
            select_best_tmdb_hit(&same_year_wrong_title, "Home", Some(2014)),
            None
        );

        let with_exact = vec![
            hit(771, "Home Alone", Some(1990)),
            hit(228161, "Home", Some(2015)),
            hit(280000, "Home", Some(2014)),
        ];
        assert_eq!(
            select_best_tmdb_hit(&with_exact, "Home", Some(2014)),
            Some(280000)
        );
        assert_eq!(
            select_best_tmdb_hit(&with_exact, "Home Alone", Some(1990)),
            Some(771)
        );
    }

    #[test]
    fn never_groups_the_ring_with_lord_of_the_rings() {
        let hits = vec![
            hit(121, "The Lord of the Rings: The Two Towers", Some(2002)),
            hit(565, "The Ring", Some(2002)),
        ];
        assert_eq!(
            select_best_tmdb_hit(&hits, "The Ring", Some(2002)),
            Some(565)
        );
        assert_eq!(
            select_best_tmdb_hit(&hits, "The Lord of the Rings - The Two Towers", Some(2002)),
            Some(121)
        );

        // If TMDB only returns LOTR for a "The Ring" query, reject instead of merging.
        let only_lotr = vec![hit(
            121,
            "The Lord of the Rings: The Two Towers",
            Some(2002),
        )];
        assert_eq!(
            select_best_tmdb_hit(&only_lotr, "The Ring", Some(2002)),
            None
        );

        // Reverse: LOTR must never match The Ring when LOTR is absent.
        let only_ring = vec![hit(565, "The Ring", Some(2002))];
        assert_eq!(
            select_best_tmdb_hit(
                &only_ring,
                "The Lord of the Rings: The Two Towers",
                Some(2002)
            ),
            None
        );
    }

    #[test]
    fn supports_valid_subtitles_roman_numerals_diacritics_original_title_and_off_by_one_year() {
        let lotr = vec![hit(
            120,
            "The Lord of the Rings: The Fellowship of the Ring",
            Some(2001),
        )];
        assert_eq!(
            select_best_tmdb_hit(&lotr, "The Fellowship of the Ring", Some(2001)),
            Some(120)
        );

        let borat = vec![hit(
            496,
            "Borat: Cultural Learnings of America for Make Benefit Glorious Nation of Kazakhstan",
            Some(2006),
        )];
        assert_eq!(select_best_tmdb_hit(&borat, "Borat", Some(2006)), Some(496));

        let mi3 = vec![hit(956, "Mission: Impossible III", Some(2006))];
        assert_eq!(
            select_best_tmdb_hit(&mi3, "Mission Impossible 3", Some(2006)),
            Some(956)
        );

        let amelie = vec![hit(194, "Amélie", Some(2001))];
        assert_eq!(
            select_best_tmdb_hit(&amelie, "Amelie", Some(2001)),
            Some(194)
        );

        let mut ringu = hit(2671, "The Ring", Some(1998));
        ringu.original_title = Some("Ringu".to_string());
        assert_eq!(
            select_best_tmdb_hit(&[ringu], "Ringu", Some(1998)),
            Some(2671)
        );

        // ±1 year tolerance for festival vs wide theatrical release (Dec 2016 vs Jan 2017)
        let gold_split = vec![
            hit(334524, "Gold", Some(2016)),
            hit(760926, "Gold", Some(2022)),
        ];
        assert_eq!(
            select_best_tmdb_hit(&gold_split, "Gold", Some(2017)),
            Some(334524)
        );
    }

    #[test]
    fn handles_special_characters_colons_superscripts_fractions_and_nfd_accents() {
        use super::build_tmdb_search_queries;
        use marquee_domain::parser::parse_release_name;

        // 3:10 to Yuma (sanitized colons: hyphen, space, stripped, Unicode modifier colons U+A789 & U+02D0, fullwidth U+FF1A)
        let yuma = vec![hit(5176, "3:10 to Yuma", Some(2007))];
        for disk_name in [
            "3:10 to Yuma (2007)",
            "3-10 to Yuma (2007)",
            "3 10 to Yuma (2007)",
            "310 to Yuma (2007)",
            "3.10.to.Yuma.2007.1080p.BluRay.mkv",
            "3\u{A789}10 to Yuma (2007)",
            "3\u{02D0}10 to Yuma (2007)",
            "3\u{FF1A}10 to Yuma (2007)",
        ] {
            let parsed = parse_release_name(disk_name);
            assert_eq!(parsed.year, Some(2007), "year parse failed for {disk_name}");
            assert_eq!(
                select_best_tmdb_hit(&yuma, &parsed.title, parsed.year),
                Some(5176),
                "expected match for {disk_name} (parsed title: {:?})",
                parsed.title
            );
        }
        assert!(
            build_tmdb_search_queries("3-10 to Yuma")
                .iter()
                .any(|q| q == "3:10 to yuma")
        );
        assert!(
            build_tmdb_search_queries("310 to Yuma")
                .iter()
                .any(|q| q == "3:10 to yuma")
        );
        assert!(
            build_tmdb_search_queries("11-14")
                .iter()
                .any(|q| q == "11:14")
        );

        // Alien³ (superscript 3 vs ASCII 3 / attached 3 / caret 3)
        let alien3 = vec![hit(8077, "Alien³", Some(1992))];
        for disk_name in [
            "Alien³ (1992)",
            "Alien 3 (1992)",
            "Alien3 (1992)",
            "Alien^3 (1992)",
            "Alien³.1992.1080p.BluRay.mkv",
        ] {
            let parsed = parse_release_name(disk_name);
            assert_eq!(parsed.year, Some(1992), "year parse failed for {disk_name}");
            assert_eq!(
                select_best_tmdb_hit(&alien3, &parsed.title, parsed.year),
                Some(8077),
                "expected match for {disk_name} (parsed title: {:?})",
                parsed.title
            );
        }
        assert!(
            build_tmdb_search_queries("Alien³")
                .iter()
                .any(|q| q == "alien 3")
        );
        assert!(
            build_tmdb_search_queries("Alien3")
                .iter()
                .any(|q| q == "alien 3")
        );

        // Déjà Vu (NFC, macOS/SMB NFD decomposed combining accents, plain ASCII, dotted release)
        let deja_vu = vec![hit(7551, "Déjà Vu", Some(2006))];
        for disk_name in [
            "Déjà Vu (2006)",
            "De\u{0301}ja\u{0300} Vu (2006)",
            "Deja Vu (2006)",
            "Déjà.Vu.2006.1080p.BluRay.mkv",
        ] {
            let parsed = parse_release_name(disk_name);
            assert_eq!(
                parsed.year,
                Some(2006),
                "year parse failed for {disk_name:?}"
            );
            assert_eq!(
                select_best_tmdb_hit(&deja_vu, &parsed.title, parsed.year),
                Some(7551),
                "expected match for {disk_name:?} (parsed title: {:?})",
                parsed.title
            );
        }
        assert!(
            build_tmdb_search_queries("De\u{0301}ja\u{0300} Vu")
                .iter()
                .any(|q| q == "deja vu")
        );

        // Middle dots, modifier apostrophes, & vulgar fractions (WALL·E, The Naked Gun 2½ / 33⅓, 8½)
        let walle = vec![hit(10681, "WALL·E", Some(2008))];
        assert_eq!(
            select_best_tmdb_hit(&walle, "WALL-E", Some(2008)),
            Some(10681)
        );
        assert_eq!(
            select_best_tmdb_hit(&walle, "WALLE", Some(2008)),
            Some(10681)
        );

        let naked_gun_2 = vec![hit(
            36597,
            "The Naked Gun 2½: The Smell of Fear",
            Some(1991),
        )];
        assert_eq!(
            select_best_tmdb_hit(&naked_gun_2, "The Naked Gun 2 1-2", Some(1991)),
            Some(36597)
        );
        let naked_gun_3 = vec![hit(
            36593,
            "The Naked Gun 33⅓: The Final Insult",
            Some(1994),
        )];
        assert_eq!(
            select_best_tmdb_hit(&naked_gun_3, "The Naked Gun 33 1-3", Some(1994)),
            Some(36593)
        );
        let eight_half = vec![hit(422, "8½", Some(1963))];
        assert_eq!(
            select_best_tmdb_hit(&eight_half, "8 1-2", Some(1963)),
            Some(422)
        );

        // Unicode modifier apostrophe U+02BC (`Schindlerʼs List`)
        let schindler = vec![hit(424, "Schindler's List", Some(1993))];
        assert_eq!(
            select_best_tmdb_hit(&schindler, "Schindler\u{02BC}s List", Some(1993)),
            Some(424)
        );
    }
}

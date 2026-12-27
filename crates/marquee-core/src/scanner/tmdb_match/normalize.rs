//! Unicode title folding, punctuation normalization, and search query variant builders.
//!
//! Owns `normalize_match_title`, `build_tmdb_search_queries`, `compact_alnum`,
//! `strip_leading_article`, `normalize_roman_tokens`, `is_title_stopword`, and `split_title_segments`.
//! Does *not* score hits (`tmdb_match::scoring`) or issue HTTP queries (`tmdb_match::search`).
//! Invariant: pure deterministic string transformations handling NFC/NFD accents and Unicode lookalikes.

fn restore_time_colon_variant(norm: &str) -> Option<String> {
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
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

pub(in crate::scanner) fn normalize_match_title(raw: &str) -> String {
    let mut buf = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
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
            '\'' | '\u{2019}' | '\u{2018}' | '`' | '\u{02BC}' | '\u{02BB}' | '\u{02B9}'
            | '\u{02C8}' | '\u{2032}' | '\u{FF07}' => {}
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

pub(super) fn compact_alnum(norm: &str) -> String {
    norm.chars().filter(|c| !c.is_whitespace()).collect()
}

pub(super) fn strip_leading_article(norm: &str) -> &str {
    for prefix in ["the ", "a ", "an "] {
        if let Some(rest) = norm.strip_prefix(prefix)
            && !rest.is_empty()
        {
            return rest;
        }
    }
    norm
}

pub(super) fn normalize_roman_tokens(norm: &str) -> String {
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

pub(super) fn is_title_stopword(tok: &str) -> bool {
    matches!(
        tok,
        "the" | "a" | "an" | "of" | "and" | "in" | "on" | "at" | "to" | "for"
    )
}

pub(super) fn split_title_segments(raw: &str) -> Option<(&str, &str)> {
    raw.split_once(':')
        .or_else(|| raw.split_once('\u{A789}'))
        .or_else(|| raw.split_once('\u{02D0}'))
        .or_else(|| raw.split_once('\u{FF1A}'))
        .or_else(|| raw.split_once(" - "))
        .map(|(a, b)| (a.trim(), b.trim()))
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
}

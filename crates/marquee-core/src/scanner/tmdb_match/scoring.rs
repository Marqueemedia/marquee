//! Candidate-vs-TMDB/TVDB hit ranking using year gating, title tiers, and token Dice similarity.
//!
//! Owns `select_best_tmdb_hit` and `title_match_tier`. Does *not* perform string normalization
//! (`tmdb_match::normalize`) or network requests (`tmdb_match::search`).
//! Invariant: uses overflow-safe `got.abs_diff(want)` for release-year gating.

use std::collections::HashMap;

use marquee_integrations::metadata::TmdbSearchResult;

use super::normalize::{
    compact_alnum, is_title_stopword, normalize_match_title, normalize_roman_tokens,
    split_title_segments, strip_leading_article,
};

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

    if compact_alnum(q_no_art) == compact_alnum(c_no_art) {
        return 3;
    }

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
        let (year_rank, exact_year_matched) = match (target_year, hit.year) {
            (Some(want), Some(got)) => {
                let diff = got.abs_diff(want);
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

        if target_year.is_some() && hit.year.is_none() && tier < 3 {
            continue;
        }
        if tier == 0 {
            continue;
        }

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

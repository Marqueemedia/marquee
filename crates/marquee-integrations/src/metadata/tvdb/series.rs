//! TheTVDB v4 extended series metadata fetching and artwork/rating normalization.
//!
//! Owns `TvdbClient::series_extended*` plus status, artwork, and content-rating selection helpers.
//! Does *not* own JWT auth/transport (`tvdb::mod`), episode pagination (`tvdb::episodes`), or
//! search/updates (`tvdb::search`).
//! Invariant: honors configured BCP-47 language translations with English fallback and prefers
//! official/high-score TVDB artwork URLs.

use std::collections::HashMap;

use anyhow::{Result, bail};

use super::dto::{
    self, TvdbArtworkRaw, TvdbSeasonSummary, TvdbSeriesExtended, TvdbSeriesExtendedResponse,
    TvdbYearRaw, extract_remote_ids, normalize_tvdb_image_url,
};
use super::{
    ARTWORK_TYPE_SEASON_POSTER, ARTWORK_TYPE_SERIES_BACKDROP, ARTWORK_TYPE_SERIES_BANNER,
    ARTWORK_TYPE_SERIES_CLEARLOGO, ARTWORK_TYPE_SERIES_POSTER, TvdbClient,
};
use crate::metadata::ConditionalFetch;

impl TvdbClient {
    /// network, content rating, broadcast schedule, aliases, and IMDb/TMDB remote IDs.
    pub async fn series_extended(&self, tvdb_id: i32) -> Result<Option<TvdbSeriesExtended>> {
        match self.series_extended_conditional(tvdb_id, None).await? {
            None => Ok(None),
            Some(ConditionalFetch::Modified { value, .. }) => Ok(Some(value)),
            Some(ConditionalFetch::NotModified) => {
                bail!("TVDB v4 /series/{tvdb_id}/extended returned unexpected 304 Not Modified")
            }
        }
    }

    /// Conditionally fetches rich series metadata with optional `If-None-Match` (`ETag`) revalidation.
    pub async fn series_extended_conditional(
        &self,
        tvdb_id: i32,
        if_none_match: Option<&str>,
    ) -> Result<Option<ConditionalFetch<TvdbSeriesExtended>>> {
        if tvdb_id <= 0 {
            return Ok(None);
        }
        let path = format!("/series/{tvdb_id}/extended");
        let query = [("meta", "translations".to_string())];
        let Some(fetched): Option<ConditionalFetch<TvdbSeriesExtendedResponse>> =
            self.authorized_get_conditional(&path, &query, if_none_match).await?
        else {
            return Ok(None);
        };
        let ConditionalFetch::Modified { value: resp, etag } = fetched else {
            return Ok(Some(ConditionalFetch::NotModified));
        };
        let Some(raw) = resp.data else {
            return Ok(None);
        };

        let pref_lang = self.preferences.preferred_tvdb_lang();
        let pref_country = self.preferences.preferred_tvdb_country();
        let (imdb_id, tmdb_id) = extract_remote_ids(&raw.remote_ids);

        let original_name = raw
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // Pick localized name & overview from `translations` when present.
        // Separate `name_langs` (respecting `prefer_english_titles`) from `overview_langs`
        // (always falling back to preferred language -> English so synopses stay readable).
        let mut localized_name: Option<String> = None;
        let mut localized_overview: Option<String> = None;
        let mut translation_aliases: Vec<String> = Vec::new();
        if let Some(tr) = &raw.translations {
            let name_langs: Vec<&str> = match pref_lang {
                Some("eng") | None => {
                    if self.preferences.prefer_english_titles {
                        vec!["eng"]
                    } else {
                        vec![]
                    }
                }
                Some(l) => {
                    if self.preferences.prefer_english_titles {
                        vec![l, "eng"]
                    } else {
                        vec![l]
                    }
                }
            };
            let overview_langs: Vec<&str> = match pref_lang {
                Some("eng") | None => vec!["eng"],
                Some(l) => vec![l, "eng"],
            };
            for target in &name_langs {
                if localized_name.is_none() {
                    localized_name = tr
                        .name_translations
                        .iter()
                        .filter(|n| {
                            n.language
                                .as_deref()
                                .is_some_and(|l| l.eq_ignore_ascii_case(target))
                                && n.is_alias != Some(true)
                        })
                        .max_by_key(|n| u8::from(n.is_primary == Some(true)))
                        .and_then(|n| n.name.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
            }
            for target in &overview_langs {
                if localized_overview.is_none() {
                    localized_overview = tr
                        .overview_translations
                        .iter()
                        .find(|o| {
                            o.language
                                .as_deref()
                                .is_some_and(|l| l.eq_ignore_ascii_case(target))
                        })
                        .and_then(|o| o.overview.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
            }
            let orig_lang = raw.original_language.as_deref().map(str::trim);
            let is_alias_lang = |lang: Option<&str>| {
                let Some(l) = lang.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                l.eq_ignore_ascii_case("eng")
                    || pref_lang.is_some_and(|p| l.eq_ignore_ascii_case(p))
                    || orig_lang.is_some_and(|o| l.eq_ignore_ascii_case(o))
            };
            const MAX_TRANSLATION_ALIASES: usize = 24;
            for nt in &tr.name_translations {
                if translation_aliases.len() >= MAX_TRANSLATION_ALIASES {
                    break;
                }
                if !is_alias_lang(nt.language.as_deref()) {
                    continue;
                }
                if let Some(n) = nt.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    translation_aliases.push(n.to_string());
                }
                for a in nt.aliases.iter().flatten() {
                    if translation_aliases.len() >= MAX_TRANSLATION_ALIASES {
                        break;
                    }
                    let trimmed = a.trim();
                    if !trimmed.is_empty() {
                        translation_aliases.push(trimmed.to_string());
                    }
                }
            }
        }

        let name = localized_name
            .or_else(|| original_name.clone())
            .unwrap_or_default();
        let overview = localized_overview.or_else(|| {
            raw.overview
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

        let year = raw
            .year
            .as_ref()
            .and_then(TvdbYearRaw::as_year)
            .or_else(|| {
                raw.first_aired
                    .as_deref()
                    .and_then(|d| d.get(0..4))
                    .and_then(|y| y.parse().ok())
            });

        // Collect unique aliases: preserve explicit TVDB `aliases` (deduped case-insensitively),
        // plus original/translated names when distinct from the resolved display `name`.
        let mut aliases = Vec::new();
        let mut push_alias = |cand: &str, skip_if_primary: bool| {
            let trimmed = cand.trim();
            if !trimmed.is_empty()
                && (!skip_if_primary || !trimmed.eq_ignore_ascii_case(&name))
                && !aliases.iter().any(|e: &String| e.eq_ignore_ascii_case(trimmed))
            {
                aliases.push(trimmed.to_string());
            }
        };
        for a in &raw.aliases {
            if let Some(n) = a.name.as_deref() {
                push_alias(n, false);
            }
        }
        if let Some(ref orig) = original_name {
            push_alias(orig, true);
        }
        for ta in &translation_aliases {
            push_alias(ta, true);
        }

        // Artwork selection: prefer matching language / language-neutral, highest score.
        let poster_url = select_best_artwork(
            &raw.artworks,
            ARTWORK_TYPE_SERIES_POSTER,
            None,
            pref_lang,
        )
        .or_else(|| normalize_tvdb_image_url(raw.image));
        let backdrop_url = select_best_artwork(
            &raw.artworks,
            ARTWORK_TYPE_SERIES_BACKDROP,
            None,
            pref_lang,
        );
        let banner_url = select_best_artwork(
            &raw.artworks,
            ARTWORK_TYPE_SERIES_BANNER,
            None,
            pref_lang,
        );
        let clearlogo_url = select_best_artwork(
            &raw.artworks,
            ARTWORK_TYPE_SERIES_CLEARLOGO,
            None,
            pref_lang,
        );

        // Prefer seasons matching `defaultSeasonType` (so season posters/names align with
        // `/episodes/default`), falling back to `"official"` and finally all seasons.
        let default_type_seasons: Vec<_> = match raw.default_season_type {
            Some(dst) => raw
                .seasons
                .iter()
                .filter(|s| s.season_type.as_ref().and_then(|t| t.id) == Some(dst))
                .collect(),
            None => Vec::new(),
        };
        let active_seasons: Vec<_> = if !default_type_seasons.is_empty() {
            default_type_seasons
        } else {
            let official_seasons: Vec<_> = raw
                .seasons
                .iter()
                .filter(|s| {
                    s.season_type
                        .as_ref()
                        .and_then(|t| t.kind.as_deref())
                        .is_some_and(|k| k.eq_ignore_ascii_case("official"))
                })
                .collect();
            if official_seasons.is_empty() {
                raw.seasons.iter().collect()
            } else {
                official_seasons
            }
        };

        // Single-pass O(artworks) season poster selection restricted to `active_seasons`.
        let active_season_ids: std::collections::HashSet<i64> =
            active_seasons.iter().filter_map(|s| s.id).collect();
        let mut season_poster_best: HashMap<i64, (u8, i64, &str)> = HashMap::new();
        for art in &raw.artworks {
            if art.kind != Some(ARTWORK_TYPE_SEASON_POSTER) {
                continue;
            }
            let Some(sid) = art.season_id.filter(|id| active_season_ids.contains(id)) else {
                continue;
            };
            let Some(raw_img) = art.image.as_deref().map(str::trim).filter(|s| !s.is_empty())
            else {
                continue;
            };
            let lang_rank = artwork_lang_rank(art.language.as_deref(), pref_lang);
            let score_key = artwork_score_key(art.score);
            let replace = match season_poster_best.get(&sid) {
                None => true,
                Some((b_lang, b_score, _)) => (lang_rank, score_key) > (*b_lang, *b_score),
            };
            if replace {
                season_poster_best.insert(sid, (lang_rank, score_key, raw_img));
            }
        }
        let season_poster_by_id: HashMap<i64, String> = season_poster_best
            .into_iter()
            .filter_map(|(sid, (_, _, url))| {
                normalize_tvdb_image_url(Some(url.to_string())).map(|norm| (sid, norm))
            })
            .collect();

        let mut seasons_by_num: HashMap<i32, TvdbSeasonSummary> = HashMap::new();
        for s in active_seasons {
            let Some(num) = s.number else {
                continue;
            };
            if num < 0 {
                continue;
            }
            let season_poster = s
                .id
                .and_then(|sid| season_poster_by_id.get(&sid).cloned())
                .or_else(|| normalize_tvdb_image_url(s.image.clone()));
            let season_name = s
                .name
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string);
            seasons_by_num
                .entry(num)
                .and_modify(|existing| {
                    if existing.name.is_none() {
                        existing.name = season_name.clone();
                    }
                    if existing.poster_url.is_none() {
                        existing.poster_url = season_poster.clone();
                    }
                })
                .or_insert(TvdbSeasonSummary {
                    season_number: num,
                    name: season_name,
                    poster_url: season_poster,
                });
        }
        let mut seasons: Vec<TvdbSeasonSummary> = seasons_by_num.into_values().collect();
        seasons.sort_by_key(|s| s.season_number);
        let season_numbers: Vec<i32> = seasons.iter().map(|s| s.season_number).collect();

        let mut genres = Vec::new();
        for g in raw.genres {
            if let Some(gn) = g.name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
                && !genres.iter().any(|e: &String| e.eq_ignore_ascii_case(&gn))
            {
                genres.push(gn);
            }
        }

        let network_name = raw
            .latest_network
            .and_then(|n| n.name)
            .or_else(|| raw.original_network.and_then(|n| n.name))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let content_rating = select_content_rating(&raw.content_ratings, pref_country);
        let airs_days = raw.airs_days.map(|d| d.to_vec()).unwrap_or_default();
        let airs_time = raw
            .airs_time
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Ok(Some(ConditionalFetch::Modified {
            value: TvdbSeriesExtended {
                tvdb_id: raw.id,
                name,
                original_name,
                slug: raw.slug.filter(|s| !s.trim().is_empty()),
                overview,
                first_aired: raw.first_aired.filter(|s| !s.trim().is_empty()),
                last_aired: raw.last_aired.filter(|s| !s.trim().is_empty()),
                next_aired: raw.next_aired.filter(|s| !s.trim().is_empty()),
                status: normalize_tvdb_status(raw.status.and_then(|s| s.name).as_deref()),
                year,
                original_language: raw
                    .original_language
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
                original_country: raw
                    .original_country
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
                poster_url,
                backdrop_url,
                banner_url,
                clearlogo_url,
                runtime_mins: raw.average_runtime.filter(|&r| r > 0),
                network_name,
                content_rating,
                genres,
                airs_days,
                airs_time,
                imdb_id,
                tmdb_id,
                aliases,
                season_numbers,
                seasons,
            },
            etag,
        }))
    }
}

pub(super) fn normalize_tvdb_status(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = match trimmed.to_ascii_lowercase().as_str() {
        "continuing" | "returning series" => "continuing".to_string(),
        "ended" | "canceled" | "cancelled" => "ended".to_string(),
        "upcoming" | "planned" | "announced" | "in production" | "post production" | "rumored"
        | "pilot" | "tba" => "announced".to_string(),
        other => other.to_string(),
    };
    Some(normalized)
}

fn artwork_lang_rank(lang: Option<&str>, pref_lang: Option<&str>) -> u8 {
    match lang.map(str::trim).filter(|s| !s.is_empty()) {
        Some(l) if pref_lang.is_some_and(|p| l.eq_ignore_ascii_case(p)) => 4,
        None => 3, // language-neutral artwork (ideal for backdrops & clean posters)
        Some(l) if l.eq_ignore_ascii_case("eng") => 2,
        Some(_) => 1,
    }
}

fn artwork_score_key(score: Option<f64>) -> i64 {
    score
        .filter(|s| s.is_finite())
        .map(|s| (s * 100.0) as i64)
        .unwrap_or(0)
}

fn select_best_artwork(
    artworks: &[TvdbArtworkRaw],
    kind: i32,
    season_id: Option<i64>,
    pref_lang: Option<&str>,
) -> Option<String> {
    let mut best: Option<(u8, i64, &str)> = None;
    for art in artworks {
        if art.kind != Some(kind) {
            continue;
        }
        if let Some(sid) = season_id
            && art.season_id != Some(sid)
        {
            continue;
        }
        let Some(raw_url) = art.image.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let lang_rank = artwork_lang_rank(art.language.as_deref(), pref_lang);
        let score_key = artwork_score_key(art.score);
        let replace = match &best {
            None => true,
            Some((b_lang, b_score, _)) => (lang_rank, score_key) > (*b_lang, *b_score),
        };
        if replace {
            best = Some((lang_rank, score_key, raw_url));
        }
    }
    best.and_then(|(_, _, url)| normalize_tvdb_image_url(Some(url.to_string())))
}

fn select_content_rating(
    ratings: &[dto::TvdbContentRatingRaw],
    pref_country: Option<&str>,
) -> Option<String> {
    let preferred_countries: Vec<&str> = match pref_country {
        Some("usa") | None => vec!["usa"],
        Some(c) => vec![c, "usa"],
    };
    for target in preferred_countries {
        if let Some(found) = ratings.iter().find(|r| {
            r.country
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(target))
                && r.name.as_deref().is_some_and(|n| !n.trim().is_empty())
        }) {
            return found.name.as_deref().map(|s| s.trim().to_string());
        }
    }
    ratings
        .iter()
        .find_map(|r| r.name.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_string)
}


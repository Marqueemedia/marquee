use std::borrow::Cow;
use std::cell::OnceCell;
use std::sync::LazyLock;

use regex::Regex;

use crate::parser::{ParsedRelease, parse_release_name};

use super::config::{MediaManagementConfig, MultiEpisodeStyle, NamingContext};
use super::sanitize::RE_MULTI_SPACE;

static RE_EMPTY_BRACKETS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\s*\]|\(\s*\)|\{\s*\}").unwrap());
static RE_SEASON_EP_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)S\{Season(?::(0+))?\}E\{Episode(?::(0+))?\}").unwrap()
});

const MAX_TEMPLATE_NESTING_DEPTH: usize = 16;

/// Core single-pass template expander (nested `{prefix-{Token}}` and `[prefix-{Token}]`
/// wrappers are expanded structurally without re-scanning substituted user metadata values).
pub fn render_template(
    template: &str,
    config: &MediaManagementConfig,
    ctx: &NamingContext,
) -> String {
    let ep_list = normalized_episodes(ctx);

    // 1. Handle combined S{Season:00}E{Episode:00} for multi-episode formatting (or omit if no episode).
    let stage1: Cow<'_, str> = if RE_SEASON_EP_TOKEN.is_match(template) {
        if let Some(season) = ctx.season {
            if ep_list.is_empty() {
                RE_SEASON_EP_TOKEN.replace_all(template, "")
            } else {
                RE_SEASON_EP_TOKEN.replace_all(template, |caps: &regex::Captures| {
                    let s_width = caps.get(1).map(|m| m.as_str().len()).unwrap_or(1).min(8);
                    let e_width = caps.get(2).map(|m| m.as_str().len()).unwrap_or(1).min(8);
                    format_season_episodes(
                        season.max(0),
                        &ep_list,
                        s_width,
                        e_width,
                        config.multi_episode_style,
                    )
                })
            }
        } else {
            RE_SEASON_EP_TOKEN.replace_all(template, "")
        }
    } else {
        Cow::Borrowed(template)
    };

    // 2. Single-pass structural `{...}` and `[prefix-{Token}]` token expansion (lazy lookup, no regex injection).
    let parsed_orig: OnceCell<ParsedRelease> = OnceCell::new();
    let (mut out, _) = expand_tokens_inner(&stage1, ctx, &ep_list, &parsed_orig, 0);

    // 3. Remove empty bracketed tags `[ ]`, `( )`, `{ }` and interior padding inside brackets.
    for _ in 0..3 {
        let cleaned = RE_EMPTY_BRACKETS.replace_all(&out, "");
        if cleaned == out {
            break;
        }
        out = cleaned.into_owned();
    }
    while out.contains("[ ") {
        out = out.replace("[ ", "[");
    }
    while out.contains(" ]") {
        out = out.replace(" ]", "]");
    }
    while out.contains("( ") {
        out = out.replace("( ", "(");
    }
    while out.contains(" )") {
        out = out.replace(" )", ")");
    }

    // 4. Collapse whitespace & trim dangling separators like trailing `-` when Release Group is empty.
    out = RE_MULTI_SPACE.replace_all(&out, " ").into_owned();
    out = out.trim().to_string();
    while out.ends_with('-') || out.ends_with('.') {
        out = out.trim_end_matches(['-', '.', ' ']).to_string();
    }
    while out.starts_with('-') {
        out = out.trim_start_matches(['-', ' ']).to_string();
    }
    // Fix ` - - ` and ` - [` artifacts when an optional middle token (like Episode Title) is missing.
    while out.contains(" - - ") {
        out = out.replace(" - - ", " - ");
    }
    while out.contains(" - [") {
        out = out.replace(" - [", " [");
    }

    out
}

/// Expands `{...}` and conditional `[...{Token}...]` blocks in a single structural pass.
/// Returns `(expanded_text, any_token_non_empty)`.
fn expand_tokens_inner(
    input: &str,
    ctx: &NamingContext,
    ep_list: &[i32],
    parsed_orig: &OnceCell<ParsedRelease>,
    depth_level: usize,
) -> (String, bool) {
    if depth_level >= MAX_TEMPLATE_NESTING_DEPTH {
        return (input.to_string(), false);
    }
    let mut out = String::with_capacity(input.len());
    let mut any_non_empty = false;
    let mut i = 0usize;
    let bytes = input.as_bytes();

    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut depth = 1usize;
            let mut j = i + 1;
            let mut has_nested = false;
            while j < bytes.len() && depth > 0 {
                if bytes[j] == b'{' {
                    depth += 1;
                    has_nested = true;
                } else if bytes[j] == b'}' {
                    depth -= 1;
                }
                if depth > 0 {
                    j += 1;
                }
            }
            if depth == 0 {
                let inner = &input[i + 1..j];
                if has_nested {
                    let (expanded_inner, inner_non_empty) =
                        expand_tokens_inner(inner, ctx, ep_list, parsed_orig, depth_level + 1);
                    let trimmed = expanded_inner.trim();
                    if inner_non_empty && !trimmed.is_empty() {
                        out.push('{');
                        out.push_str(trimmed);
                        out.push('}');
                        any_non_empty = true;
                    }
                } else {
                    let raw = inner.trim();
                    if let Some(val) = resolve_token(raw, ctx, ep_list, parsed_orig) {
                        if !val.trim().is_empty() {
                            any_non_empty = true;
                        }
                        out.push_str(&val);
                    } else if let Some((prefix, val)) = raw.split_once('-')
                        && !prefix.trim().is_empty()
                        && !val.trim().is_empty()
                    {
                        out.push('{');
                        out.push_str(raw);
                        out.push('}');
                        any_non_empty = true;
                    }
                }
                i = j + 1;
                continue;
            }
        } else if bytes[i] == b'[' {
            // Handle `[prefix-{Token}]` blocks (such as Jellyfin's `[tmdbid-{TmdbId}]`):
            // if the bracketed block contains `{...}` tokens and ALL of them resolve empty,
            // omit the entire bracketed block rather than emitting `[tmdbid-]`.
            let mut bracket_depth = 1usize;
            let mut brace_depth = 0usize;
            let mut has_brace = false;
            let mut j = i + 1;
            while j < bytes.len() && bracket_depth > 0 {
                match bytes[j] {
                    b'{' => {
                        brace_depth += 1;
                        has_brace = true;
                    }
                    b'}' => brace_depth = brace_depth.saturating_sub(1),
                    b'[' if brace_depth == 0 => bracket_depth += 1,
                    b']' if brace_depth == 0 => bracket_depth -= 1,
                    _ => {}
                }
                if bracket_depth > 0 {
                    j += 1;
                }
            }
            if bracket_depth == 0 && has_brace {
                let inner = &input[i + 1..j];
                let (expanded_inner, inner_non_empty) =
                    expand_tokens_inner(inner, ctx, ep_list, parsed_orig, depth_level + 1);
                let trimmed = expanded_inner.trim();
                if inner_non_empty && !trimmed.is_empty() {
                    out.push('[');
                    out.push_str(trimmed);
                    out.push(']');
                    any_non_empty = true;
                }
                i = j + 1;
                continue;
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, any_non_empty)
}

fn normalized_episodes(ctx: &NamingContext) -> Vec<i32> {
    let mut eps: Vec<i32> = ctx.episodes.iter().copied().filter(|&e| e >= 0).collect();
    if let Some(ep) = ctx.episode.filter(|&e| e >= 0)
        && !eps.contains(&ep)
    {
        eps.push(ep);
    }
    eps.sort_unstable();
    eps.dedup();
    eps
}

fn format_season_episodes(
    season: i32,
    episodes: &[i32],
    s_width: usize,
    e_width: usize,
    style: MultiEpisodeStyle,
) -> String {
    let s = format!("{season:0>s_width$}");
    if episodes.len() <= 1 {
        let e = format!("{:0>e_width$}", episodes[0]);
        return format!("S{s}E{e}");
    }

    let first = format!("{:0>e_width$}", episodes[0]);
    let last = format!("{:0>e_width$}", episodes[episodes.len() - 1]);

    match style {
        MultiEpisodeStyle::PrefixedRange => format!("S{s}E{first}-E{last}"),
        MultiEpisodeStyle::Range => format!("S{s}E{first}-{last}"),
        MultiEpisodeStyle::Extend => {
            let mut out = format!("S{s}E{first}");
            for ep in &episodes[1..] {
                out.push_str(&format!("-{:0>e_width$}", ep));
            }
            out
        }
        MultiEpisodeStyle::Scene => {
            let mut out = format!("S{s}E{first}");
            for ep in &episodes[1..] {
                out.push_str(&format!("-E{:0>e_width$}", ep));
            }
            out
        }
        MultiEpisodeStyle::Repeat => {
            let mut out = format!("S{s}");
            for ep in episodes {
                out.push_str(&format!("E{:0>e_width$}", ep));
            }
            out
        }
        MultiEpisodeStyle::Duplicate => episodes
            .iter()
            .map(|ep| format!("S{s}E{:0>e_width$}", ep))
            .collect::<Vec<_>>()
            .join("."),
    }
}

fn resolve_token(
    raw: &str,
    ctx: &NamingContext,
    ep_list: &[i32],
    parsed_orig: &OnceCell<ParsedRelease>,
) -> Option<String> {
    let key = raw.to_ascii_lowercase();
    let val = match key.as_str() {
        "movie title" | "series title" => ctx.title.clone(),
        "movie cleantitle" | "series cleantitle" => make_clean_title(&ctx.title),
        "movie titlethe" | "series titlethe" => make_title_the(&ctx.title),
        "release year" | "series year" => ctx.year.map(|y| y.to_string()).unwrap_or_default(),
        "edition" => ctx.edition.clone().unwrap_or_default(),
        "episode title" => ctx.episode_title.clone().unwrap_or_default(),
        "episode cleantitle" => {
            make_clean_title(ctx.episode_title.as_deref().unwrap_or_default())
        }
        "air-date" => ctx.air_date.clone().unwrap_or_default(),
        "season" => ctx.season.map(|s| s.max(0).to_string()).unwrap_or_default(),
        "episode" => ctx
            .episode
            .or_else(|| ep_list.first().copied())
            .map(|e| e.max(0).to_string())
            .unwrap_or_default(),
        "absolute" => ctx
            .absolute_episode
            .map(|a| a.max(0).to_string())
            .unwrap_or_default(),
        "tmdbid" => ctx.tmdb_id.map(|id| id.to_string()).unwrap_or_default(),
        "tvdbid" => ctx.tvdb_id.map(|id| id.to_string()).unwrap_or_default(),
        "imdbid" => ctx.imdb_id.clone().unwrap_or_default(),
        "quality full" | "quality title" => {
            format_quality_full(ctx.quality_source.as_deref(), ctx.resolution.as_deref())
        }
        "quality proper" => {
            let orig = ctx.original_filename.as_deref().unwrap_or("");
            if orig.is_empty() {
                String::new()
            } else {
                parsed_orig
                    .get_or_init(|| parse_release_name(orig))
                    .revision
                    .label()
                    .unwrap_or("")
                    .to_string()
            }
        }
        "mediainfo videocodec" => ctx.video_codec.clone().unwrap_or_default(),
        "mediainfo videobitdepth" => ctx
            .video_bit_depth
            .map(|b| b.to_string())
            .unwrap_or_default(),
        "mediainfo videodynamicrange" => {
            if ctx.hdr_format.as_deref().is_some_and(|h| !h.is_empty()) {
                "HDR".to_string()
            } else {
                String::new()
            }
        }
        "mediainfo videodynamicrangetype" => ctx.hdr_format.clone().unwrap_or_default(),
        "mediainfo audiocodec" => ctx.audio_codec.clone().unwrap_or_default(),
        "mediainfo audiochannels" => ctx.audio_channels.clone().unwrap_or_default(),
        "mediainfo audiolanguages" => ctx
            .audio_languages
            .iter()
            .map(|l| l.trim().to_ascii_uppercase())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("+"),
        "mediainfo simple" => [
            ctx.video_codec.as_deref().unwrap_or(""),
            ctx.audio_codec.as_deref().unwrap_or(""),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" "),
        "mediainfo full" => [
            ctx.video_codec.as_deref().unwrap_or(""),
            &ctx.video_bit_depth
                .map(|b| format!("{b}bit"))
                .unwrap_or_default(),
            ctx.hdr_format.as_deref().unwrap_or(""),
            ctx.audio_codec.as_deref().unwrap_or(""),
            ctx.audio_channels.as_deref().unwrap_or(""),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" "),
        "release group" => ctx.release_group.clone().unwrap_or_default(),
        "custom formats" => ctx.custom_formats.join(" "),
        "original title" => {
            let orig_name = ctx.original_filename.as_deref().unwrap_or("");
            crate::parser::strip_known_extension(orig_name).to_string()
        }
        "original filename" => ctx.original_filename.clone().unwrap_or_default(),
        _ => {
            if let Some((name, pad)) = key.split_once(':') {
                let pad_clean = pad.trim();
                if !pad_clean.is_empty() && pad_clean.bytes().all(|b| b == b'0') {
                    let width = pad_clean.len().min(8);
                    let num = match name.trim() {
                        "season" => ctx.season.map(|v| v.max(0)),
                        "episode" => ctx
                            .episode
                            .or_else(|| ep_list.first().copied())
                            .map(|v| v.max(0)),
                        "absolute" => ctx.absolute_episode.map(|v| v.max(0)),
                        _ => return None,
                    };
                    return Some(match num {
                        Some(n) => format!("{n:0>width$}"),
                        None => String::new(),
                    });
                }
            }
            return None;
        }
    };
    Some(val)
}

fn format_quality_full(source: Option<&str>, resolution: Option<&str>) -> String {
    match (source, resolution) {
        (Some(src), Some(res)) if src.eq_ignore_ascii_case("REMUX") => {
            format!("Remux-{res}")
        }
        (Some(src), Some(res)) => format!("{src}-{res}"),
        (Some(src), None) => src.to_string(),
        (None, Some(res)) => res.to_string(),
        (None, None) => String::new(),
    }
}

fn make_clean_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    RE_MULTI_SPACE
        .replace_all(cleaned.trim(), " ")
        .into_owned()
}

pub(super) fn make_title_the(title: &str) -> String {
    let trimmed = title.trim();
    for (prefix, canonical) in [("the ", "The"), ("an ", "An"), ("a ", "A")] {
        let len = prefix.len();
        if trimmed.len() > len
            && trimmed.is_char_boundary(len)
            && trimmed[..len].eq_ignore_ascii_case(prefix)
        {
            return format!("{}, {}", trimmed[len..].trim(), canonical);
        }
    }
    trimmed.to_string()
}

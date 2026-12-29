//! Single-pass Arr/TRaSH naming template parser and token expander.
//!
//! Owns `render_template`, multi-episode `S{Season}E{Episode}` formatting, nested conditional
//! `{prefix-{Token}}` / `[prefix-{Token}]` wrappers, and empty-bracket/separator cleanup. Does *not*
//! own filesystem character sanitization (`sanitize.rs`) or config presets (`config.rs`).
//! Invariants: never re-scans substituted user metadata values and caps recursion at `MAX_TEMPLATE_NESTING_DEPTH` (16).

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
    // Fix ` - - ` / ` - -` and ` - [` artifacts when an optional middle token (like Episode Title) is missing.
    while out.contains(" - - ") {
        out = out.replace(" - - ", " - ");
    }
    while out.contains(" - -") {
        out = out.replace(" - -", " - ");
    }
    while out.contains(" - [") {
        out = out.replace(" - [", " [");
    }

    out
}

fn find_closing_brace(bytes: &[u8], open_idx: usize) -> Option<(usize, bool)> {
    let mut depth = 1usize;
    let mut j = open_idx + 1;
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
    (depth == 0).then_some((j, has_nested))
}

/// Splits standard Arr conditional wrappers and separators from a token interior:
/// - Paired wrappers: `{(Release Year)}`, `{[Quality Full]}`, `{([Custom Formats])}`
/// - Conditional separators: `{-Release Group}`, `{ MediaInfo AudioChannels}`, `{.Token}`,
///   `{_Token}`, `{Token-}`
/// - Split-bracket halves used by TRaSH Guides: `{[Mediainfo AudioCodec}`, `{ Mediainfo AudioChannels]}`
fn split_token_wrappers(inner: &str) -> (&str, &str, &str) {
    let bytes = inner.as_bytes();
    let mut start = 0usize;
    while start < bytes.len()
        && matches!(bytes[start], b'(' | b'[' | b'-' | b' ' | b'.' | b'_')
    {
        start += 1;
    }
    let mut end = bytes.len();
    while end > start && matches!(bytes[end - 1], b')' | b']' | b'-' | b' ' | b'.' | b'_') {
        end -= 1;
    }
    (&inner[..start], &inner[start..end], &inner[end..])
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
            if let Some((j, has_nested)) = find_closing_brace(bytes, i) {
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
                    let (prefix1, core1, suffix1) = split_token_wrappers(inner);
                    // Handle TRaSH Guides adjacent split-bracket blocks (2..=N parts) such as
                    // `{[MediaInfo AudioCodec}{ MediaInfo AudioChannels}{ MediaInfo AudioLanguages]}`
                    // cleanly even when outer or middle tokens resolve empty.
                    let open_pair = if prefix1.starts_with('[') && !suffix1.ends_with(']') {
                        Some(('[', ']'))
                    } else if prefix1.starts_with('(') && !suffix1.ends_with(')') {
                        Some(('(', ')'))
                    } else {
                        None
                    };
                    if let Some((open_ch, close_ch)) = open_pair {
                        let mut parts: Vec<(&str, &str, &str)> = vec![(prefix1, core1, suffix1)];
                        let mut cursor = j + 1;
                        let mut closed_at: Option<usize> = None;
                        while cursor < bytes.len() && bytes[cursor] == b'{' {
                            let Some((next_j, false)) = find_closing_brace(bytes, cursor) else {
                                break;
                            };
                            let next_inner = &input[cursor + 1..next_j];
                            let (np, nc, ns) = split_token_wrappers(next_inner);
                            if np.starts_with(open_ch) {
                                break;
                            }
                            parts.push((np, nc, ns));
                            cursor = next_j + 1;
                            if ns.ends_with(close_ch) {
                                closed_at = Some(next_j);
                                break;
                            }
                        }
                        if let Some(end_j) = closed_at {
                            let resolved: Option<Vec<String>> = parts
                                .iter()
                                .map(|(_, core, _)| {
                                    resolve_token(core, ctx, ep_list, parsed_orig)
                                })
                                .collect();
                            if let Some(vals) = resolved {
                                let last_idx = parts.len() - 1;
                                let mut buf = String::new();
                                let mut emitted_any = false;
                                for (p_idx, ((pfx, _, sfx), val)) in
                                    parts.iter().zip(vals.iter()).enumerate()
                                {
                                    if val.trim().is_empty() {
                                        continue;
                                    }
                                    let clean_pfx = if p_idx == 0 {
                                        &pfx[open_ch.len_utf8()..]
                                    } else {
                                        pfx
                                    };
                                    let clean_sfx = if p_idx == last_idx {
                                        &sfx[..sfx.len() - close_ch.len_utf8()]
                                    } else {
                                        sfx
                                    };
                                    if emitted_any {
                                        buf.push_str(clean_pfx);
                                    } else {
                                        let trimmed_lead =
                                            clean_pfx.trim_start_matches([' ', '-', '.', '_']);
                                        if !trimmed_lead.is_empty() {
                                            buf.push_str(trimmed_lead);
                                        }
                                    }
                                    buf.push_str(val);
                                    buf.push_str(clean_sfx);
                                    emitted_any = true;
                                }
                                let trimmed_buf = buf.trim();
                                if emitted_any && !trimmed_buf.is_empty() {
                                    out.push(open_ch);
                                    out.push_str(trimmed_buf);
                                    out.push(close_ch);
                                    any_non_empty = true;
                                }
                                i = end_j + 1;
                                continue;
                            }
                        }
                    }

                    if !core1.is_empty()
                        && let Some(val) = resolve_token(core1, ctx, ep_list, parsed_orig)
                    {
                        if !val.trim().is_empty() {
                            out.push_str(prefix1);
                            out.push_str(&val);
                            out.push_str(suffix1);
                            any_non_empty = true;
                        }
                    } else {
                        let raw = inner.trim();
                        if let Some((prefix, val)) = raw.split_once('-')
                            && !prefix.trim().is_empty()
                            && !val.trim().is_empty()
                        {
                            out.push('{');
                            out.push_str(raw);
                            out.push('}');
                            any_non_empty = true;
                        }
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

    let contiguous = episodes.windows(2).all(|w| w[1] == w[0] + 1);
    let effective_style = match style {
        MultiEpisodeStyle::PrefixedRange | MultiEpisodeStyle::Range if !contiguous => {
            MultiEpisodeStyle::Repeat
        }
        other => other,
    };

    match effective_style {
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
        "movie originaltitle" | "series originaltitle" => ctx
            .original_title
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| ctx.title.clone()),
        "movie originaltitlethe" | "series originaltitlethe" => make_title_the(
            ctx.original_title
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&ctx.title),
        ),
        "movie certification" | "series certification" => {
            ctx.certification.clone().unwrap_or_default()
        }
        "movie cleantitle" | "series cleantitle" => make_clean_title(&ctx.title),
        "movie titlethe" | "series titlethe" => make_title_the(&ctx.title),
        "movie cleantitlethe" | "series cleantitlethe" => {
            make_clean_title(&make_title_the(&ctx.title))
        }
        "movie titlefirstcharacter" | "series titlefirstcharacter" => {
            let titled = make_title_the(&ctx.title);
            titled
                .chars()
                .find(|c| c.is_alphanumeric())
                .map(|c| {
                    fold_latin_first_char(c)
                        .map(|ch| ch.to_string())
                        .unwrap_or_else(|| "#".to_string())
                })
                .unwrap_or_default()
        }
        "movie collection" => ctx.collection.clone().unwrap_or_default(),
        "movie collectionthe" => {
            make_title_the(ctx.collection.as_deref().unwrap_or_default())
        }
        "movie titleyear" | "series titleyear" => {
            if ctx.title.is_empty() {
                String::new()
            } else if let Some(y) = ctx.year {
                format!("{} ({y})", ctx.title)
            } else {
                ctx.title.clone()
            }
        }
        "release year" | "series year" => ctx.year.map(|y| y.to_string()).unwrap_or_default(),
        "edition" | "edition tags" => ctx.edition.clone().unwrap_or_default(),
        "episode title" => ctx.episode_title.clone().unwrap_or_default(),
        "episode cleantitle" => {
            make_clean_title(ctx.episode_title.as_deref().unwrap_or_default())
        }
        "air-date" | "air date" => ctx.air_date.clone().unwrap_or_default(),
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
        "quality full" => {
            let base = format_quality_full(ctx.quality_source.as_deref(), ctx.resolution.as_deref());
            if base.is_empty() {
                base
            } else if let Some(rev_label) = original_revision_title_case(ctx, parsed_orig) {
                format!("{base} {rev_label}")
            } else {
                base
            }
        }
        "quality title" => {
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
        "mediainfo audiolanguages" | "mediainfo audiolanguagesall" => ctx
            .audio_languages
            .iter()
            .map(|l| l.trim().to_ascii_uppercase())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("+"),
        "mediainfo subtitlelanguages" => ctx
            .subtitle_languages
            .iter()
            .map(|l| l.trim().to_ascii_uppercase())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("+"),
        "mediainfo 3d" => {
            if has_3d_metadata(ctx) {
                "3D".to_string()
            } else {
                String::new()
            }
        }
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
        s if s.starts_with("custom formats ") => {
            let exclusions: Vec<String> = s["custom formats ".len()..]
                .split_whitespace()
                .filter_map(|tok| tok.strip_prefix('-'))
                .filter(|name| !name.is_empty())
                .map(|name| name.to_ascii_lowercase())
                .collect();
            if exclusions.is_empty() {
                return None;
            }
            ctx.custom_formats
                .iter()
                .filter(|cf| {
                    let cf_low = cf.to_ascii_lowercase();
                    let cf_compact = cf_low.replace([' ', '-', '_'], "");
                    !exclusions.iter().any(|ex| {
                        let ex_compact = ex.replace([' ', '-', '_'], "");
                        cf_low == *ex || cf_compact == ex_compact
                    })
                })
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")
        }
        "original title" | "original filename" => {
            let orig_name = ctx.original_filename.as_deref().unwrap_or("");
            crate::parser::strip_known_extension(orig_name).to_string()
        }
        _ => {
            if let Some((name, pad)) = key.split_once(':') {
                let name = name.trim();
                let pad_clean = pad.trim();
                if matches!(name, "episode title" | "episode cleantitle")
                    && let Ok(limit) = pad_clean.parse::<usize>()
                    && (1..=255).contains(&limit)
                {
                    let base = if name == "episode cleantitle" {
                        make_clean_title(ctx.episode_title.as_deref().unwrap_or_default())
                    } else {
                        ctx.episode_title.clone().unwrap_or_default()
                    };
                    let truncated: String = base.chars().take(limit).collect();
                    return Some(truncated.trim().to_string());
                }
                if !pad_clean.is_empty() && pad_clean.bytes().all(|b| b == b'0') {
                    let width = pad_clean.len().min(8);
                    let num = match name {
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

fn original_revision_title_case(
    ctx: &NamingContext,
    parsed_orig: &OnceCell<ParsedRelease>,
) -> Option<&'static str> {
    let orig = ctx.original_filename.as_deref()?;
    if orig.is_empty() {
        return None;
    }
    match parsed_orig
        .get_or_init(|| parse_release_name(orig))
        .revision
        .label()
    {
        Some("PROPER") => Some("Proper"),
        Some("REPACK") => Some("Repack"),
        Some("REAL") => Some("Real"),
        other => other,
    }
}

fn has_3d_token(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| {
        tok.eq_ignore_ascii_case("3D")
            || tok.eq_ignore_ascii_case("HSBS")
            || tok.eq_ignore_ascii_case("FSBS")
            || tok.eq_ignore_ascii_case("SBS")
            || tok.eq_ignore_ascii_case("HOU")
    })
}

fn has_3d_metadata(ctx: &NamingContext) -> bool {
    if ctx.edition.as_deref().is_some_and(has_3d_token) {
        return true;
    }
    if ctx.custom_formats.iter().any(|cf| has_3d_token(cf)) {
        return true;
    }
    if let Some(orig) = ctx.original_filename.as_deref() {
        let meta_start = crate::parser::metadata_start_offset(orig);
        if let Some(meta) = orig.get(meta_start..)
            && has_3d_token(meta)
        {
            return true;
        }
    }
    false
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

fn fold_latin_first_char(c: char) -> Option<char> {
    if c.is_ascii_alphabetic() {
        return Some(c.to_ascii_uppercase());
    }
    match c {
        'À'..='Å' | 'à'..='å' | 'Ā' | 'ā' | 'Ă' | 'ă' | 'Ą' | 'ą' => Some('A'),
        'Ç' | 'ç' | 'Ć' | 'ć' | 'Č' | 'č' => Some('C'),
        'È'..='Ë' | 'è'..='ë' | 'Ē' | 'ē' | 'Ę' | 'ę' | 'Ě' | 'ě' => Some('E'),
        'Ì'..='Ï' | 'ì'..='ï' | 'Ī' | 'ī' => Some('I'),
        'Ł' | 'ł' => Some('L'),
        'Ñ' | 'ñ' | 'Ń' | 'ń' | 'Ň' | 'ň' => Some('N'),
        'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' | 'Ō' | 'ō' => Some('O'),
        'Ś' | 'ś' | 'Š' | 'š' => Some('S'),
        'Ù'..='Ü' | 'ù'..='ü' | 'Ū' | 'ū' | 'Ů' | 'ů' => Some('U'),
        'Ý' | 'Ÿ' | 'ý' | 'ÿ' => Some('Y'),
        'Ź' | 'ź' | 'Ż' | 'ż' | 'Ž' | 'ž' => Some('Z'),
        _ => None,
    }
}

#[cfg(test)]
mod phase0_token_tests {
    use super::*;
    use crate::naming::config::MediaManagementConfig;

    #[test]
    fn phase0_naming_tokens_render_correctly() {
        let ctx = NamingContext {
            title: "The Dark Knight".to_string(),
            year: Some(2008),
            collection: Some("The Dark Knight Collection".to_string()),
            episode_title: Some("A Very Long Episode Title Here".to_string()),
            air_date: Some("2026-12-25".to_string()),
            custom_formats: vec![
                "DV".to_string(),
                "HDR10".to_string(),
                "Remux Tier 01".to_string(),
            ],
            ..Default::default()
        };
        let cfg = MediaManagementConfig::default();

        assert_eq!(
            render_template("{Movie TitleFirstCharacter}/{Movie CleanTitleThe}", &cfg, &ctx),
            "D/Dark Knight The"
        );
        assert_eq!(
            render_template("{Movie Collection} ({Movie CollectionThe})", &cfg, &ctx),
            "The Dark Knight Collection (Dark Knight Collection, The)"
        );
        assert_eq!(render_template("{Air Date}", &cfg, &ctx), "2026-12-25");
        assert_eq!(
            render_template("{Episode Title:11}", &cfg, &ctx),
            "A Very Long"
        );
        assert_eq!(
            render_template("{Custom Formats -DV -RemuxTier01}", &cfg, &ctx),
            "HDR10"
        );
    }
}

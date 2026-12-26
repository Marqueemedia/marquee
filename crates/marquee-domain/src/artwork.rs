//! Pure artwork domain enums, variant metadata, Arr `MediaCover` filename parser, and cache revision helpers.
//!
//! Owns `ArtworkKind`, `ArtworkVariant`, `ArtworkFormat`, `ParsedMediaCoverFilename`,
//! `parse_mediacover_filename`, `parse_collection_cover_filename`, `dotnet_ticks_from_unix_millis`,
//! and `short_revision_from_hash`. Does *not* own HTTP fetching, image decoding (`marquee-integrations`),
//! or disk/DB persistence (`marquee-core`, `marquee-db`).
//! Invariant: filename parsers enforce a strict ASCII allowlist rejecting path traversal, slashes,
//! control chars, and out-of-range season numbers.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::ParseEnumError;

/// `.NET` DateTime epoch offset (ticks between `0001-01-01T00:00:00Z` and `1970-01-01T00:00:00Z`).
const DOTNET_UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;
const MAX_SEASON_NUMBER: i32 = 9_999;

/// Canonical artwork slot cached for a media item, season, or collection.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ArtworkKind {
    Poster,
    Fanart,
    Banner,
    Clearlogo,
}

impl ArtworkKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Poster => "poster",
            Self::Fanart => "fanart",
            Self::Banner => "banner",
            Self::Clearlogo => "clearlogo",
        }
    }

    /// Returns whether this artwork kind is cached locally on disk (`poster`, `fanart`, `banner`, `clearlogo`).
    pub const fn is_supported(self) -> bool {
        let _ = self;
        true
    }

    /// Returns whether this artwork kind is supported on movie collections (`poster` and `fanart`).
    pub const fn is_collection_supported(self) -> bool {
        matches!(self, Self::Poster | Self::Fanart)
    }

    /// Default stored image encoding for this artwork kind (PNG for transparent clearlogos, JPEG otherwise).
    pub const fn default_format(self) -> ArtworkFormat {
        match self {
            Self::Clearlogo => ArtworkFormat::Png,
            _ => ArtworkFormat::Jpeg,
        }
    }
}

impl fmt::Display for ArtworkKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ArtworkKind {
    type Err = ParseEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "poster" => Ok(Self::Poster),
            "fanart" => Ok(Self::Fanart),
            "banner" => Ok(Self::Banner),
            "clearlogo" => Ok(Self::Clearlogo),
            _ => Err(ParseEnumError::new("artwork_kind", s)),
        }
    }
}

/// Canonical stored image size variants matching Sonarr/Radarr `MediaCover` filenames.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ArtworkVariant {
    Full,
    W500,
    W250,
    W360,
    W180,
    H70,
}

impl ArtworkVariant {
    pub const fn bit_mask(self) -> i32 {
        match self {
            Self::Full => 1,
            Self::W500 => 2,
            Self::W250 => 4,
            Self::W360 => 8,
            Self::W180 => 16,
            Self::H70 => 32,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::W500 => "500",
            Self::W250 => "250",
            Self::W360 => "360",
            Self::W180 => "180",
            Self::H70 => "70",
        }
    }

    /// Returns all canonical variants generated on disk for the given artwork kind.
    pub const fn variants_for_kind(kind: ArtworkKind) -> &'static [ArtworkVariant] {
        match kind {
            ArtworkKind::Poster => &[Self::Full, Self::W500, Self::W250],
            ArtworkKind::Fanart => &[Self::Full, Self::W360, Self::W180],
            ArtworkKind::Banner => &[Self::Full, Self::H70],
            ArtworkKind::Clearlogo => &[Self::Full],
        }
    }

    /// Returns the canonical disk filename for `(kind, variant)`.
    /// Falls back to the full filename when passed an incompatible variant pair.
    pub const fn disk_filename(kind: ArtworkKind, variant: ArtworkVariant) -> &'static str {
        match (kind, variant) {
            (ArtworkKind::Poster, Self::Full) => "poster.jpg",
            (ArtworkKind::Poster, Self::W500) => "poster-500.jpg",
            (ArtworkKind::Poster, Self::W250) => "poster-250.jpg",
            (ArtworkKind::Fanart, Self::Full) => "fanart.jpg",
            (ArtworkKind::Fanart, Self::W360) => "fanart-360.jpg",
            (ArtworkKind::Fanart, Self::W180) => "fanart-180.jpg",
            (ArtworkKind::Banner, Self::Full) => "banner.jpg",
            (ArtworkKind::Banner, Self::H70) => "banner-70.jpg",
            (ArtworkKind::Clearlogo, _) => "clearlogo.png",
            (ArtworkKind::Poster, _) => "poster.jpg",
            (ArtworkKind::Fanart, _) => "fanart.jpg",
            (ArtworkKind::Banner, _) => "banner.jpg",
        }
    }

    /// Parses the optional `?size=` query parameter for `/api/v1/artwork/*`.
    /// Returns `None` for unsupported values so handlers respond `400 Bad Request`.
    pub fn parse_query_size(kind: ArtworkKind, raw: Option<&str>) -> Option<Self> {
        let trimmed = raw.map(str::trim).unwrap_or("");
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("full") {
            return Some(Self::Full);
        }
        match (kind, trimmed) {
            (ArtworkKind::Poster, "500") => Some(Self::W500),
            (ArtworkKind::Poster, "250") => Some(Self::W250),
            (ArtworkKind::Fanart, "360") => Some(Self::W360),
            (ArtworkKind::Fanart, "180") => Some(Self::W180),
            (ArtworkKind::Banner, "70") => Some(Self::H70),
            _ => None,
        }
    }
}

/// Allowed encoded image formats tracked in `media_artwork.format`.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ArtworkFormat {
    Jpeg,
    Png,
    Webp,
}

impl ArtworkFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
            Self::Webp => "webp",
        }
    }

    pub const fn content_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
        }
    }
}

impl fmt::Display for ArtworkFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ArtworkFormat {
    type Err = ParseEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" => Ok(Self::Jpeg),
            "png" => Ok(Self::Png),
            "webp" => Ok(Self::Webp),
            _ => Err(ParseEnumError::new("artwork_format", s)),
        }
    }
}

/// Strictly parsed Arr `MediaCover/{id}/{filename}` target descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParsedMediaCoverFilename {
    Media {
        kind: ArtworkKind,
        variant: ArtworkVariant,
    },
    SeasonPoster {
        season_number: i32,
        variant: ArtworkVariant,
    },
}

fn has_unsafe_filename_chars(raw: &str) -> bool {
    raw.is_empty()
        || raw.len() > 64
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains("..")
        || raw.chars().any(char::is_control)
        || !raw.is_ascii()
}

/// Parses an Arr v3 `MediaCover` filename against a strict ASCII case-insensitive allowlist.
/// Rejects path traversal, slashes, control characters, and unsupported variants.
pub fn parse_mediacover_filename(raw: &str) -> Option<ParsedMediaCoverFilename> {
    if has_unsafe_filename_chars(raw) {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "poster.jpg" => {
            return Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Poster,
                variant: ArtworkVariant::Full,
            });
        }
        "poster-500.jpg" => {
            return Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Poster,
                variant: ArtworkVariant::W500,
            });
        }
        "poster-250.jpg" => {
            return Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Poster,
                variant: ArtworkVariant::W250,
            });
        }
        "fanart.jpg" => {
            return Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Fanart,
                variant: ArtworkVariant::Full,
            });
        }
        "fanart-360.jpg" => {
            return Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Fanart,
                variant: ArtworkVariant::W360,
            });
        }
        "fanart-180.jpg" => {
            return Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Fanart,
                variant: ArtworkVariant::W180,
            });
        }
        "banner.jpg" => {
            return Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Banner,
                variant: ArtworkVariant::Full,
            });
        }
        "banner-70.jpg" => {
            return Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Banner,
                variant: ArtworkVariant::H70,
            });
        }
        "clearlogo.png" => {
            return Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Clearlogo,
                variant: ArtworkVariant::Full,
            });
        }
        _ => {}
    }

    let rest = lower.strip_prefix("season-")?;
    let (digits, variant) = if let Some(d) = rest.strip_suffix("-poster.jpg") {
        (d, ArtworkVariant::Full)
    } else if let Some(d) = rest.strip_suffix("-poster-500.jpg") {
        (d, ArtworkVariant::W500)
    } else {
        let d = rest.strip_suffix("-poster-250.jpg")?;
        (d, ArtworkVariant::W250)
    };
    if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let season_number = digits.parse::<i32>().ok()?;
    if !(0..=MAX_SEASON_NUMBER).contains(&season_number) {
        return None;
    }
    Some(ParsedMediaCoverFilename::SeasonPoster {
        season_number,
        variant,
    })
}

/// Parses an Arr v3 `MediaCover/Collection/{id}/{filename}` filename (poster/fanart variants only).
pub fn parse_collection_cover_filename(raw: &str) -> Option<(ArtworkKind, ArtworkVariant)> {
    match parse_mediacover_filename(raw)? {
        ParsedMediaCoverFilename::Media { kind, variant } if kind.is_collection_supported() => {
            Some((kind, variant))
        }
        _ => None,
    }
}

/// Validates a `/MediaCoverProxy/{token}/{filename}` leaf filename against strict ASCII rules.
/// Allows only safe `[A-Za-z0-9._-]` stems ending with `.jpg`, `.jpeg`, or `.png` (case-insensitive).
pub fn is_valid_proxy_filename(raw: &str) -> bool {
    if has_unsafe_filename_chars(raw) {
        return false;
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return false;
    }
    let lower = raw.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".jpeg")
        .or_else(|| lower.strip_suffix(".jpg"))
        .or_else(|| lower.strip_suffix(".png"));
    stem.is_some_and(|s| !s.is_empty() && s.as_bytes()[0].is_ascii_alphanumeric())
}

/// Converts Unix epoch milliseconds to `.NET` DateTime ticks (`100ns` intervals since `0001-01-01Z`)
/// for exact Sonarr/Radarr `?lastWrite=` cache-buster parity.
pub const fn dotnet_ticks_from_unix_millis(unix_millis: i64) -> i64 {
    DOTNET_UNIX_EPOCH_TICKS.saturating_add(unix_millis.saturating_mul(10_000))
}

/// Derives a compact 12-character lowercase hex revision token from a SHA-256 hex digest.
pub fn short_revision_from_hash(content_hash: &str) -> String {
    content_hash
        .trim()
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(12)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Returns the Kodi/Jellyfin/Emby media-folder sidecar filename for a media artwork kind.
/// Dedicated folders use bare names (`poster.jpg`, `clearlogo.png`); standalone movie files
/// use stem-prefixed names (`Movie (2024)-poster.jpg`, `Movie (2024)-clearlogo.png`).
pub fn sidecar_artwork_filename(kind: ArtworkKind, standalone_stem: Option<&str>) -> String {
    let base = match kind {
        ArtworkKind::Poster => "poster.jpg",
        ArtworkKind::Fanart => "fanart.jpg",
        ArtworkKind::Banner => "banner.jpg",
        ArtworkKind::Clearlogo => "clearlogo.png",
    };
    match standalone_stem.map(str::trim).filter(|s| !s.is_empty()) {
        Some(stem) => format!("{stem}-{base}"),
        None => base.to_string(),
    }
}

/// Returns the Kodi/Jellyfin/Emby series-folder sidecar filename for a season poster.
/// Negative season numbers return `None`.
pub fn sidecar_season_poster_filename(season_number: i32) -> Option<String> {
    if season_number < 0 {
        None
    } else if season_number == 0 {
        Some("season-specials-poster.jpg".to_string())
    } else {
        Some(format!("season{season_number:02}-poster.jpg"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_media_and_season_filenames_case_insensitively() {
        assert_eq!(
            parse_mediacover_filename("poster.jpg"),
            Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Poster,
                variant: ArtworkVariant::Full,
            })
        );
        assert_eq!(
            parse_mediacover_filename("POSTER-500.JPG"),
            Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Poster,
                variant: ArtworkVariant::W500,
            })
        );
        assert_eq!(
            parse_mediacover_filename("poster-250.jpg"),
            Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Poster,
                variant: ArtworkVariant::W250,
            })
        );
        assert_eq!(
            parse_mediacover_filename("fanart.jpg"),
            Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Fanart,
                variant: ArtworkVariant::Full,
            })
        );
        assert_eq!(
            parse_mediacover_filename("fanart-360.jpg"),
            Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Fanart,
                variant: ArtworkVariant::W360,
            })
        );
        assert_eq!(
            parse_mediacover_filename("Fanart-180.jpg"),
            Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Fanart,
                variant: ArtworkVariant::W180,
            })
        );
        assert_eq!(
            parse_mediacover_filename("season-0-poster.jpg"),
            Some(ParsedMediaCoverFilename::SeasonPoster {
                season_number: 0,
                variant: ArtworkVariant::Full,
            })
        );
        assert_eq!(
            parse_mediacover_filename("season-12-poster-250.jpg"),
            Some(ParsedMediaCoverFilename::SeasonPoster {
                season_number: 12,
                variant: ArtworkVariant::W250,
            })
        );
        assert_eq!(
            parse_mediacover_filename("season-9999-poster-500.jpg"),
            Some(ParsedMediaCoverFilename::SeasonPoster {
                season_number: 9999,
                variant: ArtworkVariant::W500,
            })
        );
        assert_eq!(
            parse_mediacover_filename("banner.jpg"),
            Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Banner,
                variant: ArtworkVariant::Full,
            })
        );
        assert_eq!(
            parse_mediacover_filename("BANNER-70.JPG"),
            Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Banner,
                variant: ArtworkVariant::H70,
            })
        );
        assert_eq!(
            parse_mediacover_filename("Clearlogo.PNG"),
            Some(ParsedMediaCoverFilename::Media {
                kind: ArtworkKind::Clearlogo,
                variant: ArtworkVariant::Full,
            })
        );
    }

    #[test]
    fn rejects_traversal_invalid_variants_and_bad_seasons() {
        for bad in [
            "",
            "../poster.jpg",
            "poster.png",
            "poster-360.jpg",
            "fanart-500.jpg",
            "banner.png",
            "banner-250.jpg",
            "clearlogo.jpg",
            "season--1-poster.jpg",
            "season-+1-poster.jpg",
            "season-10000-poster.jpg",
            "season-abc-poster.jpg",
            "sub/poster.jpg",
            "sub\\poster.jpg",
            "poster.jpg\0",
        ] {
            assert_eq!(
                parse_mediacover_filename(bad),
                None,
                "expected filename '{bad}' to be rejected"
            );
        }
        assert_eq!(
            parse_collection_cover_filename("season-1-poster.jpg"),
            None
        );
        assert_eq!(parse_collection_cover_filename("banner.jpg"), None);
        assert_eq!(parse_collection_cover_filename("clearlogo.png"), None);
        assert_eq!(
            parse_collection_cover_filename("poster-250.jpg"),
            Some((ArtworkKind::Poster, ArtworkVariant::W250))
        );
    }

    #[test]
    fn validates_proxy_filenames_strictly() {
        for good in ["poster.jpg", "fanart.jpeg", "banner.jpg", "clearlogo.png", "POSTER-250.JPG"] {
            assert!(is_valid_proxy_filename(good), "expected '{good}' valid");
        }
        for bad in [
            "",
            ".jpg",
            "-bad.jpg",
            "../poster.jpg",
            "a/poster.jpg",
            "poster.svg",
            "poster.webp",
            "poster.html",
            "poster jpg.jpg",
            "poster.jpg\0",
        ] {
            assert!(!is_valid_proxy_filename(bad), "expected '{bad}' invalid");
        }
    }

    #[test]
    fn query_size_variant_and_ticks_helpers() {
        assert_eq!(
            ArtworkVariant::parse_query_size(ArtworkKind::Poster, None),
            Some(ArtworkVariant::Full)
        );
        assert_eq!(
            ArtworkVariant::parse_query_size(ArtworkKind::Poster, Some("250")),
            Some(ArtworkVariant::W250)
        );
        assert_eq!(
            ArtworkVariant::parse_query_size(ArtworkKind::Poster, Some("360")),
            None
        );
        assert_eq!(
            ArtworkVariant::parse_query_size(ArtworkKind::Fanart, Some("180")),
            Some(ArtworkVariant::W180)
        );
        assert_eq!(dotnet_ticks_from_unix_millis(0), 621_355_968_000_000_000);
        assert_eq!(
            dotnet_ticks_from_unix_millis(1_000),
            621_355_968_010_000_000
        );
        assert_eq!(
            short_revision_from_hash("ABCDEF1234567890"),
            "abcdef123456"
        );
    }

    #[test]
    fn formats_sidecar_artwork_and_season_filenames() {
        assert_eq!(
            sidecar_artwork_filename(ArtworkKind::Poster, None),
            "poster.jpg"
        );
        assert_eq!(
            sidecar_artwork_filename(ArtworkKind::Fanart, None),
            "fanart.jpg"
        );
        assert_eq!(
            sidecar_artwork_filename(ArtworkKind::Banner, None),
            "banner.jpg"
        );
        assert_eq!(
            sidecar_artwork_filename(ArtworkKind::Clearlogo, None),
            "clearlogo.png"
        );
        assert_eq!(
            sidecar_artwork_filename(ArtworkKind::Poster, Some("Dune (2021)")),
            "Dune (2021)-poster.jpg"
        );
        assert_eq!(
            sidecar_artwork_filename(ArtworkKind::Fanart, Some("Dune (2021)")),
            "Dune (2021)-fanart.jpg"
        );
        assert_eq!(
            sidecar_artwork_filename(ArtworkKind::Banner, Some("Dune (2021)")),
            "Dune (2021)-banner.jpg"
        );
        assert_eq!(
            sidecar_artwork_filename(ArtworkKind::Clearlogo, Some("  Dune (2021)  ")),
            "Dune (2021)-clearlogo.png"
        );
        assert_eq!(
            sidecar_artwork_filename(ArtworkKind::Poster, Some("   ")),
            "poster.jpg"
        );

        assert_eq!(sidecar_season_poster_filename(-1), None);
        assert_eq!(
            sidecar_season_poster_filename(0).as_deref(),
            Some("season-specials-poster.jpg")
        );
        assert_eq!(
            sidecar_season_poster_filename(1).as_deref(),
            Some("season01-poster.jpg")
        );
        assert_eq!(
            sidecar_season_poster_filename(12).as_deref(),
            Some("season12-poster.jpg")
        );
        assert_eq!(
            sidecar_season_poster_filename(100).as_deref(),
            Some("season100-poster.jpg")
        );
    }
}

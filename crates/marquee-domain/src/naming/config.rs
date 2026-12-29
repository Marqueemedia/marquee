//! Naming template configuration, presets, context inputs, and token reference metadata.
//!
//! Owns `MediaManagementConfig` (with `preset_trash`, `preset_plex`, `preset_jellyfin`),
//! `ColonReplacement`, `MultiEpisodeStyle`, `NamingContext`, `NamingPreviewSet`, and `token_reference`.
//! Does *not* own template expansion (`template.rs`), sanitization (`sanitize.rs`), or persistence (`marquee-core`).
//! Invariant: `Default` matches `preset_trash()` and keeps `read_only_mode` explicit for safe-mode guards.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::EpisodeTitleRequired;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColonReplacement {
    Delete,
    Dash,
    SpaceDash,
    SpaceDashSpace,
    #[default]
    Smart,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MultiEpisodeStyle {
    /// S01E01-02-03
    Extend,
    /// S01E01.S01E02
    Duplicate,
    /// S01E01E02E03
    Repeat,
    /// S01E01-E02-E03
    Scene,
    /// S01E01-03
    Range,
    /// S01E01-E03 (TRaSH / Plex / Jellyfin recommended)
    #[default]
    PrefixedRange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct MediaManagementConfig {
    // Naming toggles & sanitization
    pub rename_movies: bool,
    pub rename_episodes: bool,
    pub replace_illegal_characters: bool,
    pub colon_replacement: ColonReplacement,
    pub custom_colon_replacement: String,
    pub multi_episode_style: MultiEpisodeStyle,

    // Movie templates
    pub movie_folder_format: String,
    pub movie_file_format: String,

    // TV / Anime templates
    pub series_folder_format: String,
    pub season_folder_format: String,
    pub specials_folder_format: String,
    pub standard_episode_format: String,
    pub daily_episode_format: String,
    pub anime_episode_format: String,

    // File handling & import hygiene
    pub use_hardlinks: bool,
    pub import_extra_files: bool,
    pub extra_file_extensions: Vec<String>,
    pub recycle_bin_path: Option<String>,
    pub recycle_bin_cleanup_days: u32,
    pub use_ffprobe: bool,
    pub set_permissions: bool,
    pub chmod_folder: String,
    pub chmod_file: String,
    pub chown_group: Option<String>,
    pub episode_title_required: EpisodeTitleRequired,
    pub availability_delay_days: i32,
    pub metadata_nfo_enabled: bool,
    pub metadata_nfo_movies: bool,
    pub metadata_nfo_series: bool,
    pub metadata_nfo_episodes: bool,
    pub metadata_artwork_enabled: bool,
    pub metadata_artwork_movies: bool,
    pub metadata_artwork_series: bool,
    pub metadata_artwork_seasons: bool,
    pub metadata_artwork_overwrite: bool,
    pub create_empty_folders: bool,
    pub delete_empty_folders: bool,
    pub minimum_free_space_mb: u64,
    pub unmonitor_deleted_media: bool,
    /// App-level Read-Only Safe Mode: blocks all disk writes, moves, renames, imports, and deletions.
    pub read_only_mode: bool,
}

impl Default for MediaManagementConfig {
    fn default() -> Self {
        Self::preset_trash()
    }
}

impl MediaManagementConfig {
    /// TRaSH Guides recommended Plex/Jellyfin-friendly defaults.
    pub fn preset_trash() -> Self {
        Self {
            rename_movies: true,
            rename_episodes: true,
            replace_illegal_characters: true,
            colon_replacement: ColonReplacement::Smart,
            custom_colon_replacement: String::new(),
            multi_episode_style: MultiEpisodeStyle::PrefixedRange,
            movie_folder_format: "{Movie Title} ({Release Year}) {tmdb-{TmdbId}}".to_string(),
            movie_file_format: "{Movie Title} ({Release Year}) {edition-{Edition}} [{Quality Full}][{MediaInfo VideoDynamicRangeType}][{MediaInfo AudioCodec} {MediaInfo AudioChannels}][{MediaInfo VideoCodec}]{-Release Group}".to_string(),
            series_folder_format: "{Series Title} ({Series Year}) {tmdb-{TmdbId}}".to_string(),
            season_folder_format: "Season {Season:00}".to_string(),
            specials_folder_format: "Specials".to_string(),
            standard_episode_format: "{Series Title} - S{Season:00}E{Episode:00} - {Episode Title} [{Quality Full}][{MediaInfo VideoDynamicRangeType}][{MediaInfo AudioCodec} {MediaInfo AudioChannels}][{MediaInfo VideoCodec}]{-Release Group}".to_string(),
            daily_episode_format: "{Series Title} - {Air-Date} - {Episode Title} [{Quality Full}]{-Release Group}".to_string(),
            anime_episode_format: "{Series Title} - S{Season:00}E{Episode:00} - {Absolute:000} - {Episode Title} [{Quality Full}][{MediaInfo VideoCodec}]{-Release Group}".to_string(),
            use_hardlinks: true,
            import_extra_files: true,
            extra_file_extensions: vec![
                "srt".into(),
                "ass".into(),
                "ssa".into(),
                "sub".into(),
                "idx".into(),
                "vtt".into(),
                "nfo".into(),
            ],
            recycle_bin_path: None,
            recycle_bin_cleanup_days: 7,
            use_ffprobe: true,
            set_permissions: false,
            chmod_folder: "755".to_string(),
            chmod_file: "644".to_string(),
            chown_group: None,
            episode_title_required: EpisodeTitleRequired::Never,
            availability_delay_days: 0,
            metadata_nfo_enabled: false,
            metadata_nfo_movies: true,
            metadata_nfo_series: true,
            metadata_nfo_episodes: true,
            metadata_artwork_enabled: false,
            metadata_artwork_movies: true,
            metadata_artwork_series: true,
            metadata_artwork_seasons: true,
            metadata_artwork_overwrite: false,
            create_empty_folders: false,
            delete_empty_folders: true,
            minimum_free_space_mb: 100,
            unmonitor_deleted_media: false,
            read_only_mode: false,
        }
    }

    /// Clean Plex standard naming.
    pub fn preset_plex() -> Self {
        Self {
            movie_folder_format: "{Movie Title} ({Release Year}) {tmdb-{TmdbId}}".to_string(),
            movie_file_format: "{Movie Title} ({Release Year}) {edition-{Edition}}".to_string(),
            series_folder_format: "{Series Title} ({Series Year}) {tmdb-{TmdbId}}".to_string(),
            season_folder_format: "Season {Season:00}".to_string(),
            specials_folder_format: "Specials".to_string(),
            standard_episode_format: "{Series Title} - S{Season:00}E{Episode:00} - {Episode Title}"
                .to_string(),
            daily_episode_format: "{Series Title} - {Air-Date} - {Episode Title}".to_string(),
            anime_episode_format:
                "{Series Title} - S{Season:00}E{Episode:00} - {Absolute:000} - {Episode Title}"
                    .to_string(),
            ..Self::preset_trash()
        }
    }

    /// Clean Jellyfin / Emby standard naming (uses `[tmdbid-...]` folder tags).
    pub fn preset_jellyfin() -> Self {
        Self {
            movie_folder_format: "{Movie Title} ({Release Year}) [tmdbid-{TmdbId}]".to_string(),
            movie_file_format:
                "{Movie Title} ({Release Year}) [{Quality Full}][{MediaInfo VideoCodec}]"
                    .to_string(),
            series_folder_format: "{Series Title} ({Series Year}) [tmdbid-{TmdbId}]".to_string(),
            season_folder_format: "Season {Season:00}".to_string(),
            specials_folder_format: "Season 00".to_string(),
            standard_episode_format:
                "{Series Title} S{Season:00}E{Episode:00} {Episode Title} [{Quality Full}]"
                    .to_string(),
            daily_episode_format: "{Series Title} {Air-Date} {Episode Title}".to_string(),
            anime_episode_format:
                "{Series Title} S{Season:00}E{Episode:00} - {Absolute:000} {Episode Title}"
                    .to_string(),
            ..Self::preset_trash()
        }
    }

    /// Normalize user-submitted config values before saving.
    pub fn normalize(&mut self) {
        self.movie_folder_format = self.movie_folder_format.trim().to_string();
        self.movie_file_format = self.movie_file_format.trim().to_string();
        self.series_folder_format = self.series_folder_format.trim().to_string();
        self.season_folder_format = self.season_folder_format.trim().to_string();
        self.specials_folder_format = self.specials_folder_format.trim().to_string();
        self.standard_episode_format = self.standard_episode_format.trim().to_string();
        self.daily_episode_format = self.daily_episode_format.trim().to_string();
        self.anime_episode_format = self.anime_episode_format.trim().to_string();

        self.extra_file_extensions = self
            .extra_file_extensions
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        self.extra_file_extensions.sort();
        self.extra_file_extensions.dedup();

        self.recycle_bin_path = self
            .recycle_bin_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        self.chmod_folder = normalize_octal(&self.chmod_folder, 0o700, "755");
        self.chmod_file = normalize_octal(&self.chmod_file, 0o600, "644");
        self.custom_colon_replacement = self
            .custom_colon_replacement
            .chars()
            .filter(|&c| {
                !super::sanitize::is_unsafe_unicode_char(c)
                    && !matches!(c, ':' | '/' | '\\' | '\0' | '<' | '>' | '"' | '|' | '?' | '*')
            })
            .take(16)
            .collect();
        self.chown_group = self
            .chown_group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        self.availability_delay_days = self.availability_delay_days.clamp(-365, 365);
    }
}

fn normalize_octal(raw: &str, required_owner_bits: u32, fallback: &str) -> String {
    let trimmed = raw.trim();
    if (3..=4).contains(&trimmed.len())
        && trimmed.chars().all(|c| matches!(c, '0'..='7'))
        && let Ok(mode) = u32::from_str_radix(trimmed, 8)
        && mode <= 0o777
        && (mode & required_owner_bits) == required_owner_bits
    {
        format!("{mode:03o}")
    } else {
        fallback.to_string()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct NamingContext {
    // Common
    pub title: String,
    pub year: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub edition: Option<String>,
    #[serde(default)]
    pub collection: Option<String>,
    #[serde(default)]
    pub original_title: Option<String>,
    #[serde(default)]
    pub certification: Option<String>,

    // TV / Anime
    pub season: Option<i32>,
    /// Primary episode number (or first episode of a multi-episode file).
    pub episode: Option<i32>,
    /// Additional episode numbers for multi-episode files (including primary or extra).
    pub episodes: Vec<i32>,
    pub absolute_episode: Option<i32>,
    pub episode_title: Option<String>,
    pub air_date: Option<String>,

    // Technical / Release metadata
    pub quality_source: Option<String>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    #[serde(default)]
    pub video_bit_depth: Option<u8>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    #[serde(default)]
    pub audio_languages: Vec<String>,
    #[serde(default)]
    pub subtitle_languages: Vec<String>,
    pub release_group: Option<String>,
    pub custom_formats: Vec<String>,
    pub original_filename: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TokenDoc {
    pub token: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub example: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NamingPreviewSet {
    pub movie_folder: String,
    pub movie_file: String,
    pub series_folder: String,
    pub season_folder: String,
    pub specials_folder: String,
    pub standard_episode: String,
    pub multi_episode: String,
    pub daily_episode: String,
    pub anime_episode: String,
}

pub fn token_reference() -> Vec<TokenDoc> {
    vec![
        TokenDoc { token: "{Movie Title}", category: "movie", description: "Movie title", example: "Dune - Part Two" },
        TokenDoc { token: "{Movie OriginalTitle}", category: "movie", description: "Original movie title", example: "Dune - Part Two" },
        TokenDoc { token: "{Movie CleanTitle}", category: "movie", description: "Movie title without punctuation", example: "Dune Part Two" },
        TokenDoc { token: "{Movie TitleThe}", category: "movie", description: "Movie title with leading article moved", example: "Matrix, The" },
        TokenDoc { token: "{Movie CleanTitleThe}", category: "movie", description: "Clean movie title with leading article moved", example: "Matrix The" },
        TokenDoc { token: "{Movie TitleFirstCharacter}", category: "movie", description: "First alphanumeric character of movie title (for A/B/C folders)", example: "D" },
        TokenDoc { token: "{Movie Collection}", category: "movie", description: "Movie collection/franchise name", example: "The Dark Knight Collection" },
        TokenDoc { token: "{Movie CollectionThe}", category: "movie", description: "Movie collection with leading article moved", example: "Dark Knight Collection, The" },
        TokenDoc { token: "{Movie Certification}", category: "movie", description: "Movie content rating / certification", example: "PG-13" },
        TokenDoc { token: "{Release Year}", category: "movie", description: "Release year", example: "2024" },
        TokenDoc { token: "{Edition}", category: "movie", description: "Movie edition tag", example: "Director's Cut" },
        TokenDoc { token: "{edition-{Edition}}", category: "movie", description: "Plex/Jellyfin edition block (omitted if empty)", example: "{edition-IMAX}" },
        TokenDoc { token: "{tmdb-{TmdbId}}", category: "common", description: "Plex TMDB ID block (omitted if empty)", example: "{tmdb-693134}" },
        TokenDoc { token: "{imdb-{ImdbId}}", category: "common", description: "Plex IMDb ID block (omitted if empty)", example: "{imdb-tt15239678}" },
        TokenDoc { token: "{TmdbId}", category: "common", description: "Raw TMDB ID (e.g. for [tmdbid-{TmdbId}])", example: "693134" },
        TokenDoc { token: "{ImdbId}", category: "common", description: "Raw IMDb ID", example: "tt15239678" },
        TokenDoc { token: "{tvdb-{TvdbId}}", category: "tv", description: "Plex TVDB ID block (omitted if empty)", example: "{tvdb-81189}" },
        TokenDoc { token: "{TvdbId}", category: "tv", description: "Raw TVDB ID", example: "81189" },
        TokenDoc { token: "{Series Title}", category: "tv", description: "Series title", example: "Breaking Bad" },
        TokenDoc { token: "{Series OriginalTitle}", category: "tv", description: "Original series title", example: "Breaking Bad" },
        TokenDoc { token: "{Series CleanTitle}", category: "tv", description: "Series title without punctuation", example: "Breaking Bad" },
        TokenDoc { token: "{Series TitleThe}", category: "tv", description: "Series title with leading article moved", example: "Office, The" },
        TokenDoc { token: "{Series CleanTitleThe}", category: "tv", description: "Clean series title with leading article moved", example: "Office The" },
        TokenDoc { token: "{Series TitleFirstCharacter}", category: "tv", description: "First alphanumeric character of series title (for A/B/C folders)", example: "B" },
        TokenDoc { token: "{Series Certification}", category: "tv", description: "Series content rating / certification", example: "TV-MA" },
        TokenDoc { token: "{Series Year}", category: "tv", description: "Series premiere year", example: "2008" },
        TokenDoc { token: "{Season:00}", category: "tv", description: "Zero-padded season number", example: "01" },
        TokenDoc { token: "{Episode:00}", category: "tv", description: "Zero-padded episode number", example: "05" },
        TokenDoc { token: "{Absolute:000}", category: "tv", description: "Zero-padded anime absolute number", example: "012" },
        TokenDoc { token: "{Episode Title}", category: "tv", description: "Episode title", example: "Ozymandias" },
        TokenDoc { token: "{Episode Title:30}", category: "tv", description: "Episode title truncated to N characters", example: "Ozymandias" },
        TokenDoc { token: "{Episode CleanTitle}", category: "tv", description: "Episode title without punctuation", example: "Ozymandias" },
        TokenDoc { token: "{Air-Date}", category: "tv", description: "Episode air date (YYYY-MM-DD)", example: "2013-09-15" },
        TokenDoc { token: "{Air Date}", category: "tv", description: "Episode air date alias (YYYY-MM-DD)", example: "2013-09-15" },
        TokenDoc { token: "{Quality Full}", category: "media", description: "Quality source + resolution", example: "Remux-2160p" },
        TokenDoc { token: "{Quality Proper}", category: "media", description: "Release revision tag (PROPER / REPACK)", example: "PROPER" },
        TokenDoc { token: "{MediaInfo VideoDynamicRange}", category: "media", description: "Generic HDR indicator (HDR if present)", example: "HDR" },
        TokenDoc { token: "{MediaInfo VideoDynamicRangeType}", category: "media", description: "HDR/DV format (DV, HDR10, HDR10+)", example: "DV HDR10" },
        TokenDoc { token: "{MediaInfo VideoBitDepth}", category: "media", description: "Video color bit depth", example: "10" },
        TokenDoc { token: "{MediaInfo AudioCodec}", category: "media", description: "Audio codec", example: "TrueHD Atmos" },
        TokenDoc { token: "{MediaInfo AudioChannels}", category: "media", description: "Audio channel layout", example: "7.1" },
        TokenDoc { token: "{MediaInfo AudioLanguages}", category: "media", description: "Audio language codes joined with +", example: "EN+JA" },
        TokenDoc { token: "{MediaInfo SubtitleLanguages}", category: "media", description: "Subtitle language codes joined with +", example: "EN+ES" },
        TokenDoc { token: "{MediaInfo VideoCodec}", category: "media", description: "Video codec", example: "HEVC" },
        TokenDoc { token: "{MediaInfo Simple}", category: "media", description: "Video codec + audio codec summary", example: "HEVC TrueHD Atmos" },
        TokenDoc { token: "{MediaInfo Full}", category: "media", description: "Full video, HDR, and audio MediaInfo summary", example: "HEVC 10bit DV HDR10 TrueHD Atmos 7.1" },
        TokenDoc { token: "{Release Group}", category: "media", description: "Release group name", example: "FraMeSToR" },
        TokenDoc { token: "{Custom Formats}", category: "media", description: "Matched Custom Formats marked for renaming", example: "IMAX Enhanced" },
        TokenDoc { token: "{Custom Formats -Name}", category: "media", description: "Matched Custom Formats excluding specified names", example: "HDR10" },
        TokenDoc { token: "{Original Title}", category: "media", description: "Original release/file stem (without extension)", example: "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX" },
        TokenDoc { token: "{Original Filename}", category: "media", description: "Original release/file name (without extension)", example: "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX" },
    ]
}

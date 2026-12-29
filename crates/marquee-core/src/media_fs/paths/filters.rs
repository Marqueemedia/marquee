//! Ignored directory, sample video, and Plex/Jellyfin inline extra filename filters.
//!
//! Owns `is_ignored_system_dir_name`, `is_ignored_extra_subdir_name`, `is_ignored_dir_name`,
//! `is_probable_sample_filename`, and `is_ignored_video_extra_filename`. Does *not* own root
//! confinement (`paths::mod`) or anime extra detection (`marquee-domain::parser`).
//! Invariants: avoids matching release-group suffixes (`-OTHER`, `-SHORT`) when release tech tags exist.

use marquee_domain::parser::find_first_technical_token;

/// Returns `true` for hidden dotfiles, NAS/OS system directories, disc structures, and `sample`/`samples`.
/// Safe to apply at library root depth so real shows/movies named `Extras` or `Shorts` remain visible.
pub fn is_ignored_system_dir_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.starts_with('.') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "@eadir"
            | "@recycle"
            | "@recently-snapshot"
            | "@transcode"
            | "@__thumb"
            | "@tmp"
            | "@sharesnap"
            | "~snapshot"
            | "#recycle"
            | "$recycle.bin"
            | "lost+found"
            | "system volume information"
            | "bdmv"
            | "certificate"
            | "video_ts"
            | "audio_ts"
            | "sample"
            | "samples"
    )
}

/// Returns `true` for Plex/Jellyfin extra subdirectories meant to be skipped inside media folders.
pub fn is_ignored_extra_subdir_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "extras"
            | "featurettes"
            | "behind the scenes"
            | "deleted scenes"
            | "interviews"
            | "scenes"
            | "shorts"
            | "trailers"
    )
}

/// Returns `true` for any system, NAS, disc, sample, or Plex/Jellyfin extra directory name.
pub fn is_ignored_dir_name(name: &str) -> bool {
    is_ignored_system_dir_name(name) || is_ignored_extra_subdir_name(name)
}

pub fn is_probable_sample_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(&lower);
    let leading_sample_numbered = ["sample.", "sample-", "sample_", "sample "]
        .iter()
        .any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|rest| !rest.is_empty() && rest.chars().take(1).all(|c| c.is_ascii_digit()))
        });
    let scene_sample_group = stem.rsplit_once('-').is_some_and(|(prefix, group)| {
        !group.is_empty()
            && group.chars().all(|c| c.is_ascii_alphanumeric())
            && group.chars().any(|c| c.is_ascii_alphabetic())
            && (prefix.ends_with(".sample")
                || prefix.ends_with("-sample")
                || prefix.ends_with("_sample"))
    });
    let mid_stem_sample = find_first_technical_token(&stem.to_ascii_uppercase()).is_some()
        && (stem.contains(".sample.")
            || stem.contains("-sample-")
            || stem.contains("_sample_")
            || stem.contains(".sample-")
            || stem.contains("-sample."));
    stem == "sample"
        || stem.ends_with(".sample")
        || stem.ends_with("-sample")
        || stem.ends_with("_sample")
        || leading_sample_numbered
        || scene_sample_group
        || mid_stem_sample
}

/// Returns `true` for scene sample videos and Plex/Jellyfin inline extra files
/// (e.g. `Movie (2024)-trailer.mkv`, `Movie (2024) - featurette.mkv`, `trailer.mkv`).
/// Skips matching `-GROUP`-like suffixes when release technical tokens are present so
/// scene groups such as `-OTHER`, `-SHORT`, or `-SCENE` are never dropped.
pub fn is_ignored_video_extra_filename(name: &str) -> bool {
    if is_probable_sample_filename(name) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(&lower)
        .trim();
    if stem == "trailer" {
        return true;
    }
    const SPACED_EXTRA_SUFFIXES: &[&str] = &[
        " - behindthescenes",
        " - deleted",
        " - featurette",
        " - interview",
        " - scene",
        " - short",
        " - trailer",
        " - other",
    ];
    if SPACED_EXTRA_SUFFIXES
        .iter()
        .any(|suffix| stem.ends_with(suffix))
    {
        return true;
    }
    const DASH_EXTRA_SUFFIXES: &[&str] = &[
        "-behindthescenes",
        "-deleted",
        "-featurette",
        "-interview",
        "-scene",
        "-short",
        "-trailer",
        "-other",
    ];
    if !DASH_EXTRA_SUFFIXES.iter().any(|suffix| stem.ends_with(suffix)) {
        return false;
    }
    // When technical release tokens (1080p, WEB-DL, BluRay, x264, etc.) are present,
    // a trailing `-OTHER`/`-SHORT`/`-SCENE` is normally a release group name, not a Plex extra.
    find_first_technical_token(&stem.to_ascii_uppercase()).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_ignored_dir_name_skips_nas_and_linux_system_directories() {
        for ignored in [
            "@eaDir",
            "@Recycle",
            "@recycle",
            "@Recently-Snapshot",
            "@transcode",
            "@__thumb",
            "@TMP",
            "@sharesnap",
            "~snapshot",
            "~SNAPSHOT",
            "#recycle",
            "$RECYCLE.BIN",
            "lost+found",
            "LOST+FOUND",
            ".Trash-1000",
        ] {
            assert!(is_ignored_dir_name(ignored), "expected '{ignored}' to be ignored");
            assert!(is_ignored_system_dir_name(ignored), "expected '{ignored}' to be system-ignored");
        }

        // Top-level media titles named Extras/Shorts are NOT system dirs.
        assert!(!is_ignored_system_dir_name("Extras"));
        assert!(!is_ignored_system_dir_name("Shorts"));
        assert!(is_ignored_dir_name("Extras"));
        assert!(is_ignored_dir_name("Shorts"));

        for keep in ["Season 01", "Movies", "Anime", "Lost (2004)"] {
            assert!(!is_ignored_dir_name(keep), "expected media dir '{keep}' not to be ignored");
        }
    }

    #[test]
    fn ignored_video_extra_filename_matches_samples_and_inline_extras_only() {
        for ignored in [
            "Movie (2024)-trailer.mkv",
            "Movie (2024) - featurette.mkv",
            "Movie (2024)-behindthescenes.mp4",
            "Movie (2024)-deleted.mkv",
            "Movie (2024)-interview.mkv",
            "Movie (2024)-scene.mkv",
            "Movie (2024)-short.mkv",
            "Movie (2024)-other.mkv",
            "trailer.mkv",
            "movie-sample.mkv",
            "sample.mkv",
            "sample 01.mkv",
            "Movie.2024.1080p.SAMPLE.mkv",
            "Movie.2024.1080p.SAMPLE-GROUP.mkv",
            "Movie.2024.Sample.1080p-GRP.mkv",
        ] {
            assert!(
                is_ignored_video_extra_filename(ignored),
                "expected '{ignored}' to be ignored as sample/extra"
            );
        }

        for keep in [
            "The Interview (2014).mkv",
            "Short Term 12 (2013).mkv",
            "Trailer Park Boys S01E01.mkv",
            "The.Sample.Movie.2025.mkv",
            "Dune (2021) - 1080p.mkv",
            "Movie.2024.1080p.WEB-DL-OTHER.mkv",
            "Movie.2024.1080p.BluRay-SHORT.mkv",
            "Movie.2024.720p.HDTV-SCENE.mkv",
            "Sample People (2000).mkv",
        ] {
            assert!(
                !is_ignored_video_extra_filename(keep),
                "expected '{keep}' not to be ignored as sample/extra"
            );
        }
    }
}

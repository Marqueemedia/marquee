//! Pure download-content hygiene policy and file-list safety inspection engine.
//!
//! Owns `HygienePolicy`, `CompiledHygienePolicy`, `HygieneVerdict`, `inspect_file_paths`,
//! `glob_match_ci`, and default blocked extensions/patterns for screening suspicious downloads.
//! Does *not* own filesystem I/O, blocklisting, or unpacker orchestration (`marquee-core`).
//! Invariant: `allowed_patterns` can exempt extension/pattern rules but never bypasses NUL/BiDi/traversal/ADS checks.

use std::path::Path;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::parser::is_video_file;

pub fn default_blocked_extensions() -> Vec<String> {
    [
        ".lnk", ".exe", ".scr", ".bat", ".cmd", ".com", ".pif", ".vbs", ".vbe", ".js", ".jse",
        ".msi", ".msp", ".ps1", ".hta", ".arj", ".zipx", ".url", ".wsf", ".wsh", ".reg", ".dll",
        ".jar", ".cpl", ".inf", ".dmg", ".pkg", ".chm", ".msc", ".sct", ".sh", ".command",
        ".desktop", ".vhd", ".vhdx", ".img", ".iso", ".msix", ".appx",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

pub fn default_blocked_filename_patterns() -> Vec<String> {
    [
        "*codec*setup*",
        "*codec*install*",
        "*read_me_first*",
        "*if_you_want_to_watch*",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

pub const DEFAULT_PACKED_ARCHIVE_WAIT_MINS: i32 = 45;

fn default_packed_archive_wait_mins() -> i32 {
    DEFAULT_PACKED_ARCHIVE_WAIT_MINS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct HygienePolicy {
    pub blocked_extensions: Vec<String>,
    pub block_no_video_torrents: bool,
    /// Case-insensitive glob patterns matched against filenames (e.g. `*codec*setup*`, `*read_me_first*`).
    #[serde(default = "default_blocked_filename_patterns")]
    pub blocked_filename_patterns: Vec<String>,
    /// Case-insensitive glob patterns exempting benign release extras (e.g. `*.iso`, `*.sh`)
    /// from extension and filename-pattern blocks (never overrides NUL/BiDi/traversal/ADS checks).
    #[serde(default)]
    pub allowed_patterns: Vec<String>,
    /// When true, packed-archive-only downloads (`.rar`/`.zip`/`.7z` with no video files) are
    /// failed and blocklisted instead of waiting for an external unpacker (e.g. Unpackerr).
    #[serde(default)]
    pub block_packed_archives: bool,
    /// Minutes to wait for an external unpacker (e.g. Unpackerr) to extract packed archives
    /// before escalating to manual import (or failing when `block_packed_archives` is enabled).
    /// Range `0..=1440`; `0` escalates immediately.
    #[serde(default = "default_packed_archive_wait_mins")]
    pub packed_archive_wait_mins: i32,
}

impl Default for HygienePolicy {
    fn default() -> Self {
        Self {
            blocked_extensions: default_blocked_extensions(),
            block_no_video_torrents: true,
            blocked_filename_patterns: default_blocked_filename_patterns(),
            allowed_patterns: Vec::new(),
            block_packed_archives: false,
            packed_archive_wait_mins: default_packed_archive_wait_mins(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HygieneVerdict {
    Clean,
    PackedArchiveOnly,
    Blocked {
        reason: String,
        offending_file: String,
    },
}

#[derive(Debug, Clone)]
pub struct CompiledHygienePolicy {
    blocked_exts_no_dot: Vec<String>,
    blocked_filename_patterns: Vec<String>,
    allowed_patterns: Vec<String>,
    block_no_video_torrents: bool,
    block_packed_archives: bool,
    packed_archive_wait_mins: i32,
}

impl CompiledHygienePolicy {
    pub fn compile(policy: &HygienePolicy) -> Self {
        let mut blocked_exts_no_dot = Vec::with_capacity(policy.blocked_extensions.len());
        for raw in &policy.blocked_extensions {
            let clean = raw
                .trim()
                .trim_start_matches('.')
                .trim_end_matches(['.', ' ', '\t'])
                .to_ascii_lowercase();
            if !clean.is_empty() && !blocked_exts_no_dot.contains(&clean) {
                blocked_exts_no_dot.push(clean);
            }
        }
        let blocked_filename_patterns = normalize_glob_list(&policy.blocked_filename_patterns);
        let allowed_patterns = normalize_glob_list(&policy.allowed_patterns);
        Self {
            blocked_exts_no_dot,
            blocked_filename_patterns,
            allowed_patterns,
            block_no_video_torrents: policy.block_no_video_torrents,
            block_packed_archives: policy.block_packed_archives,
            packed_archive_wait_mins: policy.packed_archive_wait_mins.clamp(0, 1_440),
        }
    }

    pub fn block_packed_archives(&self) -> bool {
        self.block_packed_archives
    }

    pub fn packed_archive_wait_mins(&self) -> i32 {
        self.packed_archive_wait_mins
    }

    fn is_allowed(&self, raw_path: &str, filename_trimmed: &str) -> bool {
        if self.allowed_patterns.is_empty() {
            return false;
        }
        let norm_path = raw_path.replace('\\', "/");
        self.allowed_patterns
            .iter()
            .any(|pat| glob_match_ci(pat, filename_trimmed) || glob_match_ci(pat, &norm_path))
    }

    pub fn inspect(&self, paths: &[&str]) -> HygieneVerdict {
        if paths.is_empty() {
            // Magnet metadata not loaded yet — treat as clean and let caller retry next tick.
            return HygieneVerdict::Clean;
        }

        let mut video_count = 0usize;
        let mut archive_count = 0usize;

        for raw in paths {
            if raw.contains('\0') {
                return HygieneVerdict::Blocked {
                    reason: "invalid_file_path:nul_byte".to_string(),
                    offending_file: (*raw).to_string(),
                };
            }
            if raw.chars().any(is_bidi_override_char) {
                return HygieneVerdict::Blocked {
                    reason: "invalid_file_path:bidi_override".to_string(),
                    offending_file: (*raw).to_string(),
                };
            }
            if raw.split(['/', '\\']).any(|seg| seg == "..") {
                return HygieneVerdict::Blocked {
                    reason: "invalid_file_path:path_traversal".to_string(),
                    offending_file: (*raw).to_string(),
                };
            }

            let filename_raw = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
            let filename_trimmed = filename_raw.trim_end_matches(|c: char| {
                c == '.' || c.is_whitespace() || c.is_control() || is_invisible_format_char(c)
            });

            // Block NTFS Alternate Data Streams (`::$DATA` or `Payload.exe:stream`).
            if filename_trimmed.to_ascii_lowercase().contains("::$data") {
                return HygieneVerdict::Blocked {
                    reason: "invalid_file_path:ntfs_ads".to_string(),
                    offending_file: (*raw).to_string(),
                };
            }

            // Check both the full trimmed filename and (if a colon is present) the prefix before
            // the first `:` so NTFS ADS suffixes like `Payload.exe:hidden.mkv` cannot bypass
            // blocked-extension detection while legitimate Linux titles like `Dune: Part Two.mkv`
            // remain clean.
            let mut candidates = [Some(filename_trimmed), None];
            if let Some((before_colon, _)) = filename_trimmed.split_once(':') {
                let prefix_trimmed = before_colon.trim_end_matches(|c: char| {
                    c == '.' || c.is_whitespace() || c.is_control() || is_invisible_format_char(c)
                });
                if !prefix_trimmed.is_empty() {
                    candidates[1] = Some(prefix_trimmed);
                }
            }

            if !self.is_allowed(raw, filename_trimmed) {
                for cand in candidates.into_iter().flatten() {
                    if let Some(ext) = extract_filename_extension(cand)
                        && self
                            .blocked_exts_no_dot
                            .iter()
                            .any(|b| b.eq_ignore_ascii_case(ext))
                    {
                        return HygieneVerdict::Blocked {
                            reason: format!("blocked_file_extension:.{}", ext.to_ascii_lowercase()),
                            offending_file: (*raw).to_string(),
                        };
                    }
                }

                for pat in &self.blocked_filename_patterns {
                    if glob_match_ci(pat, filename_trimmed) {
                        return HygieneVerdict::Blocked {
                            reason: format!("blocked_filename_pattern:{pat}"),
                            offending_file: (*raw).to_string(),
                        };
                    }
                }
            }

            if let Some(ext) = extract_filename_extension(filename_trimmed)
                && is_archive_extension(ext)
            {
                archive_count += 1;
            }

            if is_video_file(Path::new(filename_trimmed)) && !is_in_extra_subdir(raw) {
                video_count += 1;
            }
        }

        if video_count == 0 && archive_count > 0 {
            return HygieneVerdict::PackedArchiveOnly;
        }

        if video_count == 0 && archive_count == 0 && self.block_no_video_torrents {
            return HygieneVerdict::Blocked {
                reason: "no_video_files".to_string(),
                offending_file: paths[0].to_string(),
            };
        }

        HygieneVerdict::Clean
    }
}

/// Inspect a list of relative or absolute file paths (from a torrent client's file-list API
/// or discovered on disk before import) against malware/blocked-extension and archive rules.
pub fn inspect_file_paths(paths: &[&str], policy: &HygienePolicy) -> HygieneVerdict {
    if paths.is_empty() {
        return HygieneVerdict::Clean;
    }
    CompiledHygienePolicy::compile(policy).inspect(paths)
}

fn is_bidi_override_char(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn is_invisible_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
    )
}

fn extract_filename_extension(filename: &str) -> Option<&str> {
    let dot_idx = filename.rfind('.')?;
    if dot_idx == 0 {
        return None;
    }
    let ext = &filename[dot_idx + 1..];
    (!ext.is_empty()).then_some(ext)
}

fn is_in_extra_subdir(raw: &str) -> bool {
    let mut parts = raw.split(['/', '\\']).filter(|s| !s.is_empty()).peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            // Skip final filename component.
            break;
        }
        if part.eq_ignore_ascii_case("sample")
            || part.eq_ignore_ascii_case("samples")
            || part.eq_ignore_ascii_case("extras")
            || part.eq_ignore_ascii_case("featurettes")
        {
            return true;
        }
    }
    false
}

pub fn is_archive_extension(ext: &str) -> bool {
    let clean = ext.trim().trim_start_matches('.');
    if clean.eq_ignore_ascii_case("rar")
        || clean.eq_ignore_ascii_case("zip")
        || clean.eq_ignore_ascii_case("7z")
        || clean.eq_ignore_ascii_case("tar")
        || clean.eq_ignore_ascii_case("001")
    {
        return true;
    }
    // Split RAR volumes: .r00 .. .r99 and .s00 .. .s99
    let b = clean.as_bytes();
    b.len() == 3
        && matches!(b[0], b'r' | b'R' | b's' | b'S')
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
}

fn normalize_glob_list(raw: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let clean = entry.trim().to_ascii_lowercase();
        if !clean.is_empty() && clean.len() <= 200 && !out.contains(&clean) {
            out.push(clean);
        }
    }
    out
}

/// Case-insensitive wildcard matcher supporting `*` (0+ chars) and `?` (1 char) in O(N*M)
/// worst-case time without backtracking explosion.
pub fn glob_match_ci(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let txt: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }
    pi == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_lnk_and_exe_malware() {
        let policy = HygienePolicy::default();
        let verdict = inspect_file_paths(&["Movie.2026.1080p.mkv.lnk"], &policy);
        assert_eq!(
            verdict,
            HygieneVerdict::Blocked {
                reason: "blocked_file_extension:.lnk".to_string(),
                offending_file: "Movie.2026.1080p.mkv.lnk".to_string(),
            }
        );

        let verdict2 = inspect_file_paths(&["Movie.2026/Movie.mkv", "Movie.2026/Codec.EXE"], &policy);
        assert_eq!(
            verdict2,
            HygieneVerdict::Blocked {
                reason: "blocked_file_extension:.exe".to_string(),
                offending_file: "Movie.2026/Codec.EXE".to_string(),
            }
        );

        // Trailing dot/space bypass attempts and new defaults (.url) are blocked cleanly.
        assert!(matches!(
            inspect_file_paths(&["Movie.2026/Codec.exe."], &policy),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "blocked_file_extension:.exe"
        ));
        assert!(matches!(
            inspect_file_paths(&["Movie.2026/Codec.exe "], &policy),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "blocked_file_extension:.exe"
        ));
        assert!(matches!(
            inspect_file_paths(&["Movie.2026/link.url"], &policy),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "blocked_file_extension:.url"
        ));
    }

    #[test]
    fn allows_scene_rar_archives_without_blocking() {
        let policy = HygienePolicy::default();
        let verdict = inspect_file_paths(
            &[
                "Show.S01E01/show.s01e01.rar",
                "Show.S01E01/show.s01e01.r00",
                "Show.S01E01/show.nfo",
            ],
            &policy,
        );
        assert_eq!(verdict, HygieneVerdict::PackedArchiveOnly);
    }

    #[test]
    fn scene_rar_with_root_sample_group_stays_packed_archive_only() {
        let policy = HygienePolicy::default();
        let verdict = inspect_file_paths(
            &[
                "Movie.2025.1080p.WEB-DL.SAMPLE-GROUP.mkv",
                "Movie.2025.1080p.WEB-DL-GROUP.rar",
                "Movie.2025.1080p.WEB-DL-GROUP.r00",
            ],
            &policy,
        );
        assert_eq!(verdict, HygieneVerdict::PackedArchiveOnly);

        // Legitimate titles ending with a year after "Sample" are still recognized as video.
        assert_eq!(
            inspect_file_paths(&["The Sample (2025).mkv"], &policy),
            HygieneVerdict::Clean
        );
    }

    #[test]
    fn blocks_no_video_torrents_when_enabled() {
        let policy = HygienePolicy::default();
        let verdict = inspect_file_paths(&["Readme.txt", "Poster.jpg"], &policy);
        assert_eq!(
            verdict,
            HygieneVerdict::Blocked {
                reason: "no_video_files".to_string(),
                offending_file: "Readme.txt".to_string(),
            }
        );
    }

    #[test]
    fn empty_file_list_stays_clean_for_unloaded_magnet() {
        let policy = HygienePolicy::default();
        assert_eq!(inspect_file_paths(&[], &policy), HygieneVerdict::Clean);
    }

    #[test]
    fn sample_subdir_videos_do_not_count_as_main_video() {
        let policy = HygienePolicy::default();
        let verdict = inspect_file_paths(&["Movie.2026/Sample/preview.mkv"], &policy);
        assert_eq!(
            verdict,
            HygieneVerdict::Blocked {
                reason: "no_video_files".to_string(),
                offending_file: "Movie.2026/Sample/preview.mkv".to_string(),
            }
        );
        // Backslash Windows paths from torrent clients must also match Sample subdirs on Linux.
        let win_verdict = inspect_file_paths(&[r"Movie.2026\Sample\preview.mkv"], &policy);
        assert_eq!(
            win_verdict,
            HygieneVerdict::Blocked {
                reason: "no_video_files".to_string(),
                offending_file: r"Movie.2026\Sample\preview.mkv".to_string(),
            }
        );
        assert!(is_archive_extension("RAR"));
        assert!(is_archive_extension(".R05"));
    }

    #[test]
    fn dotless_blocked_extension_is_normalized() {
        let policy = HygienePolicy {
            blocked_extensions: vec!["iso".to_string()],
            block_no_video_torrents: true,
            ..HygienePolicy::default()
        };
        let verdict = inspect_file_paths(&["Movie.2026/disc.ISO"], &policy);
        assert_eq!(
            verdict,
            HygieneVerdict::Blocked {
                reason: "blocked_file_extension:.iso".to_string(),
                offending_file: "Movie.2026/disc.ISO".to_string(),
            }
        );

        let cr_verdict = inspect_file_paths(
            &["Movie.2026/Movie.mkv", "Movie.2026/Payload.exe\r"],
            &HygienePolicy::default(),
        );
        assert_eq!(
            cr_verdict,
            HygieneVerdict::Blocked {
                reason: "blocked_file_extension:.exe".to_string(),
                offending_file: "Movie.2026/Payload.exe\r".to_string(),
            }
        );
    }

    #[test]
    fn blocks_iso_and_filename_patterns_by_default_and_honors_allowlist_safely() {
        let default_pol = HygienePolicy::default();

        // .iso is blocked by default as a dangerous disc image, not treated as an archive.
        assert!(!is_archive_extension("iso"));
        assert!(matches!(
            inspect_file_paths(&["Movie.2026/Movie.2026.iso"], &default_pol),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "blocked_file_extension:.iso"
        ));

        // Spam filename patterns are blocked case-insensitively.
        assert!(matches!(
            inspect_file_paths(
                &["Movie.2026/Movie.mkv", "Movie.2026/Install_Codec_Setup_Guide.txt"],
                &default_pol
            ),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "blocked_filename_pattern:*codec*setup*"
        ));

        // Allowlist exempts benign pack extras (e.g. *.sh, *.iso) without weakening structural blocks.
        let with_allow = HygienePolicy {
            allowed_patterns: vec!["*.sh".to_string(), "*.iso".to_string()],
            ..HygienePolicy::default()
        };
        assert_eq!(
            inspect_file_paths(&["Anime.2026/Episode01.mkv", "Anime.2026/install_fonts.sh"], &with_allow),
            HygieneVerdict::Clean
        );
        // Structural attacks (path traversal / BiDi / NUL / NTFS ADS) still block even if matching allowlist!
        assert!(matches!(
            inspect_file_paths(&["../evil.sh"], &with_allow),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "invalid_file_path:path_traversal"
        ));
        assert!(matches!(
            inspect_file_paths(&["Movie/bad\u{202E}.sh"], &with_allow),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "invalid_file_path:bidi_override"
        ));

        // Legacy JSON missing new fields deserializes cleanly with defaults.
        let legacy: HygienePolicy = serde_json::from_str(
            r#"{"blocked_extensions":[".exe"],"block_no_video_torrents":true}"#,
        )
        .unwrap();
        assert_eq!(
            legacy.blocked_filename_patterns,
            default_blocked_filename_patterns()
        );
        assert!(legacy.allowed_patterns.is_empty());
        assert!(!legacy.block_packed_archives);
        assert_eq!(legacy.packed_archive_wait_mins, DEFAULT_PACKED_ARCHIVE_WAIT_MINS);
    }

    #[test]
    fn blocks_nul_traversal_bidi_zero_width_ads_and_new_malware_extensions() {
        let policy = HygienePolicy::default();

        assert!(matches!(
            inspect_file_paths(&["Movie.2026/Payload.exe\0.mkv"], &policy),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "invalid_file_path:nul_byte"
        ));
        assert!(matches!(
            inspect_file_paths(&["../outside/Movie.mkv"], &policy),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "invalid_file_path:path_traversal"
        ));
        assert!(matches!(
            inspect_file_paths(&["Movie.2026/Payload\u{202E}vkm.exe"], &policy),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "invalid_file_path:bidi_override"
        ));
        assert!(matches!(
            inspect_file_paths(&["Movie.2026/Payload.exe\u{200B}"], &policy),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "blocked_file_extension:.exe"
        ));
        assert!(matches!(
            inspect_file_paths(&["Movie.2026/Payload.exe::$DATA"], &policy),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "invalid_file_path:ntfs_ads"
        ));
        assert!(matches!(
            inspect_file_paths(&["Movie.2026/Payload.exe:stream.mkv"], &policy),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "blocked_file_extension:.exe"
        ));
        assert!(matches!(
            inspect_file_paths(&["Movie.2026/Movie.mkv", "Movie.2026/run.sh"], &policy),
            HygieneVerdict::Blocked { ref reason, .. } if reason == "blocked_file_extension:.sh"
        ));
        // Legitimate Linux title with a colon and absolute path from local disk remain clean.
        assert_eq!(
            inspect_file_paths(&["/downloads/Dune: Part Two (2024)/Dune: Part Two.mkv"], &policy),
            HygieneVerdict::Clean
        );
    }
}

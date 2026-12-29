//! Remote path mapping translation and client tag normalization for download clients.
//!
//! Owns `RemotePathMappingRule`, `remote_path_mapping_matches_client`,
//! `apply_remote_path_mappings`, and `normalize_client_tags`. Does *not* perform filesystem
//! checks or client API calls (`downloads::mod`).
//! Invariant: selects the longest matching remote prefix, breaking ties in favor of explicit
//! host/URL rules over wildcard `"*"` rules, and supports Windows drive-letter normalization.

use serde::{Deserialize, Serialize};
use url::Url;
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RemotePathMappingRule {
    pub host: String,
    pub remote_path: String,
    pub local_path: String,
}

/// Returns `true` when a Remote Path Mapping `host` rule matches the given download client.
/// Supports wildcard `"*"`, hostname (case-insensitive), `host:port`, numeric/string `client_id`,
/// and full `client_base_url` matches.
pub fn remote_path_mapping_matches_client(
    mapping_host: &str,
    client_base_url: &str,
    client_id: &str,
) -> bool {
    let host_rule = mapping_host.trim().trim_end_matches('/');
    if host_rule.is_empty() {
        return false;
    }
    let clean_base = client_base_url.trim().trim_end_matches('/');
    if host_rule == "*" || host_rule == client_id || host_rule.eq_ignore_ascii_case(clean_base) {
        return true;
    }
    let Some(parsed_url) = Url::parse(client_base_url.trim()).ok() else {
        return false;
    };
    let Some(client_host) = parsed_url.host_str() else {
        return false;
    };
    if host_rule.eq_ignore_ascii_case(client_host) {
        return true;
    }
    parsed_url
        .port_or_known_default()
        .is_some_and(|p| host_rule.eq_ignore_ascii_case(&format!("{client_host}:{p}")))
}

/// Apply the most specific matching Remote Path Mapping for a client URL/host.
pub fn apply_remote_path_mappings(
    client_base_url: &str,
    client_id: &str,
    remote_path: &str,
    mappings: &[RemotePathMappingRule],
) -> String {
    let norm_remote = normalize_slashes(remote_path);
    let is_windows_remote = is_windows_drive_path(&norm_remote) || is_windows_unc_path(&norm_remote);

    let mut best: Option<(&RemotePathMappingRule, usize, bool)> = None;
    for m in mappings {
        if !remote_path_mapping_matches_client(&m.host, client_base_url, client_id) {
            continue;
        }

        let prefix = normalize_slashes(&m.remote_path);
        if prefix.is_empty() {
            continue;
        }
        let prefix_trimmed = if prefix.bytes().all(|b| b == b'/') {
            "/"
        } else {
            let trimmed = prefix.trim_end_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            trimmed
        };

        let is_ci_windows = is_windows_remote
            && (is_windows_drive_path(prefix_trimmed) || is_windows_unc_path(prefix_trimmed));
        let matches_prefix = if prefix_trimmed == "/" {
            norm_remote.starts_with('/')
        } else if is_ci_windows {
            norm_remote.eq_ignore_ascii_case(prefix_trimmed)
                || (norm_remote.len() > prefix_trimmed.len()
                    && norm_remote.is_char_boundary(prefix_trimmed.len())
                    && norm_remote[..prefix_trimmed.len()].eq_ignore_ascii_case(prefix_trimmed)
                    && norm_remote[prefix_trimmed.len()..].starts_with('/'))
        } else {
            norm_remote == prefix_trimmed
                || norm_remote
                    .strip_prefix(prefix_trimmed)
                    .is_some_and(|rest| rest.starts_with('/'))
        };

        if matches_prefix {
            let len = prefix_trimmed.len();
            let is_specific = m.host.trim() != "*";
            if best.is_none_or(|(_, best_len, best_specific)| {
                len > best_len || (len == best_len && is_specific && !best_specific)
            }) {
                best = Some((m, len, is_specific));
            }
        }
    }

    if let Some((mapping, prefix_len, _)) = best {
        let local_prefix = normalize_slashes(&mapping.local_path);
        let local_trimmed = local_prefix.trim_end_matches('/');
        let remainder = if prefix_len == 1 && normalize_slashes(&mapping.remote_path).bytes().all(|b| b == b'/') {
            norm_remote.as_str()
        } else {
            &norm_remote[prefix_len..]
        };
        if remainder.chars().any(char::is_control)
            || remainder.split('/').any(|seg| seg == "..")
        {
            tracing::warn!(
                remote_path = %remote_path,
                local_path = %mapping.local_path,
                "Refusing remote path mapping because relative remainder contains '..' or control characters"
            );
            return remote_path.to_string();
        }
        if local_trimmed.is_empty() && remainder.is_empty() {
            return "/".to_string();
        }
        return format!("{local_trimmed}{remainder}");
    }

    remote_path.to_string()
}

fn is_windows_drive_path(p: &str) -> bool {
    let bytes = p.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_windows_unc_path(p: &str) -> bool {
    p.starts_with("//") && p.len() > 2 && !p.starts_with("///")
}

/// Safely joins a download client's save directory and torrent name using the directory's
/// native separator (`\` for Windows paths, `/` otherwise). Returns `None` if `dir` is blank
/// or `name` is empty, `.`/`..`, or contains path separators or NUL bytes.
pub(crate) fn join_safe_output_path(dir: &str, name: &str) -> Option<String> {
    let clean_dir = dir.trim();
    if clean_dir.is_empty() {
        return None;
    }
    let leaf = name.trim();
    if leaf.is_empty()
        || leaf == "."
        || leaf == ".."
        || leaf.contains('/')
        || leaf.contains('\\')
        || leaf.contains('\0')
    {
        return None;
    }
    let sep = if clean_dir.contains('\\') && !clean_dir.contains('/') {
        '\\'
    } else {
        '/'
    };
    let trimmed_dir = clean_dir.trim_end_matches(['/', '\\']);
    if trimmed_dir.is_empty() {
        Some(format!("{sep}{leaf}"))
    } else {
        Some(format!("{trimmed_dir}{sep}{leaf}"))
    }
}

fn normalize_slashes(p: &str) -> String {
    p.trim().replace('\\', "/")
}

/// Trim, strip commas/control characters, drop empty entries, and deduplicate download client
/// tags case-insensitively.
pub fn normalize_client_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in tags {
        let cleaned: String = raw
            .trim()
            .chars()
            .filter(|c| !c.is_control() && *c != ',')
            .collect();
        let trimmed = cleaned.trim();
        if !trimmed.is_empty()
            && !out
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            out.push(trimmed.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_wildcard_host_is_treated_as_less_specific_than_exact_host() {
        let rules = vec![
            RemotePathMappingRule {
                host: " * ".to_string(),
                remote_path: "/data".to_string(),
                local_path: "/mnt/wildcard".to_string(),
            },
            RemotePathMappingRule {
                host: "http://qbit:8080".to_string(),
                remote_path: "/data".to_string(),
                local_path: "/mnt/exact".to_string(),
            },
        ];
        assert_eq!(
            apply_remote_path_mappings("http://qbit:8080", "1", "/data/movie.mkv", &rules),
            "/mnt/exact/movie.mkv"
        );
    }

    #[test]
    fn applies_specific_and_wildcard_mappings_and_guards_traversal_and_triple_slash() {
        let mappings = vec![
            RemotePathMappingRule {
                host: "*".to_string(),
                remote_path: "/downloads".to_string(),
                local_path: "/mnt/dl".to_string(),
            },
            RemotePathMappingRule {
                host: "qbit.local".to_string(),
                remote_path: "/downloads".to_string(),
                local_path: "/mnt/qbit".to_string(),
            },
            RemotePathMappingRule {
                host: "win.local:443".to_string(),
                remote_path: "\\\\NAS\\Downloads".to_string(),
                local_path: "/mnt/nas".to_string(),
            },
        ];

        assert_eq!(
            apply_remote_path_mappings(
                "http://qbit.local:8080",
                "1",
                "/downloads/Movie/file.mkv",
                &mappings
            ),
            "/mnt/qbit/Movie/file.mkv"
        );
        // Path traversal must refuse mapping and return original path unchanged.
        assert_eq!(
            apply_remote_path_mappings(
                "http://qbit.local:8080",
                "1",
                "/downloads/../../etc/passwd",
                &mappings
            ),
            "/downloads/../../etc/passwd"
        );
        // Windows UNC case-insensitive match + default HTTPS port `:443`.
        assert_eq!(
            apply_remote_path_mappings(
                "https://win.local",
                "2",
                "\\\\nas\\downloads\\Film\\movie.mkv",
                &mappings
            ),
            "/mnt/nas/Film/movie.mkv"
        );
        // Triple-slash remote path collapses to `/` and still matches prefix cleanly.
        assert!(remote_path_mapping_matches_client(
            "qbit.local:80/",
            "http://qbit.local",
            "1"
        ));
    }

    #[test]
    fn normalize_client_tags_strips_commas_and_controls() {
        let tags = vec!["a,b".to_string(), " TV \n".to_string(), "tv".to_string()];
        assert_eq!(normalize_client_tags(&tags), vec!["ab", "TV"]);
    }
}

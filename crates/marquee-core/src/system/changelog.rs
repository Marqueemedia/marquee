//! Embedded structured changelog (`changelog.json`) for Marquee v2.
//!
//! Owns compile-time embedding and parsing of release entries (`new`, `improved`, `fixed`) served
//! by `GET /api/v1/system/changelog` and used by the frontend "What's New" modal. Does *not*
//! fetch remote GitHub changelogs (`marquee-integrations::update_check`).
//! Invariants: top entry version must match `CARGO_PKG_VERSION` and `ui/package.json` (enforced by unit tests).

use serde::{Deserialize, Serialize};

const RAW_CHANGELOG_JSON: &str = include_str!("../../../../changelog.json");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChangelogEntry {
    pub version: String,
    pub date: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub new: Vec<String>,
    #[serde(default)]
    pub improved: Vec<String>,
    #[serde(default)]
    pub fixed: Vec<String>,
}

impl From<marquee_integrations::RemoteChangelogEntry> for ChangelogEntry {
    fn from(r: marquee_integrations::RemoteChangelogEntry) -> Self {
        Self {
            version: r.version,
            date: r.date,
            title: r.title,
            new: r.new,
            improved: r.improved,
            fixed: r.fixed,
        }
    }
}

/// Returns all embedded release entries from `changelog.json` (newest first).
pub fn embedded_changelog() -> Vec<ChangelogEntry> {
    serde_json::from_str(RAW_CHANGELOG_JSON).unwrap_or_default()
}

/// Validates strict SemVer 2.0 syntax (`MAJOR.MINOR.PATCH[-prerelease][+build]`).
#[cfg(test)]
fn is_valid_semver(version: &str) -> bool {
    let (core_and_pre, build) = match version.split_once('+') {
        Some((left, right)) => (left, Some(right)),
        None => (version, None),
    };
    if let Some(b) = build
        && (b.is_empty()
            || !b.split('.').all(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }))
    {
        return false;
    }

    let (core, pre) = match core_and_pre.split_once('-') {
        Some((left, right)) => (left, Some(right)),
        None => (core_and_pre, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    for part in parts {
        if part.is_empty()
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|c| c.is_ascii_digit())
        {
            return false;
        }
    }
    if let Some(p) = pre
        && (p.is_empty()
            || !p.split('.').all(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }))
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn embedded_changelog_is_valid_and_matches_workspace_and_ui_versions() {
        let entries: Vec<ChangelogEntry> =
            serde_json::from_str(RAW_CHANGELOG_JSON).expect("changelog.json must be valid JSON");
        assert!(
            !entries.is_empty(),
            "changelog.json must contain at least one release entry"
        );

        let mut seen = HashSet::new();
        for entry in &entries {
            assert!(
                is_valid_semver(&entry.version),
                "changelog entry '{}' is not valid SemVer 2.0",
                entry.version
            );
            assert!(
                seen.insert(entry.version.clone()),
                "duplicate changelog version '{}'",
                entry.version
            );
            assert!(
                !entry.date.trim().is_empty(),
                "changelog entry '{}' must include a date",
                entry.version
            );
            assert!(
                !entry.new.is_empty() || !entry.improved.is_empty() || !entry.fixed.is_empty(),
                "changelog entry '{}' must have at least one new/improved/fixed bullet",
                entry.version
            );
        }

        let pkg_version = env!("CARGO_PKG_VERSION");
        assert_eq!(
            entries[0].version, pkg_version,
            "top changelog.json version must match Cargo.toml workspace version ({pkg_version})"
        );

        let ui_pkg: serde_json::Value =
            serde_json::from_str(include_str!("../../../../ui/package.json"))
                .expect("ui/package.json must be valid JSON");
        assert_eq!(
            ui_pkg["version"].as_str(),
            Some(pkg_version),
            "ui/package.json version must match Cargo.toml workspace version ({pkg_version})"
        );
    }
}

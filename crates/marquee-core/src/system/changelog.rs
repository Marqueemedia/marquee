//! Embedded structured changelog (`changelog.json`) and strict SemVer 2.0 parsing/ordering.
//!
//! Owns compile-time embedding (cached via `LazyLock`) of release entries served by
//! `GET /api/v1/system/changelog`, plus [`SemVer`] comparison reused by `system::updates`.
//! Does *not* fetch remote GitHub changelogs (`marquee-integrations::update_check`).
//! Invariants: top entry version must match `CARGO_PKG_VERSION` and `ui/package.json`.

use std::cmp::Ordering;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

const RAW_CHANGELOG_JSON: &str = include_str!("../../../../changelog.json");

static EMBEDDED_CHANGELOG: LazyLock<Vec<ChangelogEntry>> =
    LazyLock::new(|| serde_json::from_str(RAW_CHANGELOG_JSON).unwrap_or_default());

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
    EMBEDDED_CHANGELOG.clone()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreId {
    Numeric(u64),
    AlphaNum(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNum(_)) => Ordering::Less,
            (Self::AlphaNum(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNum(a), Self::AlphaNum(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Strict SemVer 2.0 version (`MAJOR.MINOR.PATCH[-prerelease][+build]`) ignoring `+build` in ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<PreId>,
}

impl SemVer {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let version = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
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
            return None;
        }

        let (core, pre_str) = match core_and_pre.split_once('-') {
            Some((left, right)) => (left, Some(right)),
            None => (core_and_pre, None),
        };
        let mut parts = core.split('.');
        let parse_core = |s: &str| -> Option<u64> {
            if s.is_empty()
                || (s.len() > 1 && s.starts_with('0'))
                || !s.bytes().all(|c| c.is_ascii_digit())
            {
                return None;
            }
            s.parse::<u64>().ok()
        };
        let major = parse_core(parts.next()?)?;
        let minor = parse_core(parts.next()?)?;
        let patch = parse_core(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }

        let mut pre = Vec::new();
        if let Some(p) = pre_str {
            if p.is_empty() {
                return None;
            }
            for id in p.split('.') {
                if id.is_empty()
                    || !id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                {
                    return None;
                }
                if id.bytes().all(|c| c.is_ascii_digit()) {
                    // SemVer 2.0 §9 forbids leading zeros on numeric prerelease identifiers.
                    if id.len() > 1 && id.starts_with('0') {
                        return None;
                    }
                    pre.push(PreId::Numeric(id.parse::<u64>().ok()?));
                } else {
                    pre.push(PreId::AlphaNum(id.to_string()));
                }
            }
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn semver_ordering_and_leading_zero_prerelease_validation() {
        assert!(SemVer::parse("2.0.0-rc.01").is_none());
        assert!(SemVer::parse("2.0.0-01").is_none());
        assert!(SemVer::parse("2.0.0-0a").is_some());
        assert!(SemVer::parse("2.0.0-rc.15").unwrap() > SemVer::parse("2.0.0-rc.14").unwrap());
        assert!(SemVer::parse("2.0.0").unwrap() > SemVer::parse("2.0.0-rc.15").unwrap());
        assert_eq!(
            SemVer::parse("2.0.0+build.1").unwrap(),
            SemVer::parse("2.0.0+build.2").unwrap()
        );
    }

    #[test]
    fn embedded_changelog_is_valid_and_matches_workspace_and_ui_versions() {
        let entries: Vec<ChangelogEntry> =
            serde_json::from_str(RAW_CHANGELOG_JSON).expect("changelog.json must be valid JSON");
        assert!(!entries.is_empty());

        let mut seen = HashSet::new();
        for entry in &entries {
            assert!(
                SemVer::parse(&entry.version).is_some(),
                "changelog entry '{}' is not valid SemVer 2.0",
                entry.version
            );
            assert!(seen.insert(entry.version.clone()));
            assert!(!entry.date.trim().is_empty());
            assert!(!entry.new.is_empty() || !entry.improved.is_empty() || !entry.fixed.is_empty());
        }

        let pkg_version = env!("CARGO_PKG_VERSION");
        assert_eq!(entries[0].version, pkg_version);

        let ui_pkg: serde_json::Value =
            serde_json::from_str(include_str!("../../../../ui/package.json")).unwrap();
        assert_eq!(ui_pkg["version"].as_str(), Some(pkg_version));
    }
}

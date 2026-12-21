//! Pure finite-state machine for tracked downloads (`DownloadState` + `DownloadEvent`).
//!
//! Owns legal state transitions (`DownloadState::transition`), active-claim lock predicates
//! (`holds_active_claim`), terminal state checks, and snake_case string parsing. Does *not*
//! own download-client polling, DB updates, or CDH orchestration (`marquee-core::acquisition`).
//! Invariant: invalid transitions fail deterministically with `InvalidTransitionError`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::{InvalidTransitionError, ParseEnumError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    Submitting,
    Queued,
    Downloading,
    Relocating,
    Importing,
    ImportedSeeding,
    Imported,
    NeedsManualImport,
    Failed,
    Removed,
}

impl DownloadState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Submitting => "submitting",
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Relocating => "relocating",
            Self::Importing => "importing",
            Self::ImportedSeeding => "imported_seeding",
            Self::Imported => "imported",
            Self::NeedsManualImport => "needs_manual_import",
            Self::Failed => "failed",
            Self::Removed => "removed",
        }
    }

    /// Whether an active grab claim in `active_download_claims` must remain locked.
    pub const fn holds_active_claim(self) -> bool {
        matches!(
            self,
            Self::Submitting
                | Self::Queued
                | Self::Downloading
                | Self::Relocating
                | Self::Importing
                | Self::NeedsManualImport
        )
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Imported | Self::Failed | Self::Removed)
    }

    /// Pure state transition function for tracked downloads.
    pub fn transition(self, event: DownloadEvent) -> Result<Self, InvalidTransitionError> {
        use DownloadEvent as E;
        use DownloadState as S;

        let next = match (self, event) {
            (S::Submitting, E::Submitted) => S::Queued,
            (S::Submitting, E::SubmitFailed) => S::Failed,

            (S::Queued, E::DownloadStarted) => S::Downloading,
            (S::Queued | S::Downloading, E::RelocationStarted) => S::Relocating,
            (S::Queued | S::Downloading | S::Relocating, E::ImportStarted) => S::Importing,

            (S::Importing, E::ImportSucceededSeeding) => S::ImportedSeeding,
            (S::Importing, E::ImportSucceededFinal) => S::Imported,
            (
                S::Queued | S::Downloading | S::Relocating | S::Importing,
                E::ImportNeedsManual,
            ) => S::NeedsManualImport,

            (S::NeedsManualImport, E::ManualImportStarted) => S::Importing,
            (S::ImportedSeeding, E::SeedingCompleted) => S::Imported,
            (S::ImportedSeeding, E::SeedingFailed) => S::Imported,
            (S::ImportedSeeding, E::RemovedFromClient) => S::Imported,

            (
                S::Queued | S::Downloading | S::Relocating | S::Importing | S::NeedsManualImport,
                E::DownloadFailed,
            ) => S::Failed,

            (state, E::RemovedFromClient) if !state.is_terminal() => S::Removed,

            _ => {
                return Err(InvalidTransitionError {
                    from: self.as_str(),
                    event: event.as_str(),
                });
            }
        };

        Ok(next)
    }
}

impl fmt::Display for DownloadState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DownloadState {
    type Err = ParseEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("submitting") {
            Ok(Self::Submitting)
        } else if trimmed.eq_ignore_ascii_case("queued") {
            Ok(Self::Queued)
        } else if trimmed.eq_ignore_ascii_case("downloading") {
            Ok(Self::Downloading)
        } else if trimmed.eq_ignore_ascii_case("relocating") {
            Ok(Self::Relocating)
        } else if trimmed.eq_ignore_ascii_case("importing") {
            Ok(Self::Importing)
        } else if trimmed.eq_ignore_ascii_case("imported_seeding") {
            Ok(Self::ImportedSeeding)
        } else if trimmed.eq_ignore_ascii_case("imported") {
            Ok(Self::Imported)
        } else if trimmed.eq_ignore_ascii_case("needs_manual_import") {
            Ok(Self::NeedsManualImport)
        } else if trimmed.eq_ignore_ascii_case("failed") {
            Ok(Self::Failed)
        } else if trimmed.eq_ignore_ascii_case("removed") {
            Ok(Self::Removed)
        } else {
            Err(ParseEnumError::new("download_state", s))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DownloadEvent {
    Submitted,
    SubmitFailed,
    DownloadStarted,
    RelocationStarted,
    ImportStarted,
    ImportSucceededSeeding,
    ImportSucceededFinal,
    ImportNeedsManual,
    ManualImportStarted,
    SeedingCompleted,
    SeedingFailed,
    DownloadFailed,
    RemovedFromClient,
}

impl DownloadEvent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Submitted => "submitted",
            Self::SubmitFailed => "submit_failed",
            Self::DownloadStarted => "download_started",
            Self::RelocationStarted => "relocation_started",
            Self::ImportStarted => "import_started",
            Self::ImportSucceededSeeding => "import_succeeded_seeding",
            Self::ImportSucceededFinal => "import_succeeded_final",
            Self::ImportNeedsManual => "import_needs_manual",
            Self::ManualImportStarted => "manual_import_started",
            Self::SeedingCompleted => "seeding_completed",
            Self::SeedingFailed => "seeding_failed",
            Self::DownloadFailed => "download_failed",
            Self::RemovedFromClient => "removed_from_client",
        }
    }
}

impl fmt::Display for DownloadEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn torrent_happy_path_releases_claim_on_imported_seeding() {
        let s = DownloadState::Submitting;
        assert!(s.holds_active_claim());

        let s = s.transition(DownloadEvent::Submitted).unwrap();
        assert_eq!(s, DownloadState::Queued);
        assert!(s.holds_active_claim());

        let s = s.transition(DownloadEvent::DownloadStarted).unwrap();
        let s = s.transition(DownloadEvent::RelocationStarted).unwrap();
        let s = s.transition(DownloadEvent::ImportStarted).unwrap();
        let s = s.transition(DownloadEvent::ImportSucceededSeeding).unwrap();
        assert_eq!(s, DownloadState::ImportedSeeding);
        assert!(!s.holds_active_claim());
        assert!(!s.is_terminal());

        let s = s.transition(DownloadEvent::SeedingCompleted).unwrap();
        assert_eq!(s, DownloadState::Imported);
        assert!(s.is_terminal());
    }

    #[test]
    fn manual_import_recovery_and_invalid_transitions() {
        let s = DownloadState::Queued
            .transition(DownloadEvent::ImportStarted)
            .unwrap()
            .transition(DownloadEvent::ImportNeedsManual)
            .unwrap();
        assert_eq!(s, DownloadState::NeedsManualImport);
        assert!(s.holds_active_claim());

        let s = s
            .transition(DownloadEvent::ManualImportStarted)
            .unwrap()
            .transition(DownloadEvent::ImportSucceededFinal)
            .unwrap();
        assert_eq!(s, DownloadState::Imported);
        assert!(s.is_terminal());

        // Terminal states cannot transition further.
        assert!(s.transition(DownloadEvent::DownloadStarted).is_err());
        assert!(s.transition(DownloadEvent::RemovedFromClient).is_err());

        // Submitting cannot jump directly to Downloading.
        assert!(
            DownloadState::Submitting
                .transition(DownloadEvent::DownloadStarted)
                .is_err()
        );

        // Removing a seeded torrent after import finalizes it as Imported, never Removed.
        assert_eq!(
            DownloadState::ImportedSeeding
                .transition(DownloadEvent::RemovedFromClient)
                .unwrap(),
            DownloadState::Imported
        );
        assert_eq!(
            DownloadState::ImportedSeeding
                .transition(DownloadEvent::SeedingFailed)
                .unwrap(),
            DownloadState::Imported
        );
        // Import retries exhausted from pre-import states escalate cleanly to NeedsManualImport.
        for pre in [
            DownloadState::Queued,
            DownloadState::Downloading,
            DownloadState::Relocating,
            DownloadState::Importing,
        ] {
            assert_eq!(
                pre.transition(DownloadEvent::ImportNeedsManual).unwrap(),
                DownloadState::NeedsManualImport
            );
        }
        // Submitting failure & removal
        assert_eq!(
            DownloadState::Submitting
                .transition(DownloadEvent::SubmitFailed)
                .unwrap(),
            DownloadState::Failed
        );
        assert_eq!(
            DownloadState::Submitting
                .transition(DownloadEvent::RemovedFromClient)
                .unwrap(),
            DownloadState::Removed
        );
        assert_eq!(
            DownloadState::NeedsManualImport
                .transition(DownloadEvent::DownloadFailed)
                .unwrap(),
            DownloadState::Failed
        );
        assert!(DownloadState::from_str("  IMPORTED_SEEDING ").unwrap() == DownloadState::ImportedSeeding);
        assert!(DownloadState::from_str("bogus").is_err());
    }
}

//! Arr v3 `/series` and `/series/editor` compatibility handlers.
//!
//! Owns submodule wiring and re-exports across `crud`, `add`, and `editor`. Does *not* own movie
//! endpoints (`media/movies.rs`) or episode monitoring (`media/episodes.rs`).
//! Invariant: enforces `ArrScope` episodic-library isolation, pre-body RBAC, and `MAX_EDITOR_IDS` (200).

mod add;
mod crud;
mod editor;

pub use add::add_series;
pub use crud::{delete_series, get_series, list_series, update_series_by_path, update_series_from_body};
pub use editor::{bulk_delete_series, bulk_edit_series};

pub(super) const MAX_EDITOR_IDS: usize = 200;
pub(super) const METADATA_SYNC_TIMEOUT_SECS: u64 = 10;

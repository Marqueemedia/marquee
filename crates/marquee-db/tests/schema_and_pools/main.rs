//! Integration test suite for `marquee-db` schema parity, pools, migrations, and rollups.
//!
//! Preserves the single `schema_and_pools` integration test binary while splitting
//! responsibilities into `common`, `parity`, `rollups`, and `migrations`.

mod common;
mod migrations;
mod parity;
mod rollups;

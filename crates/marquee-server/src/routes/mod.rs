//! Module registry for all `/api/v1/*` HTTP route groups.
//!
//! Organizes thin Axum handlers and `utoipa` DTOs by domain; each submodule delegates business
//! logic and transactions to `marquee-core` services and enforces explicit RBAC/session policies.

pub mod account_lists;
pub mod acquisition;
pub mod activity;
pub mod activity_monitors;
pub mod analytics;
pub mod auth;
pub mod dashboard;
pub mod events;
pub mod iam;
pub mod import_lists;
pub mod integrations;
pub mod jobs;
pub mod libraries;
pub mod media;
pub mod media_management;
pub mod mobile;
pub mod quality;
pub mod requests;
pub mod retention;
pub mod routing;
pub mod security;
pub mod settings;
pub mod subtitles;
pub mod system;
pub mod tags;

//! Shared core error taxonomy (`CoreError`) and cross-engine SQL constraint helpers.
//!
//! Owns typed application error variants (`Validation`, `Unauthorized`, `Forbidden`, `NotFound`,
//! `Conflict`, `External`, `Internal`) and dual SQLite/PostgreSQL violation classifiers
//! (`is_unique_violation`, `is_foreign_key_violation`). Does *not* own HTTP status mapping
//! (`marquee-server`) or domain-only errors (`marquee_domain::DomainError`).
//! Invariants: internal database/anyhow errors stay opaque in `Display` to avoid leaking internals.

use marquee_domain::{DomainError, ParseEnumError};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("{message}")]
    Validation {
        message: String,
        field: Option<String>,
    },

    #[error("{0}")]
    BadRequest(String),

    #[error("{0}")]
    Unauthorized(String),

    #[error("{0}")]
    Forbidden(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Conflict(String),

    #[error("{0}")]
    TooManyRequests(String),

    #[error("{0}")]
    External(String),

    #[error("internal error")]
    Internal(#[from] anyhow::Error),
}

impl CoreError {
    pub fn validation(message: impl Into<String>, field: Option<impl Into<String>>) -> Self {
        Self::Validation {
            message: message.into(),
            field: field.map(Into::into),
        }
    }
}

impl From<sea_orm::DbErr> for CoreError {
    fn from(err: sea_orm::DbErr) -> Self {
        Self::Internal(err.into())
    }
}

impl From<DomainError> for CoreError {
    fn from(err: DomainError) -> Self {
        Self::BadRequest(err.to_string())
    }
}

impl From<ParseEnumError> for CoreError {
    fn from(err: ParseEnumError) -> Self {
        Self::BadRequest(err.to_string())
    }
}

/// Returns `true` when a `sea_orm::DbErr` represents a SQLite or PostgreSQL unique/PK violation.
pub fn is_unique_violation(err: &sea_orm::DbErr) -> bool {
    if let Some(sql_err) = err.sql_err()
        && matches!(sql_err, sea_orm::SqlErr::UniqueConstraintViolation(_))
    {
        return true;
    }
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("unique constraint failed")
        || lower.contains("primary key constraint failed")
        || lower.contains("duplicate key value violates unique constraint")
        || lower.contains("(code: 2067)")
        || lower.contains("(code: 1555)")
        || lower.contains("sqlstate(23505)")
        || lower.contains("code: \"23505\"")
}

/// Returns `true` when a `sea_orm::DbErr` represents a SQLite or PostgreSQL foreign-key violation.
pub fn is_foreign_key_violation(err: &sea_orm::DbErr) -> bool {
    if let Some(sql_err) = err.sql_err()
        && matches!(sql_err, sea_orm::SqlErr::ForeignKeyConstraintViolation(_))
    {
        return true;
    }
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("foreign key constraint failed")
        || lower.contains("violates foreign key constraint")
        || lower.contains("(code: 787)")
        || lower.contains("sqlstate(23503)")
        || lower.contains("code: \"23503\"")
}

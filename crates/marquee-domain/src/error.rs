//! Pure domain error types for enum parsing, state transitions, and invariant validation.
//!
//! Owns `ParseEnumError`, `InvalidTransitionError`, and `DomainError`. Does *not* own HTTP
//! status mapping (`marquee-server` / `marquee-arr-v3`) or service/database error wrappers
//! (`marquee-core::CoreError`).
//! Invariant: side-effect-free `thiserror` types with zero external I/O dependencies.

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid {kind} value '{value}'")]
pub struct ParseEnumError {
    pub kind: &'static str,
    pub value: String,
}

impl ParseEnumError {
    pub fn new(kind: &'static str, value: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid download state transition from '{from}' on event '{event}'")]
pub struct InvalidTransitionError {
    pub from: &'static str,
    pub event: &'static str,
}

#[derive(Debug, Error)]
pub enum DomainError {
    #[error(transparent)]
    ParseEnum(#[from] ParseEnumError),

    #[error(transparent)]
    InvalidTransition(#[from] InvalidTransitionError),

    #[error("{0}")]
    Validation(String),
}

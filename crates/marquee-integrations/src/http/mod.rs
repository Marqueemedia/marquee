//! Hardened `rustls` outbound HTTP subsystem: client factory, bounded readers, SSRF, and redaction.
//!
//! Owns submodule wiring and re-exports for `http::{body, client, redact, ssrf}`.
//! Does *not* own retry, rate-limiting, or circuit-breaker state (`resilience.rs`).
//! Invariants: instance-owned caches (zero globals), strict `rustls` TLS only, and bounded I/O.

mod body;
mod client;
mod redact;
mod ssrf;

pub use self::body::*;
pub use self::client::*;
pub use self::redact::*;
pub use self::ssrf::*;

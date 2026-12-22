//! Notification channel management, secret encryption, and outbox delivery fan-out.
//!
//! Owns CRUD over `notification_channels`, per-row AEAD encryption of channel secrets and
//! credential-bearing URLs, input/origin validation, and bounded-concurrency outbox delivery.
//! Does *not* own provider-specific HTTP payload formatting or transport adapters
//! (`marquee-integrations::notifications`).
//! Invariants: all outbound HTTP deliveries run outside DB write transactions; delivery statuses
//! are persisted in a single batched `write_tx`; changing channel type, URL origin, or enabling
//! `allow_insecure_tls` requires re-entering or clearing stored credentials.

mod email_outbox;
mod outbox;
mod service;
mod types;
mod validation;

pub use email_outbox::EmailOutboxHandler;
pub use outbox::NotificationOutboxHandler;
pub use service::NotificationService;
pub use types::{
    NotificationChannelView, NotificationDispatchOutcome, SaveNotificationChannelInput,
};

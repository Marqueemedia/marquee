//! Notification channel management, secret encryption, and outbox delivery fan-out.
//!
//! Owns CRUD over `notification_channels`, per-row AEAD encryption of channel secrets and
//! credential-bearing URLs, input/origin validation, `NotificationOutboxHandler` (`outbox.rs`),
//! and per-requester `EmailOutboxHandler` (`email_outbox.rs`).
//! Does *not* own provider-specific HTTP payload formatting or transport adapters
//! (`marquee-integrations::notifications`).
//! Invariants: all outbound HTTP/SMTP deliveries run outside DB write transactions; delivery statuses
//! are persisted in a single batched `write_tx`; changing channel type, URL origin, or enabling
//! `allow_insecure_tls` requires re-entering or clearing stored credentials.

mod crypto;
mod dispatch;
mod email_outbox;
mod outbox;
mod service;
mod testing;
mod types;
mod validation;

pub(crate) use crypto::{
    NOTIFICATION_SECRET_AAD, decrypt_notification_public_config_for_id,
    encrypt_notification_secrets_for_id, serialize_notification_public_config_for_id,
};
pub use email_outbox::EmailOutboxHandler;
pub use outbox::NotificationOutboxHandler;
pub use service::NotificationService;
pub use types::{
    NotificationChannelView, NotificationDispatchOutcome, SaveNotificationChannelInput,
};

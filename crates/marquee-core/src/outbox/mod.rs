//! Transactional outbox dispatcher, topic constants, lease management, and dead-letter replay.
//!
//! Owns reliable post-commit delivery of external side effects (`media_server.refresh_path`,
//! `notification.dispatch`, `cross_seed.webhook`, `email.send`, `invite.send_email`,
//! `mobile.push_send`) via
//! `outbox_events`, delegating contracts to `outbox::types`, coalescing/advisory-locked enqueue
//! to `outbox::enqueue`, RBAC-scoped/masked dead-letter ops to `outbox::dead_letter`, and
//! concurrent lane dispatch/recovery to `outbox::dispatcher`.
//! Does *not* own the domain logic of individual consumers.

mod dead_letter;
mod dispatcher;
mod enqueue;
#[cfg(test)]
mod tests;
mod types;

use marquee_db::DbPools;

pub use self::types::{
    DeadOutboxEventView, LoggingOutboxHandler, OutboxBatchSummary, OutboxDispatchError,
    OutboxEventInput, OutboxHandler, RoutingOutboxHandler,
};

pub const OUTBOX_TOPIC_MEDIA_SERVER_REFRESH: &str = "media_server.refresh_path";
pub const OUTBOX_TOPIC_NOTIFICATION_DISPATCH: &str = "notification.dispatch";
pub const OUTBOX_TOPIC_CROSS_SEED_WEBHOOK: &str = "cross_seed.webhook";
pub const OUTBOX_TOPIC_EMAIL_SEND: &str = "email.send";
pub const OUTBOX_TOPIC_INVITE_EMAIL: &str = "invite.send_email";
pub const OUTBOX_TOPIC_MOBILE_PUSH: &str = "mobile.push_send";

pub const MAX_OUTBOX_ATTEMPTS: i32 = 8;
pub const MEDIA_SERVER_REFRESH_DEBOUNCE_SECS: i64 = 15;
pub(super) const OUTBOX_LEASE_SECS: i64 = 120;
pub(super) const OUTBOX_LEASE_RENEW_SECS: u64 = 40;
pub(super) const OUTBOX_BATCH_SIZE: u64 = 50;
pub(super) const OUTBOX_CONCURRENCY: usize = 4;
pub(super) const OUTBOX_RECOVERY_BATCH_SIZE: u64 = 500;
pub(super) const MAX_OUTBOX_BACKOFF_SECS: i64 = 1800;
pub(super) const MAX_OUTBOX_DEDUP_KEY_BYTES: usize = 255;

pub(super) const USER_PII_TOPICS: &[&str] = &[
    OUTBOX_TOPIC_INVITE_EMAIL,
    OUTBOX_TOPIC_EMAIL_SEND,
    OUTBOX_TOPIC_MOBILE_PUSH,
];

/// Topics that contain user email/invite/push PII and require `system.users` in addition to
/// `system.settings` for dead-letter inspection, replay, or dismissal.
pub(super) fn is_user_pii_topic(topic: &str) -> bool {
    USER_PII_TOPICS.contains(&topic)
}

#[derive(Clone)]
pub struct OutboxDispatcher {
    pub(super) db: DbPools,
}

impl OutboxDispatcher {
    pub fn new(db: DbPools) -> Self {
        Self { db }
    }
}

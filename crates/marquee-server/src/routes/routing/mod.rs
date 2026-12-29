//! Multi-library routing settings, rules, evaluation, and reconciliation HTTP routes (`/routing/*`).
//!
//! Owns shared constants, serde helpers, router assembly, and re-exports from `rules` and
//! `reconcile`. Does *not* own rule matching (`marquee-domain::routing`) or moves (`marquee-core`).
//! Invariants: `GET /routing/{settings,rules}` accept `library.manage` or `system.settings`;
//! rule/settings writes require `system.settings`; reconcile requires `library.manage` (plus
//! `library.delete` on `ReplaceExisting`).

mod reconcile;
mod rules;

pub use reconcile::{
    EvaluateRoutingBody, EvaluateRoutingResponse, MoveCollisionActionBody, ReconcileApplyBody,
    ReconcileApplyItemBody, ReconcileItemPreviewResponse, ReconcilePreviewQuery,
    RoutingSuggestionResponse,
};
pub use rules::{
    CreateRoutingRuleBody, ReorderRoutingRulesBody, RoutingRuleResponse, UpdateRoutingRuleBody,
    UpdateVersionsSettingsBody, VersionsSettingsResponse,
};

use std::sync::Arc;

use serde::{Deserialize, Deserializer};
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::error::ApiError;
use crate::middleware::ServerState;

pub(super) const MAX_ROUTING_VEC: usize = 200;
pub(super) const MAX_ELEMENT_CHARS: usize = 64;
pub(super) const MAX_EVAL_FIELD_CHARS: usize = 256;
pub(super) const MAX_DEST_FOLDER_CHARS: usize = 512;
pub(super) const MAX_REORDER_RULES: usize = 500;
pub(super) const MAX_TAG_IDS: usize = 128;

pub(super) fn deserialize_double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

pub(super) fn default_true() -> bool {
    true
}

pub(super) fn validate_opt_bounded_text(
    field: &str,
    raw: Option<&str>,
    max_chars: usize,
) -> Result<(), ApiError> {
    if let Some(s) = raw
        && (s.chars().any(char::is_control) || s.chars().count() > max_chars)
    {
        return Err(ApiError::validation(
            field,
            format!("{field} must be at most {max_chars} characters and contain no control characters"),
        ));
    }
    Ok(())
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(
            rules::get_routing_settings,
            rules::update_routing_settings
        ))
        .routes(routes!(
            rules::list_routing_rules,
            rules::create_routing_rule
        ))
        .routes(routes!(rules::reorder_routing_rules))
        .routes(routes!(
            rules::update_routing_rule,
            rules::delete_routing_rule
        ))
        .routes(routes!(reconcile::evaluate_routing))
        .routes(routes!(reconcile::preview_reconcile))
        .routes(routes!(reconcile::apply_reconcile))
}

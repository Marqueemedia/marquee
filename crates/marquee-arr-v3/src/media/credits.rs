//! Arr v3 `/credit` cast and crew endpoint backed by `MediaItemDetail.credits`.
//!
//! Owns projecting catalog movie credits into Radarr credit JSON objects. Does *not* query
//! SeaORM directly or mutate catalog metadata (`marquee-core::catalog`).
//! Invariant: requires `library.view` and enforces `ArrScope` boundaries on `movieId`.

use std::sync::Arc;

use axum::{Json, extract::State};
use serde_json::{Value, json};

use marquee_core::AppRuntime;
use marquee_domain::VersionTargetId;

use super::load_scoped_target_and_item;
use crate::{ArrError, ArrPrincipal, ArrQuery, ArrScopeExt};

pub async fn list_credits(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let Some(movie_id) = q.get_i64("movieId").filter(|&id| id > 0) else {
        return Ok(Json(Value::Array(Vec::new())));
    };
    let (detail, item) = load_scoped_target_and_item(
        &runtime,
        scope,
        VersionTargetId::new(movie_id),
        true,
        "Movie",
    )
    .await?;
    let metadata_id = detail.summary.id.as_i64();
    let out: Vec<Value> = item
        .credits
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            let images: Vec<Value> = match c.profile_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
                Some(url) => vec![json!({
                    "coverType": "headshot",
                    "remoteUrl": url,
                    "url": url,
                })],
                None => Vec::new(),
            };
            let credit_type = if c.credit_type.eq_ignore_ascii_case("crew") {
                "crew"
            } else {
                "cast"
            };
            let mut obj = json!({
                "id": (idx as i64) + 1,
                "personName": c.name,
                "creditTmdbId": c.tmdb_person_id.to_string(),
                "personTmdbId": c.tmdb_person_id,
                "movieMetadataId": metadata_id,
                "images": images,
                "department": c.department.clone().unwrap_or_default(),
                "job": c.job.clone().unwrap_or_default(),
                "character": c.character_name.clone().unwrap_or_default(),
                "order": c.billing_order,
                "type": credit_type,
            });
            if let Some(map) = obj.as_object_mut()
                && credit_type == "cast"
            {
                map.remove("department");
                map.remove("job");
            }
            obj
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

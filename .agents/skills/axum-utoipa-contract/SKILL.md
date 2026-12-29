---
name: axum-utoipa-contract
description: >-
  Axum 0.8, utoipa 6.0, utoipa-axum 0.3, and OpenAPI-to-TypeScript contract
  patterns for Marquee v2 HTTP routes. Activate whenever adding or modifying
  /api/v1/* endpoints, DTOs, extractors, error responses, OpenAPI annotations,
  or marquee-arr-v3 compatibility routes.
---

# Axum 0.8 + utoipa 6.0 — HTTP Contract Runbook

Use this skill alongside [marquee-rbac-guard](../marquee-rbac-guard/SKILL.md) whenever adding or editing HTTP routes or DTOs in `crates/marquee-server` or `crates/marquee-arr-v3`.

## Canonical Files
- Top-level router & OpenAPI root: [crates/marquee-server/src/router/mod.rs](../../../crates/marquee-server/src/router/mod.rs)
- Route modules: [crates/marquee-server/src/routes/mod.rs](../../../crates/marquee-server/src/routes/mod.rs) (reference example: [tags.rs](../../../crates/marquee-server/src/routes/tags.rs))
- Strict JSON object extractor: [crates/marquee-server/src/extractors.rs](../../../crates/marquee-server/src/extractors.rs)
- Error envelope & status mapping: [crates/marquee-server/src/error.rs](../../../crates/marquee-server/src/error.rs)
- Generated specs: [ui/openapi.json](../../../ui/openapi.json) & [ui/src/api/schema.d.ts](../../../ui/src/api/schema.d.ts)

## Non-Negotiable Rules

1. **Axum 0.8 Path Syntax & `OpenApiRouter`:**
   - Use Axum 0.8 brace syntax (`/{id}`, `/libraries/{id}/scan`) — **never** Axum 0.7 colon syntax (`/:id`).
   - Register every `/api/v1/*` route with `utoipa_axum::router::OpenApiRouter` and `routes!(...)` so the handler and OpenAPI spec cannot drift.
   - Annotate 100% of `/api/v1/*` handlers with `#[utoipa::path(...)]` and every request/response DTO with `#[derive(ToSchema)]`.

2. **Strict Extractors & Error Envelopes:**
   - Use `JsonObject<T>` (or `parse_optional_json_object`) from `crate::extractors` for JSON request bodies — especially structs with `#[serde(default)]` fields — so `[]` or scalar payloads return `400 Bad Request` instead of silently resetting defaults.
   - Return `Result<..., ApiError>` and let `From<CoreError> for ApiError` map domain errors to `ErrorEnvelope` (`400`/`401`/`403`/`404`/`409`/`429`/`503`/`500`). Never leak raw internal errors or unredacted secrets.
   - On every endpoint accepting an ID array, validate invalid (`[999_999_999]`), foreign (`[other_parent_child_id]`), duplicate (`[id, id]`), and empty (`[]`) inputs so they return `400`/`404`, never `500`.

3. **Zero-Escape RBAC & Session Policy:**
   - Every handler must take an explicit typed auth/permission extractor (e.g. `RequireLibraryView`, `RequireLibraryManage`, `RequireAdminSession`) and declare matching `security(...)` in `#[utoipa::path(...)]`.
   - Interactive control-plane routes (`/iam/*`, `/invites*`, `/security/*`, `/settings/auth*`, `/system/backups/*/restore*`, etc.) must reject `AuthMethod::ApiKey` and omit `BearerAuth`/`ApiKeyAuth` from `security(...)`.
   - Long-running mutations (scans, refreshes, syncs, backups) enqueue a job and return `StatusCode::ACCEPTED` (`202`) with `{ job_id }`.

4. **Thin Handlers & Arr v3 Isolation:**
   - Keep `marquee-server` and `marquee-arr-v3` thin: validate/extract → call `state.runtime.<service>` → map DTO. Never query SeaORM or call `reqwest` directly from HTTP handlers.
   - Keep `/api/v3/*` (`marquee-arr-v3`) permissions at least as strict as `/api/v1/*`.
   - If a `utoipa 6.0` or `axum 0.8` attribute/extractor signature is unclear, query **Context7 MCP** (`query-docs`) instead of guessing older v5/0.7 syntax.

## Route Template

```rust
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateWidgetBody {
    pub name: String,
}

#[utoipa::path(
    post,
    path = "/widgets",
    tag = "Widgets",
    request_body = CreateWidgetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Widget created", body = WidgetResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
    )
)]
async fn create_widget(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<CreateWidgetBody>,
) -> Result<(StatusCode, Json<WidgetResponse>), ApiError> {
    let created = state.runtime.widgets.create(&principal.actor, body.into()).await?;
    Ok((StatusCode::CREATED, Json(created.into())))
}
```

## Verification & OpenAPI Regeneration Checklist
After **any** `/api/v1/*` route or DTO change, regenerate and verify parity:
```bash
cargo run -p marquee-server -- openapi --output ui/openapi.json
cd ui && npm run api:gen && npm run typecheck
cargo nextest run -P fast --workspace -E 'package(marquee-server)'
```

//! Curated public OpenAPI 3.1 document for external Marquee v2 integrations.
//!
//! Filters the full internal `openapi_document()` down to API-key-compatible integration endpoints
//! served at `GET /api/v1/openapi.json` and rendered by `/api/docs`. Does *not* alter the full
//! internal spec exported by `marquee openapi` for `ui/src/api/schema.d.ts` codegen or RBAC tests.
//! Invariants: never exposes `CookieAuth`-only, browser-auth/OAuth, IAM, security, invite, or
//! internal admin-configuration routes; strips `CookieAuth` and prunes unreachable schemas/tags.

use std::collections::{BTreeSet, HashSet};

use serde_json::{Map, Value, json};

const HTTP_METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

const CURATED_FULL_TAGS: [&str; 15] = [
    "Health",
    "Dashboard",
    "Libraries",
    "Media",
    "Targets",
    "Files",
    "Collections",
    "People",
    "Wanted",
    "Calendar",
    "Discover",
    "Watchlist",
    "Jobs",
    "Events",
    "Tags",
];

const CURATED_SYSTEM_PATHS: [&str; 3] = [
    "/api/v1/system/status",
    "/api/v1/system/health",
    "/api/v1/system/diskspace",
];

const CURATED_INDEXER_PATHS: [&str; 5] = [
    "/api/v1/indexers",
    "/api/v1/indexers/search",
    "/api/v1/indexers/search-bulk",
    "/api/v1/indexers/rss-sync",
    "/api/v1/indexers/sweep",
];

const PUBLIC_API_DESCRIPTION: &str = "\
Curated external integration API for **Marquee v2**.

### Authentication
Authenticate requests using a scoped API key created under **Settings → API & External Apps** in either header:
- `X-Api-Key: mqk_...`
- `Authorization: Bearer mqk_...`

### Conventions
- **Async Operations (`202 Accepted`):** Long-running actions (scans, metadata refreshes, syncs) enqueue a background job and return `{ \"job_id\": \"...\" }`. Poll `GET /api/v1/jobs/{id}` or subscribe to `GET /api/v1/events` (SSE).
- **Real-Time Events:** `GET /api/v1/events` streams RBAC-filtered Server-Sent Events using the same API key headers.
- **Errors:** All non-2xx responses return a structured JSON `ErrorEnvelope` (`{ \"error\", \"code\", \"request_id\", \"details\" }`).
- **Arr v3 Compatibility:** Legacy Radarr/Sonarr v3 shims remain available separately at `/api/v3`, `/radarr/api/v3`, `/sonarr/api/v3`, and `/arr/library/{library_id}/api/v3`.";

/// Builds the curated public OpenAPI 3.1 JSON document served at `GET /api/v1/openapi.json`.
///
/// Retains only API-key-compatible external integration endpoints (plus `GET /api/v1/health`),
/// removes `CookieAuth` from security schemes and operation requirements, and prunes unreachable
/// `components.schemas` and `tags` so the published specification stays lean and accurate.
pub fn public_openapi_document() -> Value {
    let mut doc = serde_json::to_value(crate::router::openapi_document())
        .unwrap_or_else(|_| json!({ "openapi": "3.1.0", "paths": {} }));

    if let Some(info) = doc.get_mut("info").and_then(Value::as_object_mut) {
        info.insert("title".to_string(), json!("Marquee v2 External API"));
        info.insert("description".to_string(), json!(PUBLIC_API_DESCRIPTION));
    }

    let mut used_tags = HashSet::new();
    let mut filtered_paths = Map::new();

    if let Some(paths) = doc.get("paths").and_then(Value::as_object) {
        for (path, path_item) in paths {
            let Some(item_obj) = path_item.as_object() else {
                continue;
            };
            let mut kept_item = Map::new();
            let mut has_op = false;

            for (key, value) in item_obj {
                if !HTTP_METHODS.contains(&key.as_str()) {
                    kept_item.insert(key.clone(), value.clone());
                    continue;
                }
                if !operation_is_curated(path, key, value) {
                    continue;
                }
                let mut op = value.clone();
                strip_cookie_auth_from_operation(&mut op);
                if let Some(tags) = op.get("tags").and_then(Value::as_array) {
                    for tag in tags.iter().filter_map(Value::as_str) {
                        used_tags.insert(tag.to_string());
                    }
                }
                kept_item.insert(key.clone(), op);
                has_op = true;
            }

            if has_op {
                filtered_paths.insert(path.clone(), Value::Object(kept_item));
            }
        }
    }

    if let Some(root) = doc.as_object_mut() {
        root.insert("paths".to_string(), Value::Object(filtered_paths));

        if let Some(tags) = root.get_mut("tags").and_then(Value::as_array_mut) {
            tags.retain(|t| {
                t.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| used_tags.contains(name))
            });
        }
    }

    if let Some(schemes) = doc
        .pointer_mut("/components/securitySchemes")
        .and_then(Value::as_object_mut)
    {
        schemes.remove("CookieAuth");
    }

    prune_unreachable_schemas(&mut doc);
    doc
}

fn operation_is_curated(path: &str, method: &str, op: &Value) -> bool {
    if path == "/api/v1/health" && method == "get" {
        return true;
    }

    if !operation_accepts_api_key(op) {
        return false;
    }

    let tag = op
        .get("tags")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .unwrap_or("");

    if CURATED_FULL_TAGS.contains(&tag) {
        return true;
    }

    match tag {
        "System" => CURATED_SYSTEM_PATHS.contains(&path),
        "Requests" => path.starts_with("/api/v1/requests"),
        "Downloads" => {
            !path.starts_with("/api/v1/downloads/clients")
                && !path.starts_with("/api/v1/downloads/mappings")
        }
        "Indexers" => {
            if path == "/api/v1/indexers" {
                method == "get"
            } else {
                CURATED_INDEXER_PATHS.contains(&path)
            }
        }
        _ => false,
    }
}

fn operation_accepts_api_key(op: &Value) -> bool {
    let Some(security) = op.get("security").and_then(Value::as_array) else {
        return false;
    };
    security.iter().any(|entry| {
        entry.as_object().is_some_and(|obj| {
            obj.contains_key("ApiKeyAuth") || obj.contains_key("BearerAuth")
        })
    })
}

fn strip_cookie_auth_from_operation(op: &mut Value) {
    let Some(security) = op.get_mut("security").and_then(Value::as_array_mut) else {
        return;
    };
    security.retain(|entry| {
        entry
            .as_object()
            .is_some_and(|obj| !obj.contains_key("CookieAuth") || obj.len() > 1)
    });
    for entry in security.iter_mut() {
        if let Some(obj) = entry.as_object_mut() {
            obj.remove("CookieAuth");
        }
    }
}

fn collect_schema_refs(value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(ref_str) = map.get("$ref").and_then(Value::as_str)
                && let Some(name) = ref_str.strip_prefix("#/components/schemas/")
            {
                out.insert(name.to_string());
            }
            for child in map.values() {
                collect_schema_refs(child, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_schema_refs(item, out);
            }
        }
        _ => {}
    }
}

fn prune_unreachable_schemas(doc: &mut Value) {
    let mut reachable = BTreeSet::new();
    if let Some(paths) = doc.get("paths") {
        collect_schema_refs(paths, &mut reachable);
    }

    let Some(all_schemas) = doc
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .cloned()
    else {
        return;
    };

    let mut frontier: Vec<String> = reachable.iter().cloned().collect();
    while let Some(name) = frontier.pop() {
        if let Some(schema) = all_schemas.get(&name) {
            let mut nested = BTreeSet::new();
            collect_schema_refs(schema, &mut nested);
            for next in nested {
                if reachable.insert(next.clone()) {
                    frontier.push(next);
                }
            }
        }
    }

    if let Some(schemas_mut) = doc
        .pointer_mut("/components/schemas")
        .and_then(Value::as_object_mut)
    {
        schemas_mut.retain(|name, _| reachable.contains(name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_openapi_excludes_internal_and_cookie_only_routes() {
        let doc = public_openapi_document();
        let paths = doc["paths"].as_object().expect("paths object");

        // Must include core external integration endpoints.
        for required in [
            "/api/v1/health",
            "/api/v1/dashboard",
            "/api/v1/system/status",
            "/api/v1/system/health",
            "/api/v1/system/diskspace",
            "/api/v1/libraries",
            "/api/v1/media",
            "/api/v1/media/request",
            "/api/v1/targets",
            "/api/v1/files",
            "/api/v1/collections",
            "/api/v1/wanted/missing",
            "/api/v1/calendar",
            "/api/v1/calendar/feed.ics",
            "/api/v1/discover/shelves",
            "/api/v1/requests",
            "/api/v1/watchlist",
            "/api/v1/downloads/queue",
            "/api/v1/downloads/history",
            "/api/v1/indexers",
            "/api/v1/indexers/search",
            "/api/v1/jobs",
            "/api/v1/schedules",
            "/api/v1/events",
            "/api/v1/tags",
        ] {
            assert!(
                paths.contains_key(required),
                "public OpenAPI spec missing curated path '{required}'"
            );
        }

        // Must exclude internal, cookie-only, auth, IAM, security, and admin config routes.
        for excluded in [
            "/api/v1/auth/login",
            "/api/v1/auth/setup",
            "/api/v1/auth/oidc/start",
            "/api/v1/iam/users",
            "/api/v1/iam/roles",
            "/api/v1/security/api-keys",
            "/api/v1/security/sessions",
            "/api/v1/invites",
            "/api/v1/account/plex",
            "/api/v1/account/request-preferences",
            "/api/v1/calendar/feed-token",
            "/api/v1/settings/general",
            "/api/v1/settings/auth",
            "/api/v1/settings/email",
            "/api/v1/settings/mobile",
            "/api/v1/mobile/devices",
            "/api/v1/system/backups",
            "/api/v1/system/backups/staged-db-restore",
            "/api/v1/system/backups/{filename}/stage-db-restore",
            "/api/v1/system/fs/browse",
            "/api/v1/downloads/clients",
            "/api/v1/indexers/prowlarr",
            "/api/v1/quality/profiles",
            "/api/v1/routing/rules",
        ] {
            assert!(
                !paths.contains_key(excluded),
                "public OpenAPI spec must not expose internal path '{excluded}'"
            );
        }

        // Indexers list is GET-only in the public spec (no POST create indexer).
        assert!(paths["/api/v1/indexers"].get("get").is_some());
        assert!(paths["/api/v1/indexers"].get("post").is_none());

        // CookieAuth must be stripped from securitySchemes and every operation.
        let schemes = doc["components"]["securitySchemes"]
            .as_object()
            .expect("securitySchemes");
        assert!(schemes.contains_key("ApiKeyAuth"));
        assert!(schemes.contains_key("BearerAuth"));
        assert!(!schemes.contains_key("CookieAuth"));

        for (path, item) in paths {
            for method in HTTP_METHODS {
                let Some(op) = item.get(method) else {
                    continue;
                };
                if let Some(sec) = op.get("security").and_then(Value::as_array) {
                    for req in sec {
                        assert!(
                            req.get("CookieAuth").is_none(),
                            "{method} {path} must not advertise CookieAuth in public spec"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn public_openapi_prunes_orphaned_schemas_with_zero_dangling_refs() {
        let full = serde_json::to_value(crate::router::openapi_document()).unwrap();
        let public = public_openapi_document();

        let full_schema_count = full["components"]["schemas"].as_object().unwrap().len();
        let public_schemas = public["components"]["schemas"].as_object().unwrap();
        assert!(
            public_schemas.len() < full_schema_count,
            "expected pruned schema count ({}) < full schema count ({full_schema_count})",
            public_schemas.len()
        );

        // Every $ref in paths and retained schemas must resolve.
        let mut all_refs = BTreeSet::new();
        collect_schema_refs(&public["paths"], &mut all_refs);
        collect_schema_refs(&public["components"]["schemas"], &mut all_refs);
        for name in &all_refs {
            assert!(
                public_schemas.contains_key(name),
                "dangling schema ref '#/components/schemas/{name}'"
            );
        }
    }
}

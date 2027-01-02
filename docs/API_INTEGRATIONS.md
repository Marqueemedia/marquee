# Marquee v2 — External Integration API Guide

Marquee v2 exposes a curated, API-key-authenticated REST API under `/api/v1/*` alongside an interactive explorer and machine-readable OpenAPI 3.1 specification.

| Resource | URL | Auth |
| :--- | :--- | :--- |
| **Interactive API Explorer** | `{base_url}/api/docs` | Public (supports pasting an API key or using an active browser session) |
| **Curated OpenAPI 3.1 Spec** | `{base_url}/api/v1/openapi.json` | Public |
| **Health Probe** | `{base_url}/api/v1/health` | Public |
| **Real-Time Events (SSE)** | `{base_url}/api/v1/events` | API Key / Bearer |

> **Note on Internal vs. Public Spec:** `GET /api/v1/openapi.json` intentionally publishes only the curated external integration surface (excluding cookie-only IAM/security/invite/backup-restore control-plane routes and browser OAuth/login flows). The build-time CLI (`marquee openapi`) continues to export the full internal schema for frontend TypeScript generation.

---

## 1. Authentication & Scoped API Keys

Create a scoped API key under **Settings → Security** (with optional expiration and least-privilege scopes such as the **Homepage** preset).

Pass the key in either header:

```bash
# Header form
curl -H "X-Api-Key: mqk_your_key_here" https://marquee.example.com/api/v1/system/status

# Bearer form
curl -H "Authorization: Bearer mqk_your_key_here" https://marquee.example.com/api/v1/system/status
```

- API keys inherit the intersection of the owning user's live RBAC permissions and the key's configured scopes.
- Interactive-only control plane endpoints (IAM mutations, API key/session management, auth settings, backup restore) always reject API keys with `403 Forbidden`.

---

## 2. Curated Endpoint Groups

The runtime `/api/v1/openapi.json` and `/api/docs` cover:

- **Status & Telemetry:** `Health`, `Dashboard`, `System` (`/system/status`, `/system/health`, `/system/diskspace`)
- **Catalog & Media:** `Libraries`, `Media`, `Targets`, `Files`, `Collections`, `People`, `Tags`, `Wanted`, `Calendar`, `Discover`
- **Requests & Watchlists:** `Requests`, `Watchlist`
- **Acquisition & Automation:** `Downloads` (queue, history, grab, delayed, blocklist, tracked), `Indexers` (list, search, RSS sync, sweep), `Jobs` (jobs & schedules), `Events` (SSE)

---

## 3. Conventions

### Async Background Jobs (`202 Accepted`)
Long-running actions (library scans, metadata refreshes, RSS syncs, scheduled task triggers) enqueue a persistent job and return `202 Accepted`:

```json
{
  "job_id": "42"
}
```

Poll `GET /api/v1/jobs/{id}` until `status` is `succeeded`, `failed`, or `cancelled`, or listen for live `job_*` events on `/api/v1/events`.

### Real-Time Events (SSE)
Connect to `GET /api/v1/events` with `X-Api-Key` or `Authorization: Bearer`. Events are automatically filtered to the caller's effective RBAC permissions and streams are terminated immediately if the API key is revoked or expires.

### Error Envelope
All non-2xx responses return a consistent JSON structure with a correlation `request_id` (also echoed in the `X-Request-Id` response header):

```json
{
  "error": "Human-readable error message",
  "code": "validation_error",
  "request_id": "req_0195...",
  "details": { "field": "reason" }
}
```

### Legacy *arr v3 Compatibility
For tools expecting Radarr/Sonarr v3 (Seerr, Bazarr, Recyclarr, Profilarr), use the dedicated compatibility shims under `/radarr/api/v3`, `/sonarr/api/v3`, `/api/v3`, or `/arr/library/{library_id}/api/v3` (see **Settings → Integrations**).

---

## 4. External Transcoder Rescan Bridge (`POST /api/v1/files/rescan`)

External GPU transcoding tools (**Tdarr**, **FileFlows**, **Unmanic**) can trigger a targeted, `ffprobe`-forced rescan after swapping or re-encoding a file in place:

- **Auth:** Scoped API key (or browser session) with `library.manage`.
- **Root Confinement:** `path` must be an absolute path inside a configured library root folder (outside the recycle bin, no `..` traversal or symlinks). Paths outside configured roots return `403 Forbidden`; symlink/lexical errors return `400 Bad Request`; untracked paths return `404 Not Found`.
- **In-Place Stem-Swap Reconciliation:** When a transcoder replaces `.mp4`/`.avi` with `.mkv` (same stem or codec-tag rename such as `x264` → `x265`) inside the same target folder, Marquee updates `media_files.relative_path` **in place** rather than pruning and re-inserting, preserving `media_files.id`, `original_filename`, `quality_source`, `release_group`, `edition`, `revision`, `indexer_flags_json`, `discovered_at`, `media_file_episodes`, and `media_subtitles` / `subtitle_blocklist` foreign keys. Standalone-file movie targets also update `version_targets.folder_path` automatically.

```bash
curl -X POST https://marquee.example.com/api/v1/files/rescan \
  -H "X-Api-Key: mqk_your_library_manage_key" \
  -H "Content-Type: application/json" \
  -d '{
    "path": "/media/movies/Inception (2010)/Inception (2010) BluRay-1080p.mkv",
    "force_reprobe": true,
    "prune_missing": true,
    "refresh_media_servers": true
  }'
```

Response (`202 Accepted`):

```json
{
  "job_id": 42,
  "deduplicated": false,
  "version_target_id": 7,
  "media_item_id": 3,
  "library_id": 1,
  "root_folder_id": 1
}
```

When multiple version targets share the same folder and the path cannot be uniquely disambiguated by filename/stem, the response also includes `additional_target_ids` and queues a single deduplicated `library_rescan` job covering all of them.

# Marquee Metadata Relay — Mobile Push Endpoint Specification (`/push/v1/*`)

> **Status:** Standalone Implementation Specification (Ready for Metadata Relay Repo)  
> **Target Service:** Marquee Metadata Relay (`https://metadata.getmarquee.org`, Cloudflare Worker)  
> **Companion Backend Spec:** [`MOBILE_API_TECH_SPEC.md`](./MOBILE_API_TECH_SPEC.md)

> [!IMPORTANT]
> **Purpose:** Add a **stateless, zero-knowledge** push-forwarding module at `/push/v1/*` inside the existing **Marquee Metadata Relay** Cloudflare Worker (alongside `/3/*`, `/v4/*`, and `/oauth/*`). Standard notifications are end-to-end encrypted (`RFC 8291 aes128gcm`) by the user's Marquee server before leaving their network; the relay never sees movie titles, usernames, or server URLs, requires **zero database/KV/D1 storage**, and isolates failures from metadata/OAuth traffic.

---

## 1. Threat Model, Guarantees & Non-Goals

- **Zero Storage:** No database, no user accounts, no device-token registry, no delivery queue, and no stored payloads.
- **Zero-Knowledge Alerts:** For `provider: "apns"` and `provider: "fcm"`, the relay receives only opaque base64url RFC 8291 `aes128gcm` ciphertext (`payload_b64`). It cannot decrypt or inspect alert titles, bodies, artwork paths, or deep links.
- **Sanitized Live Activities:** Because Apple ActivityKit does not invoke `UNNotificationServiceExtension`, `provider: "apns_live_activity"` enforces a **strict allowlisted numeric/enum schema** (rejecting any unknown keys) so titles, usernames, or URLs can never transit the relay in plaintext.
- **Private Self-Hosted Relay Parity:** When `RELAY_BEARER_TOKEN` is configured as a Worker secret, `/push/v1/send` requires a constant-time matching `Authorization: Bearer <token>` header. When unset (public `metadata.getmarquee.org`), `/push/v1/send` is keyless and protected by strict validation + Cloudflare rate limiting.
- **Non-Goals:** No retry queue (Marquee's own transactional `OutboxDispatcher` owns retries/backoff), no UnifiedPush proxying (Android UnifiedPush delivers directly from Marquee server → user's distributor), no browser CORS access, and no WebSockets.

---

## 2. Wire API Contract

### 2.1 `GET /push/v1/status`

Public capability probe called by Marquee servers and health checks. Returns `200 OK` with `Cache-Control: public, max-age=60`:

```json
{
  "enabled": true,
  "version": 1,
  "providers": {
    "apns": true,
    "apns_live_activity": true,
    "fcm": true
  },
  "max_payload_bytes": 3072,
  "supported_encodings": ["aes128gcm"]
}
```

### 2.2 `POST /push/v1/send`

Server-to-server push dispatch endpoint.

- **Auth:** Keyless on public relay; if `env.RELAY_BEARER_TOKEN` is non-empty, require `Authorization: Bearer <token>` verified via constant-time byte comparison (`crypto.subtle.timingSafeEqual`).
- **Headers:** `Content-Type: application/json` required. Reject requests containing an `Origin` header (`403 forbidden`) — this is strictly server-to-server.
- **Body Size Caps:**
  - Reject raw HTTP bodies `> 6144` bytes immediately (`413 payload_too_large`), enforcing byte count while streaming (do not trust `Content-Length` alone).
  - Decoded `payload_b64` must be `1..=3072` bytes (`413 payload_too_large`).

#### Discriminated Request Schemas

```ts
export type PushSendRequest =
  | ApnsAlertRequest
  | ApnsLiveActivityRequest
  | FcmDataRequest;

export interface ApnsAlertRequest {
  provider: "apns";
  environment?: "production" | "sandbox"; // default: "production"
  device_token: string; // ^[0-9a-fA-F]{64,200}$
  encoding: "aes128gcm";
  payload_b64: string; // base64url (no padding), decoded <= 3072 bytes
  ttl_secs?: number; // clamped 0..=604800 (default 86400)
  priority?: "high" | "normal"; // default: "high" -> apns-priority 10 vs 5
  collapse_id?: string; // optional, <= 64 ASCII chars
  thread_id?: string; // optional opaque UUID/short category id, <= 64 chars
}

export interface ApnsLiveActivityRequest {
  provider: "apns_live_activity";
  environment?: "production" | "sandbox"; // default: "production"
  device_token: string; // ^[0-9a-fA-F]{64,200}$
  event: "update" | "end";
  timestamp: number; // Unix seconds (must be within +/- 300s of server clock)
  dismissal_date?: number; // optional Unix seconds (when event === "end")
  priority?: "high" | "normal"; // default: "normal" -> apns-priority 5 vs 10
  content_state: {
    // STRICT allowlist — reject request with 400 if ANY extra property is present!
    stage: "queued" | "downloading" | "importing" | "available" | "failed";
    progress_pct: number; // integer 0..=100
    eta_secs?: number | null; // optional integer 0..=86400
  };
}

export interface FcmDataRequest {
  provider: "fcm";
  device_token: string; // ^[A-Za-z0-9_:-]{64,4096}$
  encoding: "aes128gcm";
  payload_b64: string; // base64url (no padding), decoded <= 3072 bytes
  ttl_secs?: number; // clamped 0..=604800 (default 86400)
  priority?: "high" | "normal"; // default: "high"
  collapse_key?: string; // optional, <= 64 ASCII chars
}
```

> [!CAUTION]
> Reject unknown properties inside `content_state` with `400 invalid_request` so a buggy or compromised client can never smuggle titles, usernames, or URLs inside unencrypted APNs Live Activity updates.

#### Normalized Responses & HTTP Status Codes

Success (`202 Accepted`):

```json
{ "ok": true, "provider": "apns" }
```

Error envelope (`Content-Type: application/json`):

```json
{ "ok": false, "error": "token_unregistered", "message": "Device token is no longer active" }
```

| HTTP Status | `error` Code | Retryable by Marquee? | Meaning |
| :--- | :--- | :--- | :--- |
| `202` | — | No | Accepted by APNs or FCM |
| `400` | `invalid_request` | No (permanent) | Schema, token regex, encoding, or extra-key validation failure |
| `401` | `unauthorized` | No (permanent) | Missing/invalid `RELAY_BEARER_TOKEN` (private relay mode) |
| `403` | `forbidden` | No (permanent) | Sandbox disabled (`APNS_ALLOW_SANDBOX != "true"`) or browser `Origin` rejected |
| `410` | `token_unregistered` | **No — Delete device row** | Apple/Google reports uninstalled app or invalid/mismatched token |
| `413` | `payload_too_large` | No (permanent) | Body `> 6144` bytes or decoded `payload_b64 > 3072` bytes |
| `429` | `rate_limited` | Yes (`Retry-After` header) | Per-token or per-IP limit, or upstream APNs/FCM throttle |
| `502` | `upstream_error` | Yes (backoff) | Upstream APNs/FCM `5xx`, network error, or auth token refresh failure |
| `503` | `provider_not_configured` | No (permanent) | Requested provider secrets missing in Worker env |

---

## 3. APNs HTTP/2 + ES256 `.p8` Implementation (Cloudflare Web Crypto)

Cloudflare Workers natively support outbound HTTP/2 over `fetch()` and Web Crypto `ECDSA P-256` (`ES256`)—zero external npm packages needed.

### 3.1 Upstream Hosts
- Production (`environment === "production"` or omitted): `https://api.push.apple.com/3/device/{device_token}`
- Sandbox (`environment === "sandbox"`): `https://api.sandbox.push.apple.com/3/device/{device_token}` — **allow only when `env.APNS_ALLOW_SANDBOX === "true"`**; otherwise return `403 forbidden`.

### 3.2 ES256 Provider JWT Signing & Isolate Caching
1. Strip `-----BEGIN PRIVATE KEY-----`, `-----END PRIVATE KEY-----`, and whitespace from `env.APNS_PRIVATE_KEY_P8`; base64-decode to PKCS#8 `ArrayBuffer`.
2. Import once per isolate:
   ```ts
   const key = await crypto.subtle.importKey(
     "pkcs8",
     pkcs8Bytes,
     { name: "ECDSA", namedCurve: "P-256" },
     false,
     ["sign"],
   );
   ```
3. Build header `{ "alg": "ES256", "kid": env.APNS_KEY_ID }` and claims `{ "iss": env.APNS_TEAM_ID, "iat": Math.floor(Date.now() / 1000) }`.
4. Sign `base64url(header) + "." + base64url(claims)` using `crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, key, data)`.
   - **Important Web Crypto Detail:** Cloudflare Workers (like standard Web Crypto) return a **raw 64-byte IEEE P1363 `r || s` signature**, which goes **directly** into `base64url()` for JWS `ES256`—do *not* run ASN.1 DER conversion.
5. Cache the signed JWT in module-level memory for **50 minutes** (Apple's hard limit is 60 minutes). On APNs `403 ExpiredProviderToken`, invalidate cache, regenerate once, and retry.

### 3.3 Request Headers & Payloads

**Standard Encrypted Alert (`provider: "apns"`):**
- Headers:
  - `authorization: bearer <jwt>`
  - `apns-push-type: alert`
  - `apns-topic: <APNS_BUNDLE_ID>`
  - `apns-priority: "10"` (if `high`) or `"5"` (if `normal`)
  - `apns-expiration: <Math.floor(Date.now()/1000) + ttl_secs>` (or `"0"` if `ttl_secs === 0`)
  - `apns-collapse-id: <collapse_id>` (if provided)
- Body:
  ```json
  {
    "aps": {
      "mutable-content": 1,
      "alert": { "title": "Marquee", "body": "New notification" },
      "sound": "default",
      "thread-id": "<thread_id_if_present>"
    },
    "mq_v": 1,
    "mq_enc": "<payload_b64>"
  }
  ```
  *(The generic `alert` fallback guarantees iOS still delivers a notification if the `UNNotificationServiceExtension` ever hits an OS timeout or memory limit; under normal operation the extension decrypts `mq_enc` and replaces title/body/artwork/actions.)*

**Live Activity Update (`provider: "apns_live_activity"`):**
- Headers:
  - `authorization: bearer <jwt>`
  - `apns-push-type: liveactivity`
  - `apns-topic: <APNS_BUNDLE_ID>.push-type.liveactivity`
  - `apns-priority: "10"` (if `high`) or `"5"` (if `normal`)
- Body:
  ```json
  {
    "aps": {
      "timestamp": 1767214800,
      "event": "update",
      "dismissal-date": 1767215100,
      "content-state": {
        "stage": "downloading",
        "progress_pct": 68,
        "eta_secs": 140
      }
    }
  }
  ```
  *(Include `"dismissal-date"` only when `event === "end"` and provided.)*

### 3.4 APNs Error Mapping

| APNs Status / `reason` | Relay Response |
| :--- | :--- |
| `200` | `202` `{ ok: true, provider: "apns" }` |
| `410` `Unregistered`, `400` `BadDeviceToken`, `400` `DeviceTokenNotForTopic` | `410 token_unregistered` |
| `413` `PayloadTooLarge` | `413 payload_too_large` |
| `429` `TooManyRequests` | `429 rate_limited` (forward `Retry-After` if present, else `60`) |
| `403` `ExpiredProviderToken` | Clear cached JWT, re-sign, retry **once**; else `502 upstream_error` |
| Other `400` | `400 invalid_request` |
| `403` (other), `500`, `503` | `502 upstream_error` |

---

## 4. FCM HTTP v1 + RS256 OAuth2 Implementation (Cloudflare Web Crypto)

### 4.1 Service Account OAuth2 Token Exchange & Caching
1. Strip PEM markers & whitespace from `env.FCM_PRIVATE_KEY_PEM` (converting literal `\n` escapes if present); import PKCS#8 key with `{ name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" }`.
2. Build JWT assertion:
   - Header: `{ "alg": "RS256", "typ": "JWT" }`
   - Claims:
     ```json
     {
       "iss": "<FCM_CLIENT_EMAIL>",
       "scope": "https://www.googleapis.com/auth/firebase.messaging",
       "aud": "https://oauth2.googleapis.com/token",
       "iat": 1767214800,
       "exp": 1767218400
     }
     ```
3. Exchange via `POST https://oauth2.googleapis.com/token` (`Content-Type: application/x-www-form-urlencoded`):
   `grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=<jwt>`
4. Cache `access_token` in isolate memory for **50 minutes** (Google tokens expire at 60 min). On FCM `401`, clear cache, fetch a fresh token, and retry **once**.

### 4.2 FCM HTTP v1 Data-Only Message
- Endpoint: `POST https://fcm.googleapis.com/v1/projects/${env.FCM_PROJECT_ID}/messages:send`
- Header: `Authorization: Bearer <oauth_access_token>`
- Body (**data-only** so Android's `FirebaseMessagingService` always runs to decrypt `mq_enc`—never include a top-level `notification` object):

```json
{
  "message": {
    "token": "<device_token>",
    "data": {
      "mq_v": "1",
      "mq_enc": "<payload_b64>"
    },
    "android": {
      "priority": "HIGH",
      "ttl": "86400s",
      "collapse_key": "<collapse_key_if_present>"
    }
  }
}
```

### 4.3 FCM Error Mapping
Inspect `body.error.details[].errorCode` (and `body.error.status`):

| FCM Error | Relay Response |
| :--- | :--- |
| `200` | `202` `{ ok: true, provider: "fcm" }` |
| `UNREGISTERED` or `404` `NOT_FOUND` | `410 token_unregistered` |
| `INVALID_ARGUMENT` | `400 invalid_request` |
| `QUOTA_EXCEEDED` or `429` | `429 rate_limited` (default `Retry-After: 60`) |
| `401` `UNAUTHENTICATED` | Clear OAuth cache, refresh, retry **once**; else `502 upstream_error` |
| `UNAVAILABLE`, `INTERNAL`, `5xx` | `502 upstream_error` |

---

## 5. Abuse Protection, Rate Limiting & Privacy Logging

1. **Strict Input Validation:**
   - APNs token: `/^[0-9a-fA-F]{64,200}$/`
   - FCM token: `/^[A-Za-z0-9_:-]{64,4096}$/`
   - `payload_b64`: `/^[A-Za-z0-9_-]+$/` (unpadded base64url), decoded byte length `1..=3072`.
   - Reject `Origin` headers on `/push/v1/send` (`403 forbidden`).
2. **Cloudflare Rate Limiting Bindings (or WAF Rules):**
   - **Per-device token:** `60` requests / `60s` keyed by `hex(sha256(device_token))` (prevents a buggy server loop from spamming one phone or burning APNs quota).
   - **Per-source IP:** `300` requests / `60s` keyed by `CF-Connecting-IP` (in memory/binding only — never logged).
   - On limit exceeded, return `429 rate_limited` with `Retry-After: 60`.
3. **Zero-PII Structured Logging:**
   - **NEVER** log `device_token`, `payload_b64`, `Authorization`, `CF-Connecting-IP`, or raw upstream error bodies that might echo tokens.
   - Emit only: `{ "route": "/push/v1/send", "provider": "apns", "status": 202, "upstream_status": 200, "latency_ms": 48 }`.

---

## 6. Worker Module Structure, Wrangler Config & Credential Setup

### 6.1 Suggested Module Layout (Metadata Relay Repo)

```text
src/push/
├── index.ts        # Router dispatch (/push/v1/status, /push/v1/send), bearer auth, Origin block
├── types.ts        # PushEnv interface & discriminated request/response types
├── validate.ts     # Stream-bounded JSON reader (6 KiB), token regex, strict Live Activity schema
├── apns.ts         # Web Crypto ES256 JWT cache + APNs HTTP/2 alert & liveactivity sender
├── fcm.ts          # Web Crypto RS256 OAuth2 cache + FCM HTTP v1 data-only sender
└── rate_limit.ts   # Optional CF Rate Limiting binding wrapper (sha256(token) + source IP)
```

Top-level Worker `fetch(request, env, ctx)` integration (isolated from `/3/*`, `/v4/*`, `/oauth/*`):

```ts
if (url.pathname.startsWith("/push/v1/")) {
  return handlePushRequest(request, env, ctx);
}
```

### 6.2 `wrangler.toml` Variables & Secrets

```toml
[vars]
APNS_BUNDLE_ID = "org.getmarquee.mobile"
APNS_ALLOW_SANDBOX = "false" # Set "true" only in dev/staging Worker

# Optional Cloudflare Rate Limiting bindings (Workers Paid / Beta)
# [[unsafe.bindings]]
# name = "PUSH_IP_LIMITER"
# type = "ratelimit"
# namespace_id = "1001"
# simple = { limit = 300, period = 60 }
#
# [[unsafe.bindings]]
# name = "PUSH_TOKEN_LIMITER"
# type = "ratelimit"
# namespace_id = "1002"
# simple = { limit = 60, period = 60 }
```

| Secret Name | Required For | Source |
| :--- | :--- | :--- |
| `APNS_TEAM_ID` | APNs | 10-char Apple Developer Team ID (*Membership details*) |
| `APNS_KEY_ID` | APNs | 10-char Key ID of the APNs `.p8` key |
| `APNS_PRIVATE_KEY_P8` | APNs | Full contents of `AuthKey_XXXXXXXXXX.p8` |
| `FCM_PROJECT_ID` | FCM | Firebase project ID (e.g., `marquee-mobile`) |
| `FCM_CLIENT_EMAIL` | FCM | Service account `client_email` |
| `FCM_PRIVATE_KEY_PEM` | FCM | Service account `private_key` PEM |
| `RELAY_BEARER_TOKEN` | Private relays only | Leave **unset** on public `metadata.getmarquee.org` |

### 6.3 Credential Provisioning Runbook

**Apple APNs `.p8` Key (One-Time Setup):**
1. Sign in to **Apple Developer Portal → Certificates, Identifiers & Profiles → Keys → `+`**.
2. Name: `Marquee Push Relay`. Check **Apple Push Notifications service (APNs)** (supports both Production & Sandbox with one key, never expires).
3. Download `AuthKey_<KEY_ID>.p8` (one-time download — store in password manager).
4. Record `Key ID` and your 10-character `Team ID` (*Account → Membership details*).
5. Upload secrets:
   ```bash
   wrangler secret put APNS_TEAM_ID
   wrangler secret put APNS_KEY_ID
   wrangler secret put APNS_PRIVATE_KEY_P8 < AuthKey_XXXXXXXXXX.p8
   ```

**Firebase FCM HTTP v1 Service Account (One-Time Setup):**
1. Open **Firebase Console → Project Settings → Cloud Messaging** and confirm **Firebase Cloud Messaging API (V1)** is enabled.
2. Go to **Project Settings → Service accounts → Generate new private key** (or create a dedicated IAM role with `cloudmessaging.messages.create` only for least privilege).
3. Extract `project_id`, `client_email`, and `private_key` from the downloaded JSON, then upload:
   ```bash
   wrangler secret put FCM_PROJECT_ID
   wrangler secret put FCM_CLIENT_EMAIL
   wrangler secret put FCM_PRIVATE_KEY_PEM
   ```

*(If deploying to a separate staging Worker for Xcode Debug builds, set `APNS_ALLOW_SANDBOX = "true"` there while keeping production locked to `"false"`.)*

---

## 7. Testing & Deployment Verification Checklist

### Unit Test Matrix (Vitest / Miniflare)
- [ ] `GET /push/v1/status` reflects configured vs. missing APNs/FCM secrets accurately.
- [ ] ES256 JWT has valid 3-part base64url structure, raw 64-byte P1363 signature verifiable via Web Crypto `crypto.subtle.verify`, caches for 50 min, and refreshes once on `403 ExpiredProviderToken`.
- [ ] RS256 Google assertion exchanges for OAuth2 token, caches for 50 min, and refreshes once on `401`.
- [ ] APNs `410 Unregistered`, `400 BadDeviceToken`, `400 DeviceTokenNotForTopic` and FCM `UNREGISTERED` / `NOT_FOUND` all normalize to HTTP `410` with `{ error: "token_unregistered" }`.
- [ ] `apns_live_activity` rejects extra properties inside `content_state` (e.g., `title`, `username`) with `400 invalid_request`.
- [ ] `environment: "sandbox"` returns `403 forbidden` when `APNS_ALLOW_SANDBOX !== "true"`.
- [ ] Bodies `> 6144` bytes and decoded `payload_b64 > 3072` bytes return `413 payload_too_large`.
- [ ] `Origin` header on `/push/v1/send` returns `403 forbidden`.
- [ ] Rate-limiter mock returns `429 rate_limited` with `Retry-After`.
- [ ] Captured console logs contain **zero** occurrences of test `device_token`, `payload_b64`, `Authorization`, or synthetic IP strings.

### Smoke Verification Commands

```bash
# Local dev server
npx wrangler dev
curl -sS http://localhost:8787/push/v1/status | jq .

# Confirm browser Origin is blocked (expect HTTP 403)
curl -i -X POST http://localhost:8787/push/v1/send \
  -H 'Content-Type: application/json' \
  -H 'Origin: https://evil.example' \
  -d '{}'

# Confirm Live Activity rejects extra PII keys (expect HTTP 400)
curl -i -X POST http://localhost:8787/push/v1/send \
  -H 'Content-Type: application/json' \
  -d '{"provider":"apns_live_activity","device_token":"'"$(printf 'a%.0s' {1..64})"'","event":"update","timestamp":'"$(date +%s)"',"content_state":{"stage":"downloading","progress_pct":50,"title":"SHOULD_REJECT"}}'

# Production check after deploy
curl -sS https://metadata.getmarquee.org/push/v1/status | jq .
```

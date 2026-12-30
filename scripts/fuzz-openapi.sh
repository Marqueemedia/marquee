#!/usr/bin/env bash
# OpenAPI contract fuzzer powered by Schemathesis against an ephemeral isolated `marquee serve`.
#
# Usage:
#   ./scripts/fuzz-openapi.sh                # default: 5 examples/endpoint across all safe /api/v1/* routes
#   MAX_EXAMPLES=15 ./scripts/fuzz-openapi.sh
#
# Writes a full report to `docs/schemathesis-report.txt` (gitignored) and cleans up temp config/DB on exit.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${MARQUEE_FUZZ_BIN:-$REPO_ROOT/target/debug/marquee}"
PORT="${MARQUEE_FUZZ_PORT:-19905}"
MAX_EXAMPLES="${MAX_EXAMPLES:-5}"
REPORT_PATH="$REPO_ROOT/docs/schemathesis-report.txt"

if [[ ! -x "$BINARY" ]]; then
  echo "[fuzz-openapi] Missing marquee binary at $BINARY. Run 'cargo build -p marquee-server' first." >&2
  exit 1
fi

if ! command -v schemathesis >/dev/null 2>&1; then
  echo "[fuzz-openapi] 'schemathesis' not found in PATH." >&2
  exit 1
fi

TMP_DIR="$(mktemp -d /tmp/marquee-fuzz-XXXXXX)"
CONFIG_DIR="$TMP_DIR/config"
COOKIE_JAR="$TMP_DIR/cookies.txt"
mkdir -p "$CONFIG_DIR"

SERVER_PID=""
cleanup() {
  if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

BASE_URL="http://127.0.0.1:$PORT"

CONFIG_DIR="$CONFIG_DIR" \
MARQUEE_BIND="127.0.0.1:$PORT" \
PUBLIC_URL="$BASE_URL" \
RUST_LOG="warn,marquee_server=warn" \
  "$BINARY" serve >"$TMP_DIR/server.log" 2>&1 &
SERVER_PID=$!

# Wait for /healthz with bounded per-request timeouts.
READY=0
for _ in $(seq 1 60); do
  if curl -fsS --max-time 1 "$BASE_URL/healthz" >/dev/null 2>&1; then
    READY=1
    break
  fi
  if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    echo "[fuzz-openapi] marquee-server exited prematurely:" >&2
    cat "$TMP_DIR/server.log" >&2
    exit 1
  fi
  sleep 0.25
done

if [[ "$READY" -ne 1 ]]; then
  echo "[fuzz-openapi] Timed out waiting for $BASE_URL/healthz" >&2
  exit 1
fi

# Initialize admin account and capture session cookie.
curl -fsS --max-time 5 \
  -c "$COOKIE_JAR" \
  -H "Content-Type: application/json" \
  -H "X-Requested-With: Marquee" \
  -H "Origin: $BASE_URL" \
  -d '{"username":"fuzzadmin","password":"FuzzAdmin!Password2026","email":"fuzz@example.local"}' \
  "$BASE_URL/api/v1/auth/setup" >/dev/null

COOKIE_HEADER="$(sed 's/^#HttpOnly_//' "$COOKIE_JAR" | awk '!/^#/ && NF >= 7 { printf "%s=%s; ", $6, $7 }' | sed 's/; $//')"
if [[ -z "$COOKIE_HEADER" ]]; then
  echo "[fuzz-openapi] Failed to extract session cookie from auth/setup" >&2
  exit 1
fi

echo "[fuzz-openapi] Fuzzing $BASE_URL using ui/openapi.json (max-examples=$MAX_EXAMPLES)..."

# Exclude streaming SSE, session-destroying auth/IAM/restore routes, and external network probes
# that cannot succeed offline, so fuzzing focuses on contract, validation, and 5xx detection.
EXCLUDE_REGEX='^/api/v1/(events$|auth/(setup|logout|login|change-password|oidc|plex|jellyfin|forward)|security/sessions|iam/users|system/backups/.*/restore|logs/download)'

EXTRA_ARGS=()
if [[ -n "${INCLUDE_REGEX:-}" ]]; then
  EXTRA_ARGS+=(--include-path-regex "$INCLUDE_REGEX")
fi

set +e
schemathesis run "$REPO_ROOT/ui/openapi.json" \
  --url "$BASE_URL" \
  --phases examples,coverage,fuzzing \
  --max-examples "$MAX_EXAMPLES" \
  --workers 2 \
  --request-timeout 8 \
  --continue-on-failure \
  --checks not_a_server_error,status_code_conformance,content_type_conformance,response_schema_conformance \
  --exclude-path-regex "$EXCLUDE_REGEX" \
  "${EXTRA_ARGS[@]}" \
  -H "Cookie: $COOKIE_HEADER" \
  -H "X-Requested-With: Marquee" \
  -H "Origin: $BASE_URL" \
  --suppress-health-check all \
  | tee "$REPORT_PATH"
STATUS=${PIPESTATUS[0]}
set -e

echo "[fuzz-openapi] Report written to $REPORT_PATH (exit=$STATUS)"
exit "$STATUS"

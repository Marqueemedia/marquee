#!/usr/bin/env bash
# Local CI verification runner for Marquee v2.
# Mirrors `.github/workflows/ci-docker.yml` locally so failures are caught in seconds
# instead of waiting on GitHub Actions round-trips.
#
# Usage:
#   ./scripts/ci-check.sh [--mode pre-commit|pre-push|full] [--files-file <path>]
#                         [--skip-tests] [--skip-openapi] [--skip-trivy]
#
# Environment toggles:
#   MARQUEE_SKIP_HOOKS=1     Skip running from git hooks
#   MARQUEE_SKIP_TESTS=1     Skip cargo nextest in pre-push/full
#   MARQUEE_SKIP_OPENAPI=1   Skip OpenAPI/TypeScript parity check
#   MARQUEE_SKIP_TRIVY=1     Skip trivy filesystem scan
#   MARQUEE_BUILD_JOBS=4     Parallel build jobs for cargo nextest (default: 4)
#   TEST_POSTGRES_URL=...    If set, also run PostgreSQL 17 parity tests

set -euo pipefail

REPO_ROOT="$(git rev-parse --show-toplevel)"
cd "$REPO_ROOT"

# Ensure user-installed Rust, local binaries, and nvm Node are on PATH even in non-login shells.
for dir in "$HOME/.cargo/bin" "$HOME/.local/bin"; do
  if [ -d "$dir" ] && [[ ":$PATH:" != *":$dir:"* ]]; then
    PATH="$dir:$PATH"
  fi
done

if ! command -v npm >/dev/null 2>&1 && [ -d "$HOME/.nvm/versions/node" ]; then
  latest_node_bin="$(find "$HOME/.nvm/versions/node" -maxdepth 2 -type d -name bin 2>/dev/null | sort -V | tail -n 1 || true)"
  if [ -n "$latest_node_bin" ]; then
    PATH="$latest_node_bin:$PATH"
  fi
fi
export PATH

MODE="full"
FILES_FILE=""
SKIP_TESTS="${MARQUEE_SKIP_TESTS:-0}"
SKIP_OPENAPI="${MARQUEE_SKIP_OPENAPI:-0}"
SKIP_TRIVY="${MARQUEE_SKIP_TRIVY:-0}"
BUILD_JOBS="${MARQUEE_BUILD_JOBS:-4}"

while [ $# -gt 0 ]; do
  case "$1" in
    --mode)
      MODE="${2:-}"
      shift 2
      ;;
    --files-file)
      FILES_FILE="${2:-}"
      shift 2
      ;;
    --skip-tests)
      SKIP_TESTS=1
      shift
      ;;
    --skip-openapi)
      SKIP_OPENAPI=1
      shift
      ;;
    --skip-trivy)
      SKIP_TRIVY=1
      shift
      ;;
    -h|--help)
      sed -n '2,18p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

if [ -t 1 ]; then
  C_BLUE=$'\033[1;34m'
  C_GREEN=$'\033[1;32m'
  C_YELLOW=$'\033[1;33m'
  C_RED=$'\033[1;31m'
  C_RESET=$'\033[0m'
else
  C_BLUE=""
  C_GREEN=""
  C_YELLOW=""
  C_RED=""
  C_RESET=""
fi

step() {
  echo "${C_BLUE}==>${C_RESET} $*"
}

ok() {
  echo "${C_GREEN}✓${C_RESET} $*"
}

warn() {
  echo "${C_YELLOW}!${C_RESET} $*" >&2
}

fail() {
  echo "${C_RED}✗${C_RESET} $*" >&2
  exit 1
}

require_cmd() {
  local cmd="$1"
  local hint="$2"
  if ! command -v "$cmd" >/dev/null 2>&1; then
    fail "Required tool '$cmd' is not installed or not on PATH. ${hint}"
  fi
}

# Match `paths-ignore` in `.github/workflows/ci-docker.yml`.
is_ignored_path() {
  case "$1" in
    docs/*|reviews/*|*.md|docker/Dockerfile.ci|.github/workflows/ci-image.yml)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

CHANGED_FILES=()
RUN_ALL=0

collect_changed_files() {
  local raw=()
  if [ "$MODE" = "full" ]; then
    RUN_ALL=1
    return
  fi

  if [ "$MODE" = "pre-commit" ]; then
    while IFS= read -r f; do
      [ -n "$f" ] && raw+=("$f")
    done < <(git diff --cached --name-only --diff-filter=ACMR)
  elif [ -n "$FILES_FILE" ] && [ -f "$FILES_FILE" ]; then
    while IFS= read -r f; do
      [ -n "$f" ] && raw+=("$f")
    done < <(sort -u "$FILES_FILE")
  else
    local upstream=""
    upstream="$(git rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' 2>/dev/null || true)"
    if [ -n "$upstream" ]; then
      while IFS= read -r f; do
        [ -n "$f" ] && raw+=("$f")
      done < <(git diff --name-only "${upstream}...HEAD")
    else
      RUN_ALL=1
      return
    fi
  fi

  for f in "${raw[@]}"; do
    if ! is_ignored_path "$f"; then
      CHANGED_FILES+=("$f")
    fi
  done
}

matches_any() {
  if [ "$RUN_ALL" -eq 1 ]; then
    return 0
  fi
  local pattern f
  for f in "${CHANGED_FILES[@]}"; do
    for pattern in "$@"; do
      # shellcheck disable=SC2053
      if [[ "$f" == $pattern ]]; then
        return 0
      fi
    done
  done
  return 1
}

ensure_ui_deps() {
  require_cmd npm "Install Node.js / npm (v24+)."
  if [ ! -d "$REPO_ROOT/ui/node_modules" ]; then
    step "Installing UI dependencies (ui/node_modules missing)"
    (cd "$REPO_ROOT/ui" && npm ci)
  fi
}

run_pre_commit() {
  if [ "$RUN_ALL" -eq 0 ] && [ "${#CHANGED_FILES[@]}" -eq 0 ]; then
    ok "pre-commit: only docs/ignored files staged, skipping checks."
    exit 0
  fi

  if matches_any 'ui/*'; then
    ensure_ui_deps
    step "UI i18n check & TypeScript typecheck"
    (cd "$REPO_ROOT/ui" && npm run i18n:check && npm run typecheck)
    ok "UI pre-commit checks passed"
  fi

  if matches_any 'Cargo.toml' 'Cargo.lock' 'deny.toml'; then
    if command -v cargo-deny >/dev/null 2>&1; then
      step "cargo-deny offline check (bans, licenses, sources)"
      cargo deny --offline check bans licenses sources
      ok "cargo-deny offline check passed"
    else
      warn "cargo-deny not installed; skipping offline dependency check in pre-commit."
    fi
  fi

  ok "All pre-commit checks passed."
}

run_openapi_parity() {
  ensure_ui_deps
  local tmp_dir
  tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/marquee-openapi.XXXXXX")"
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp_dir'" RETURN

  step "OpenAPI & TypeScript schema parity"
  cargo run --locked -q -p marquee-server --bin marquee -- openapi -o "$tmp_dir/openapi.json"
  (cd "$REPO_ROOT/ui" && npx --no-install openapi-typescript "$tmp_dir/openapi.json" -o "$tmp_dir/schema.d.ts")

  local drift=0
  if ! diff -u "$REPO_ROOT/ui/openapi.json" "$tmp_dir/openapi.json" >/dev/null; then
    warn "ui/openapi.json is out of sync with marquee-server!"
    drift=1
  fi
  if ! diff -u "$REPO_ROOT/ui/src/api/schema.d.ts" "$tmp_dir/schema.d.ts" >/dev/null; then
    warn "ui/src/api/schema.d.ts is out of sync with ui/openapi.json!"
    drift=1
  fi

  if [ "$drift" -ne 0 ]; then
    fail "OpenAPI schema drift detected. Run: cargo run -p marquee-server -- openapi -o ui/openapi.json && (cd ui && npm run api:gen)"
  fi
  ok "OpenAPI & TypeScript schema parity verified"
}

run_pre_push_or_full() {
  if [ "$RUN_ALL" -eq 0 ] && [ "${#CHANGED_FILES[@]}" -eq 0 ]; then
    ok "No code/config changes to verify (docs/ignored paths only)."
    exit 0
  fi

  local start_ts
  start_ts="$(date +%s)"

  local need_ui=0
  local need_rust=0
  local need_deny=0
  local need_tests=0
  local need_openapi=0

  if matches_any 'ui/*'; then
    need_ui=1
  fi
  if matches_any 'crates/*' 'Cargo.toml' 'Cargo.lock' '.cargo/*'; then
    need_rust=1
  fi
  if matches_any 'crates/*' 'Cargo.toml' 'Cargo.lock' 'deny.toml'; then
    need_deny=1
  fi
  if matches_any 'crates/*' 'Cargo.toml' 'Cargo.lock' 'changelog.json' 'ui/package.json'; then
    need_tests=1
  fi
  if matches_any 'crates/marquee-server/*' 'crates/marquee-core/*' 'crates/marquee-domain/*' 'crates/marquee-integrations/*' 'Cargo.toml' 'ui/openapi.json' 'ui/src/api/schema.d.ts'; then
    need_openapi=1
  fi

  # 1. UI Audit, i18n, Unit Tests & Production Build
  if [ "$need_ui" -eq 1 ]; then
    ensure_ui_deps
    step "UI audit, i18n, unit tests & build"
    (
      cd "$REPO_ROOT/ui"
      npm audit --omit=dev --audit-level=high
      npm run i18n:check
      npm test
      npm run build
    )
    ok "UI checks passed"
  fi

  # 2. Rust Supply-Chain (cargo-deny)
  if [ "$need_deny" -eq 1 ]; then
    require_cmd cargo-deny "Install with: cargo install --locked cargo-deny"
    step "Rust supply-chain check (cargo-deny)"
    cargo deny check bans advisories sources licenses
    ok "cargo-deny passed"
  fi

  # 3. Filesystem Vulnerability & Secret Scan (Trivy)
  if [ "$SKIP_TRIVY" -ne 1 ]; then
    require_cmd trivy "Install Trivy v0.77.0 into ~/.local/bin/trivy"
    step "Security scan (trivy fs: vuln & secret)"
    trivy fs \
      --scanners vuln,secret \
      --severity CRITICAL,HIGH \
      --ignore-unfixed \
      --skip-dirs target \
      --skip-dirs ui/dist \
      --skip-dirs ui/node_modules \
      --skip-dirs node_modules \
      --exit-code 1 \
      .
    ok "Trivy filesystem scan passed"
  fi

  # 4. Rust Clippy & Rustdoc
  if [ "$need_rust" -eq 1 ]; then
    require_cmd cargo "Install Rust toolchain via rustup."
    step "Rust clippy (--workspace --all-targets -- -D warnings)"
    cargo clippy --workspace --all-targets -- -D warnings
    step "Rustdoc (RUSTDOCFLAGS=-D warnings)"
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
    ok "Rust clippy & rustdoc passed"
  fi

  # 5. Rust Nextest (SQLite)
  if [ "$need_tests" -eq 1 ] && [ "$SKIP_TESTS" -ne 1 ]; then
    require_cmd cargo-nextest "Install with: cargo install --locked cargo-nextest"
    step "Rust test suite (cargo nextest -P ci --build-jobs ${BUILD_JOBS})"
    cargo nextest run -P ci --build-jobs "$BUILD_JOBS" --workspace
    ok "Rust SQLite test suite passed"
  fi

  # 6. OpenAPI & TypeScript Schema Parity
  if [ "$need_openapi" -eq 1 ] && [ "$SKIP_OPENAPI" -ne 1 ]; then
    run_openapi_parity
  fi

  # 7. Optional PostgreSQL 17 Parity (when TEST_POSTGRES_URL is configured locally)
  if [ -n "${TEST_POSTGRES_URL:-}" ] && [ "$need_tests" -eq 1 ] && [ "$SKIP_TESTS" -ne 1 ]; then
    step "PostgreSQL 17 parity tests (TEST_POSTGRES_URL detected)"
    REQUIRE_POSTGRES_PARITY=true cargo nextest run -P ci --build-jobs "$BUILD_JOBS" -p marquee-db
    REQUIRE_POSTGRES_PARITY=true cargo nextest run -P ci --build-jobs "$BUILD_JOBS" -p marquee-core bootstrap_defaults_idempotent_on_postgres
    ok "PostgreSQL 17 parity tests passed"
  fi

  local elapsed
  elapsed=$(( $(date +%s) - start_ts ))
  ok "All local CI checks passed in ${elapsed}s."
}

collect_changed_files

case "$MODE" in
  pre-commit)
    run_pre_commit
    ;;
  pre-push|full)
    run_pre_push_or_full
    ;;
  *)
    fail "Invalid --mode '$MODE' (expected: pre-commit, pre-push, or full)"
    ;;
esac

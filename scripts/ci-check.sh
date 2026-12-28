#!/usr/bin/env bash
# Local CI verification runner for Marquee v2.
# Mirrors `.github/workflows/ci-docker.yml` locally so failures are caught in seconds
# instead of waiting on GitHub Actions round-trips.
#
# Usage:
#   ./scripts/ci-check.sh [--mode pre-commit|pre-push|full] [--files-file <path>]
#                         [--skip-tests] [--skip-openapi] [--skip-trivy] [--skip-pg]
#
# Environment toggles:
#   MARQUEE_SKIP_HOOKS=1     Skip running from git hooks
#   MARQUEE_SKIP_TESTS=1     Skip cargo nextest (SQLite + Postgres) in pre-push/full
#   MARQUEE_SKIP_PG=1        Skip local PostgreSQL parity tests
#   MARQUEE_SKIP_OPENAPI=1   Skip OpenAPI/TypeScript parity check
#   MARQUEE_SKIP_TRIVY=1     Skip trivy filesystem scan
#   MARQUEE_BUILD_JOBS=4          Parallel build jobs for cargo nextest (default: auto, 4..8)
#   MARQUEE_WAVE_WARN_LINES=1500  Warn when staged handwritten insertions reach this count
#   MARQUEE_WAVE_MAX_LINES=2500   Block commit when staged handwritten insertions reach this count
#   MARQUEE_WAVE_WARN_FILES=20    Warn when staged handwritten source files reach this count
#   MARQUEE_MAX_FILE_LINES=800    Warn when staged non-test source files exceed this line count
#   MARQUEE_ALLOW_LARGE_COMMIT=1  Bypass staged wave-size hard block (mechanical splits/renames)
#   TEST_POSTGRES_URL=...         Use an existing PostgreSQL instance instead of auto-starting an ephemeral local one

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
SKIP_PG="${MARQUEE_SKIP_PG:-0}"
SKIP_OPENAPI="${MARQUEE_SKIP_OPENAPI:-0}"
SKIP_TRIVY="${MARQUEE_SKIP_TRIVY:-0}"
default_build_jobs() {
  local cpus=""
  if command -v nproc >/dev/null 2>&1; then
    cpus="$(nproc 2>/dev/null || true)"
  elif command -v getconf >/dev/null 2>&1; then
    cpus="$(getconf _NPROCESSORS_ONLN 2>/dev/null || true)"
  fi
  if ! [[ "$cpus" =~ ^[0-9]+$ ]] || [ "$cpus" -le 0 ]; then
    cpus=4
  fi
  local jobs=$((cpus / 2))
  if [ "$jobs" -lt 4 ]; then
    jobs=4
  elif [ "$jobs" -gt 8 ]; then
    jobs=8
  fi
  printf '%s\n' "$jobs"
}

BUILD_JOBS="${MARQUEE_BUILD_JOBS:-$(default_build_jobs)}"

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
    --skip-pg)
      SKIP_PG=1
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
    docs/*|reviews/*|*.md|docker/Dockerfile.ci|.github/workflows/ci-image.yml|.githooks/*|scripts/ci-check.sh|scripts/audit-risk-tier.sh)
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

  local wave_warn_lines="${MARQUEE_WAVE_WARN_LINES:-1500}"
  local wave_max_lines="${MARQUEE_WAVE_MAX_LINES:-2500}"
  local wave_warn_files="${MARQUEE_WAVE_WARN_FILES:-20}"
  local staged_added=0
  local staged_files=0
  while IFS=$'\t' read -r added _deleted _path; do
    [ -z "${added:-}" ] && continue
    staged_files=$((staged_files + 1))
    if [ "$added" != "-" ]; then
      staged_added=$((staged_added + added))
    fi
  done < <(
    git diff --cached --numstat -- . \
      ':!ui/openapi.json' ':!ui/src/api/schema.d.ts' ':!Cargo.lock' \
      ':!ui/package-lock.json' ':!docs/*' ':!*.md' ':!changelog.json'
  )

  if [ "${MARQUEE_ALLOW_LARGE_COMMIT:-0}" != "1" ] && [ "$staged_added" -ge "$wave_max_lines" ]; then
    fail "Staged wave is too large (+${staged_added} handwritten lines across ${staged_files} files; max ${wave_max_lines}). Split into smaller vertical wave commits (<= 1,500-2,500 lines), or set MARQUEE_ALLOW_LARGE_COMMIT=1 for mechanical splits/renames."
  elif [ "$staged_added" -ge "$wave_warn_lines" ] || [ "$staged_files" -ge "$wave_warn_files" ]; then
    warn "Large staged wave (+${staged_added} handwritten lines across ${staged_files} files; warn at ${wave_warn_lines} lines / ${wave_warn_files} files). Ensure you ran a read-only diff review (marquee-wave-review) before committing."
  fi

  local max_file_lines="${MARQUEE_MAX_FILE_LINES:-800}"
  if ! [[ "$max_file_lines" =~ ^[0-9]+$ ]]; then
    max_file_lines=800
  fi
  local f staged_line_count
  while IFS= read -r f; do
    [ -z "$f" ] && continue
    case "$f" in
      crates/*/src/*.rs|ui/src/*.ts|ui/src/*.vue) ;;
      *) continue ;;
    esac
    case "$f" in
      */entities/*|*/migration/*|*/tests/*|*_tests.rs|*/tests.rs|ui/src/api/schema.d.ts|ui/src/__tests__/*|*.spec.ts)
        continue
        ;;
    esac
    if ! staged_line_count="$(git show ":$f" 2>/dev/null | wc -l)"; then
      continue
    fi
    staged_line_count="${staged_line_count//[[:space:]]/}"
    if [[ "$staged_line_count" =~ ^[0-9]+$ ]] && [ "$staged_line_count" -gt "$max_file_lines" ]; then
      warn "Oversized staged source file: ${f} (${staged_line_count} lines; threshold ${max_file_lines}). Consider extracting a cohesive submodule per AGENTS.md §3.3."
    fi
  done < <(git -c core.quotepath=false diff --cached --name-only --diff-filter=ACMR)

  if [ -x "$REPO_ROOT/scripts/audit-risk-tier.sh" ]; then
    local tier_summary=""
    if tier_summary="$("$REPO_ROOT/scripts/audit-risk-tier.sh" --staged --brief 2>/dev/null)" && [ -n "$tier_summary" ]; then
      step "$tier_summary"
    fi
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
  local verified_by_nextest="${1:-0}"
  ensure_ui_deps
  local tmp_dir
  tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/marquee-openapi.XXXXXX")"
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp_dir'" RETURN

  local drift=0
  local source_spec="$REPO_ROOT/ui/openapi.json"
  if [ "$verified_by_nextest" -eq 1 ]; then
    step "TypeScript schema parity (ui/openapi.json already verified by nextest)"
  else
    step "OpenAPI & TypeScript schema parity"
    cargo run --locked -q -p marquee-server --bin marquee -- openapi -o "$tmp_dir/openapi.json"
    source_spec="$tmp_dir/openapi.json"
    if ! diff -u "$REPO_ROOT/ui/openapi.json" "$tmp_dir/openapi.json" >/dev/null; then
      warn "ui/openapi.json is out of sync with marquee-server!"
      drift=1
    fi
  fi

  (cd "$REPO_ROOT/ui" && npx --no-install openapi-typescript "$source_spec" -o "$tmp_dir/schema.d.ts")

  if ! diff -u "$REPO_ROOT/ui/src/api/schema.d.ts" "$tmp_dir/schema.d.ts" >/dev/null; then
    warn "ui/src/api/schema.d.ts is out of sync with ui/openapi.json!"
    drift=1
  fi

  if [ "$drift" -ne 0 ]; then
    fail "OpenAPI schema drift detected. Run: cargo run -p marquee-server -- openapi -o ui/openapi.json && (cd ui && npm run api:gen)"
  fi
  ok "OpenAPI & TypeScript schema parity verified"
}

EPHEMERAL_PG_BIN=""
EPHEMERAL_PG_TMP=""
EPHEMERAL_PG_DATA=""
CI_BG_TMP=""
BG_PIDS=()
BG_NAMES=()
BG_LOGS=()

cleanup_ephemeral_pg() {
  if [ -n "$EPHEMERAL_PG_DATA" ] && [ -n "$EPHEMERAL_PG_BIN" ] && [ -x "$EPHEMERAL_PG_BIN/pg_ctl" ]; then
    "$EPHEMERAL_PG_BIN/pg_ctl" -D "$EPHEMERAL_PG_DATA" -m immediate stop >/dev/null 2>&1 || true
  fi
  if [ -n "$EPHEMERAL_PG_TMP" ] && [ -d "$EPHEMERAL_PG_TMP" ]; then
    rm -rf "$EPHEMERAL_PG_TMP"
  fi
  EPHEMERAL_PG_DATA=""
  EPHEMERAL_PG_TMP=""
}

cleanup_bg_jobs() {
  local pid
  if [ "${#BG_PIDS[@]}" -gt 0 ]; then
    for pid in "${BG_PIDS[@]}"; do
      kill "$pid" >/dev/null 2>&1 || true
    done
    for pid in "${BG_PIDS[@]}"; do
      wait "$pid" >/dev/null 2>&1 || true
    done
    BG_PIDS=()
    BG_NAMES=()
    BG_LOGS=()
  fi
  if [ -n "$CI_BG_TMP" ] && [ -d "$CI_BG_TMP" ]; then
    rm -rf "$CI_BG_TMP"
  fi
  CI_BG_TMP=""
}

cleanup_all() {
  cleanup_bg_jobs
  cleanup_ephemeral_pg
}
trap cleanup_all EXIT INT TERM

find_postgres_bin_dir() {
  if command -v initdb >/dev/null 2>&1 && command -v pg_ctl >/dev/null 2>&1; then
    dirname "$(command -v pg_ctl)"
    return 0
  fi
  if [ -d /usr/lib/postgresql ]; then
    local best=""
    best="$(find /usr/lib/postgresql -maxdepth 2 -type d -name bin 2>/dev/null | sort -V | tail -n 1 || true)"
    if [ -n "$best" ] && [ -x "$best/initdb" ] && [ -x "$best/pg_ctl" ]; then
      printf '%s\n' "$best"
      return 0
    fi
  fi
  return 1
}

pick_free_local_port() {
  if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'
  else
    printf '55439\n'
  fi
}

run_postgres_parity() {
  local pg_url="${TEST_POSTGRES_URL:-}"
  local started_ephemeral=0

  if [ -z "$pg_url" ]; then
    local pg_bin=""
    if ! pg_bin="$(find_postgres_bin_dir)"; then
      fail "PostgreSQL server binaries (initdb/pg_ctl) not found and TEST_POSTGRES_URL is unset. Install postgresql or pass --skip-pg."
    fi
    EPHEMERAL_PG_BIN="$pg_bin"
    EPHEMERAL_PG_TMP="$(mktemp -d "${TMPDIR:-/tmp}/marquee-pg.XXXXXX")"
    EPHEMERAL_PG_DATA="$EPHEMERAL_PG_TMP/data"
    local pg_log="$EPHEMERAL_PG_TMP/postgres.log"
    local pg_port
    pg_port="$(pick_free_local_port)"

    step "Starting ephemeral local PostgreSQL on 127.0.0.1:${pg_port}"
    "$pg_bin/initdb" -D "$EPHEMERAL_PG_DATA" -U marquee --auth=trust --no-sync >"$pg_log" 2>&1 || {
      cat "$pg_log" >&2 || true
      fail "Failed to initialize ephemeral local PostgreSQL cluster"
    }
    "$pg_bin/pg_ctl" -D "$EPHEMERAL_PG_DATA" -l "$pg_log" \
      -o "-h 127.0.0.1 -p ${pg_port} -k ${EPHEMERAL_PG_TMP} -c fsync=off -c synchronous_commit=off -c full_page_writes=off" \
      start >/dev/null 2>&1 || {
        cat "$pg_log" >&2 || true
        fail "Failed to start ephemeral local PostgreSQL"
      }
    "$pg_bin/createdb" -h 127.0.0.1 -p "$pg_port" -U marquee marquee_test
    pg_url="postgres://marquee@127.0.0.1:${pg_port}/marquee_test?sslmode=disable"
    started_ephemeral=1
  else
    step "PostgreSQL parity tests (using configured TEST_POSTGRES_URL)"
  fi

  # Use `--workspace -E ...` (not `-p`) so Cargo keeps the exact same unified feature
  # fingerprint as the full SQLite nextest run and avoids a 2+ minute recompile.
  TEST_POSTGRES_URL="$pg_url" REQUIRE_POSTGRES_PARITY=true \
    cargo nextest run -P ci --build-jobs "$BUILD_JOBS" --workspace \
      -E 'package(marquee-db)'
  TEST_POSTGRES_URL="$pg_url" REQUIRE_POSTGRES_PARITY=true \
    cargo nextest run -P ci --build-jobs "$BUILD_JOBS" --workspace \
      -E 'package(marquee-core) & test(bootstrap_defaults_idempotent_on_postgres)'
  TEST_POSTGRES_URL="$pg_url" REQUIRE_POSTGRES_PARITY=true \
    cargo nextest run -P ci --build-jobs "$BUILD_JOBS" --test-threads 1 --workspace \
      -E 'package(marquee-core) & (test(pg_concurrent_) | test(postgres_parity))' --no-tests=pass
  TEST_POSTGRES_URL="$pg_url" REQUIRE_POSTGRES_PARITY=true \
    cargo nextest run -P ci --build-jobs "$BUILD_JOBS" --workspace \
      -E 'package(marquee-server) & test(postgres_parity)'

  if [ "$started_ephemeral" -eq 1 ]; then
    cleanup_ephemeral_pg
  fi
  ok "PostgreSQL dual-DB parity tests passed"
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
  local need_pg=0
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
  if matches_any 'crates/marquee-db/*' 'crates/marquee-core/*' 'crates/marquee-domain/*' 'crates/marquee-arr-v3/*' 'crates/marquee-server/*' 'Cargo.toml' 'Cargo.lock'; then
    need_pg=1
  fi
  if matches_any 'crates/marquee-server/*' 'crates/marquee-core/*' 'crates/marquee-domain/*' 'crates/marquee-integrations/*' 'Cargo.toml' 'ui/openapi.json' 'ui/src/api/schema.d.ts'; then
    need_openapi=1
  fi

  # Validate required commands upfront so missing tools fail immediately.
  if [ "$need_ui" -eq 1 ]; then
    ensure_ui_deps
  fi
  if [ "$need_deny" -eq 1 ]; then
    require_cmd cargo-deny "Install with: cargo install --locked cargo-deny"
  fi
  if [ "$SKIP_TRIVY" -ne 1 ]; then
    require_cmd trivy "Install Trivy v0.77.0 into ~/.local/bin/trivy"
  fi
  if [ "$need_rust" -eq 1 ]; then
    require_cmd cargo "Install Rust toolchain via rustup."
  fi

  # Defer `vite build` on warm trees when Rust checks run so updating `ui/dist`
  # mtimes does not invalidate `rust-embed` right before clippy/doc/nextest.
  local defer_vite_build=0
  if [ "$need_ui" -eq 1 ] && [ "$need_rust" -eq 1 ] && [ -f "$REPO_ROOT/ui/dist/index.html" ]; then
    defer_vite_build=1
  fi

  CI_BG_TMP="$(mktemp -d "${TMPDIR:-/tmp}/marquee-ci-bg.XXXXXX")"
  BG_PIDS=()
  BG_NAMES=()
  BG_LOGS=()

  # 1-3. Run independent non-Rust checks in parallel with Rust clippy/doc.
  if [ "$need_ui" -eq 1 ]; then
    local ui_log="$CI_BG_TMP/ui.log"
    step "Starting in background: UI audit, i18n, unit tests & typecheck"
    (
      cd "$REPO_ROOT/ui"
      npm audit --omit=dev --audit-level=high
      npm run i18n:check
      npm test
      npm run typecheck
      if [ "$defer_vite_build" -eq 0 ]; then
        npx --no-install vite build
      fi
    ) >"$ui_log" 2>&1 &
    BG_PIDS+=("$!")
    BG_NAMES+=("UI checks")
    BG_LOGS+=("$ui_log")
  fi

  if [ "$need_deny" -eq 1 ]; then
    local deny_log="$CI_BG_TMP/cargo-deny.log"
    step "Starting in background: Rust supply-chain check (cargo-deny)"
    cargo deny check bans advisories sources licenses >"$deny_log" 2>&1 &
    BG_PIDS+=("$!")
    BG_NAMES+=("cargo-deny")
    BG_LOGS+=("$deny_log")
  fi

  if [ "$SKIP_TRIVY" -ne 1 ]; then
    local trivy_log="$CI_BG_TMP/trivy.log"
    step "Starting in background: Security scan (trivy fs: vuln & secret)"
    trivy fs \
      --scanners vuln,secret \
      --severity CRITICAL,HIGH \
      --ignore-unfixed \
      --skip-dirs target \
      --skip-dirs ui/dist \
      --skip-dirs ui/node_modules \
      --skip-dirs node_modules \
      --exit-code 1 \
      . >"$trivy_log" 2>&1 &
    BG_PIDS+=("$!")
    BG_NAMES+=("Trivy filesystem scan")
    BG_LOGS+=("$trivy_log")
  fi

  # 4. Rust Clippy & Rustdoc (foreground while background checks execute)
  if [ "$need_rust" -eq 1 ]; then
    step "Rust clippy (--workspace --all-targets -- -D warnings)"
    cargo clippy --workspace --all-targets -- -D warnings
    step "Rustdoc (RUSTDOCFLAGS=-D warnings)"
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
    ok "Rust clippy & rustdoc passed"
  fi

  # Reap parallel background checks before starting nextest / PG parity.
  local bg_failed=0
  local i pid name log rc
  for i in "${!BG_PIDS[@]}"; do
    pid="${BG_PIDS[$i]}"
    name="${BG_NAMES[$i]}"
    log="${BG_LOGS[$i]}"
    rc=0
    wait "$pid" || rc=$?
    if [ "$rc" -eq 0 ]; then
      ok "${name} passed"
    else
      warn "${name} failed (exit ${rc}):"
      cat "$log" >&2 || true
      bg_failed=1
    fi
  done
  BG_PIDS=()
  BG_NAMES=()
  BG_LOGS=()
  if [ -n "$CI_BG_TMP" ] && [ -d "$CI_BG_TMP" ]; then
    rm -rf "$CI_BG_TMP"
  fi
  CI_BG_TMP=""
  if [ "$bg_failed" -ne 0 ]; then
    fail "One or more parallel CI checks failed."
  fi

  # 5. Rust Nextest (SQLite)
  local openapi_verified_by_nextest=0
  if [ "$need_tests" -eq 1 ] && [ "$SKIP_TESTS" -ne 1 ]; then
    require_cmd cargo-nextest "Install with: cargo install --locked cargo-nextest"
    step "Rust test suite (cargo nextest -P ci --build-jobs ${BUILD_JOBS})"
    if [ "$SKIP_OPENAPI" -eq 1 ]; then
      cargo nextest run -P ci --build-jobs "$BUILD_JOBS" --workspace \
        -E 'not test(committed_openapi_json_matches_live_spec)'
    else
      cargo nextest run -P ci --build-jobs "$BUILD_JOBS" --workspace
      openapi_verified_by_nextest=1
    fi
    ok "Rust SQLite test suite passed"
  fi

  # 6. OpenAPI & TypeScript Schema Parity
  if [ "$need_openapi" -eq 1 ] && [ "$SKIP_OPENAPI" -ne 1 ]; then
    run_openapi_parity "$openapi_verified_by_nextest"
  fi

  # 7. Local PostgreSQL Dual-DB Parity (ephemeral temp instance if TEST_POSTGRES_URL is unset)
  if [ "$need_pg" -eq 1 ] && [ "$SKIP_TESTS" -ne 1 ] && [ "$SKIP_PG" -ne 1 ]; then
    run_postgres_parity
  fi

  # 8. Deferred UI production build (avoids invalidating `rust-embed` before Rust checks)
  if [ "$defer_vite_build" -eq 1 ]; then
    step "UI production build (vite build)"
    (cd "$REPO_ROOT/ui" && npx --no-install vite build)
    ok "UI production build passed"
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

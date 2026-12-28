#!/usr/bin/env bash
# Deterministic path-based review/audit risk-tier classifier for Marquee v2.
# Assigns Tier 1 (High Risk), Tier 2 (Standard), or Tier 3 (Lightweight) so
# wave reviews and incremental audits match subagent model depth and fan-out
# to the blast radius of touched files.
#
# Usage:
#   ./scripts/audit-risk-tier.sh [--brief] --staged
#   ./scripts/audit-risk-tier.sh [--brief] --working
#   ./scripts/audit-risk-tier.sh [--brief] --range <revspec>
#   ./scripts/audit-risk-tier.sh [--brief] <path> [<path> ...]

set -euo pipefail

BRIEF=0
MODE=""
RANGE=""
PATHS=()

while [ $# -gt 0 ]; do
  case "$1" in
    --brief)
      BRIEF=1
      shift
      ;;
    --staged)
      MODE="staged"
      shift
      ;;
    --working)
      MODE="working"
      shift
      ;;
    --range)
      MODE="range"
      RANGE="${2:-}"
      if [ -z "$RANGE" ]; then
        echo "Missing revspec for --range" >&2
        exit 2
      fi
      shift 2
      ;;
    -h|--help)
      sed -n '2,12p' "$0"
      exit 0
      ;;
    --)
      shift
      while [ $# -gt 0 ]; do
        PATHS+=("$1")
        shift
      done
      ;;
    *)
      PATHS+=("$1")
      shift
      ;;
  esac
done

collect_paths() {
  if [ "$MODE" = "staged" ]; then
    git -c core.quotepath=false diff --cached --name-only --diff-filter=ACMR
  elif [ "$MODE" = "working" ]; then
    {
      git -c core.quotepath=false diff HEAD --name-only --diff-filter=ACMR
      git -c core.quotepath=false ls-files --others --exclude-standard -- crates ui scripts .github
    } | sort -u
  elif [ "$MODE" = "range" ]; then
    git -c core.quotepath=false diff --name-only --diff-filter=ACMR "$RANGE"
  elif [ "${#PATHS[@]}" -gt 0 ]; then
    printf '%s\n' "${PATHS[@]}" | sort -u
  else
    git -c core.quotepath=false diff --cached --name-only --diff-filter=ACMR
  fi
}

# Echoes 1 (High Risk), 2 (Standard), or 3 (Lightweight).
classify_path() {
  local p="$1"
  p="${p#./}"

  # Generated artifacts, docs, changelog, and test-only files never elevate review tier.
  case "$p" in
    ui/openapi.json|ui/src/api/schema.d.ts|Cargo.lock|ui/package-lock.json|*.md|docs/*|changelog.json)
      echo 3
      return
      ;;
    */tests/*|*_tests.rs|*_test.rs|*/tests.rs|ui/src/__tests__/*|*.spec.ts)
      echo 3
      return
      ;;
  esac

  # Tier 1: Security/auth/IAM, backup control plane, DB migrations/pools/rollups,
  # destructive FS/scanner/importer/relocation, acquisition core, Arr v3, HTTP edge & SSRF.
  case "$p" in
    crates/marquee-core/src/auth/*|\
    crates/marquee-core/src/iam/*|\
    crates/marquee-core/src/external_auth/*|\
    crates/marquee-core/src/settings/auth*|\
    crates/marquee-core/src/settings/general*|\
    crates/marquee-core/src/system/backups/*|\
    crates/marquee-core/src/hooks.rs|\
    crates/marquee-core/src/crypto.rs|\
    crates/marquee-core/src/media_fs/*|\
    crates/marquee-core/src/importer/*|\
    crates/marquee-core/src/scanner/*|\
    crates/marquee-core/src/targets/relocation/*|\
    crates/marquee-core/src/catalog/merge.rs|\
    crates/marquee-core/src/artwork/storage.rs|\
    crates/marquee-core/src/artwork/proxy.rs|\
    crates/marquee-core/src/artwork/sidecar/*|\
    crates/marquee-core/src/acquisition/cdh/*|\
    crates/marquee-core/src/acquisition/grab/*|\
    crates/marquee-core/src/acquisition/history/*|\
    crates/marquee-core/src/acquisition/search/*|\
    crates/marquee-db/src/migration/*|\
    crates/marquee-db/src/pools/*|\
    crates/marquee-db/src/rollups/*|\
    crates/marquee-arr-v3/src/*|\
    crates/marquee-server/src/middleware/*|\
    crates/marquee-server/src/proxy/*|\
    crates/marquee-server/src/router/*|\
    crates/marquee-server/src/routes/security*|\
    crates/marquee-server/src/routes/auth*|\
    crates/marquee-server/src/routes/iam*|\
    crates/marquee-server/src/routes/settings/auth*|\
    crates/marquee-server/src/routes/system/backups*|\
    crates/marquee-server/src/routes/media_management/*|\
    crates/marquee-integrations/src/http/ssrf*|\
    crates/marquee-integrations/src/http/redact*|\
    crates/marquee-integrations/src/auth_providers/*)
      echo 1
      return
      ;;
  esac

  # Explicitly keep read-only/diagnostic core modules in Tier 3 before the Tier 2 catch-all.
  # Note: system/fs_browse.rs owns cap_std confined open/read/remove primitives and stays Tier 2.
  case "$p" in
    crates/marquee-core/src/read_models/*|\
    crates/marquee-core/src/system/health.rs|\
    crates/marquee-core/src/system/topology.rs|\
    crates/marquee-core/src/system/updates.rs|\
    crates/marquee-core/src/system/changelog.rs|\
    crates/marquee-core/src/system/logs.rs)
      echo 3
      return
      ;;
  esac

  # Tier 2: Standard backend services, domain logic, integration adapters, and stateful UI flows.
  case "$p" in
    crates/marquee-core/src/*|\
    crates/marquee-db/src/*|\
    crates/marquee-integrations/src/*|\
    crates/marquee-domain/src/*|\
    crates/marquee-server/src/*|\
    ui/src/views/settings/*|\
    ui/src/views/auth/*|\
    ui/src/views/activity/*|\
    ui/src/stores/auth.ts|\
    ui/src/lib/api.ts|\
    ui/src/lib/http.ts|\
    ui/src/composables/*)
      echo 2
      return
      ;;
  esac

  # Tier 3: Display views, components, locales, tests, docs, scripts, CI config.
  echo 3
}

is_non_test_source_file() {
  local p="${1#./}"
  case "$p" in
    crates/*/src/*.rs|ui/src/*.ts|ui/src/*.vue) ;;
    *) return 1 ;;
  esac
  case "$p" in
    */entities/*|*/migration/*|*/tests/*|*_tests.rs|*_test.rs|*/tests.rs|ui/src/api/schema.d.ts|ui/src/__tests__/*|*.spec.ts)
      return 1
      ;;
  esac
  return 0
}

T1_FILES=()
T2_FILES=()
T3_FILES=()
NON_TEST_LINES=0
SLICE_MAX_LINES="${MARQUEE_SLICE_MAX_LINES:-2500}"
if ! [[ "$SLICE_MAX_LINES" =~ ^[0-9]+$ ]]; then
  SLICE_MAX_LINES=2500
fi

RAW_PATHS="$(collect_paths)"
while IFS= read -r path; do
  [ -z "$path" ] && continue
  tier="$(classify_path "$path")"
  case "$tier" in
    1) T1_FILES+=("$path") ;;
    2) T2_FILES+=("$path") ;;
    *) T3_FILES+=("$path") ;;
  esac
  if is_non_test_source_file "$path" && [ -f "$path" ]; then
    file_lines="$(wc -l < "$path" 2>/dev/null || echo 0)"
    file_lines="${file_lines//[[:space:]]/}"
    if [[ "$file_lines" =~ ^[0-9]+$ ]]; then
      NON_TEST_LINES=$((NON_TEST_LINES + file_lines))
    fi
  fi
done <<< "$RAW_PATHS"

T1_COUNT="${#T1_FILES[@]}"
T2_COUNT="${#T2_FILES[@]}"
T3_COUNT="${#T3_FILES[@]}"
TOTAL=$((T1_COUNT + T2_COUNT + T3_COUNT))

if [ "$TOTAL" -eq 0 ]; then
  if [ "$BRIEF" -eq 1 ]; then
    echo "Review tier: none (0 files)"
  else
    echo "No matching files to classify."
  fi
  exit 0
fi

if [ "$T1_COUNT" -gt 0 ]; then
  OVERALL="Tier 1 (High Risk)"
  SUBAGENT_BRIEF="pro/inherit (deep)"
  GUIDANCE="Use Model='pro' (or 'inherit') for marquee-wave-review; reserve 2-4 focused auditors only for multi-seam Tier 1 audits."
elif [ "$T2_COUNT" -gt 0 ]; then
  OVERALL="Tier 2 (Standard)"
  SUBAGENT_BRIEF="flash (escalate on C/H)"
  GUIDANCE="Use 1 research subagent with Model='flash'; escalate to Model='pro' only if it flags a Critical/High security, RBAC, or concurrency seam."
else
  OVERALL="Tier 3 (Lightweight)"
  SUBAGENT_BRIEF="flash_lite or CI-only"
  GUIDANCE="Skip subagent review for small waves (<300 insertions) and rely on CI + static guards + Vitest; for larger Tier 3 waves use 1 Model='flash_lite'/'flash' pass."
fi

if [ "$BRIEF" -eq 1 ]; then
  echo "Review tier: ${OVERALL} — ${T1_COUNT} T1, ${T2_COUNT} T2, ${T3_COUNT} T3 | Subagent: ${SUBAGENT_BRIEF}"
  exit 0
fi

print_group() {
  local label="$1"
  shift
  local count="$#"
  if [ "$count" -eq 0 ]; then
    return
  fi
  echo "${label} (${count}):"
  local shown=0
  local item
  for item in "$@"; do
    if [ "$shown" -ge 15 ]; then
      echo "  ... ($((count - shown)) more)"
      break
    fi
    echo "  - ${item}"
    shown=$((shown + 1))
  done
}

echo "Overall: ${OVERALL}"
echo "Counts:  ${T1_COUNT} Tier 1, ${T2_COUNT} Tier 2, ${T3_COUNT} Tier 3 (${TOTAL} total)"
echo "Budget:  ${NON_TEST_LINES} non-test source lines (slice ceiling: ${SLICE_MAX_LINES})"
if [ "$NON_TEST_LINES" -gt "$SLICE_MAX_LINES" ]; then
  echo "Warning: Slice exceeds ${SLICE_MAX_LINES} non-test lines (${NON_TEST_LINES}) — split into sub-slices (A/B) before spawning auditors."
fi
echo "Routing: ${GUIDANCE}"
if [ "$T1_COUNT" -gt 0 ]; then
  print_group "Tier 1 (High Risk)" "${T1_FILES[@]}"
fi
if [ "$T2_COUNT" -gt 0 ]; then
  print_group "Tier 2 (Standard)" "${T2_FILES[@]}"
fi
if [ "$T3_COUNT" -gt 0 ]; then
  print_group "Tier 3 (Lightweight)" "${T3_FILES[@]}"
fi
exit 0

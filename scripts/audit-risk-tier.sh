#!/usr/bin/env bash
# Deterministic vertical-slice risk classifier, steady-state Audit Gate dashboard,
# and zero-token subagent context packer for Marquee v2 (Audit System v2).
#
# Pure Bash + awk + git (zero Python/Node runtime dependency; runs in bare CI containers).
#
# Usage:
#   # 1. Path & Diff Risk Classification (backward-compatible with git hooks):
#   ./scripts/audit-risk-tier.sh [--brief] --staged
#   ./scripts/audit-risk-tier.sh [--brief] --working
#   ./scripts/audit-risk-tier.sh [--brief] --range <revspec>
#   ./scripts/audit-risk-tier.sh [--brief] <path_or_dir> [<path_or_dir> ...]
#
#   # 2. Steady-State Per-Slice Audit Gate Dashboard & Manifest Self-Check:
#   ./scripts/audit-risk-tier.sh [--brief] --status
#   ./scripts/audit-risk-tier.sh --verify-manifest
#
#   # 3. Zero-Token Pre-Packed Subagent Brief Generators (cuts subagent turns from ~20 to 2-4):
#   ./scripts/audit-risk-tier.sh --wave-brief [--out <file>]
#   ./scripts/audit-risk-tier.sh --slice-brief <slice_id> [--base <rev>] [--out <file>]
#   ./scripts/audit-risk-tier.sh --feature-brief <base_rev> [--spec <tech_spec.md>] [--out <file>]

set -euo pipefail

REPO_ROOT="$(git rev-parse --show-toplevel)"
cd "$REPO_ROOT"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [ -n "${MARQUEE_AUDIT_SLICES_TSV:-}" ]; then
  MANIFEST="$MARQUEE_AUDIT_SLICES_TSV"
elif [ -f "$SCRIPT_DIR/audit-slices.tsv" ]; then
  MANIFEST="$SCRIPT_DIR/audit-slices.tsv"
else
  MANIFEST="$REPO_ROOT/scripts/audit-slices.tsv"
fi

if [ ! -f "$MANIFEST" ]; then
  echo "Missing slice manifest: $MANIFEST" >&2
  exit 2
fi

BRIEF=0
MODE=""
RANGE=""
TARGET_SLICE=""
BASE_REV=""
SPEC_DOC=""
OUT_FILE=""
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
    --status)
      MODE="status"
      shift
      ;;
    --verify-manifest)
      MODE="verify-manifest"
      shift
      ;;
    --wave-brief)
      MODE="wave-brief"
      shift
      ;;
    --slice-brief)
      MODE="slice-brief"
      TARGET_SLICE="${2:-}"
      if [ -z "$TARGET_SLICE" ]; then
        echo "Missing <slice_id> for --slice-brief" >&2
        exit 2
      fi
      shift 2
      ;;
    --feature-brief)
      MODE="feature-brief"
      BASE_REV="${2:-}"
      if [ -z "$BASE_REV" ]; then
        echo "Missing <base_rev> for --feature-brief" >&2
        exit 2
      fi
      shift 2
      ;;
    --base)
      BASE_REV="${2:-}"
      if [ -z "$BASE_REV" ]; then
        echo "Missing <rev> for --base" >&2
        exit 2
      fi
      shift 2
      ;;
    --spec)
      SPEC_DOC="${2:-}"
      if [ -z "$SPEC_DOC" ]; then
        echo "Missing <path> for --spec" >&2
        exit 2
      fi
      shift 2
      ;;
    --out)
      OUT_FILE="${2:-}"
      if [ -z "$OUT_FILE" ]; then
        echo "Missing <file> for --out" >&2
        exit 2
      fi
      shift 2
      ;;
    -h|--help)
      sed -n '2,21p' "$0"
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

SLICE_MAX_LINES="${MARQUEE_SLICE_MAX_LINES:-2500}"
if ! [[ "$SLICE_MAX_LINES" =~ ^[0-9]+$ ]]; then
  SLICE_MAX_LINES=2500
fi

T1_SLICE_GATE="${MARQUEE_T1_SLICE_GATE_LINES:-400}"
T1_SLICE_WARN="${MARQUEE_T1_SLICE_WARN_LINES:-250}"
T1_SLICE_FILES_GATE="${MARQUEE_T1_SLICE_GATE_FILES:-10}"
T1_TOTAL_GATE="${MARQUEE_T1_TOTAL_GATE_LINES:-900}"
T1_TOTAL_WARN="${MARQUEE_T1_TOTAL_WARN_LINES:-600}"
T1_COMMITS_GATE="${MARQUEE_T1_GATE_COMMITS:-4}"

T2_SLICE_GATE="${MARQUEE_T2_SLICE_GATE_LINES:-1200}"
T2_SLICE_WARN="${MARQUEE_T2_SLICE_WARN_LINES:-800}"
T2_TOTAL_GATE="${MARQUEE_T2_TOTAL_GATE_LINES:-2500}"
T2_TOTAL_WARN="${MARQUEE_T2_TOTAL_WARN_LINES:-1800}"

is_generated_or_doc_path() {
  local p="${1#./}"
  case "$p" in
    ui/openapi.json|ui/src/api/schema.d.ts|Cargo.lock|ui/package-lock.json|*.md|docs/*|changelog.json|*/entities/*)
      return 0
      ;;
  esac
  return 1
}

is_test_only_path() {
  local p="${1#./}"
  case "$p" in
    */tests/*|*_tests.rs|*_test.rs|*/tests.rs|ui/src/__tests__/*|*.spec.ts)
      return 0
      ;;
  esac
  return 1
}

is_critical_zero_threshold_seam() {
  local p="${1#./}"
  case "$p" in
    crates/marquee-db/src/migration/*|\
    crates/marquee-core/src/system/backups/*|\
    crates/marquee-core/src/crypto.rs)
      return 0
      ;;
  esac
  return 1
}

is_countable_prod_file() {
  local p="${1#./}"
  if is_generated_or_doc_path "$p" || is_test_only_path "$p"; then
    return 1
  fi
  case "$p" in
    */migration/*) return 1 ;;
    crates/*/src/*.rs|crates/*/data/*.json|ui/src/*.ts|ui/src/*.vue) return 0 ;;
  esac
  return 1
}

is_handwritten_audit_diff_path() {
  local p="${1#./}"
  if is_generated_or_doc_path "$p"; then
    return 1
  fi
  case "$p" in
    crates/*/src/*.rs|crates/*/data/*.json|ui/src/*.ts|ui/src/*.vue) return 0 ;;
  esac
  return 1
}

# Prints "<prod_lines> <inline_test_lines> <total_lines>" for a file on disk.
# Strips `#[cfg(test)]` / `#[cfg(all(test,...))]` blocks cleanly in Rust files.
count_file_lines() {
  local f="${1#./}"
  if [ ! -f "$f" ]; then
    echo "0 0 0"
    return
  fi
  case "$f" in
    *.rs)
      awk '
        BEGIN { prod=0; test_lines=0; total=0; in_cfg_test=0; waiting_body=0; depth=0 }
        {
          total++
          line=$0
          if (!in_cfg_test && !waiting_body) {
            if (line ~ /^[[:space:]]*#\[cfg\((test([[:space:],\)]|$)|all\([[:space:]]*test([[:space:],\)]|$))/) {
              waiting_body=1
              test_lines++
              next
            }
            prod++
          } else if (waiting_body) {
            test_lines++
            if (line ~ /^[[:space:]]*#/ || line ~ /^[[:space:]]*\/\// || line ~ /^[[:space:]]*$/) {
              next
            }
            clean = line
            gsub(/\\./, "", clean)
            gsub(/"[^"]*"/, "\"\"", clean)
            sub(/\/\/.*$/, "", clean)
            opens = gsub(/\{/, "{", clean)
            closes = gsub(/\}/, "}", clean)
            if (opens > 0) {
              depth = opens - closes
              if (depth > 0) {
                in_cfg_test=1
                waiting_body=0
              } else {
                waiting_body=0
              }
            } else if (clean ~ /;[[:space:]]*$/) {
              waiting_body=0
            }
          } else {
            test_lines++
            clean = line
            gsub(/\\./, "", clean)
            gsub(/"[^"]*"/, "\"\"", clean)
            sub(/\/\/.*$/, "", clean)
            opens = gsub(/\{/, "{", clean)
            closes = gsub(/\}/, "}", clean)
            depth += (opens - closes)
            if (depth <= 0) {
              in_cfg_test=0
              depth=0
            }
          }
        }
        END { printf "%d %d %d\n", prod, test_lines, total }
      ' "$f"
      ;;
    *)
      local n
      n="$(wc -l < "$f" 2>/dev/null || echo 0)"
      n="${n//[[:space:]]/}"
      echo "${n:-0} 0 ${n:-0}"
      ;;
  esac
}

# Batch-resolves input paths (one per line on stdin) against $MANIFEST.
# Output per path: "<path>\t<slice_id>\t<effective_tier>\t<slice_tier>"
map_paths_to_slices() {
  awk -F'\t' -v manifest="$MANIFEST" '
    function glob_to_ere(g,   r, i, c) {
      r = "^"
      for (i = 1; i <= length(g); i++) {
        c = substr(g, i, 1)
        if (c == "*") {
          r = r ".*"
        } else if (c == "?") {
          r = r "."
        } else if (c ~ /[\.\+\^\$\(\)\[\]\{\}\|\\]/) {
          r = r "\\" c
        } else {
          r = r c
        }
      }
      return r "$"
    }
    function is_tier3_override(p) {
      if (p ~ /^(ui\/openapi\.json|ui\/src\/api\/schema\.d\.ts|Cargo\.lock|ui\/package-lock\.json|changelog\.json)$/) return 1
      if (p ~ /\.md$/ || p ~ /^docs\// || p ~ /\/entities\//) return 1
      if (p ~ /\/tests\// || p ~ /_tests\.rs$/ || p ~ /_test\.rs$/ || p ~ /\/tests\.rs$/) return 1
      if (p ~ /^ui\/src\/__tests__\// || p ~ /\.spec\.ts$/) return 1
      return 0
    }
    BEGIN {
      ns = 0
      while ((getline line < manifest) > 0) {
        if (line ~ /^[[:space:]]*#/ || line ~ /^[[:space:]]*$/) continue
        n = split(line, cols, "\t")
        if (n < 3) continue
        ns++
        sid[ns] = cols[1]
        stier[ns] = cols[2]
        np = split(cols[3], globs, ",")
        pcount[ns] = np
        for (j = 1; j <= np; j++) {
          gsub(/^[[:space:]]+|[[:space:]]+$/, "", globs[j])
          regex[ns, j] = glob_to_ere(globs[j])
        }
      }
      close(manifest)
    }
    {
      p = $0
      sub(/^\.\//, "", p)
      if (p == "") next
      matched_sid = "unmapped"
      matched_tier = 3
      for (i = 1; i <= ns; i++) {
        for (j = 1; j <= pcount[i]; j++) {
          if (p ~ regex[i, j]) {
            matched_sid = sid[i]
            matched_tier = stier[i] + 0
            i = ns + 1
            break
          }
        }
      }
      eff_tier = is_tier3_override(p) ? 3 : matched_tier
      printf "%s\t%s\t%d\t%d\n", p, matched_sid, eff_tier, matched_tier
    }
  '
}

expand_input_paths() {
  local item clean
  for item in "$@"; do
    clean="${item#./}"
    clean="${clean%/}"
    if [ -d "$clean" ]; then
      find "$clean" -type f \
        ! -path '*/target/*' \
        ! -path '*/node_modules/*' \
        ! -path '*/dist/*'
    else
      printf '%s\n' "$clean"
    fi
  done
}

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
    expand_input_paths "${PATHS[@]}" | sed 's#^\./##' | sort -u
  else
    git -c core.quotepath=false diff --cached --name-only --diff-filter=ACMR
  fi
}

# Computes "<added> <deleted> <t1_changed_lines> <critical_seam_hits>" for diff modes.
measure_diff_volume_for_mode() {
  local tmp_numstat
  tmp_numstat="$(mktemp "${TMPDIR:-/tmp}/marquee-numstat.XXXXXX")"
  if [ "$MODE" = "staged" ]; then
    git -c core.quotepath=false diff --cached --numstat -- . > "$tmp_numstat"
  elif [ "$MODE" = "working" ] || [ "$MODE" = "wave-brief" ]; then
    git -c core.quotepath=false diff HEAD --numstat -- . > "$tmp_numstat"
    while IFS= read -r uf; do
      [ -z "$uf" ] && continue
      if [ -f "$uf" ]; then
        local ul
        ul="$(wc -l < "$uf" 2>/dev/null || echo 0)"
        printf '%s\t0\t%s\n' "${ul//[[:space:]]/}" "$uf" >> "$tmp_numstat"
      fi
    done < <(git -c core.quotepath=false ls-files --others --exclude-standard -- crates ui)
  elif [ "$MODE" = "range" ]; then
    git -c core.quotepath=false diff --numstat "$RANGE" -- . > "$tmp_numstat"
  fi

  local total_add=0 total_del=0 t1_changed=0 crit_hits=0
  if [ -s "$tmp_numstat" ]; then
    while IFS=$'\t' read -r add del path eff_tier; do
      [ -z "${path:-}" ] && continue
      if is_generated_or_doc_path "$path"; then
        continue
      fi
      [[ "$add" =~ ^[0-9]+$ ]] || add=0
      [[ "$del" =~ ^[0-9]+$ ]] || del=0
      total_add=$((total_add + add))
      total_del=$((total_del + del))
      if [ "$eff_tier" -eq 1 ]; then
        t1_changed=$((t1_changed + add + del))
      fi
      if is_critical_zero_threshold_seam "$path"; then
        crit_hits=$((crit_hits + 1))
      fi
    done < <(
      awk -F'\t' 'NF>=3 {print $3}' "$tmp_numstat" | map_paths_to_slices | \
      awk -F'\t' 'NR==FNR {tier[$1]=$3; next} NF>=3 {printf "%s\t%s\t%s\t%d\n", $1, $2, $3, tier[$3]+0}' - "$tmp_numstat"
    )
  fi
  rm -f "$tmp_numstat"
  echo "$total_add $total_del $t1_changed $crit_hits"
}

# Resolves baseline SHA for a given slice_id.
resolve_slice_baseline() {
  local slice_id="$1"
  local sha=""
  local escaped_id
  escaped_id="$(printf '%s' "$slice_id" | sed 's/[.[\*^$()+?{|]/\\&/g')"
  sha="$(git log -1 --extended-regexp --regexp-ignore-case \
    --grep="^[[:space:]]*Audit-Slices:.*([[:space:],:]|\[)(${escaped_id}|all)($|[][:space:],])" \
    --format=%H 2>/dev/null || true)"
  if [ -z "$sha" ]; then
    sha="$(git log -1 --format=%H --grep='^chore(audit):' 2>/dev/null || true)"
  fi
  if [ -z "$sha" ]; then
    if git rev-parse --verify --quiet cf8882a >/dev/null 2>&1; then
      sha="$(git rev-parse cf8882a)"
    else
      sha="$(git rev-list --max-parents=0 HEAD | head -n 1)"
    fi
  fi
  printf '%s\n' "$sha"
}

lookup_slice_field() {
  local target="$1"
  local col="$2"
  awk -F'\t' -v s="$target" -v c="$col" '
    $0 !~ /^[[:space:]]*#/ && $1 == s { print $c; exit }
  ' "$MANIFEST"
}

# ==============================================================================
# MODE: --status (Per-Slice Steady-State Audit Gate Dashboard)
# ==============================================================================
run_status_mode() {
  local slice_ids=()
  local slice_tiers=()
  while IFS=$'\t' read -r sid stier _rest; do
    [[ -z "${sid:-}" || "$sid" =~ ^[[:space:]]*# ]] && continue
    slice_ids+=("$sid")
    slice_tiers+=("$stier")
  done < "$MANIFEST"

  # Cache unique baseline SHAs so git diff runs once per distinct baseline SHA.
  declare -A base_for_slice=()
  declare -A unique_bases=()
  local sid bsha
  for sid in "${slice_ids[@]}"; do
    bsha="$(resolve_slice_baseline "$sid")"
    base_for_slice["$sid"]="$bsha"
    unique_bases["$bsha"]=1
  done

  local tmp_dir
  tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/marquee-audit-status.XXXXXX")"
  trap "rm -rf '$tmp_dir'" EXIT

  # Untracked handwritten files count toward working-tree dirty delta.
  git -c core.quotepath=false ls-files --others --exclude-standard -- crates ui > "$tmp_dir/untracked.txt"

  for bsha in "${!unique_bases[@]}"; do
    # Diff from baseline directly against working tree (includes both committed base..HEAD and uncommitted edits).
    git -c core.quotepath=false diff --numstat "$bsha" -- . > "$tmp_dir/numstat_${bsha}.txt"
    while IFS= read -r uf; do
      [ -z "$uf" ] && continue
      if [ -f "$uf" ]; then
        local ul
        ul="$(wc -l < "$uf" 2>/dev/null || echo 0)"
        printf '%s\t0\t%s\n' "${ul//[[:space:]]/}" "$uf" >> "$tmp_dir/numstat_${bsha}.txt"
      fi
    done < "$tmp_dir/untracked.txt"

    awk -F'\t' 'NF>=3 {print $3}' "$tmp_dir/numstat_${bsha}.txt" | sort -u | map_paths_to_slices > "$tmp_dir/map_${bsha}.txt"
  done

  declare -A s_add=() s_del=() s_files=() s_crit=() s_state=()
  local t1_total_add=0 t2_total_add=0
  local tripped_reasons=()
  local warn_reasons=()

  local idx
  for idx in "${!slice_ids[@]}"; do
    sid="${slice_ids[$idx]}"
    local stier="${slice_tiers[$idx]}"
    bsha="${base_for_slice[$sid]}"
    local add_sum=0 del_sum=0 f_cnt=0 crit_cnt=0

    while IFS=$'\t' read -r a d p mapped_sid eff_tier; do
      [ -z "${p:-}" ] && continue
      [ "$mapped_sid" != "$sid" ] && continue
      if ! is_handwritten_audit_diff_path "$p"; then
        continue
      fi
      if is_test_only_path "$p"; then
        continue
      fi
      [[ "$a" =~ ^[0-9]+$ ]] || a=0
      [[ "$d" =~ ^[0-9]+$ ]] || d=0
      add_sum=$((add_sum + a))
      del_sum=$((del_sum + d))
      f_cnt=$((f_cnt + 1))
      if is_critical_zero_threshold_seam "$p"; then
        crit_cnt=$((crit_cnt + 1))
      fi
    done < <(
      awk -F'\t' '
        NR==FNR { ms[$1]=$2; et[$1]=$3; next }
        NF>=3 { printf "%s\t%s\t%s\t%s\t%d\n", $1, $2, $3, ms[$3], et[$3]+0 }
      ' "$tmp_dir/map_${bsha}.txt" "$tmp_dir/numstat_${bsha}.txt"
    )

    s_add["$sid"]=$add_sum
    s_del["$sid"]=$del_sum
    s_files["$sid"]=$f_cnt
    s_crit["$sid"]=$crit_cnt

    local st="CLEAN"
    if [ "$crit_cnt" -gt 0 ]; then
      st="TRIPPED(seam)"
      tripped_reasons+=("${sid} (+${add_sum}/-${del_sum}L, touched zero-threshold migration/backup/crypto seam)")
    elif [ "$stier" -eq 1 ]; then
      t1_total_add=$((t1_total_add + add_sum))
      if [ "$add_sum" -ge "$T1_SLICE_GATE" ] || [ "$f_cnt" -ge "$T1_SLICE_FILES_GATE" ]; then
        st="TRIPPED"
        tripped_reasons+=("${sid} (+${add_sum}L across ${f_cnt} T1 files >= ${T1_SLICE_GATE}L/${T1_SLICE_FILES_GATE}f)")
      elif [ "$add_sum" -ge "$T1_SLICE_WARN" ]; then
        st="WARN"
        warn_reasons+=("${sid} (+${add_sum}L / ${T1_SLICE_GATE}L T1 gate)")
      elif [ "$f_cnt" -gt 0 ]; then
        st="dirty"
      fi
    elif [ "$stier" -eq 2 ]; then
      t2_total_add=$((t2_total_add + add_sum))
      if [ "$add_sum" -ge "$T2_SLICE_GATE" ]; then
        st="TRIPPED"
        tripped_reasons+=("${sid} (+${add_sum}L >= ${T2_SLICE_GATE}L T2 gate)")
      elif [ "$add_sum" -ge "$T2_SLICE_WARN" ]; then
        st="WARN"
        warn_reasons+=("${sid} (+${add_sum}L / ${T2_SLICE_GATE}L T2 gate)")
      elif [ "$f_cnt" -gt 0 ]; then
        st="dirty"
      fi
    else
      if [ "$f_cnt" -gt 0 ]; then
        st="exempt"
      fi
    fi
    s_state["$sid"]="$st"
  done

  if [ "$t1_total_add" -ge "$T1_TOTAL_GATE" ]; then
    tripped_reasons+=("Combined Tier 1 additions +${t1_total_add}L >= ${T1_TOTAL_GATE}L")
  elif [ "$t1_total_add" -ge "$T1_TOTAL_WARN" ]; then
    warn_reasons+=("Combined Tier 1 additions +${t1_total_add}L / ${T1_TOTAL_GATE}L")
  fi

  if [ "$t2_total_add" -ge "$T2_TOTAL_GATE" ]; then
    tripped_reasons+=("Combined Tier 2 additions +${t2_total_add}L >= ${T2_TOTAL_GATE}L")
  elif [ "$t2_total_add" -ge "$T2_TOTAL_WARN" ]; then
    warn_reasons+=("Combined Tier 2 additions +${t2_total_add}L / ${T2_TOTAL_GATE}L")
  fi

  local gate_verdict="CLEAN"
  if [ "${#tripped_reasons[@]}" -gt 0 ]; then
    gate_verdict="GATE TRIPPED"
  elif [ "${#warn_reasons[@]}" -gt 0 ]; then
    gate_verdict="HEADS-UP"
  fi

  if [ "$BRIEF" -eq 1 ]; then
    if [ "$gate_verdict" = "GATE TRIPPED" ]; then
      echo "Audit HUD: GATE TRIPPED (T1:+${t1_total_add}L, T2:+${t2_total_add}L) — ${tripped_reasons[0]} (run ./scripts/audit-risk-tier.sh --status before starting next feature)"
    elif [ "$gate_verdict" = "HEADS-UP" ]; then
      echo "Audit HUD: HEADS-UP (T1:+${t1_total_add}L, T2:+${t2_total_add}L) — ${warn_reasons[0]}"
    else
      echo "Audit HUD: CLEAN (T1:+${t1_total_add}/${T1_TOTAL_GATE}L, T2:+${t2_total_add}/${T2_TOTAL_GATE}L dirty across 19 slices)"
    fi
    return 0
  fi

  echo "=== Marquee v2 Steady-State Audit Gate Status ==="
  echo "Verdict:      ${gate_verdict}"
  echo "Tier 1 Pool:  +${t1_total_add} / ${T1_TOTAL_GATE} added prod lines (per-slice gate: +${T1_SLICE_GATE}L or ${T1_SLICE_FILES_GATE} files; migration/backup/crypto = 1L)"
  echo "Tier 2 Pool:  +${t2_total_add} / ${T2_TOTAL_GATE} added prod lines (per-slice gate: +${T2_SLICE_GATE}L)"
  echo ""
  printf "%-38s | %-4s | %-10s | %-15s | %-5s | %-13s\n" "Slice ID" "Tier" "Base" "Dirty (+ / -)" "Files" "Status"
  printf "%-38s-+-%-4s-+-%-10s-+-%-15s-+-%-5s-+-%-13s\n" "--------------------------------------" "----" "----------" "---------------" "-----" "-------------"

  for idx in "${!slice_ids[@]}"; do
    sid="${slice_ids[$idx]}"
    local stier="${slice_tiers[$idx]}"
    local short_base
    short_base="$(git rev-parse --short=7 "${base_for_slice[$sid]}" 2>/dev/null || echo "${base_for_slice[$sid]:0:7}")"
    local delta_str="+${s_add[$sid]} / -${s_del[$sid]}"
    printf "%-38s | T%-3s | %-10s | %-15s | %5d | %-13s\n" \
      "$sid" "$stier" "$short_base" "$delta_str" "${s_files[$sid]}" "${s_state[$sid]}"
  done

  if [ "${#tripped_reasons[@]}" -gt 0 ]; then
    echo ""
    echo "Gate Triggers (audit dirty slices before starting a NEW feature; do NOT pause mid-feature):"
    local r
    for r in "${tripped_reasons[@]}"; do
      echo "  [!] $r"
    done
  fi
  if [ "${#warn_reasons[@]}" -gt 0 ]; then
    echo ""
    echo "Approaching Thresholds:"
    local w
    for w in "${warn_reasons[@]}"; do
      echo "  [~] $w"
    done
  fi
}

# ==============================================================================
# HELPER: Emit Static-Guard Exemption Block (Saves Subagent Turns & Tokens)
# ==============================================================================
emit_static_guard_exemption_block() {
  cat <<'EOF'
## Zero-Token Static Guard Stamp (FORBIDDEN TO RE-CHECK)

Deterministic local CI guards ALREADY enforce all mechanical invariants below.
**Do NOT spend turns, greps, or thinking tokens checking:**
1. 6-crate 1-way Cargo DAG or `openssl-sys` / `native-tls` / `serde_yaml` bans (`cargo deny`).
2. Core-vs-Sidecar module/entity import boundaries (`sidecar_boundaries.rs`).
3. Raw `reqwest` usage inside `marquee-core` (`sidecar_boundaries.rs`).
4. Multiple `acquire_tx_advisory_locks` calls inside a single `write_tx` (`sidecar_boundaries.rs`).
5. Blocking `std::fs::*` or `std::thread::sleep` inside `async fn` (`sidecar_boundaries.rs`).
6. Legacy locked `.write_tx(...)` vs `.write_tx_retry(...)` ratchets (`sidecar_boundaries.rs`).
7. Rust `//!` module header presence (`sidecar_boundaries.rs`).
8. `/api/v1/*` route policy registration & `ui/openapi.json` / `schema.d.ts` sync (`rbac_zero_escape_matrix.rs`, `api_v1_and_openapi.rs`).

**Focus 100% of your reasoning budget strictly on semantic bugs static analysis cannot prove:**
- Logical race conditions, TOCTOU, cross-table PG lock *ordering* (`40P01` deadlocks), and TX-across-I/O leaks.
- Partial-failure / crash / destructive-FS rollback & orphan cleanup (`Move` / `Copy` / `Hardlink` / delete / recycle bin).
- Authorization *logic*, cross-user scoping / IDOR, `SessionUser` control-plane gates, and 4-case API ID arrays (`[999_999_999]`, `[foreign_id]`, `[dup, dup]`, `[]` -> `400`/`404`, never `500`).
- SQLite <-> PostgreSQL semantic/type parity, `sqlite_rebuild.rs` index/FK preservation, populated-FK `down()` data preservation, and legacy RC serde / backup / `bootstrap` non-clobber upgrades.
- Cross-pipeline & Core<->Sidecar behavioral parity (offline DB rollups === live search === delay bypass === `Clone to Advanced` === Arr v3 === UI).
EOF
}

# Extracts changed `pub fn` / `pub struct` / `pub enum` symbols from unified diff stdin
# and prints up to 40 cross-crate caller locations so subagents skip blind grep loops.
emit_cross_crate_callers_from_diff() {
  local diff_file="$1"
  local syms
  syms="$(awk '
    /^[+-][[:space:]]*pub(\([^)]*\))?[[:space:]]+(async[[:space:]]+)?(fn|struct|enum|trait)[[:space:]]+[A-Za-z0-9_]+/ {
      line = $0
      sub(/^[+-][[:space:]]*pub(\([^)]*\))?[[:space:]]+(async[[:space:]]+)?(fn|struct|enum|trait)[[:space:]]+/, "", line)
      sub(/[^A-Za-z0-9_].*$/, "", line)
      if (length(line) >= 4 && line != "new" && line != "from" && line != "default" && line != "main") {
        print line
      }
    }
  ' "$diff_file" | sort -u | head -n 16)"

  if [ -z "$syms" ]; then
    echo "_No modified \`pub\` Rust symbols detected in diff._"
    return
  fi

  local sym
  for sym in $syms; do
    echo "### Symbol: \`${sym}\`"
    grep -rn --include='*.rs' -w "$sym" crates/*/src 2>/dev/null \
      | grep -v '/entities/' \
      | grep -v '_tests\.rs:' \
      | grep -v '/tests\.rs:' \
      | head -n 8 \
      | sed 's/^/- /' || true
  done
}

# Lists existing test function names across comma-separated test globs.
emit_existing_tests_for_globs() {
  local csv_globs="$1"
  if [ -z "$csv_globs" ]; then
    echo "_No registered test globs._"
    return
  fi
  local IFS=','
  local g matched=0
  for g in $csv_globs; do
    g="${g//[[:space:]]/}"
    [ -z "$g" ] && continue
    # Expand shell glob safely
    local f
    for f in $g; do
      if [ -f "$f" ]; then
        matched=1
        echo "- \`$f\`:"
        grep -E '^[[:space:]]*(async[[:space:]]+)?fn[[:space:]]+[a-zA-Z0-9_]+' "$f" 2>/dev/null \
          | sed -E 's/^[[:space:]]*(async[[:space:]]+)?fn[[:space:]]+([a-zA-Z0-9_]+).*/  - `\2`/' \
          | head -n 25 || true
      fi
    done
  done
  if [ "$matched" -eq 0 ]; then
    echo "_No matching test files expanded for \`${csv_globs}\`._"
  fi
}

# ==============================================================================
# MODE: --wave-brief (Pre-Packed Diff Brief for Pre-Commit Wave Review)
# ==============================================================================
run_wave_brief_mode() {
  local out="${OUT_FILE:-/tmp/marquee-wave-brief.md}"
  local add del t1_chg crit_hits
  read -r add del t1_chg crit_hits < <(measure_diff_volume_for_mode)

  local raw_paths
  raw_paths="$({
    git -c core.quotepath=false diff HEAD --name-only --diff-filter=ACMR
    git -c core.quotepath=false ls-files --others --exclude-standard -- crates ui
  } | sort -u)"

  local t1_cnt=0 t2_cnt=0 t3_cnt=0 src_cnt=0 touched_prod=0
  local slice_list=()
  declare -A seen_slice=()
  local t2_rust_cnt=0 high_sec_db_hits=0
  local path sid eff_tier stier
  while IFS=$'\t' read -r path sid eff_tier stier; do
    [ -z "${path:-}" ] && continue
    case "$eff_tier" in
      1)
        t1_cnt=$((t1_cnt + 1))
        case "$sid" in
          iam:*|auth:*|system:backups-and-crypto|db:migrations-pools-and-rollups)
            high_sec_db_hits=$((high_sec_db_hits + 1))
            ;;
        esac
        ;;
      2)
        t2_cnt=$((t2_cnt + 1))
        case "$path" in
          crates/*) t2_rust_cnt=$((t2_rust_cnt + 1)) ;;
        esac
        ;;
      *) t3_cnt=$((t3_cnt + 1)) ;;
    esac
    if is_handwritten_audit_diff_path "$path" && ! is_test_only_path "$path"; then
      src_cnt=$((src_cnt + 1))
      if [ -z "${seen_slice[$sid]:-}" ]; then
        seen_slice["$sid"]=1
        slice_list+=("${sid}(T${stier})")
      fi
      if is_countable_prod_file "$path" && [ -f "$path" ]; then
        local pl _tl _tot
        read -r pl _tl _tot < <(count_file_lines "$path")
        touched_prod=$((touched_prod + pl))
      fi
    fi
  done < <(printf '%s\n' "$raw_paths" | map_paths_to_slices)

  local subagent_plan=""
  local subagent_model="none"
  if [ "$t1_cnt" -gt 0 ]; then
    if [ "$crit_hits" -gt 0 ] || { [ "$high_sec_db_hits" -gt 0 ] && [ "$t1_chg" -ge 80 ]; }; then
      subagent_model="Gemini Carbon (High)"
      subagent_plan="1 research subagent with Model=\"Gemini Carbon (High)\" (or \"Gemini Neon (XHigh)\"; NEVER \"inherit\" or generic \"pro\"/\"flash\" — target <= 3-4 turns)"
    elif [ "$t1_chg" -lt 80 ]; then
      subagent_model="Gemini Neon (Medium)"
      subagent_plan="1 research subagent with Model=\"Gemini Neon (Medium)\" (NEVER \"inherit\"; surgical <80L Tier 1 touch — save Carbon/Neon High for end-of-feature --feature-brief)"
    else
      subagent_model="Gemini Neon (High)"
      subagent_plan="1 research subagent with Model=\"Gemini Neon (High)\" (NEVER \"inherit\" or generic \"pro\"; target <= 3 turns)"
    fi
  elif [ "$t2_cnt" -gt 0 ]; then
    if [ "$add" -lt 200 ] && [ "$src_cnt" -lt 3 ]; then
      subagent_model="none"
      subagent_plan="0 subagents (small <200L/<3-file Tier 2 wave — rely on pre-commit + fast nextest)"
    elif [ "$t2_rust_cnt" -gt 0 ]; then
      subagent_model="Gemini Neon (Medium)"
      subagent_plan="1 research subagent with Model=\"Gemini Neon (Medium)\" (NEVER \"inherit\"; escalate to \"Gemini Neon (High)\" on flagged Critical/High race or auth seam)"
    else
      subagent_model="Gemini Helium (High)"
      subagent_plan="1 research subagent with Model=\"Gemini Helium (High)\" (NEVER \"inherit\"; UI wave — escalate to \"Gemini Neon (High)\" on flagged auth/security seam)"
    fi
  else
    if [ "$src_cnt" -eq 0 ] || [ "$add" -lt 500 ]; then
      subagent_model="none"
      subagent_plan="0 subagents (Tier 3 <500L or test/script/doc-only wave — rely on CI static guards + nextest/Vitest)"
    else
      subagent_model="Gemini Helium (Medium)"
      subagent_plan="1 research subagent with Model=\"Gemini Helium (Medium)\" (NEVER \"inherit\"; UI/read-model sanity check)"
    fi
  fi

  local tmp_diff
  tmp_diff="$(mktemp "${TMPDIR:-/tmp}/marquee-wdiff.XXXXXX")"
  git -c core.quotepath=false diff -U4 HEAD -- crates ui \
    ':!ui/openapi.json' ':!ui/src/api/schema.d.ts' ':!Cargo.lock' \
    ':!ui/package-lock.json' ':!crates/marquee-db/src/entities/*' \
    ':!*/tests/*' ':!*_tests.rs' ':!*_test.rs' ':!*/tests.rs' \
    ':!ui/src/__tests__/*' ':!*.spec.ts' > "$tmp_diff" || true

  {
    echo "# Marquee v2 — Pre-Packed Wave Review Brief"
    echo ""
    echo "- **Handwritten Diff Volume:** \`+${add} / -${del}\` lines across \`${src_cnt}\` non-test source/data files (\`${touched_prod}\` touched prod lines)"
    echo "- **Tier Breakdown:** \`${t1_cnt}\` Tier 1, \`${t2_cnt}\` Tier 2, \`${t3_cnt}\` Tier 3 (Tier 1 changed lines: \`${t1_chg}\`, zero-threshold seams: \`${crit_hits}\`)"
    echo "- **Touched Slices:** ${slice_list[*]:-none}"
    echo "- **Prescribed Subagent Routing:** ${subagent_plan}"
    echo "- **Turn Budget:** Read this single file first, read at most 1–3 specific seam file ranges if needed, and return Critical/High findings in **<= 3 turns**."
    echo ""
    emit_static_guard_exemption_block
    echo ""
    echo "## Changed Files (\`git status --short\`)"
    echo '```text'
    git status --short -- crates ui
    echo '```'
    echo ""
    echo "## Cross-Crate Callers of Modified \`pub\` Symbols"
    emit_cross_crate_callers_from_diff "$tmp_diff"
    echo ""
    echo "## Production Unified Diff (Tests & Generated Files Stripped; First 1,100 Lines)"
    echo '```diff'
    head -n 1100 "$tmp_diff"
    echo '```'
    local diff_total
    diff_total="$(wc -l < "$tmp_diff" | tr -d ' ')"
    if [ "$diff_total" -gt 1100 ]; then
      echo ""
      echo "_Diff truncated at 1,100 / ${diff_total} lines; use targeted \`read_file\` line ranges only on remaining high-risk hunks._"
    fi
  } > "$out"

  rm -f "$tmp_diff"
  echo "Wave brief packed: ${out}"
  echo "Diff volume:       +${add} / -${del} handwritten lines (${src_cnt} non-test files, ${t1_chg} T1 changed lines)"
  echo "Prescription:      ${subagent_plan}"
  if [ "$subagent_model" != "none" ]; then
    echo "Subagent prompt:   \"Read ${out} first. Follow its Static Guard Stamp and report ONLY Critical/High findings in <= 3 turns.\""
  fi
}

# ==============================================================================
# MODE: --slice-brief <slice_id> (Pre-Packed Delta/Rewrite/Cold Slice Brief)
# ==============================================================================
run_slice_brief_mode() {
  local sid="$TARGET_SLICE"
  local stier path_globs test_globs seam_notes
  stier="$(lookup_slice_field "$sid" 2)"
  if [ -z "$stier" ]; then
    echo "Unknown slice_id '${sid}'. Valid slices in ${MANIFEST}:" >&2
    awk -F'\t' '$0 !~ /^[[:space:]]*#/ && NF>=2 {printf "  - %-38s (Tier %s)\n", $1, $2}' "$MANIFEST" >&2
    exit 2
  fi
  path_globs="$(lookup_slice_field "$sid" 3)"
  test_globs="$(lookup_slice_field "$sid" 4)"
  seam_notes="$(lookup_slice_field "$sid" 5)"

  local base_sha="${BASE_REV:-$(resolve_slice_baseline "$sid")}"
  local safe_sid="${sid//:/_}"
  safe_sid="${safe_sid//\//_}"
  local out="${OUT_FILE:-/tmp/marquee-slice-brief-${safe_sid}.md}"

  local tmp_numstat tmp_diff
  tmp_numstat="$(mktemp "${TMPDIR:-/tmp}/marquee-snum.XXXXXX")"
  tmp_diff="$(mktemp "${TMPDIR:-/tmp}/marquee-sdiff.XXXXXX")"

  git -c core.quotepath=false diff --numstat "$base_sha" -- . > "$tmp_numstat"
  while IFS= read -r uf; do
    [ -z "$uf" ] && continue
    if [ -f "$uf" ]; then
      local ul
      ul="$(wc -l < "$uf" 2>/dev/null || echo 0)"
      printf '%s\t0\t%s\n' "${ul//[[:space:]]/}" "$uf" >> "$tmp_numstat"
    fi
  done < <(git -c core.quotepath=false ls-files --others --exclude-standard -- crates ui)

  local add_sum=0 del_sum=0 touched_prod=0 touched_cnt=0 crit_cnt=0
  local touched_files=()
  local batch_a=() batch_b=()
  local batch_a_lines=0 batch_b_lines=0

  while IFS=$'\t' read -r a d p mapped_sid; do
    [ -z "${p:-}" ] && continue
    [ "$mapped_sid" != "$sid" ] && continue
    if ! is_handwritten_audit_diff_path "$p" || is_test_only_path "$p"; then
      continue
    fi
    [[ "$a" =~ ^[0-9]+$ ]] || a=0
    [[ "$d" =~ ^[0-9]+$ ]] || d=0
    add_sum=$((add_sum + a))
    del_sum=$((del_sum + d))
    touched_cnt=$((touched_cnt + 1))
    local pl=0
    if is_countable_prod_file "$p" && [ -f "$p" ]; then
      local _tl _tot
      read -r pl _tl _tot < <(count_file_lines "$p")
    fi
    touched_prod=$((touched_prod + pl))
    if is_critical_zero_threshold_seam "$p"; then
      crit_cnt=$((crit_cnt + 1))
    fi
    touched_files+=("${p} (+${a}/-${d}L, ${pl} prod L)")
    if [ $((batch_a_lines + pl)) -le "$SLICE_MAX_LINES" ] || [ "${#batch_a[@]}" -eq 0 ]; then
      batch_a+=("$p (${pl} prod L)")
      batch_a_lines=$((batch_a_lines + pl))
    else
      batch_b+=("$p (${pl} prod L)")
      batch_b_lines=$((batch_b_lines + pl))
    fi
  done < <(
    awk -F'\t' 'NF>=3 {print $3}' "$tmp_numstat" | sort -u | map_paths_to_slices | \
    awk -F'\t' 'NR==FNR {ms[$1]=$2; next} NF>=3 {printf "%s\t%s\t%s\t%s\n", $1, $2, $3, ms[$3]}' - "$tmp_numstat"
  )

  local audit_mode="DELTA"
  if [ "$touched_cnt" -eq 0 ]; then
    audit_mode="CLEAN (0 dirty files)"
  elif [ "$del_sum" -ge 150 ] || { [ "$touched_prod" -gt 0 ] && [ $((del_sum * 100 / (touched_prod + 1))) -ge 40 ]; }; then
    audit_mode="REWRITE"
  fi

  local model_plan=""
  local is_sec_db_slice=0
  case "$sid" in
    iam:*|auth:*|system:backups-and-crypto|db:migrations-pools-and-rollups)
      is_sec_db_slice=1
      ;;
  esac
  if [ "$touched_cnt" -eq 0 ]; then
    model_plan="0 subagents — slice has 0 dirty changes since $(git rev-parse --short=7 "$base_sha"). Do NOT cold-audit untouched slices."
  elif [ "$stier" -eq 1 ]; then
    if [ "${#batch_b[@]}" -gt 0 ] || [ "$add_sum" -ge 400 ] || [ "$audit_mode" = "REWRITE" ]; then
      if [ "$is_sec_db_slice" -eq 1 ] || [ "$crit_cnt" -gt 0 ]; then
        model_plan="Max 2 research subagents (NEVER \"inherit\" or generic \"pro\"): Auditor A = Model=\"Gemini Carbon (High)\", Auditor B = Model=\"Gemini Neon (XHigh)\" (or \"Gemini Neon (High)\"), split by seam or Batch A/B (target <= 4 turns each)"
      else
        model_plan="Max 2 research subagents (NEVER \"inherit\" or generic \"pro\"): Auditor A = Model=\"Gemini Carbon (High)\" (State/Locks/Rollback), Auditor B = Model=\"Gemini Neon (High)\" (Callsites/RBAC/Parity), split by seam or Batch A/B (target <= 4 turns each)"
      fi
    elif [ "$is_sec_db_slice" -eq 1 ] || [ "$crit_cnt" -gt 0 ]; then
      model_plan="1 research subagent with Model=\"Gemini Carbon (High)\" (or \"Gemini Neon (XHigh)\"; NEVER \"inherit\" or generic \"pro\"; micro-delta <400L, target <= 3-4 turns)"
    else
      model_plan="1 research subagent with Model=\"Gemini Neon (High)\" (NEVER \"inherit\" or generic \"pro\"; micro-delta <400L, target <= 3 turns)"
    fi
  elif [ "$stier" -eq 2 ]; then
    if [ "$audit_mode" = "REWRITE" ]; then
      model_plan="1 research subagent with Model=\"Gemini Neon (High)\" (NEVER \"inherit\" or generic \"pro\"; REWRITE mode checks dropped invariants + upgrade safety)"
    elif [ "$sid" = "ui:stateful-and-settings" ]; then
      model_plan="1 research subagent with Model=\"Gemini Helium (High)\" (NEVER \"inherit\"; escalate to \"Gemini Neon (High)\" on flagged Critical/High auth or state bug)"
    else
      model_plan="1 research subagent with Model=\"Gemini Neon (Medium)\" (NEVER \"inherit\"; escalate to \"Gemini Neon (High)\" on flagged Critical/High bug)"
    fi
  else
    model_plan="0 subagents (Tier 3 slice — rely on CI static guards + Vitest)"
  fi

  # Extract unified diff for touched slice files only
  local only_paths=()
  local tf
  for tf in "${touched_files[@]}"; do
    only_paths+=("${tf%% (*}")
  done
  if [ "${#only_paths[@]}" -gt 0 ]; then
    git -c core.quotepath=false diff -U4 "$base_sha" -- "${only_paths[@]}" > "$tmp_diff" || true
  fi

  {
    echo "# Marquee v2 — Pre-Packed Slice Audit Brief: \`${sid}\`"
    echo ""
    echo "- **Slice Tier:** Tier ${stier}"
    echo "- **Baseline Commit:** \`$(git log -1 --oneline "$base_sha" 2>/dev/null || echo "$base_sha")\`"
    echo "- **Audit Mode:** **\`${audit_mode}\`**"
    echo "- **Dirty Delta:** \`+${add_sum} / -${del_sum}\` lines across \`${touched_cnt}\` modified non-test files (\`${touched_prod}\` touched prod lines; zero-threshold seams: \`${crit_cnt}\`)"
    echo "- **Key Slice Seams:** ${seam_notes}"
    echo "- **Prescribed Subagent Routing:** ${model_plan}"
    echo "- **Checkpoint Commit Trailer (after fixing findings):** \`Audit-Slices: ${sid}\`"
    echo ""
    emit_static_guard_exemption_block
    echo ""
    if [ "$audit_mode" = "REWRITE" ]; then
      cat <<'EOF'
## Mandatory REWRITE Mode Checks (High Churn / Deletions Detected)
1. **Dropped-Invariant Check:** Inspect the `-` (deleted) lines in the diff below and confirm every prior PG advisory lock order, anti-escalation check, root-confinement check, and rollback cleanup survived into the replacement code.
2. **Legacy RC/GA Upgrade & Boot-Repair Safety:** Confirm existing SQLite/PG rows, `settings` JSON payloads (`#[serde(default)]`), and pre-rewrite `.zip` config backups still deserialize without silent behavior drift, AND confirm `bootstrap/` repair hooks do not clobber v2 state on server restart.
3. **0-Delta Cross-Slice Callers & Multi-Pipeline Parity:** Verify every cross-crate caller listed below still satisfies the new contract and zero dead v1 helpers/branches remain.
EOF
      echo ""
    fi
    echo "## Touched Production Files (Audit Working Set — Do NOT Cold-Sweep Untouched Siblings)"
    if [ "${#touched_files[@]}" -eq 0 ]; then
      echo "_None (clean)._"
    else
      for tf in "${touched_files[@]}"; do
        echo "- \`${tf}\`"
      done
    fi
    if [ "${#batch_b[@]}" -gt 0 ]; then
      echo ""
      echo "### Sub-Batch Split (Touched Prod Lines > ${SLICE_MAX_LINES})"
      echo "- **Subagent A (${batch_a_lines} prod L):** ${batch_a[*]}"
      echo "- **Subagent B (${batch_b_lines} prod L):** ${batch_b[*]}"
    fi
    echo ""
    echo "## Existing Slice Tests (Baseline Already Covered — Do NOT Re-Report)"
    emit_existing_tests_for_globs "$test_globs"
    echo ""
    echo "## Cross-Crate Callers of Modified \`pub\` Symbols"
    emit_cross_crate_callers_from_diff "$tmp_diff"
    echo ""
    echo "## Production Unified Diff (\`${base_sha:0:7}..WORKING\`, First 1,200 Lines)"
    echo '```diff'
    head -n 1200 "$tmp_diff"
    echo '```'
  } > "$out"

  rm -f "$tmp_numstat" "$tmp_diff"
  echo "Slice brief packed: ${out}"
  echo "Mode & Delta:       ${audit_mode} | +${add_sum} / -${del_sum} lines across ${touched_cnt} files (${touched_prod} touched prod lines)"
  echo "Prescription:       ${model_plan}"
  echo "Commit trailer:     Audit-Slices: ${sid}"
}

# ==============================================================================
# MODE: --feature-brief <base_rev> [--spec <doc.md>] (Hub-and-Spoke Feature Audit)
# ==============================================================================
run_feature_brief_mode() {
  if ! git rev-parse --verify --quiet "${BASE_REV}^{commit}" >/dev/null 2>&1; then
    echo "Invalid --feature-brief <base_rev>: '${BASE_REV}'" >&2
    exit 2
  fi
  local base_sha
  base_sha="$(git rev-parse "${BASE_REV}^{commit}")"
  local out="${OUT_FILE:-/tmp/marquee-feature-brief.md}"

  local tmp_numstat tmp_diff
  tmp_numstat="$(mktemp "${TMPDIR:-/tmp}/marquee-fnum.XXXXXX")"
  tmp_diff="$(mktemp "${TMPDIR:-/tmp}/marquee-fdiff.XXXXXX")"

  git -c core.quotepath=false diff --numstat "$base_sha" -- . > "$tmp_numstat"
  while IFS= read -r uf; do
    [ -z "$uf" ] && continue
    if [ -f "$uf" ]; then
      local ul
      ul="$(wc -l < "$uf" 2>/dev/null || echo 0)"
      printf '%s\t0\t%s\n' "${ul//[[:space:]]/}" "$uf" >> "$tmp_numstat"
    fi
  done < <(git -c core.quotepath=false ls-files --others --exclude-standard -- crates ui)

  declare -A sl_add=() sl_del=() sl_files=() sl_tier=() sl_crit=()
  local touched_slices=()
  local only_paths=()
  local tot_add=0 tot_del=0 t1_spokes=0 has_rewrite=0

  while IFS=$'\t' read -r a d p sid eff_tier stier; do
    [ -z "${p:-}" ] && continue
    if ! is_handwritten_audit_diff_path "$p" || is_test_only_path "$p"; then
      continue
    fi
    [[ "$a" =~ ^[0-9]+$ ]] || a=0
    [[ "$d" =~ ^[0-9]+$ ]] || d=0
    if [ -z "${sl_tier[$sid]:-}" ]; then
      sl_tier["$sid"]="$stier"
      sl_add["$sid"]=0
      sl_del["$sid"]=0
      sl_files["$sid"]=0
      sl_crit["$sid"]=0
      touched_slices+=("$sid")
    fi
    sl_add["$sid"]=$(( ${sl_add[$sid]} + a ))
    sl_del["$sid"]=$(( ${sl_del[$sid]} + d ))
    sl_files["$sid"]=$(( ${sl_files[$sid]} + 1 ))
    if is_critical_zero_threshold_seam "$p"; then
      sl_crit["$sid"]=$(( ${sl_crit[$sid]} + 1 ))
    fi
    tot_add=$((tot_add + a))
    tot_del=$((tot_del + d))
    only_paths+=("$p")
  done < <(
    awk -F'\t' 'NF>=3 {print $3}' "$tmp_numstat" | sort -u | map_paths_to_slices | \
    awk -F'\t' 'NR==FNR {ms[$1]=$2; et[$1]=$3; st[$1]=$4; next} NF>=3 {printf "%s\t%s\t%s\t%s\t%d\t%d\n", $1, $2, $3, ms[$3], et[$3]+0, st[$3]+0}' - "$tmp_numstat"
  )

  local trailer_slices=()
  local s
  for s in "${touched_slices[@]}"; do
    if [ "${sl_tier[$s]}" -le 2 ]; then
      trailer_slices+=("$s")
    fi
    if [ "${sl_tier[$s]}" -eq 1 ]; then
      t1_spokes=$((t1_spokes + 1))
    fi
    if [ "${sl_del[$s]}" -ge 150 ]; then
      has_rewrite=1
    fi
  done

  if [ "${#only_paths[@]}" -gt 0 ]; then
    git -c core.quotepath=false diff -U4 "$base_sha" -- "${only_paths[@]}" > "$tmp_diff" || true
  fi

  local trailer_csv
  trailer_csv="$(IFS=', '; echo "${trailer_slices[*]}")"

  local model_plan=""
  if [ "$t1_spokes" -gt 0 ] || [ "$has_rewrite" -eq 1 ]; then
    if { [ "$tot_add" -ge 500 ] && [ "$t1_spokes" -ge 1 ]; } || [ "$has_rewrite" -eq 1 ]; then
      model_plan="2 research subagents (NEVER \"inherit\" or generic \"pro\"): Auditor A = Model=\"Gemini Carbon (High)\" (DB/Migration/Locks/Rollups/Backups/Serde Upgrade); Auditor B = Model=\"Gemini Neon (High)\" (Core Callsites/RBAC/Arr-v3/UI & Tech-Spec Parity) — target <= 4 turns each"
    else
      model_plan="1 research subagent with Model=\"Gemini Carbon (High)\" (or \"Gemini Neon (High)\"; NEVER \"inherit\" or generic \"pro\" — covers Hub + all touched Tier 1 spokes in <= 4 turns)"
    fi
  else
    model_plan="1 research subagent with Model=\"Gemini Neon (Medium)\" (or \"Gemini Helium (High)\" if UI-only; NEVER \"inherit\" — pure Tier 2/3 feature with 0 Tier 1 spokes)"
  fi

  {
    echo "# Marquee v2 — Hub-and-Spoke Post-Feature Audit Brief"
    echo ""
    echo "- **Feature Range:** \`$(git rev-parse --short=7 "$base_sha")..WORKING\` (\`+${tot_add} / -${tot_del}\` handwritten non-test lines)"
    echo "- **Mode:** $([ "$has_rewrite" -eq 1 ] && echo "**\`HUB+SPOKE REWRITE\`**" || echo "**\`HUB+SPOKE FEATURE\`**") (\`${t1_spokes}\` Tier 1 spoke slice(s) touched — ALL included even if <400L)"
    if [ -n "$SPEC_DOC" ]; then
      echo "- **Governing Tech Spec:** \`${SPEC_DOC}\`"
    fi
    echo "- **Prescribed Subagent Routing:** ${model_plan}"
    echo "- **Checkpoint Commit Trailer:** \`Audit-Slices: ${trailer_csv:-all}\`"
    echo ""
    emit_static_guard_exemption_block
    echo ""
    cat <<'EOF'
## Mandatory Cross-Wave Feature & Rewrite Invariants
1. **Multi-Pipeline Parity:** If domain scoring, language, size, or routing logic changed, verify identical behavior across: (a) offline DB rollups (`marquee-db/src/rollups/`), (b) live search/grab (`acquisition/search/*`), (c) delay/hold bypass (`acquisition/grab/delayed/*`), (d) scanner/importer, (e) `Clone to Advanced` & `marquee-arr-v3`, and (f) UI simulator/presets.
2. **Every Creation & Async-Hydration Callsite:** For any new inherited default/FK column, verify direct CRUD, `quick_add`, `scanner`, sidecar `requests/{fulfill,options}`, AND async `import_lists` stub -> `catalog::refresh` hydration promotion.
3. **Legacy RC/GA Serde + Boot-Repair Non-Clobber:** Verify existing DB rows & `.zip` backups deserialize without shifting runtime behavior, and `bootstrap/` repair jobs never clobber new v2 variants on restart.
4. **Migration + Backup Round-Trip:** Verify `sqlite_rebuild.rs` index/FK preservation, populated-FK `down()`->`up()`, parent->child PG lock ordering, and `system/backups/{archive,config_restore,validation}`.
5. **UI IA Deep-Links & Legacy Entities:** Verify legacy `?tab=...` URLs redirect cleanly, unscoped (`media_type == "any"`) rows remain visible, and per-entity editors never fire hidden global mutations.
EOF
    if [ -n "$SPEC_DOC" ] && [ -f "$SPEC_DOC" ]; then
      echo ""
      echo "## Extracted Tech-Spec Headings & Locked Decisions (\`${SPEC_DOC}\`)"
      grep -E '^(##+ |[0-9]+\. \*\*)' "$SPEC_DOC" | head -n 45 || true
    fi
    echo ""
    echo "## Touched Slices Breakdown (Hub + Spokes)"
    for s in "${touched_slices[@]}"; do
      local seam_hint
      seam_hint="$(lookup_slice_field "$s" 5)"
      echo "- **\`${s}\`** (Tier ${sl_tier[$s]}): \`+${sl_add[$s]} / -${sl_del[$s]}\` across \`${sl_files[$s]}\` files (critical seams: \`${sl_crit[$s]}\`) — _${seam_hint}_"
    done
    echo ""
    echo "## Feature Commit Log (\`${base_sha:0:7}..HEAD\`)"
    echo '```text'
    git log --oneline "${base_sha}..HEAD" || true
    echo '```'
    echo ""
    echo "## Cross-Crate Callers of Modified \`pub\` Symbols"
    emit_cross_crate_callers_from_diff "$tmp_diff"
    echo ""
    echo "## Production Unified Diff (First 1,200 Lines)"
    echo '```diff'
    head -n 1200 "$tmp_diff"
    echo '```'
  } > "$out"

  rm -f "$tmp_numstat" "$tmp_diff"
  echo "Feature brief packed: ${out}"
  echo "Feature volume:       +${tot_add} / -${tot_del} lines across ${#touched_slices[@]} slices (${t1_spokes} Tier 1 spoke(s))"
  echo "Prescription:         ${model_plan}"
  echo "Commit trailer:       Audit-Slices: ${trailer_csv:-all}"
}

# ==============================================================================
# MODE: --verify-manifest (Validates 100% Repo Coverage & Live Test Globs)
# ==============================================================================
run_verify_manifest_mode() {
  local errors=0
  local all_files
  all_files="$(git -c core.quotepath=false ls-files crates ui/src \
    | grep -E '^(crates/[^/]+/(src/.*\.rs|data/.*)|ui/src/.*\.(ts|vue))$' \
    | grep -v '/entities/' \
    | grep -v '^ui/src/api/schema\.d\.ts$' || true)"

  local mapped
  mapped="$(printf '%s\n' "$all_files" | map_paths_to_slices)"

  local unmapped
  unmapped="$(printf '%s\n' "$mapped" | awk -F'\t' '$2 == "unmapped" {print $1}')"
  if [ -n "$unmapped" ]; then
    echo "ERROR: Unmapped source/data files in ${MANIFEST}:" >&2
    printf '%s\n' "$unmapped" | sed 's/^/  - /' >&2
    errors=$((errors + 1))
  fi

  while IFS=$'\t' read -r sid stier pglobs tglobs seams; do
    [[ -z "${sid:-}" || "$sid" =~ ^[[:space:]]*# ]] && continue
    if ! [[ "$stier" =~ ^[123]$ ]]; then
      echo "ERROR: Slice '${sid}' has invalid tier '${stier}' (expected 1, 2, or 3)" >&2
      errors=$((errors + 1))
    fi
    if [ -z "${seams:-}" ]; then
      echo "ERROR: Slice '${sid}' is missing column 5 (SEAM_NOTES)" >&2
      errors=$((errors + 1))
    fi
    local match_cnt
    match_cnt="$(printf '%s\n' "$mapped" | awk -F'\t' -v s="$sid" '$2 == s {c++} END {print c+0}')"
    if [ "$match_cnt" -eq 0 ]; then
      echo "ERROR: Slice '${sid}' matched 0 tracked files (stale path globs: ${pglobs})" >&2
      errors=$((errors + 1))
    fi
    local IFS=',' g found_test=0 f
    for g in $tglobs; do
      g="${g//[[:space:]]/}"
      [ -z "$g" ] && continue
      for f in $g; do
        if [ -f "$f" ]; then
          found_test=1
          break 2
        fi
      done
    done
    if [ "$found_test" -eq 0 ]; then
      echo "ERROR: Slice '${sid}' matched 0 live test files on disk (stale test globs: ${tglobs})" >&2
      errors=$((errors + 1))
    fi
  done < "$MANIFEST"

  if [ "$errors" -gt 0 ]; then
    echo "Manifest verification FAILED with ${errors} error(s)." >&2
    exit 1
  fi
  local total_checked
  total_checked="$(printf '%s\n' "$all_files" | grep -c . || echo 0)"
  echo "Manifest verified: 100% of ${total_checked} non-generated source/data files mapped across all slices with live test globs."
}

# Dispatch dedicated v2 subcommands early
case "$MODE" in
  status)
    run_status_mode
    exit 0
    ;;
  verify-manifest)
    run_verify_manifest_mode
    exit 0
    ;;
  wave-brief)
    run_wave_brief_mode
    exit 0
    ;;
  slice-brief)
    run_slice_brief_mode
    exit 0
    ;;
  feature-brief)
    run_feature_brief_mode
    exit 0
    ;;
esac

# ==============================================================================
# Default Path / Staged / Working / Range Classification Mode (v1-Compatible)
# ==============================================================================
T1_FILES=()
T2_FILES=()
T3_FILES=()
T2_RUST_COUNT=0
HIGH_SEC_DB_COUNT=0
PROD_LINES=0
INLINE_TEST_LINES=0
TOUCHED_SLICES=()
declare -A SEEN_SLICES=()

RAW_PATHS="$(collect_paths)"
if [ -n "$RAW_PATHS" ]; then
  while IFS=$'\t' read -r path sid eff_tier stier; do
    [ -z "${path:-}" ] && continue
    case "$eff_tier" in
      1)
        T1_FILES+=("$path")
        case "$sid" in
          iam:*|auth:*|system:backups-and-crypto|db:migrations-pools-and-rollups)
            HIGH_SEC_DB_COUNT=$((HIGH_SEC_DB_COUNT + 1))
            ;;
        esac
        ;;
      2)
        T2_FILES+=("$path")
        case "$path" in
          crates/*) T2_RUST_COUNT=$((T2_RUST_COUNT + 1)) ;;
        esac
        ;;
      *) T3_FILES+=("$path") ;;
    esac
    if [ "$eff_tier" -le 2 ] && [ -z "${SEEN_SLICES[$sid]:-}" ]; then
      SEEN_SLICES["$sid"]=1
      TOUCHED_SLICES+=("${sid}(T${stier})")
    fi
    if is_countable_prod_file "$path" && [ -f "$path" ]; then
      read -r pl tl _tot < <(count_file_lines "$path")
      PROD_LINES=$((PROD_LINES + pl))
      INLINE_TEST_LINES=$((INLINE_TEST_LINES + tl))
    fi
  done < <(printf '%s\n' "$RAW_PATHS" | map_paths_to_slices)
fi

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

DIFF_ADD=0
DIFF_DEL=0
DIFF_T1_CHG=999999
DIFF_CRIT=0
if [ "$MODE" = "staged" ] || [ "$MODE" = "working" ] || [ "$MODE" = "range" ]; then
  read -r DIFF_ADD DIFF_DEL DIFF_T1_CHG DIFF_CRIT < <(measure_diff_volume_for_mode)
fi

if [ "$T1_COUNT" -gt 0 ]; then
  OVERALL="Tier 1 (High Risk)"
  if [ "$DIFF_CRIT" -gt 0 ] || { [ "$HIGH_SEC_DB_COUNT" -gt 0 ] && [ "$DIFF_T1_CHG" -ge 80 ]; }; then
    SUBAGENT_BRIEF="Gemini Carbon (High) / Neon (XHigh) (1 auditor, <=3-4 turns; NEVER inherit/pro)"
    GUIDANCE="Run --wave-brief (or --slice-brief) first, then spawn 1 research subagent with Model='Gemini Carbon (High)' or 'Gemini Neon (XHigh)' (NEVER 'inherit' or generic 'pro')."
  elif [ "$DIFF_T1_CHG" -lt 80 ]; then
    SUBAGENT_BRIEF="Gemini Neon (Medium) (surgical <80L T1; NEVER inherit)"
    GUIDANCE="Surgical <80L Tier 1 touch: use 1 research subagent with Model='Gemini Neon (Medium)' via --wave-brief; save Carbon (High) + Neon (High) for end-of-feature --feature-brief."
  else
    SUBAGENT_BRIEF="Gemini Neon (High) (1 auditor, <=3 turns; NEVER inherit/pro)"
    GUIDANCE="Run --wave-brief (or --slice-brief) first, then spawn 1 research subagent with Model='Gemini Neon (High)' (NEVER 'inherit' or generic 'pro')."
  fi
elif [ "$T2_COUNT" -gt 0 ]; then
  OVERALL="Tier 2 (Standard)"
  if { [ "$MODE" = "staged" ] || [ "$MODE" = "working" ] || [ "$MODE" = "range" ]; } && [ "$DIFF_ADD" -lt 200 ] && [ "$T2_COUNT" -lt 3 ]; then
    SUBAGENT_BRIEF="none (<200L/<3f; CI + guards)"
    GUIDANCE="Small Tier 2 diff (<200 insertions, <3 source files): skip subagent review and rely on pre-commit + fast nextest."
  elif [ "$T2_RUST_COUNT" -gt 0 ]; then
    SUBAGENT_BRIEF="Gemini Neon (Medium) (1 auditor; NEVER inherit)"
    GUIDANCE="Run --wave-brief first, then use 1 research subagent with Model='Gemini Neon (Medium)' (NEVER 'inherit'); escalate to 'Gemini Neon (High)' on flagged Critical/High race or auth seam."
  else
    SUBAGENT_BRIEF="Gemini Helium (High) (1 UI auditor; NEVER inherit)"
    GUIDANCE="Run --wave-brief first, then use 1 research subagent with Model='Gemini Helium (High)' (NEVER 'inherit'); escalate to 'Gemini Neon (High)' on flagged auth/security seam."
  fi
else
  OVERALL="Tier 3 (Lightweight)"
  if [ "$PROD_LINES" -gt 0 ] && { [ "$MODE" = "staged" ] || [ "$MODE" = "working" ] || [ "$MODE" = "range" ]; } && [ "$DIFF_ADD" -ge 500 ]; then
    SUBAGENT_BRIEF="Gemini Helium (Medium) (>500L T3; NEVER inherit)"
    GUIDANCE="Large Tier 3 wave (>=500 insertions): use 1 Model='Gemini Helium (Medium)' sanity pass (NEVER 'inherit'), plus Vitest + typecheck + i18n:check."
  else
    SUBAGENT_BRIEF="none (CI + static guards + Vitest)"
    GUIDANCE="0 subagents needed — rely on CI static guards, nextest, typecheck, i18n:check, and Vitest."
  fi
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
  local shown=0 item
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
if [ "${#TOUCHED_SLICES[@]}" -gt 0 ]; then
  echo "Slices:  ${TOUCHED_SLICES[*]}"
fi
echo "Budget:  ${PROD_LINES} prod lines (+${INLINE_TEST_LINES} inline #[cfg(test)] lines excluded; working-set ceiling: ${SLICE_MAX_LINES})"
if [ "$PROD_LINES" -gt "$SLICE_MAX_LINES" ]; then
  echo "Note:    Touched file bodies total ${PROD_LINES} prod lines (> ${SLICE_MAX_LINES}) — audit via --slice-brief / --wave-brief delta hunks (or A/B sub-batches if cold)."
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

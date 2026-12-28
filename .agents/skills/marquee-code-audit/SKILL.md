---
name: marquee-code-audit
description: >-
  Runbook for Marquee v2 incremental code audits and enforcing the pre-feature Code Audit Gate.
  Activate whenever the Code Audit Gate threshold is exceeded before starting a new feature,
  or when the user asks to audit recent additions.
---

# Marquee v2 — Incremental Code Audit Runbook

Use this runbook whenever the **Code Audit Gate** in `AGENTS.md` triggers (or when explicitly asked to audit recent additions). The goal is to catch architectural drift, security/RBAC regressions, TX boundary leaks, and file bloat **early** (every ~1,500–2,500 handwritten lines) so the codebase never accumulates giant-rewrite debt.

- For **per-wave pre-commit checks** on a single small uncommitted wave (`>= 3` source files or `>= 200` insertions), use **`marquee-wave-review`** instead.
- Prefer **vertical flow slices** (~500–2,000 lines, 5–15 files + direct seams; see `docs/CODEBASE_MAP.md` §8) rather than giant subsystem-wide or isolated single-file passes.
- **Tiered Audit Depth:** Reserve deep/extra-high multi-agent passes for security/RBAC/auth, DB locking/migrations, destructive filesystem operations, and external compatibility boundaries. Use lightweight reviews, static guards, and live runtime/soak verification for read-only views and low-risk CRUD screens.

---

## 1. Measure Audit Debt Since Last Checkpoint

Find the last `chore(audit):` commit (falling back to the last major consolidation commit if none exists) and measure handwritten diff volume (excluding generated OpenAPI/schema/lockfiles):

```bash
BASE=$(git log -1 --format=%H --grep='^chore(audit):')
BASE=${BASE:-cf8882a}

echo "Audit baseline: $(git log -1 --oneline "$BASE")"
git rev-list --count "$BASE..HEAD"
git diff --shortstat "$BASE..HEAD" -- ':!ui/openapi.json' ':!ui/src/api/schema.d.ts' ':!Cargo.lock' ':!ui/package-lock.json'
./scripts/audit-risk-tier.sh --range "$BASE..HEAD"
```

Check for oversized non-test source files touched since `$BASE` (>800 lines):

```bash
git diff --name-only --diff-filter=AM "$BASE..HEAD" -- \
  'crates/*/src/*' 'ui/src/*' \
  ':!ui/src/api/schema.d.ts' ':!ui/src/__tests__/*' \
  | xargs wc -l 2>/dev/null | awk '$1 > 800 && $2 != "total"' | sort -rn
```

### Trigger Thresholds (Any One Trips the Gate)
- **Handwritten insertions:** `>= 2,500` lines added since `$BASE`
- **Touched source files:** `>= 25` files changed since `$BASE`
- **Commit count:** `>= 5` `feat` commits or `>= 10` total commits since `$BASE`
- **File bloat:** Any modified/added non-test source file crosses `800` lines (or grows by `+300` lines while already `> 800`)

---

## 2. Incremental Audit Checklist

- **Slice Size Ceiling (`<= 2,500` non-test lines):** Run `./scripts/audit-risk-tier.sh <slice_files...>` first; if `NON_TEST_LINES > 2500`, split into sub-slices (`A`/`B`) before spawning auditors.
- **Pre-Audit Delta Brief (Mandatory Before Spawning Auditors):**
  1. Check `Last Audited` in `docs/CODEBASE_MAP.md` §8 and inspect `git log --oneline <last_rc_or_commit>..HEAD -- <slice_paths>` plus matching `changelog.json` bullets.
  2. List existing slice test names (`grep -rn 'fn ' <slice_test_paths>`).
  3. Include this **Delta Brief** in every auditor prompt: *"Prior audit `<rc>` and tests `<list>` already cover baseline invariants. Do NOT re-report verified behavior; hunt strictly for uncovered races, crash/rollback cleanup bugs, auth/path bypasses, and SQLite/PostgreSQL dialect gaps."*
- **Right-Sized Fan-Out & Model Caps** (match `./scripts/audit-risk-tier.sh` output):
  - **Tier 1 (`<= 2,500` lines):** **1–2 focused `pro`/`inherit` auditors max** (split by seam, e.g., disk/rollback vs. DB/locking) + at most **1 `flash` auditor** for adjacent Tier 2 DTO/route wrappers (unless the user explicitly asks for full `inherit`/extra-high depth).
  - **Tier 2:** **1 `flash` auditor**; escalate to `pro` only on flagged Critical/High seams.
  - **Tier 3:** **0 auditors** (rely on CI + static guards + Vitest) or 1 `flash_lite` sanity check.

Inspect the diff `$BASE..HEAD` across only the touched crates/areas:

1. **Architecture & Boundaries**
   - Strictly 1-way 6-crate DAG (`domain -> db/integrations -> core -> arr-v3/server`).
   - Core Kernel never imports Sidecars (`requests/`, `invites/`, `watchlist/`, `import_lists/`); Sidecars never touch core IAM/auth/settings tables directly.
   - Zero `reqwest` in `marquee-core` or `marquee-server`; zero `OnceLock` mutable globals; zero `openssl-sys`/`native-tls`.
   - Every non-generated Rust module has a `//!` header; every touched UI view/composable/api/store/reusable component has a `/** ... */` JSDoc header.
   - New modules/submodules, pluggable targets, shared helpers, and guard tests are reflected in `docs/CODEBASE_MAP.md` (and new external API endpoints in `docs/EXTERNAL_API_REFERENCE.md`).
2. **Database & Transaction Discipline**
   - Migrations preserve dual SQLite + PostgreSQL parity (indexes, unique indexes, FKs recreated in `sqlite_rebuild.rs`, CHECK constraints, clean `down`).
   - Zero DB write transactions held across external HTTP calls, Argon2 hashing, or disk/process I/O.
   - All HTTP `GET` handlers and `read_models/*` accept `ReadDb` only — zero writes on `GET`.
3. **Security, RBAC & Secrets**
   - Zero-Escape RBAC on all `/api/v1/*` and `/api/v3/*` routes (pre-body auth/RBAC, Interactive Session Control Plane rejects `AuthMethod::ApiKey` on sensitive control-plane routes).
   - Secrets wrapped in `SecretString`, encrypted with ChaCha20-Poly1305, never logged in plaintext or unredacted error strings.
   - External HTTP calls use SSRF-safe pooled client, bounded decompression, timeouts, and `docs/EXTERNAL_API_REFERENCE.md` rules.
4. **Modularity & Duplication**
   - Flag files >800 lines that absorbed multiple responsibilities and identify surgical split seams (no generic `helpers.rs`/`utils.rs` dumping grounds).
   - Flag duplicated logic across adapters, services, or views.
5. **Frontend Contract & Mobile-First UI**
   - `ui/openapi.json` and `ui/src/api/schema.d.ts` synced; all API calls go through `ui/src/lib/api.ts`.
   - Views stay thin (state/fetching in `composables/`, modals/cards in `components/`).
   - Mobile-first invariants: `390px` & `768px`, no horizontal overflow, `text-base sm:text-sm` on inputs/selects/textareas, `dvh`, no hover-only actions, timers/polling cleaned up in `onUnmounted`.
6. **Recurring Critical/High Defect Classes & Core↔Sidecar Seams**
   - Destructive + alternate FS/import paths (`Move`, `Copy`, `Hardlink`, rollback cleanup).
   - Migration `down()` with populated FK children (no silent `ON DELETE CASCADE` wipes).
   - Invalid/foreign/duplicate/empty IDs on every new/changed API array (`400`/`404`, never `500`).
   - Concurrent `write_tx` lock ordering on PostgreSQL (single `acquire_tx_advisory_locks` call per `write_tx`, sorted+deduped IDs, `pg_concurrent_*` coverage).
   - Cross-subsystem Core↔Sidecar seams: sidecar capabilities/policies/FKs attached to Core entities (`users`, `roles`, `version_targets`, `libraries`) must enforce invariants on Core mutations through `crates/marquee-core/src/hooks.rs`.

---

## 3. Run Guard Verification

Run the fast guard tests matching the touched areas (always pass `--workspace -E 'package(...)'` instead of `-p` to preserve Cargo's unified workspace feature fingerprint):

```bash
cargo nextest run -P fast --workspace -E 'package(marquee-core) & test(sidecar_boundaries)'
cargo nextest run -P fast --workspace -E 'package(marquee-server) & (test(rbac_zero_escape) | test(openapi))'
```

---

## 4. Report & Reset Checkpoint

1. Present findings grouped by severity: **Critical** (security/data-loss/TX deadlock), **High** (RBAC/parity/bug), **Medium** (validation/UX/duplication), **Low / Maintainability** (file splits, headers, cleanup), with exact file links and line numbers.
2. **Guard & PG-Parity Promotion:**
   - Any PostgreSQL SQL/lock defect fixed during an audit must add a live test case to `crates/marquee-server/tests/integration/postgres_parity.rs` or `pg_concurrent_*`.
   - Any recurring structural defect class seen `>= 2` times across slices must be promoted into a static guard in `crates/marquee-core/tests/sidecar_boundaries.rs` or `crates/marquee-db/tests/schema_and_pools/parity.rs`.
3. **Hard-Stop Rule:** Once the registered Tier 1 backend slices in `docs/CODEBASE_MAP.md` §8 are complete, do not run cold sweeps on untouched Tier 2/3 views — only fire when new feature diffs trip the Code Audit Gate.
4. Fix Critical/High issues (and any agreed refactors), verify tests pass, and commit with a `chore(audit): <summary>` message so the next audit cycle automatically baselines from that commit.

---
name: marquee-wave-review
description: >-
  Fast read-only diff-only pre-commit review for multi-file feature or fix waves
  (>= 3 source files or >= 200 handwritten insertions). Activate right before
  committing any multi-file wave to catch Critical/High bugs early without full-repo noise.
---

# Marquee v2 — Pre-Commit Wave Review

Use this runbook **before committing every multi-file wave** (`>= 3` source files or `>= 200` handwritten insertions). The goal is a fast, high-recall read-only check focused strictly on the **Critical & High** defect classes that slip past single-file edits.

---

## 1. Verify Wave Size & Risk Tier First

Measure the uncommitted wave (excluding generated OpenAPI/schema/lockfiles and docs) and classify its risk tier:

```bash
git diff HEAD --numstat -- . \
  ':!ui/openapi.json' ':!ui/src/api/schema.d.ts' ':!Cargo.lock' \
  ':!ui/package-lock.json' ':!docs/*' ':!*.md' ':!changelog.json'
git ls-files --others --exclude-standard -- crates ui
./scripts/audit-risk-tier.sh --working
```

- Target: `<= 1,500` handwritten insertions per commit.
- Hard pre-commit block: `>= 2,500` handwritten insertions (enforced in `.githooks/pre-commit` / `scripts/ci-check.sh`).
- If the diff spans multiple unrelated waves or exceeds `2,500` lines, split and commit one vertical slice at a time before reviewing.

---

## 2. Run a Fresh Read-Only Diff Review (Tier-Routed)

Route the reviewer subagent's model and depth directly from `./scripts/audit-risk-tier.sh`:

| Risk Tier | `invoke_subagent` `Model` & Depth |
| :--- | :--- |
| **Tier 1 (High Risk)** | `TypeName: "research"`, `Model: "pro"` (or `"inherit"`) inspecting all 6 defect classes below |
| **Tier 2 (Standard)** | 1 `research` subagent with `Model: "flash"`; escalate to `"pro"` only if it flags an ambiguous Critical/High security, RBAC, or concurrency seam |
| **Tier 3 (Lightweight)** | Skip subagent review for small waves (`< 300` insertions) and rely on CI + static guards + Vitest; for larger Tier 3 waves use 1 `Model: "flash_lite"` or `"flash"` pass |

Delegate to a fresh read-only `research` subagent (zero author bias) inspecting **only** `git diff HEAD`, untracked wave files, and the directly adjacent seam files. Report **Critical** and **High** issues across these 6 checks:

1. **Destructive & Alternate Execution Paths**
   - Verify both non-destructive (`Copy`/`Hardlink`) and destructive (`Move`) paths, delete/rollback cleanup, and partial-failure recovery.
   - Ensure source files and DB rows stay consistent on injected errors.
2. **Migration `down()` With Populated FK Children**
   - Check dual SQLite + PostgreSQL schema parity, `CHECK` constraints, and full index/unique-index/FK recreation inside `sqlite_rebuild.rs`.
   - Confirm `down()` tests do **not** delete child FK rows beforehand and never silently lose rows via `ON DELETE CASCADE` (use `assert_sqlite_migration_down_up_preserves_tables` in `crates/marquee-db/tests/schema_and_pools/common.rs`).
3. **Invalid / Foreign / Duplicate / Empty API ID Arrays**
   - On every new or modified API endpoint accepting an ID array, verify explicit 4-case negative coverage: `[999_999_999]` (non-existent), `[other_parent_child_id]` (foreign scope), `[valid, valid]` (duplicates), and `[]` (empty) — all must return `400`/`404` or idempotently dedupe, **never** `500`.
4. **Lock Ordering Across Concurrent `write_tx`s**
   - Single `acquire_tx_advisory_locks` call per `write_tx` (all keys collected up front; enforced by `sidecar_boundaries.rs`).
   - Sort and dedup IDs before batch `FOR UPDATE` or DML; follow canonical parent→child lock order (`roles(Admin) -> settings(auth) -> roles sorted -> users sorted` for IAM).
   - Zero external HTTP, Argon2, or slow disk/process I/O inside `write_tx`; zero DB writes in HTTP `GET` handlers.
5. **Cross-Subsystem Core ↔ Sidecar Seams**
   - Whenever a sidecar policy, capability, or FK attaches to a Core entity (`users`, `roles`, `version_targets`, `libraries`), verify **every** Core mutation entry point (create, update, role/target reassignment, credential reset, delete, delegation) enforces it through a narrow hook in `crates/marquee-core/src/hooks.rs` (e.g., `UserPrivilegeGuard`, `RoleDeleteGuard`, `IdentityLifecycleHook`, `TargetLifecycleHook`).
6. **RBAC, Control Plane, Secrets & Contract Sync**
   - Explicit route policy (`Public`, `SelfService*`, or typed permission), interactive `SessionUser` on control-plane routes, `SecretString` + ChaCha20-Poly1305 encryption + `redact_secrets_in_text`, and `ui/openapi.json` / `ui/src/api/schema.d.ts` synced.

---

## 3. Fix, Re-Review Fix Diff & Commit

1. Fix confirmed **Critical** and **High** findings in-place (avoid unrelated refactors).
2. Re-review **only** the small fix diff to confirm zero second-order regressions.
3. Run targeted verification tests (including `pg_concurrent_*` on PostgreSQL when locking changed), then commit the single wave before starting the next.
4. **Guard & PG-Parity Promotion:** If a wave fixes a PostgreSQL dialect or lock bug, add a live regression test in `crates/marquee-server/tests/integration/postgres_parity.rs` or `pg_concurrent_*`. If a recurring structural defect class appears across `>= 2` waves, promote it to a static guard in `crates/marquee-core/tests/sidecar_boundaries.rs` or `crates/marquee-db/tests/schema_and_pools/parity.rs`.

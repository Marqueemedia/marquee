---
name: marquee-wave-review
description: >-
  Fast, quota-disciplined read-only diff review for multi-file feature or fix waves
  (>= 3 source files or >= 200 handwritten insertions, or any Tier 1 edit). Activate
  right before committing a wave to catch Critical/High bugs in <= 3 subagent turns.
---

# Marquee v2 — Pre-Commit Wave Review (Audit System v2)

Use this runbook **before committing standalone multi-file bugfix/tweak waves** (`>= 3` non-test source files, `>= 200` non-test insertions, or any standalone Tier 1 fix).
- **Two-Speed Multi-Wave Rule:** On **intermediate waves (`1..N-1`) of a planned multi-wave feature/rewrite**, do **not** run full multi-auditor passes per wave (use local `clippy` + targeted `nextest` + static guards, or at most 1 **`Model: "Gemini Neon (High)"`** pass on migration/destructive-FS waves, and spend the dual-frontier **`"Gemini Carbon (High)"` + `"Gemini Neon (High)"`** audit **once** after final Wave `N` via `marquee-code-audit` `--feature-brief`).

---

## 1. Pack the Zero-Token Wave Brief First (1 Command)

Never spawn a cold subagent to run `git diff` or `grep` loops on its own. Pack the filtered diff, touched slices, and cross-crate `pub` symbol callers locally first:

```bash
./scripts/audit-risk-tier.sh --wave-brief
```

- Target wave size: `<= 1,500` non-test production insertions per commit (hard block at `>= 2,500` non-test lines in `.githooks/pre-commit`; **test files are excluded** so thorough tests are never penalized).
- Never split a cohesive single-scope file just to hit an arbitrary line count; split files only along responsibility or I/O-vs-`write_tx` boundaries.

---

## 2. Explicit Frontier Subagent Routing (`NEVER` Use `"inherit"` or Generic `"pro"`/`"flash"`)

> **Hard Model Rule:** **NEVER** pass `Model: "inherit"` (which clones nested `Orchestrator` loops) and **NEVER** rely on generic `"pro"` / `"flash"` aliases (`"pro"` maps to `Helium` and `"flash"` maps to `Hydrogen`, bypassing `Carbon` and `Neon`). Always pass the explicit Gemini 4 `Model` prescribed by `--wave-brief`:

| Wave Classification (`--wave-brief`) | `invoke_subagent` `Model` & Turn Cap |
| :--- | :--- |
| **Critical Seam / Security & DB Tier 1** (any touch in `migration/*`, `system/backups/*`, `crypto.rs`, or `>= 80` T1 lines in `auth`/`iam`/`db`/`backups`) | **1** `research` subagent with **`Model: "Gemini Carbon (High)"`** (or **`"Gemini Neon (XHigh)"`**, `<= 3–4` turns; reads `/tmp/marquee-wave-brief.md` first) |
| **Tier 1 Substantive** (`>= 80` changed T1 lines in other Tier 1 slices) | **1** `research` subagent with **`Model: "Gemini Neon (High)"`** (`<= 3` turns; reads `/tmp/marquee-wave-brief.md` first) |
| **Tier 1 Surgical Spoke** (`< 80` changed T1 lines, 0 zero-threshold seams) | **1** `research` subagent with **`Model: "Gemini Neon (Medium)"`** (`<= 2–3` turns; save `Carbon (High)` + `Neon (High)` for end-of-feature `--feature-brief`) |
| **Tier 2 Rust Backend** (`>= 200` insertions or `>= 3` source files touching `crates/`, 0 T1 files) | **1** `research` subagent with **`Model: "Gemini Neon (Medium)"`** (`<= 3` turns; escalate to **`"Gemini Neon (High)"`** on flagged Critical/High race or auth seam) |
| **Tier 2 Frontend UI** (`>= 200` insertions or `>= 3` source files in `ui/` only, 0 T1 files) | **1** `research` subagent with **`Model: "Gemini Helium (High)"`** (`<= 3` turns; escalate to **`"Gemini Neon (High)"`** on flagged auth/security seam) |
| **Tier 2 Small** (`< 200` insertions & `< 3` files) or **Tier 3 `< 500` insertions** | **0 subagents** — rely on `pre-commit`, fast `nextest`, `typecheck`, `i18n:check`, and Vitest |
| **Tier 3 Large UI** (`>= 500` insertions, 0 Tier 1/2 files) | **1** `research` subagent with **`Model: "Gemini Helium (Medium)"`** (`<= 2` turns) |

### Subagent Prompt Template (Copy-Paste Pattern)
Pass this exact bounded instruction to the `research` subagent:
> *"Call `read_file` on `/tmp/marquee-wave-brief.md` in Turn 1. Obey its Static Guard Stamp (do NOT check `//!` headers, Core↔Sidecar imports, `reqwest`, single `acquire_tx_advisory_locks`, blocking `std::fs` in `async fn`, `.write_tx_retry` ratchets, or OpenAPI sync). Read at most 1–3 targeted line ranges on adjacent seam files in Turn 2 if needed, and report ONLY **Critical** and **High** defects across the 6 semantic checks below in Turn 3."*

### The 6 Semantic Checks (What Static Guards Cannot Prove)
1. **Destructive & Alternate FS Paths:** Both `Copy`/`Hardlink` and destructive `Move`/delete/recycle-bin paths preserve source/backup data and DB consistency on injected mid-flight errors.
2. **Migration `down()` & Dual-DB Parity:** Identical SQLite + PostgreSQL constraints/types, full index/unique-index/FK recreation in `sqlite_rebuild.rs`, and populated-FK `Migrator::down()` → `up()` row preservation (`assert_sqlite_migration_down_up_preserves_tables`).
3. **4-Case API ID-Array Validation:** Every new/modified ID-array endpoint handles `[999_999_999]`, `[other_parent_child_id]`, `[valid, valid]`, and `[]` with `400`/`404` or clean dedup — **never** `500`.
4. **PostgreSQL Lock Ordering & TX Hygiene:** Canonical parent→child lock key order (`roles(Admin) -> settings(auth) -> roles sorted -> users sorted` for IAM; sorted+deduped IDs before batch locks/DML), zero external HTTP/Argon2/disk I/O inside `write_tx`, zero DB writes on HTTP `GET`.
5. **Core ↔ Sidecar & Cross-Pipeline Seams:** Core entity mutations enforce sidecar policies via `crates/marquee-core/src/hooks.rs`; scoring/language/default changes stay consistent across offline `marquee-db/src/rollups/`, live search, delay bypass, `Clone to Advanced`, Arr v3, and backups.
6. **Authorization Logic & Secret Redaction:** `SessionUser` enforced on control-plane routes, live `!user.disabled` & anti-escalation inside `write_tx`, `SecretString` + ChaCha20-Poly1305 AAD + `redact_secrets_in_text`.

---

## 3. Fix & Commit Without Double-Subagent Burn

1. Fix confirmed **Critical** and **High** findings in-place.
2. **Direct Fix Verification (Skip Second Subagent Turn on `< 80`-Line Fixes):** Verify small, targeted fixes directly via `git diff` + regression test. Only spawn a second subagent pass if the fix fundamentally redesigned lock ordering or rollback state machines.
3. Run targeted verification tests (`cargo nextest run -P fast --workspace -E '...'`, plus `pg_concurrent_*` / `postgres_parity` when DB/locks changed) and commit the wave.
4. **Guard & PG-Parity Promotion:** Promote any PostgreSQL dialect/lock fix into `postgres_parity.rs` or `pg_concurrent_*`, and promote any structural bug class seen `>= 2` times into `sidecar_boundaries.rs` or `parity.rs`.

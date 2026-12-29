---
name: marquee-code-audit
description: >-
  Steady-state delta, feature, and rewrite audit runbook for Marquee v2 (Audit System v2).
  Activate when ./scripts/audit-risk-tier.sh --status shows a tripped slice gate before a
  new feature, at the completion of a multi-wave feature/rewrite, or when asked to audit.
---

# Marquee v2 — Steady-State Delta & Feature Audit Runbook (v2)

All 12 initial full-repo cold sweeps (`v2.0.0-rc.13..rc.31`) are complete. **Never run cold full-directory sweeps on untouched slices.** Audit System v2 tracks **per-slice git baselines** (`scripts/audit-slices.tsv`), packs subagent context locally for **0 AI tokens**, and strictly caps subagent models so audits finish in minutes instead of burning weekly quota.

---

## 1. Human Session & Subagent Quota Discipline

- **Human Top-Level Session Selection:**
  - *Routine multi-wave coding, UI, & tests:* Use **`Orchestrator (Neon)`** (with `Medium`/`High` planner + `Helium`/`Hydrogen` executor) or **`Gemini Neon (Medium / High)`**. Avoid leaving `Neon (Extra / XHigh)` or `Carbon (High)` pinned across routine edit/compile loops.
  - *End-of-feature audits & subtle concurrency design:* Use **`Gemini Neon (High)`** (reserve `Neon Extra` or `Carbon High` strictly for cold architectural specs or elusive race/deadlock root-causing).
- **Hard Subagent Rule (Explicit Frontier Gemini 4 Models — `NEVER` Use `"inherit"`, `Orchestrator (...)`, or Generic `"pro"`/`"flash"`):**
  - **NEVER** pass `Model: "inherit"` (or omit `Model`) on `invoke_subagent` for `research` auditors — inheriting `Orchestrator` multiplies token burn across file-read turns.
  - **NEVER** rely on generic `"pro"` / `"flash"` aliases for Tier 1 or Rust audits (`"pro"` routes to `Helium` and `"flash"` routes to `Hydrogen`, which can miss multi-step Slice 7–8 auth/DB/lock bugs).
  - Always pass the explicit Gemini 4 model prescribed by `audit-risk-tier.sh` (`"Gemini Carbon (High)"`, `"Gemini Neon (XHigh)"`, `"Gemini Neon (High)"`, `"Gemini Neon (Medium)"`, or `"Gemini Helium (High)"`), hand each subagent a pre-packed `/tmp/marquee-*-brief*.md` file, and enforce a **`<= 4` turn budget**.

---

## 2. Check Per-Slice Audit Gate Status (1 Command)

Before starting any **new feature** (or after completing the final wave of a multi-wave feature/rewrite), run:

```bash
./scripts/audit-risk-tier.sh --status
```

### Steady-State Gate Thresholds (Per-Slice Baselines via `Audit-Slices:` Trailers)
- **Zero-Threshold Critical Seams (`1` line trips gate):** Any edit to `crates/marquee-db/src/migration/*`, `crates/marquee-core/src/system/backups/*`, or `crates/marquee-core/src/crypto.rs`.
- **Tier 1 Slice Gate:** Any single Tier 1 slice hits **`>= 400` added lines** (warn at `250`) or **`>= 10` modified source files**, OR combined dirty Tier 1 hits **`>= 900` added lines**.
- **Tier 2 Slice Gate:** Any single Tier 2 slice hits **`>= 1,200` added lines** (warn at `800`), OR combined dirty Tier 2 hits **`>= 2,500` added lines** (note: `crates/*/data/*.json` embedded catalogs count as Tier 2 production code).
- **Tier 3 Exemption & Zero File-Line Rules:** Pure Tier 3 changes (`read_models/*`, system diagnostics, display Vue components, locales, tests, docs) **never** trip backend code audits, and there is **no per-file line-count gate** (split files strictly along responsibility or I/O-vs-`write_tx` boundaries, never to hit an arbitrary line number).

---

## 3. Multi-Wave Feature & Rewrite Rhythm (Zero Double-Auditing)

1. **Pre-Wave-1 Clean Check:** Run `./scripts/audit-risk-tier.sh --status` before Wave 1; if unrelated slices are tripped, clear them first and note `<pre_wave_1_sha>`.
2. **During Intermediate Waves `1..N-1` (`<= 1,500` non-test prod lines/wave, tests excluded):**
   - **Skip multi-auditor passes on intermediate waves** of a planned multi-wave feature so you never pay frontier tokens twice on the same diff. Rely on `clippy`, targeted `nextest`, static guards, and at most a single **`Model: "Gemini Neon (High)"`** check if an intermediate wave contains a migration `down()` or destructive FS move.
3. **Post-Wave-`N` Cohesive Audit (Pack Context First — 0 Tokens):**
   - **For a multi-wave feature or rewrite (Hub + Spokes):**
     ```bash
     ./scripts/audit-risk-tier.sh --feature-brief <pre_wave_1_sha> --spec docs/<FEATURE>_TECH_SPEC.md
     ```
     Bundles the primary Hub slice(s) **plus every touched Tier 1 spoke (even 10-line edits in `migration/`, `rollups/`, `delayed/`, `scanner/`, `backups/`, `arr-v3/`)** into `/tmp/marquee-feature-brief.md`.
   - **For a single tripped slice:**
     ```bash
     ./scripts/audit-risk-tier.sh --slice-brief <slice_id>
     ```
     Auto-detects **`DELTA`**, **`REWRITE`** (`>= 150` deleted lines or `>= 40%` churn), or **`COLD`** (new slice), and packs diff hunks, cross-crate `pub` callers, and existing slice test names into `/tmp/marquee-slice-brief-<id>.md`.

### Right-Sized Frontier Subagent Ladder
- **Tier 1 Standard Delta (`>= 400` added L), Hub+Spoke Feature, or Any Tier 1 `REWRITE`:** **Max 2** cross-model frontier `research` subagents (`<= 4` turns each), split cleanly by orthogonal seam:
  - *Auditor A — **`Model: "Gemini Carbon (High)"`** (Data, State & Upgrade Safety):* Migrations, `sqlite_rebuild.rs`, PG lock ordering, offline rollups, legacy RC serde + `bootstrap` non-clobber, crypto/backup/restore round-trip.
  - *Auditor B — **`Model: "Gemini Neon (High)"`** (or **`"Gemini Neon (XHigh)"`** on `auth`/`iam`/`db`/`backups`/`crypto`; Callsites, Security & Parity):* Destructive FS rollback, RBAC/`SessionUser`/anti-escalation, 4-case ID arrays, 6-pipeline behavioral parity, Arr v3, UI deep-links/legacy entities, and `--spec` parity.
- **Tier 1 Micro-Delta (`< 400` added L, non-rewrite):** **1** `research` subagent with **`Model: "Gemini Carbon (High)"`** on zero-threshold / `auth` / `iam` / `db` / `backups` / `crypto` slices, or **`Model: "Gemini Neon (High)"`** on other Tier 1 slices (`<= 3–4` turns).
- **Tier 2 `REWRITE`:** **1** `research` subagent with **`Model: "Gemini Neon (High)"`** (`<= 3–4` turns).
- **Tier 2 Non-Rewrite Delta:** **1** `research` subagent with **`Model: "Gemini Neon (Medium)"`** on Rust slices (or **`Model: "Gemini Helium (High)"`** on `ui:stateful-and-settings`, `<= 3` turns; escalate to **`"Gemini Neon (High)"`** if it flags an ambiguous Critical/High bug).
- **Tier 3 / Clean Slices (`0` dirty files):** **0 subagents**.

---

## 4. Six Mandatory Feature & Rewrite Invariants (Focus Only Beyond Static Guards)

Every generated brief includes the **Zero-Token Static Guard Stamp** forbidding auditors from wasting turns on `//!` headers, Core↔Sidecar imports, `reqwest`, single `acquire_tx_advisory_locks`, blocking `std::fs` in `async fn`, `.write_tx_retry` ratchets, or OpenAPI sync. Auditors hunt strictly for:

1. **Dropped Invariants in `REWRITE` Mode:** Compare `-` (deleted) lines in `<base>..HEAD` against replacement code so no PG lock order, root-confinement check, anti-escalation guard, or error rollback is silently lost.
2. **Multi-Pipeline Evaluation & Default-Resolution Parity ("Zero Forgotten 6th Callsite"):**
   - Scoring/language/size/upgrade rules must match across: (a) offline `marquee-db/src/rollups/`, (b) live `acquisition/search/*`, (c) `acquisition/grab/delayed/*` hold bypass, (d) `scanner/*` & `importer/*`, (e) `simple_clone.rs` & `marquee-arr-v3`, and (f) UI simulator/presets (including embedded `crates/*/data/*.json` stage contiguity).
   - New inherited parent defaults/FKs (e.g. `libraries.default_daily_quality_profile_id`) must wire **all** paths: CRUD, `quick_add`, `scanner`, sidecar `requests/{fulfill,options}`, **and** async stub→hydration promotion (`import_lists` → `catalog::refresh`).
3. **Legacy RC/GA Serde Upgrade + Boot-Repair Non-Clobber:** Existing DB JSON/rows deserialize without shifting live behavior (`#[serde(default)]` compat), **and** `bootstrap/` (`backfills.rs` / `repair_*_tx`) never clobbers new v2 variants back to v1 on server restart.
4. **Zero-Touch Schema, Lock & Backup Omission Check:** Populated-FK `Migrator::down()` → `up()`, full index/FK recreation in `sqlite_rebuild.rs`, parent→child PG lock order + type-narrowing/delete guards, and `system/backups/{archive,config_restore,validation}` round-trip.
5. **UI IA Reorganization, Deep-Links & Legacy-Entity Visibility:** Legacy `?tab=...` query params redirect cleanly, unscoped (`media_type == "any"`) entities remain visible/badged, and per-entity editors never fire hidden global mutations.
6. **Tech-Spec Contract Parity (`--spec`):** Cross-check every locked decision and Verification Matrix item in `docs/*_TECH_SPEC.md` against landed code and tests.

---

## 5. Verify Guards, Fix & Stamp Per-Slice Checkpoint

1. Run fast deterministic guards (`0` tokens, always using `--workspace -E` to keep Cargo's unified feature cache):
   ```bash
   ./scripts/audit-risk-tier.sh --verify-manifest
   cargo nextest run -P fast --workspace -E 'package(marquee-core) & binary(sidecar_boundaries)'
   cargo nextest run -P fast --workspace -E 'package(marquee-server) & (test(rbac_zero_escape) | test(openapi))'
   ```
2. Promote any PG SQL/lock fix to `postgres_parity.rs` or `pg_concurrent_*`, and any recurring (`>= 2×`) structural bug to `sidecar_boundaries.rs` or `parity.rs`.
3. Fix Critical/High findings, verify `./scripts/ci-check.sh`, and commit with an explicit **`Audit-Slices:` trailer** on any commit (e.g., `chore(audit): ...` or the feature's final fix commit — **no `Cargo.toml` SemVer bump required**, avoiding full-workspace recompiles) so **only the audited slices reset**:
   ```text
   chore(audit): harden <feature or slice summary>

   Audit-Slices: <slice-id-1>, <slice-id-2>
   ```
   *(Use `Audit-Slices: all` only on full-repo consolidation checkpoints.)*

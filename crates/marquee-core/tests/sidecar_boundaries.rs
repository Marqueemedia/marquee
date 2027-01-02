//! Automated CI architecture guard enforcing Marquee v2's Core-vs-Sidecar boundaries,
//! HTTP layer isolation, and workspace Rust `//!` module header coverage.
//!
//! Owns static source-level checks across workspace crates:
//! 1. Core Kernel modules must never import sidecar modules (`requests`, `invites`, `watchlist`,
//!    `import_lists`) or sidecar SeaORM entities (`media_requests`, `user_invites`,
//!    `user_watchlist_*`, `import_lists*`, etc.).
//! 2. Sidecar modules must never import Core auth/RBAC/identity/settings/schedule SeaORM entities
//!    (`users`, `roles`, `role_permissions`, `user_roles`, `user_permission_overrides`,
//!    `user_identities`, `sessions`, `api_keys`, `settings`, `job_schedules`).
//! 3. `marquee-core` must never depend on or reference `reqwest` directly.
//! 4. No single `.write_tx(...)` or `.write_tx_retry(...)` closure in `marquee-core` may chain
//!    multiple `acquire_tx_advisory_locks` / `acquire_tx_advisory_lock_key` calls.
//! 5. Every non-generated Rust source file under `crates/*/src/` (excluding `entities/` and
//!    `migration/`) must begin with a `//!` module header per `AGENTS.md` Section 3.5.
//! 6. Production `async fn` bodies across `crates/*/src/` must not call blocking `std::fs::*`
//!    (except pure in-memory `std::fs::Permissions::from_mode`) or `std::thread::sleep` outside
//!    `spawn_blocking`.
//! 7. Legacy locked `.write_tx(...)` calls in `marquee-core` are ratcheted so no new locked
//!    transaction can bypass `.write_tx_retry(...)`.
//! 8. `scripts/audit-slices.tsv` must deterministically claim 100% of non-generated source and
//!    embedded `data/` files across `crates/` and `ui/src/` with zero stale/empty slices.
//!
//! Only the composition root (`lib.rs`, `runtime.rs`) and explicitly documented read-only /
//! Track-4 allowlisted files may bridge Core and Sidecar layers, so any accidental regression
//! fails CI.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const SIDECAR_DIRS: &[&str] = &[
    "requests",
    "invites",
    "watchlist",
    "import_lists",
    "retention",
    "subtitles",
];

const SIDECAR_MODULES: &[&str] = &[
    "crate::requests",
    "crate::invites",
    "crate::watchlist",
    "crate::import_lists",
    "crate::retention",
    "crate::subtitles",
];

const SIDECAR_ENTITIES: &[&str] = &[
    "media_requests",
    "media_request_seasons",
    "media_issues",
    "media_issue_watchers",
    "media_issue_comments",
    "media_watch_state",
    "media_watch_sync_cursors",
    "retention_rules",
    "retention_candidates",
    "retention_history",
    "subtitle_providers",
    "subtitle_profiles",
    "subtitle_profile_items",
    "subtitle_profile_assignments",
    "media_subtitles",
    "subtitle_history",
    "subtitle_blocklist",
    "role_request_profile_grants",
    "user_request_profile_grants",
    "role_request_quotas",
    "user_request_quotas",
    "user_invites",
    "user_watchlist_items",
    "user_watchlist_links",
    "user_watchlist_preferences",
    "import_lists",
    "import_list_items",
    "import_list_managed_targets",
    "import_list_tags",
    "user_import_list_preferences",
];

const CORE_FORBIDDEN_IN_SIDECARS_ENTITIES: &[&str] = &[
    "users",
    "roles",
    "role_permissions",
    "user_roles",
    "user_permission_overrides",
    "user_identities",
    "sessions",
    "api_keys",
    "settings",
    "job_schedules",
];

/// Files outside sidecar directories that are explicitly permitted to bridge Core & Sidecar
/// layers (composition root, read-only Discover CQRS view, Tag summary count, or Track-4
/// backup config validator). Every entry here must be intentional and verified to exist.
const CORE_TO_SIDECAR_ALLOWLIST: &[&str] = &[
    "lib.rs",
    "runtime.rs",
    "read_models/discover.rs",
    "read_models/mobile.rs",
    "read_models/matchmaker.rs",
    "read_models/rewind.rs",
    "read_models/taste.rs",
    "read_models/taste_tests.rs",
    "tags.rs",
    "system/backups/config_restore.rs",
    "system/backups/settings_registry.rs",
    "system/backups/validation/mod.rs",
    "system/backups/key_rotation.rs",
];

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).expect("read directory");
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Strips `//` line comments and nested `/* ... */` block comments while preserving string
/// literals so doc-comments describing boundaries don't trigger false positives.
fn strip_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut block_depth: usize = 0;
    let mut in_string = false;

    while i < bytes.len() {
        if block_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
                out.push(' ');
            } else {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }

        if in_string {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            if ch == '\\' && i + 1 < bytes.len() {
                let next = src[i + 1..].chars().next().unwrap();
                out.push(next);
                i += 1 + next.len_utf8();
            } else {
                if ch == '"' {
                    in_string = false;
                }
                i += ch.len_utf8();
            }
            continue;
        }

        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }

        let ch = src[i..].chars().next().unwrap();
        if ch == '"' {
            in_string = true;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Extracts every SeaORM entity module name referenced via `entities::<name>` or
/// `entities::{ a, b as c, d::Column }` in comment-stripped Rust source.
fn extract_referenced_entities(code: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let needle = "entities::";
    let mut offset = 0;

    while let Some(pos) = code[offset..].find(needle) {
        let abs = offset + pos;
        let preceded_by_ident = abs > 0 && is_ident_char(code.as_bytes()[abs - 1]);
        offset = abs + needle.len();
        if preceded_by_ident {
            continue;
        }
        let rest = code[offset..].trim_start();
        if let Some(after_brace) = rest.strip_prefix('{') {
            let mut depth = 1usize;
            let mut end = 0usize;
            for (idx, ch) in after_brace.char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = idx;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let block = &after_brace[..end];
            // Split top-level comma-separated entries inside `entities::{ ... }`.
            let mut item_depth = 0usize;
            let mut start = 0usize;
            for (idx, ch) in block.char_indices() {
                match ch {
                    '{' => item_depth += 1,
                    '}' => item_depth = item_depth.saturating_sub(1),
                    ',' if item_depth == 0 => {
                        record_first_ident(&block[start..idx], &mut found);
                        start = idx + 1;
                    }
                    _ => {}
                }
            }
            record_first_ident(&block[start..], &mut found);
        } else {
            record_first_ident(rest, &mut found);
        }
    }

    found
}

fn record_first_ident(segment: &str, out: &mut BTreeSet<String>) {
    let trimmed = segment.trim();
    if trimmed.is_empty() {
        return;
    }
    let ident: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if !ident.is_empty() && ident != "self" && ident != "prelude" {
        out.insert(ident);
    }
}

fn contains_module_path(code: &str, module_path: &str) -> bool {
    let mut offset = 0;
    while let Some(pos) = code[offset..].find(module_path) {
        let abs = offset + pos;
        let before_ok = abs == 0 || !is_ident_char(code.as_bytes()[abs - 1]);
        let end = abs + module_path.len();
        let after_ok = end == code.len() || !is_ident_char(code.as_bytes()[end]);
        if before_ok && after_ok {
            return true;
        }
        offset = end;
    }
    false
}

#[test]
fn core_kernel_never_imports_sidecar_modules_or_entities() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_root, &mut files);
    files.sort();

    // Ensure every allowlist path still exists so stale exceptions are removed promptly.
    for allowed in CORE_TO_SIDECAR_ALLOWLIST {
        assert!(
            src_root.join(allowed).exists(),
            "CORE_TO_SIDECAR_ALLOWLIST entry '{allowed}' no longer exists — remove stale allowlist entry"
        );
    }

    let mut violations = Vec::new();

    for file in files {
        let rel = file
            .strip_prefix(&src_root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");

        let is_sidecar = SIDECAR_DIRS
            .iter()
            .any(|dir| rel.starts_with(&format!("{dir}/")));
        if is_sidecar || CORE_TO_SIDECAR_ALLOWLIST.contains(&rel.as_str()) {
            continue;
        }

        let raw = fs::read_to_string(&file).expect("read rust source");
        let code = strip_comments(&raw);

        for sidecar_mod in SIDECAR_MODULES {
            if contains_module_path(&code, sidecar_mod) {
                violations.push(format!(
                    "{rel}: Core module imports/references sidecar module `{sidecar_mod}`"
                ));
            }
        }

        let entities = extract_referenced_entities(&code);
        for ent in SIDECAR_ENTITIES {
            if entities.contains(*ent) {
                violations.push(format!(
                    "{rel}: Core module imports/references sidecar SeaORM entity `{ent}`"
                ));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Core-vs-Sidecar boundary violations detected:\n{}",
        violations.join("\n")
    );
}

#[test]
fn sidecars_never_import_core_auth_rbac_identity_settings_or_schedule_entities() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    for dir in SIDECAR_DIRS {
        collect_rs_files(&src_root.join(dir), &mut files);
    }
    files.sort();

    assert!(
        !files.is_empty(),
        "expected sidecar source files under {SIDECAR_DIRS:?}"
    );

    let mut violations = Vec::new();

    for file in files {
        let rel = file
            .strip_prefix(&src_root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read_to_string(&file).expect("read sidecar rust source");
        let code = strip_comments(&raw);
        let entities = extract_referenced_entities(&code);

        for forbidden in CORE_FORBIDDEN_IN_SIDECARS_ENTITIES {
            if entities.contains(*forbidden) {
                violations.push(format!(
                    "{rel}: Sidecar directly imports Core SeaORM entity `{forbidden}` (use Core service contracts instead)"
                ));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Sidecar-to-Core table boundary violations detected:\n{}",
        violations.join("\n")
    );
}

#[test]
fn marquee_core_never_depends_on_or_calls_reqwest() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = fs::read_to_string(manifest_dir.join("Cargo.toml"))
        .expect("read crates/marquee-core/Cargo.toml");
    let has_reqwest_dep = cargo_toml.lines().any(|line| {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        trimmed.starts_with("reqwest ")
            || trimmed.starts_with("reqwest=")
            || trimmed.starts_with("reqwest.")
    });
    assert!(
        !has_reqwest_dep,
        "crates/marquee-core/Cargo.toml must not depend on `reqwest` — keep all outbound HTTP adapters inside `marquee-integrations`"
    );

    let src_root = manifest_dir.join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_root, &mut files);
    files.sort();

    let mut violations = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(&src_root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read_to_string(&file).expect("read core rust source");
        let code = strip_comments(&raw);
        if contains_module_path(&code, "reqwest::") || contains_module_path(&code, "use reqwest") {
            violations.push(format!(
                "{rel}: marquee-core references `reqwest` directly (move HTTP protocol code into marquee-integrations)"
            ));
        }
    }

    assert!(
        violations.is_empty(),
        "HTTP layer boundary violations in marquee-core:\n{}",
        violations.join("\n")
    );
}

fn collect_non_generated_crate_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).expect("read directory");
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "entities" | "migration") {
                continue;
            }
            collect_non_generated_crate_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn has_module_doc_header(raw: &str) -> bool {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("#![") {
            continue;
        }
        return trimmed.starts_with("//!") || trimmed.starts_with("/*!");
    }
    false
}

#[test]
fn all_non_generated_workspace_rust_modules_have_doc_headers() {
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates workspace directory");

    let mut crate_dirs: Vec<PathBuf> = fs::read_dir(crates_dir)
        .expect("read crates/")
        .map(|entry| entry.expect("crate dir entry").path())
        .filter(|path| path.is_dir() && path.join("src").is_dir())
        .collect();
    crate_dirs.sort();
    assert!(
        crate_dirs.len() >= 6,
        "expected at least 6 workspace crates under {}",
        crates_dir.display()
    );

    let mut checked_files = 0usize;
    let mut missing = Vec::new();

    for crate_dir in crate_dirs {
        let mut files = Vec::new();
        collect_non_generated_crate_rs_files(&crate_dir.join("src"), &mut files);
        files.sort();

        for file in files {
            checked_files += 1;
            let raw = fs::read_to_string(&file).expect("read rust source");
            if !has_module_doc_header(&raw) {
                let rel = file
                    .strip_prefix(crates_dir)
                    .unwrap_or(&file)
                    .to_string_lossy()
                    .replace('\\', "/");
                missing.push(format!("crates/{rel}"));
            }
        }
    }

    assert!(
        checked_files >= 300,
        "expected to audit at least 300 workspace Rust source files, audited {checked_files}"
    );
    assert!(
        missing.is_empty(),
        "Workspace Rust modules missing a top-of-file `//!` module header (AGENTS.md Section 3.5):\n{}",
        missing.join("\n")
    );
}

/// If `bytes[i..]` starts a Rust string, raw string (`r#*"..."#*`), or char literal (`'a'`, `'\n'`),
/// returns the index immediately after the closing delimiter.
fn skip_rust_literal(bytes: &[u8], i: usize) -> Option<usize> {
    let b = *bytes.get(i)?;
    if b == b'"' {
        let mut j = i + 1;
        while j < bytes.len() {
            if bytes[j] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j] == b'"' {
                return Some(j + 1);
            }
            j += 1;
        }
        return Some(bytes.len());
    }
    if b == b'r'
        && (i == 0 || !is_ident_char(bytes[i - 1]))
        && i + 1 < bytes.len()
        && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#')
    {
        let mut j = i + 1;
        let mut hashes = 0usize;
        while j < bytes.len() && bytes[j] == b'#' {
            hashes += 1;
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b'"' {
            j += 1;
            while j < bytes.len() {
                if bytes[j] == b'"' {
                    let mut k = 0usize;
                    while k < hashes && j + 1 + k < bytes.len() && bytes[j + 1 + k] == b'#' {
                        k += 1;
                    }
                    if k == hashes {
                        return Some(j + 1 + hashes);
                    }
                }
                j += 1;
            }
            return Some(bytes.len());
        }
    }
    if b == b'\'' && i + 2 < bytes.len() {
        if bytes[i + 1] == b'\\' && i + 3 < bytes.len() && bytes[i + 3] == b'\'' {
            return Some(i + 4);
        }
        if bytes[i + 2] == b'\'' {
            return Some(i + 3);
        }
    }
    None
}

/// Finds the matching closing delimiter for `open_ch` at `open_idx`, skipping Rust string,
/// raw-string, and char literals so delimiters inside literals cannot skew nesting depth.
fn find_matching_delim(code: &str, open_idx: usize, open_ch: u8, close_ch: u8) -> Option<usize> {
    let bytes = code.as_bytes();
    let mut i = open_idx;
    let mut depth = 0usize;

    while i < bytes.len() {
        if let Some(next_i) = skip_rust_literal(bytes, i) {
            i = next_i;
            continue;
        }
        let b = bytes[i];
        if b == open_ch {
            depth += 1;
        } else if b == close_ch {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn find_matching_brace(code: &str, open_idx: usize) -> Option<usize> {
    find_matching_delim(code, open_idx, b'{', b'}')
}

fn is_test_source_rel_path(rel: &str) -> bool {
    rel.ends_with("_tests.rs")
        || rel.ends_with("/tests.rs")
        || rel == "tests.rs"
        || rel.contains("/tests/")
}

/// Returns `true` if a `cfg(...)` predicate *requires* `test` to be enabled:
/// - `test` -> `true`
/// - `all(a, b, ...)` -> `true` if any argument requires `test`
/// - `any(a, b, ...)` -> `true` only if *every* argument requires `test` (so `any(unix, test)` is preserved!)
/// - `not(...)` -> `false` (so `not(test)` is preserved)
fn cfg_requires_test(expr: &str) -> bool {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed == "test" {
        return true;
    }
    if let Some(inner) = strip_cfg_call(trimmed, "not") {
        let _ = inner;
        return false;
    }
    if let Some(inner) = strip_cfg_call(trimmed, "all") {
        return split_top_level_cfg_args(inner)
            .into_iter()
            .any(cfg_requires_test);
    }
    if let Some(inner) = strip_cfg_call(trimmed, "any") {
        let args = split_top_level_cfg_args(inner);
        return !args.is_empty() && args.into_iter().all(cfg_requires_test);
    }
    false
}

fn strip_cfg_call<'a>(expr: &'a str, name: &str) -> Option<&'a str> {
    let rest = expr.strip_prefix(name)?.trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let close_p = find_matching_delim(rest, 0, b'(', b')')?;
    if !rest[close_p + 1..].trim().is_empty() {
        return None;
    }
    Some(&rest[1..close_p])
}

fn split_top_level_cfg_args(inner: &str) -> Vec<&str> {
    let bytes = inner.as_bytes();
    let mut args = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next_i) = skip_rust_literal(bytes, i) {
            i = next_i;
            continue;
        }
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                let seg = inner[start..i].trim();
                if !seg.is_empty() {
                    args.push(seg);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        args.push(tail);
    }
    args
}

/// Masks `#[cfg(...test...)]`-gated items (modules, fns, declarations) with spaces while
/// preserving newlines so line numbers stay accurate. Expects comment-stripped Rust source.
fn strip_cfg_test_items(code: &str) -> String {
    let bytes = code.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0usize;

    while i < bytes.len() {
        if let Some(next_i) = skip_rust_literal(bytes, i) {
            i = next_i;
            continue;
        }
        if bytes[i] == b'#' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'[' {
                let Some(close_bracket) = find_matching_delim(code, j, b'[', b']') else {
                    i += 1;
                    continue;
                };
                let mut k = j + 1;
                while k < close_bracket && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if bytes[k..close_bracket].starts_with(b"cfg") {
                    let mut p = k + 3;
                    while p < close_bracket && bytes[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if p < close_bracket
                        && bytes[p] == b'('
                        && let Some(close_paren) = find_matching_delim(code, p, b'(', b')')
                        && close_paren < close_bracket
                        && cfg_requires_test(&code[p + 1..close_paren])
                    {
                        // Skip any chained outer attributes `#[...]` before the item body.
                        let mut cur = close_bracket + 1;
                        let mut item_end = cur;
                        loop {
                            while cur < bytes.len() && bytes[cur].is_ascii_whitespace() {
                                cur += 1;
                            }
                            if cur < bytes.len() && bytes[cur] == b'#' {
                                let mut attr_j = cur + 1;
                                while attr_j < bytes.len() && bytes[attr_j].is_ascii_whitespace() {
                                    attr_j += 1;
                                }
                                if attr_j < bytes.len()
                                    && bytes[attr_j] == b'['
                                    && let Some(next_close) =
                                        find_matching_delim(code, attr_j, b'[', b']')
                                {
                                    cur = next_close + 1;
                                    continue;
                                }
                            }
                            break;
                        }
                        let mut paren_depth = 0usize;
                        let mut bracket_depth = 0usize;
                        while cur < bytes.len() {
                            if let Some(next_cur) = skip_rust_literal(bytes, cur) {
                                cur = next_cur;
                                continue;
                            }
                            match bytes[cur] {
                                b'(' => paren_depth += 1,
                                b')' => paren_depth = paren_depth.saturating_sub(1),
                                b'[' => bracket_depth += 1,
                                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                                b';' | b',' if paren_depth == 0 && bracket_depth == 0 => {
                                    item_end = cur + 1;
                                    break;
                                }
                                b'}' if paren_depth == 0 && bracket_depth == 0 => {
                                    // Inside a struct/enum/match block, stop before the enclosing `}`.
                                    item_end = cur;
                                    break;
                                }
                                b'{' if paren_depth == 0 && bracket_depth == 0 => {
                                    item_end = find_matching_brace(code, cur)
                                        .map(|end_b| end_b + 1)
                                        .unwrap_or(bytes.len());
                                    break;
                                }
                                _ => {}
                            }
                            cur += 1;
                        }
                        let mask_end = item_end.min(out.len());
                        for b in &mut out[i..mask_end] {
                            if *b != b'\n' {
                                *b = b' ';
                            }
                        }
                        i = item_end.max(close_bracket + 1);
                        continue;
                    }
                }
                i = close_bracket + 1;
                continue;
            }
        }
        i += 1;
    }

    String::from_utf8(out).expect("utf-8 preserved when masking ASCII tokens")
}

fn find_tx_closure_bodies<'a>(code: &'a str, needles: &[&str]) -> Vec<(usize, &'a str)> {
    let mut bodies = Vec::new();
    let bytes = code.as_bytes();
    for needle in needles {
        let mut offset = 0;
        while let Some(pos) = code[offset..].find(needle) {
            let start = offset + pos;
            let after = start + needle.len();
            offset = after;
            // Ensure `.write_tx` does not double-match `.write_tx_retry` or other suffixes.
            if after < bytes.len() && is_ident_char(bytes[after]) {
                continue;
            }
            let mut j = after;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            // Optional turbofish `::<...>` before `(`.
            if j + 2 < bytes.len() && &bytes[j..j + 3] == b"::<" {
                let Some(close_angle) = find_matching_delim(code, j + 2, b'<', b'>') else {
                    continue;
                };
                j = close_angle + 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
            }
            if j >= bytes.len() || bytes[j] != b'(' {
                continue;
            }
            let open_paren = j;
            let Some(close_paren) = find_matching_delim(code, open_paren, b'(', b')') else {
                continue;
            };
            j = open_paren + 1;
            while j < close_paren && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            // Optional `move` keyword before closure parameter list `|...|`.
            if j + 4 < close_paren
                && &bytes[j..j + 4] == b"move"
                && !is_ident_char(bytes[j + 4])
            {
                j += 4;
                while j < close_paren && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
            }
            if j >= close_paren || bytes[j] != b'|' {
                continue;
            }
            j += 1;
            while j < close_paren && bytes[j] != b'|' {
                j += 1;
            }
            if j >= close_paren {
                continue;
            }
            j += 1;
            while j < close_paren && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= close_paren {
                continue;
            }
            let line = code[..start].bytes().filter(|&b| b == b'\n').count() + 1;
            if bytes[j] == b'{' {
                if let Some(close_idx) = find_matching_brace(code, j) {
                    bodies.push((line, &code[j..=close_idx]));
                }
            } else {
                // Expression closure body (e.g. `|tx| Box::pin(async move { ... })`).
                bodies.push((line, &code[j..close_paren]));
            }
        }
    }
    bodies
}

fn find_write_tx_closure_bodies(code: &str) -> Vec<(usize, &str)> {
    find_tx_closure_bodies(code, &[".write_tx_retry", ".write_tx"])
}

fn imports_std_fs(code: &str) -> bool {
    let bytes = code.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next_i) = skip_rust_literal(bytes, i) {
            i = next_i;
            continue;
        }
        if bytes[i..].starts_with(b"use")
            && (i == 0 || !is_ident_char(bytes[i - 1]))
            && (i + 3 == bytes.len() || !is_ident_char(bytes[i + 3]))
        {
            let stmt_start = i + 3;
            let Some(rel_semi) = code[stmt_start..].find(';') else {
                i = stmt_start;
                continue;
            };
            let stmt = code[stmt_start..stmt_start + rel_semi].trim();
            let stmt = stmt.strip_prefix("::").unwrap_or(stmt);
            let check_std_branch = |s: &str| -> bool {
                let s = s.trim();
                let s = s.strip_prefix("::").unwrap_or(s);
                let Some(after_std) = s.strip_prefix("std::") else {
                    return false;
                };
                if let Some(rest) = after_std.strip_prefix("fs")
                    && (rest.is_empty() || !is_ident_char(rest.as_bytes()[0]))
                {
                    return true;
                }
                if let Some(brace_inner) = after_std
                    .strip_prefix('{')
                    .and_then(|inner| inner.strip_suffix('}'))
                {
                    for item in brace_inner.split(',') {
                        let first = item.trim();
                        if first == "fs"
                            || first.starts_with("fs::")
                            || first.starts_with("fs ")
                        {
                            return true;
                        }
                    }
                }
                false
            };
            if check_std_branch(stmt) {
                return true;
            }
            if let Some(brace_inner) = stmt
                .strip_prefix('{')
                .and_then(|inner| inner.strip_suffix('}'))
                && brace_inner.split(',').any(check_std_branch)
            {
                return true;
            }
            i = stmt_start + rel_semi + 1;
            continue;
        }
        i += 1;
    }
    false
}

/// Masks `spawn_blocking(|| ...)` / `spawn_blocking(move || ...)` closure spans inside an
/// `async fn` body. Leaves method calls (`foo.spawn_blocking(...)`) and eagerly evaluated
/// non-closure arguments (`spawn_blocking(std::fs::read_to_string(p))`) unmasked so blocking
/// calls on the async thread are still caught.
fn mask_spawn_blocking_calls(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut out = bytes.to_vec();
    let needle = "spawn_blocking";
    let mut i = 0usize;

    while i < bytes.len() {
        if let Some(next_i) = skip_rust_literal(bytes, i) {
            i = next_i;
            continue;
        }
        if bytes[i..].starts_with(needle.as_bytes())
            && (i == 0 || (!is_ident_char(bytes[i - 1]) && bytes[i - 1] != b'.'))
            && (i + needle.len() == bytes.len() || !is_ident_char(bytes[i + needle.len()]))
        {
            let mut j = i + needle.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len()
                && bytes[j] == b'('
                && let Some(close_p) = find_matching_delim(body, j, b'(', b')')
            {
                let mut arg = j + 1;
                while arg < close_p && bytes[arg].is_ascii_whitespace() {
                    arg += 1;
                }
                if arg + 4 <= close_p
                    && &bytes[arg..arg + 4] == b"move"
                    && !is_ident_char(bytes[arg + 4])
                {
                    arg += 4;
                    while arg < close_p && bytes[arg].is_ascii_whitespace() {
                        arg += 1;
                    }
                }
                if arg < close_p && bytes[arg] == b'|' {
                    for b in &mut out[j..=close_p] {
                        if *b != b'\n' {
                            *b = b' ';
                        }
                    }
                    i = close_p + 1;
                    continue;
                }
            }
        }
        i += 1;
    }

    String::from_utf8(out).expect("utf-8 preserved when masking spawn_blocking")
}

/// Scans comment-stripped, `cfg(test)`-stripped Rust source for blocking `std::fs::*`
/// (excluding pure in-memory `std::fs::Permissions::from_mode`), bare `fs::*` (when `std::fs`
/// is imported), or `std::thread::sleep(...)` calls inside `async fn` outside `spawn_blocking`.
fn find_async_blocking_calls(code: &str) -> Vec<(usize, String, String)> {
    const ALLOWED_STD_FS_CALLS: &[&str] = &[
        "std::fs::Permissions::from_mode",
        "fs::Permissions::from_mode",
    ];

    let uses_std_fs = imports_std_fs(code);
    let bytes = code.as_bytes();
    let mut hits = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if let Some(next_i) = skip_rust_literal(bytes, i) {
            i = next_i;
            continue;
        }
        if bytes[i..].starts_with(b"async")
            && (i == 0 || !is_ident_char(bytes[i - 1]))
            && (i + 5 == bytes.len() || !is_ident_char(bytes[i + 5]))
        {
            let mut j = i + 5;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes[j..].starts_with(b"fn")
                && (j + 2 == bytes.len() || !is_ident_char(bytes[j + 2]))
            {
                j += 2;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                let name_start = j;
                while j < bytes.len() && is_ident_char(bytes[j]) {
                    j += 1;
                }
                let fn_name = code[name_start..j].to_string();
                if fn_name.is_empty() {
                    i += 5;
                    continue;
                }
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'<' {
                    // Track angle-bracket depth while skipping `->` arrows inside generic bounds
                    // (e.g. `async fn foo<F: Fn() -> u32>(f: F)`).
                    let mut angle_depth = 0usize;
                    let mut k_gen = j;
                    while k_gen < bytes.len() {
                        if let Some(next_k) = skip_rust_literal(bytes, k_gen) {
                            k_gen = next_k;
                            continue;
                        }
                        if bytes[k_gen] == b'<' {
                            angle_depth += 1;
                        } else if bytes[k_gen] == b'>'
                            && !(k_gen > 0 && bytes[k_gen - 1] == b'-')
                        {
                            angle_depth = angle_depth.saturating_sub(1);
                            if angle_depth == 0 {
                                j = k_gen + 1;
                                break;
                            }
                        }
                        k_gen += 1;
                    }
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                }
                if j >= bytes.len() || bytes[j] != b'(' {
                    i += 5;
                    continue;
                }
                let Some(close_params) = find_matching_delim(code, j, b'(', b')') else {
                    i += 5;
                    continue;
                };
                let mut k = close_params + 1;
                let mut paren_depth = 0usize;
                let mut bracket_depth = 0usize;
                let mut brace_idx = None;
                while k < bytes.len() {
                    if let Some(next_k) = skip_rust_literal(bytes, k) {
                        k = next_k;
                        continue;
                    }
                    match bytes[k] {
                        b'(' => paren_depth += 1,
                        b')' => paren_depth = paren_depth.saturating_sub(1),
                        b'[' => bracket_depth += 1,
                        b']' => bracket_depth = bracket_depth.saturating_sub(1),
                        b';' if paren_depth == 0 && bracket_depth == 0 => break,
                        b'{' if paren_depth == 0 && bracket_depth == 0 => {
                            brace_idx = Some(k);
                            break;
                        }
                        _ => {}
                    }
                    k += 1;
                }
                if let Some(open_b) = brace_idx
                    && let Some(close_b) = find_matching_brace(code, open_b)
                {
                    let base_line = code[..open_b].bytes().filter(|&b| b == b'\n').count() + 1;
                    let masked = mask_spawn_blocking_calls(&code[open_b..=close_b]);
                    let mbytes = masked.as_bytes();
                    let mut p = 0usize;
                    while p < mbytes.len() {
                        if let Some(next_p) = skip_rust_literal(mbytes, p) {
                            p = next_p;
                            continue;
                        }
                        let matched_prefix = if mbytes[p..].starts_with(b"std::fs::")
                            && (p == 0 || !is_ident_char(mbytes[p - 1]))
                        {
                            Some("std::fs::")
                        } else if mbytes[p..].starts_with(b"std::thread::sleep")
                            && (p == 0 || !is_ident_char(mbytes[p - 1]))
                        {
                            let end_sleep = p + "std::thread::sleep".len();
                            let mut s = end_sleep;
                            while s < mbytes.len() && mbytes[s].is_ascii_whitespace() {
                                s += 1;
                            }
                            if s < mbytes.len() && mbytes[s] == b'(' {
                                let line = base_line
                                    + mbytes[..p].iter().filter(|&&b| b == b'\n').count();
                                hits.push((
                                    line,
                                    fn_name.clone(),
                                    "std::thread::sleep".to_string(),
                                ));
                                p = s + 1;
                                continue;
                            }
                            None
                        } else if uses_std_fs
                            && mbytes[p..].starts_with(b"fs::")
                            && (p == 0 || (!is_ident_char(mbytes[p - 1]) && mbytes[p - 1] != b':'))
                        {
                            Some("fs::")
                        } else {
                            None
                        };

                        if let Some(prefix) = matched_prefix {
                            let mut q = p + prefix.len();
                            while q < mbytes.len()
                                && (is_ident_char(mbytes[q]) || mbytes[q] == b':')
                            {
                                q += 1;
                            }
                            let call = &masked[p..q];
                            let mut s = q;
                            while s < mbytes.len() && mbytes[s].is_ascii_whitespace() {
                                s += 1;
                            }
                            if s < mbytes.len()
                                && mbytes[s] == b'('
                                && q > p + prefix.len()
                                && !ALLOWED_STD_FS_CALLS.contains(&call)
                            {
                                let line = base_line
                                    + mbytes[..p].iter().filter(|&&b| b == b'\n').count();
                                hits.push((line, fn_name.clone(), call.to_string()));
                            }
                            p = q;
                            continue;
                        }
                        p += 1;
                    }
                    // Continue scanning right after the opening brace so nested async fns
                    // (rare, e.g. closures/helper items) are still inspected.
                    i = open_b + 1;
                    continue;
                }
            }
        }
        i += 1;
    }

    hits
}

fn has_looped_advisory_lock_call(body: &str) -> bool {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next_i) = skip_rust_literal(bytes, i) {
            i = next_i;
            continue;
        }
        let matched_kw = ["for", "while", "loop"].iter().find(|&&kw| {
            let end = i + kw.len();
            end <= bytes.len()
                && &bytes[i..end] == kw.as_bytes()
                && (i == 0 || !is_ident_char(bytes[i - 1]))
                && (end == bytes.len() || !is_ident_char(bytes[end]))
        });
        let Some(&kw) = matched_kw else {
            i += 1;
            continue;
        };
        let mut j = i + kw.len();
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_idx = None;
        while j < bytes.len() {
            if let Some(next_j) = skip_rust_literal(bytes, j) {
                j = next_j;
                continue;
            }
            match bytes[j] {
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b';' if paren_depth == 0 && bracket_depth == 0 => break,
                b'{' if paren_depth == 0 && bracket_depth == 0 => {
                    brace_idx = Some(j);
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        if let Some(open_b) = brace_idx
            && let Some(close_b) = find_matching_brace(body, open_b)
            && count_advisory_lock_calls(&body[open_b..=close_b]) > 0
        {
            return true;
        }
        i += kw.len();
    }
    false
}

fn count_advisory_lock_calls(body: &str) -> usize {
    let mut count = 0usize;
    for needle in ["acquire_tx_advisory_locks(", "acquire_tx_advisory_lock_key("] {
        let mut offset = 0;
        while let Some(pos) = body[offset..].find(needle) {
            let abs = offset + pos;
            let before_ok = abs == 0 || !is_ident_char(body.as_bytes()[abs - 1]);
            offset = abs + needle.len();
            if before_ok {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn write_tx_never_chains_multiple_advisory_lock_calls() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_root, &mut files);
    files.sort();

    let mut violations = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(&src_root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read_to_string(&file).expect("read core rust source");
        let code = strip_comments(&raw);
        for (line, body) in find_write_tx_closure_bodies(&code) {
            let calls = count_advisory_lock_calls(body);
            if calls >= 2 {
                violations.push(format!(
                    "{rel}:{line}: write_tx closure calls acquire_tx_advisory_lock* {calls} times — collect all keys up front and call acquire_tx_advisory_locks once"
                ));
            }
            if has_looped_advisory_lock_call(body) {
                violations.push(format!(
                    "{rel}:{line}: write_tx closure calls acquire_tx_advisory_lock* inside a loop — collect all keys up front and call acquire_tx_advisory_locks once"
                ));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Chained or looped advisory lock calls inside a single write_tx (PostgreSQL deadlock risk):\n{}",
        violations.join("\n")
    );
}

#[test]
fn async_fns_never_call_blocking_std_fs_or_thread_sleep() {
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates workspace directory");

    let mut crate_dirs: Vec<PathBuf> = fs::read_dir(crates_dir)
        .expect("read crates/")
        .map(|entry| entry.expect("crate dir entry").path())
        .filter(|path| path.is_dir() && path.join("src").is_dir())
        .collect();
    crate_dirs.sort();

    let mut checked_files = 0usize;
    let mut violations = Vec::new();

    for crate_dir in crate_dirs {
        let src_dir = crate_dir.join("src");
        let mut files = Vec::new();
        collect_non_generated_crate_rs_files(&src_dir, &mut files);
        files.sort();

        for file in files {
            let rel = file
                .strip_prefix(&src_dir)
                .unwrap_or(&file)
                .to_string_lossy()
                .replace('\\', "/");
            if is_test_source_rel_path(&rel) {
                continue;
            }
            checked_files += 1;
            let raw = fs::read_to_string(&file).expect("read rust source");
            let code = strip_cfg_test_items(&strip_comments(&raw));
            let crate_rel = file
                .strip_prefix(crates_dir)
                .unwrap_or(&file)
                .to_string_lossy()
                .replace('\\', "/");
            for (line, fn_name, call) in find_async_blocking_calls(&code) {
                violations.push(format!(
                    "crates/{crate_rel}:{line} ({fn_name}): blocking `{call}` inside async fn — use `tokio::fs` / `tokio::time::sleep` or wrap in `tokio::task::spawn_blocking`"
                ));
            }
        }
    }

    assert!(
        checked_files >= 250,
        "expected to audit at least 250 production Rust source files, audited {checked_files}"
    );
    assert!(
        violations.is_empty(),
        "Blocking std::fs/std::thread::sleep calls detected inside async fn:\n{}",
        violations.join("\n")
    );
}

/// Ratchet of existing `.write_tx(...)` call sites in `marquee-core` that acquire PostgreSQL
/// advisory or row locks. New locked write transactions must use `.write_tx_retry(...)`; when a
/// legacy file is migrated, lower or remove its entry here.
const LEGACY_LOCKED_WRITE_TX_RATCHET: &[(&str, usize)] = &[
    ("acquisition/clients/mod.rs", 1),
    ("acquisition/indexers/health.rs", 2),
    ("acquisition/indexers/mod.rs", 1),
    ("acquisition/prowlarr.rs", 3),
    ("auth/api_keys.rs", 2),
    ("catalog/anime_mappings.rs", 2),
    ("external_auth/contracts.rs", 1),
    ("external_auth/identity/mod.rs", 1),
    ("import_lists/personal/legacy_migration.rs", 1),
    ("import_lists/personal/mod.rs", 2),
    ("import_lists/settings.rs", 1),
    ("import_lists/sync/mod.rs", 2),
    ("invites/service.rs", 1),
    ("libraries/crud.rs", 1),
    ("libraries/root_folders.rs", 1),
    ("libraries/virtual_libraries.rs", 1),
    ("media_servers/service.rs", 1),
    ("notifications/service.rs", 1),
    ("quality/delay_profiles.rs", 1),
    ("requests/policy/mod.rs", 1),
    ("requests/service/create.rs", 1),
    ("requests/service/moderation.rs", 4),
    ("system/backups/key_rotation.rs", 1),
    ("tags.rs", 1),
    ("watchlist/mdblist_sync.rs", 1),
    ("watchlist/plex_sync.rs", 1),
    ("watchlist/service.rs", 1),
    ("watchlist/settings.rs", 1),
    ("watchlist/trakt/sync.rs", 1),
];

fn body_acquires_db_locks(body: &str) -> bool {
    [
        "acquire_tx_advisory_locks(",
        "acquire_tx_advisory_lock_key(",
        ".lock_exclusive_pg(",
        ".lock_shared_pg(",
        ".lock_update_skip_locked_pg(",
    ]
    .iter()
    .any(|needle| body.contains(needle))
}

#[test]
fn locked_write_tx_must_use_write_tx_retry_ratchet() {
    use std::collections::BTreeMap;

    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let ratchet: BTreeMap<&str, usize> = LEGACY_LOCKED_WRITE_TX_RATCHET.iter().copied().collect();

    let mut files = Vec::new();
    collect_rs_files(&src_root, &mut files);
    files.sort();

    let mut observed: BTreeMap<String, usize> = BTreeMap::new();
    let mut violations = Vec::new();

    for file in files {
        let rel = file
            .strip_prefix(&src_root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if is_test_source_rel_path(&rel) {
            continue;
        }
        let raw = fs::read_to_string(&file).expect("read core rust source");
        let code = strip_cfg_test_items(&strip_comments(&raw));
        let count = find_tx_closure_bodies(&code, &[".write_tx"])
            .into_iter()
            .filter(|(_, body)| body_acquires_db_locks(body))
            .count();
        if count > 0 {
            observed.insert(rel, count);
        }
    }

    for (&path, &max_allowed) in &ratchet {
        if !src_root.join(path).exists() {
            violations.push(format!(
                "{path}: stale LEGACY_LOCKED_WRITE_TX_RATCHET entry (file no longer exists)"
            ));
            continue;
        }
        let actual = observed.get(path).copied().unwrap_or(0);
        if actual == 0 {
            violations.push(format!(
                "{path}: stale LEGACY_LOCKED_WRITE_TX_RATCHET entry (now 0 locked .write_tx calls — remove from ratchet)"
            ));
        } else if actual < max_allowed {
            violations.push(format!(
                "{path}: locked .write_tx count dropped from {max_allowed} to {actual} — tighten LEGACY_LOCKED_WRITE_TX_RATCHET"
            ));
        } else if actual > max_allowed {
            violations.push(format!(
                "{path}: locked .write_tx count increased from {max_allowed} to {actual} — use .write_tx_retry(...) instead"
            ));
        }
    }

    for (path, actual) in &observed {
        if !ratchet.contains_key(path.as_str()) {
            violations.push(format!(
                "{path}: {actual} locked .write_tx call(s) outside LEGACY_LOCKED_WRITE_TX_RATCHET — use .write_tx_retry(...) instead"
            ));
        }
    }

    assert!(
        violations.is_empty(),
        "Locked `.write_tx` ratchet violations in marquee-core:\n{}",
        violations.join("\n")
    );
}

#[test]
fn strip_cfg_test_items_and_async_blocking_scanner_self_test() {
    let sample = r#"
use std::fs;

#[cfg(test)]
mod tests {
    async fn test_ok() {
        let _ = std::fs::read_to_string("/tmp/a");
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    async fn test_unix_ok() {
        let _ = std::fs::write("/tmp/b", b"x");
    }
}

#[cfg(any(unix, test))]
async fn prod_any_unix_or_test() {
    let _ = fs::Permissions::from_mode(0o600);
    let _ = tokio::task::spawn_blocking(std::fs::read_dir(".")).await;
}

#[cfg(not(test))]
async fn prod_bad() {
    let _ = std::fs::read_to_string("/tmp/c");
    let _ = fs::write("/tmp/d", b"x");
    std::thread::sleep(std::time::Duration::from_millis(1));
}

async fn prod_ok() {
    let _ = tokio::fs::read_to_string("/tmp/e").await;
    let _ = std::fs::Permissions::from_mode(0o600);
    let _ = tokio::task::spawn_blocking(|| std::fs::read_to_string("/tmp/f")).await;
}
"#;
    let stripped = strip_cfg_test_items(&strip_comments(sample));
    assert!(!stripped.contains("test_ok"));
    assert!(!stripped.contains("test_unix_ok"));
    assert!(stripped.contains("prod_any_unix_or_test"));
    assert!(stripped.contains("prod_bad"));
    assert!(stripped.contains("prod_ok"));

    let hits = find_async_blocking_calls(&stripped);
    let summary: Vec<(&str, &str)> = hits
        .iter()
        .map(|(_, f, c)| (f.as_str(), c.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("prod_any_unix_or_test", "std::fs::read_dir"),
            ("prod_bad", "std::fs::read_to_string"),
            ("prod_bad", "fs::write"),
            ("prod_bad", "std::thread::sleep"),
        ]
    );
}

fn simple_glob_matches(pat: &str, text: &str) -> bool {
    let p = pat.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn collect_all_files_filtered(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if matches!(name, "target" | "node_modules" | "dist" | "entities") {
                continue;
            }
            collect_all_files_filtered(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn audit_slices_manifest_covers_all_source_and_data_files() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let manifest_path = repo_root.join("scripts/audit-slices.tsv");
    let raw = fs::read_to_string(&manifest_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", manifest_path.display()));

    struct SliceRule {
        id: String,
        globs: Vec<String>,
        matched_count: usize,
    }

    let mut slices: Vec<SliceRule> = Vec::new();
    let mut seen_ids = BTreeSet::new();

    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(
            cols.len(),
            5,
            "scripts/audit-slices.tsv line {} must have 5 tab-separated columns",
            idx + 1
        );
        let id = cols[0].trim();
        let tier = cols[1].trim();
        let path_globs = cols[2].trim();
        let test_globs = cols[3].trim();
        let seam_notes = cols[4].trim();

        assert!(
            !id.is_empty() && seen_ids.insert(id.to_string()),
            "duplicate or empty slice ID '{id}' on line {}",
            idx + 1
        );
        assert!(
            matches!(tier, "1" | "2" | "3"),
            "slice '{id}' has invalid tier '{tier}' (expected 1, 2, or 3)"
        );
        assert!(!path_globs.is_empty(), "slice '{id}' has empty path_globs");
        assert!(!test_globs.is_empty(), "slice '{id}' has empty test_globs");
        assert!(!seam_notes.is_empty(), "slice '{id}' has empty seam_notes");

        let globs = path_globs
            .split(',')
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>();
        slices.push(SliceRule {
            id: id.to_string(),
            globs,
            matched_count: 0,
        });
    }

    assert!(
        !slices.is_empty(),
        "scripts/audit-slices.tsv defined 0 slices"
    );

    let mut candidates = Vec::new();
    if let Ok(crate_dirs) = fs::read_dir(repo_root.join("crates")) {
        for entry in crate_dirs.flatten() {
            let crate_path = entry.path();
            if crate_path.is_dir() {
                collect_all_files_filtered(&crate_path.join("src"), &mut candidates);
                collect_all_files_filtered(&crate_path.join("data"), &mut candidates);
            }
        }
    }
    collect_all_files_filtered(&repo_root.join("ui/src"), &mut candidates);
    candidates.sort();

    let mut unmapped = Vec::new();
    for file in candidates {
        let rel = file
            .strip_prefix(repo_root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel == "ui/src/api/schema.d.ts" {
            continue;
        }
        let trackable = (rel.starts_with("crates/")
            && (rel.contains("/data/")
                || (rel.contains("/src/")
                    && Path::new(&rel).extension().and_then(|e| e.to_str()) == Some("rs"))))
            || (rel.starts_with("ui/src/")
                && matches!(
                    Path::new(&rel).extension().and_then(|e| e.to_str()),
                    Some("ts" | "vue")
                ));
        if !trackable {
            continue;
        }

        if let Some(rule) = slices
            .iter_mut()
            .find(|s| s.globs.iter().any(|g| simple_glob_matches(g, &rel)))
        {
            rule.matched_count += 1;
        } else {
            unmapped.push(rel);
        }
    }

    assert!(
        unmapped.is_empty(),
        "Unmapped source/data files not claimed by scripts/audit-slices.tsv (assign to an existing slice or add a new slice):\n{}",
        unmapped.join("\n")
    );

    let empty_slices: Vec<&str> = slices
        .iter()
        .filter(|s| s.matched_count == 0)
        .map(|s| s.id.as_str())
        .collect();
    assert!(
        empty_slices.is_empty(),
        "Stale slice(s) in scripts/audit-slices.tsv matched 0 workspace files: {}",
        empty_slices.join(", ")
    );
}

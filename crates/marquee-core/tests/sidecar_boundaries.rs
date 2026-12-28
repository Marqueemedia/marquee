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
//!
//! Only the composition root (`lib.rs`, `runtime.rs`) and explicitly documented read-only /
//! Track-4 allowlisted files may bridge Core and Sidecar layers, so any accidental regression
//! fails CI.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const SIDECAR_DIRS: &[&str] = &["requests", "invites", "watchlist", "import_lists"];

const SIDECAR_MODULES: &[&str] = &[
    "crate::requests",
    "crate::invites",
    "crate::watchlist",
    "crate::import_lists",
];

const SIDECAR_ENTITIES: &[&str] = &[
    "media_requests",
    "media_request_seasons",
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

fn find_write_tx_closure_bodies(code: &str) -> Vec<(usize, &str)> {
    let mut bodies = Vec::new();
    let bytes = code.as_bytes();
    for needle in [".write_tx_retry", ".write_tx"] {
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

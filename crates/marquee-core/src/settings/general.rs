//! General settings persistence and canonical reverse-proxy/CSP3 validators.
//!
//! Owns [`MAX_TRUSTED_PROXIES`], [`canonicalize_ip_net`], [`parse_public_url_strict`],
//! [`parse_trusted_proxies_strict`], [`validate_frame_ancestors`],
//! [`validate_and_normalize_general_settings`], and `SettingsService::{get_general_saved,
//! get_general, update_general, update_update_branch}`.
//! Does *not* own HTTP header parsing (`marquee-server::proxy`) or runtime reloads.
//! Invariants: canonicalizes IPv4-mapped IPv6 CIDRs before checking `/0`; restricts
//! `frame-ancestors` strictly to `'none'`, `'self'`, or `http(s)://[*.]host[:port]`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use marquee_db::acquire_tx_advisory_locks;
use url::Url;

use crate::error::CoreError;

use super::{CONFIG_KEY_GENERAL, GeneralSettings, SCHEMA_VERSION, SettingsService};

/// Maximum number of `trusted_proxies` IP/CIDR entries accepted across config, routes, and backups.
pub const MAX_TRUSTED_PROXIES: usize = 64;

fn normalize_base_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        String::new()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

/// Truncates host bits and maps IPv4-mapped IPv6 CIDRs (`::ffff:0:0/96`) to canonical IPv4 CIDRs
/// so wildcard ranges like `::ffff:0.0.0.0/96` cannot bypass `/0` rejection.
pub fn canonicalize_ip_net(net: IpNet) -> IpNet {
    let truncated = net.trunc();
    match truncated {
        IpNet::V6(v6) => {
            if let Some(ipv4) = v6.addr().to_ipv4_mapped()
                && v6.prefix_len() >= 96
            {
                let v4_prefix = v6.prefix_len() - 96;
                if let Ok(v4_net) = Ipv4Net::new(ipv4, v4_prefix) {
                    return IpNet::V4(v4_net.trunc());
                }
            }
            IpNet::V6(v6)
        }
        other => other,
    }
}

/// Validates and parses an optional public URL into `(public_origin, base_path, public_is_https)`.
pub fn parse_public_url_strict(raw: &str) -> Result<(Option<String>, String, bool), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((None, String::new(), false));
    }
    if trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
        return Err("public_url must be at most 512 characters without control characters".to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid public_url '{trimmed}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("public_url must use http:// or https://".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("public_url must not contain embedded credentials".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("public_url must not contain a query string or fragment".to_string());
    }
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" {
        return Err("public_url must have a valid host".to_string());
    }
    let public_is_https = parsed.scheme() == "https";
    // Inspect the raw input path before `url::Url::parse` collapses dot-segments (`/app/..` -> `/`)
    // or empty interior slashes (`//`).
    if let Some((_, after_scheme)) = trimmed.split_once("://")
        && let Some((_, raw_after_authority)) = after_scheme.split_once('/')
    {
        let raw_path = format!("/{}", raw_after_authority.trim_end_matches('/'));
        if raw_path.contains("//") || raw_path.contains('%') {
            return Err(
                "public_url subpath must not contain empty ('//') or percent-encoded segments"
                    .to_string(),
            );
        }
        if raw_path
            .trim_start_matches('/')
            .split('/')
            .any(|seg| seg == "." || seg == "..")
        {
            return Err("public_url subpath must not contain '.' or '..' segments".to_string());
        }
    }
    let base_path = normalize_base_path(parsed.path());
    if !base_path.is_empty() {
        for segment in base_path.trim_start_matches('/').split('/') {
            if segment.is_empty()
                || segment == "."
                || segment == ".."
                || !segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            {
                return Err(format!(
                    "Invalid public_url subpath segment '{segment}': only ASCII letters, digits, '.', '_', and '-' are allowed"
                ));
            }
        }
    }
    Ok((Some(origin), base_path, public_is_https))
}

/// Validates, canonicalizes, and deduplicates a list of IP addresses or CIDR ranges for
/// `trusted_proxies`, rejecting wildcard `/0` ranges (including IPv4-mapped `::ffff:0.0.0.0/96`).
pub fn parse_trusted_proxies_strict(entries: &[String]) -> Result<Vec<IpNet>, String> {
    if entries.len() > MAX_TRUSTED_PROXIES * 4 {
        return Err(format!(
            "trusted_proxies input cannot exceed {} entries",
            MAX_TRUSTED_PROXIES * 4
        ));
    }
    let mut nets = Vec::with_capacity(entries.len().min(MAX_TRUSTED_PROXIES));
    for raw in entries {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if nets.len() >= MAX_TRUSTED_PROXIES {
            return Err(format!(
                "trusted_proxies cannot exceed {MAX_TRUSTED_PROXIES} entries"
            ));
        }
        let net = if let Ok(parsed_net) = t.parse::<IpNet>() {
            canonicalize_ip_net(parsed_net)
        } else if let Ok(ip) = t.parse::<IpAddr>() {
            IpNet::from(ip.to_canonical())
        } else {
            return Err(format!(
                "Invalid trusted proxy entry '{t}': expected an IP address or CIDR range"
            ));
        };
        if net.prefix_len() == 0 {
            return Err(format!(
                "Wildcard CIDR '{t}' (/0) is not permitted in trusted_proxies"
            ));
        }
        if let IpNet::V6(v6) = net
            && v6.prefix_len() < 96
            && let Ok(mapped_space) =
                Ipv6Net::new(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0, 0), 96)
            && v6.contains(&mapped_space)
        {
            return Err(format!(
                "IPv6 CIDR '{t}' spans the entire IPv4-mapped address space (::ffff:0:0/96) and is not permitted in trusted_proxies"
            ));
        }
        if !nets.contains(&net) {
            nets.push(net);
        }
    }
    Ok(nets)
}

fn is_valid_port_str(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.contains('*') {
        return false;
    }
    if host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn is_valid_frame_ancestor_source(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    let authority = if let Some(rest) = lower.strip_prefix("https://") {
        rest
    } else if let Some(rest) = lower.strip_prefix("http://") {
        rest
    } else {
        return false;
    };
    if authority.is_empty()
        || authority
            .bytes()
            .any(|b| matches!(b, b'/' | b'?' | b'#' | b'@'))
    {
        return false;
    }

    if let Some(rest) = authority.strip_prefix('[') {
        let Some(end_bracket) = rest.find(']') else {
            return false;
        };
        let ipv6_str = &rest[..end_bracket];
        if ipv6_str.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        let after = &rest[end_bracket + 1..];
        return after.is_empty() || after.strip_prefix(':').is_some_and(is_valid_port_str);
    }

    let (host, port_opt) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(port) = port_opt
        && !is_valid_port_str(port)
    {
        return false;
    }

    if let Some(wildcard_base) = host.strip_prefix("*.") {
        return wildcard_base.parse::<Ipv4Addr>().is_err() && is_valid_hostname(wildcard_base);
    }

    host.parse::<Ipv4Addr>().is_ok() || is_valid_hostname(host)
}

/// Strictly validates a CSP3 `frame-ancestors` directive value.
///
/// Permits only `'none'` (alone), `'self'`, or explicit `http(s)://[*.]<non-wildcard-host>[:port]`
/// sources, rejecting bare schemes (`http:`, `https:`), wildcards (`*`, `http://*`, `*:*`),
/// paths/queries/fragments, embedded credentials, and invalid quoted keywords.
pub fn validate_frame_ancestors(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let value = if trimmed.is_empty() {
        "'self'"
    } else {
        trimmed
    };
    if value.len() > 512 {
        return Err("frame_ancestors must be at most 512 characters".to_string());
    }
    if value
        .chars()
        .any(|c| !c.is_ascii() || c.is_ascii_control() || matches!(c, ';' | ',' | '"' | '\\'))
    {
        return Err("frame_ancestors contains invalid CSP characters".to_string());
    }
    let tokens: Vec<&str> = value.split_whitespace().collect();
    if tokens.is_empty() {
        return Err("frame_ancestors must not be empty".to_string());
    }
    if tokens.len() > 1 && tokens.iter().any(|t| t.eq_ignore_ascii_case("'none'")) {
        return Err("frame_ancestors cannot combine 'none' with other sources".to_string());
    }
    for token in &tokens {
        let lower = token.to_ascii_lowercase();
        if lower == "'none'" || lower == "'self'" {
            continue;
        }
        if token.starts_with('\'') || token.ends_with('\'') {
            return Err(format!("Invalid CSP keyword in frame_ancestors: {token}"));
        }
        if lower == "*" {
            return Err(
                "Wildcard '*' is not permitted in frame_ancestors (disables clickjacking protection)"
                    .to_string(),
            );
        }
        if !is_valid_frame_ancestor_source(token) {
            return Err(format!(
                "Invalid frame_ancestors source '{token}': expected 'none', 'self', or http(s)://[*.]host[:port]"
            ));
        }
    }
    Ok(tokens.join(" "))
}

/// Validates and normalizes `GeneralSettings` in place. Shared by `SettingsService::update_general`
/// and configuration backup restore validation.
pub fn validate_and_normalize_general_settings(input: &mut GeneralSettings) -> Result<(), CoreError> {
    if input.instance_name.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Instance name must not contain control characters",
            Some("instance_name"),
        ));
    }
    input.instance_name = input.instance_name.trim().to_string();
    if input.instance_name.is_empty() || input.instance_name.len() > 128 {
        return Err(CoreError::validation(
            "Instance name must be between 1 and 128 characters",
            Some("instance_name"),
        ));
    }
    input.public_url = input.public_url.trim().trim_end_matches('/').to_string();
    if !input.public_url.is_empty() {
        let (origin_opt, base_path, _) = parse_public_url_strict(&input.public_url)
            .map_err(|msg| CoreError::validation(msg, Some("public_url")))?;
        if let Some(origin) = origin_opt {
            input.public_url = format!("{origin}{base_path}");
        }
    }
    let parsed_proxies = parse_trusted_proxies_strict(&input.trusted_proxies)
        .map_err(|msg| CoreError::validation(msg, Some("trusted_proxies")))?;
    input.trusted_proxies = parsed_proxies.iter().map(ToString::to_string).collect();
    input.frame_ancestors = if input.frame_ancestors.trim().is_empty() {
        String::new()
    } else {
        validate_frame_ancestors(&input.frame_ancestors)
            .map_err(|msg| CoreError::validation(msg, Some("frame_ancestors")))?
    };
    input.timezone = input.timezone.trim().to_string();
    if input.timezone.is_empty() {
        input.timezone = "UTC".to_string();
    }
    if input.timezone.len() > 64
        || !input
            .timezone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'+' | b'-'))
    {
        return Err(CoreError::validation("Invalid timezone", Some("timezone")));
    }
    input.language = input.language.trim().to_string();
    if input.language.is_empty() {
        input.language = "en".to_string();
    }
    if input.language.len() > 32
        || !input
            .language
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(CoreError::validation("Invalid language", Some("language")));
    }
    input.log_level = match input.log_level.trim().to_ascii_lowercase().as_str() {
        "trace" => "trace".to_string(),
        "debug" => "debug".to_string(),
        "info" | "" => "info".to_string(),
        "warn" | "warning" => "warn".to_string(),
        "error" => "error".to_string(),
        other => {
            return Err(CoreError::validation(
                format!(
                    "Invalid log level '{other}'; expected one of trace, debug, info, warn, error"
                ),
                Some("log_level"),
            ));
        }
    };
    input.update_branch = if input.update_branch.trim().is_empty() {
        GeneralSettings::default().update_branch
    } else {
        marquee_integrations::validate_update_branch(&input.update_branch)
            .map_err(|msg| CoreError::validation(msg, Some("update_branch")))?
    };
    Ok(())
}

impl SettingsService {
    pub async fn get_general_saved(&self) -> Result<Option<GeneralSettings>, CoreError> {
        Ok(self
            .config
            .get_json::<GeneralSettings>(CONFIG_KEY_GENERAL)
            .await?
            .map(|(_, v)| v))
    }

    pub async fn get_general(&self) -> Result<GeneralSettings, CoreError> {
        Ok(self.get_general_saved().await?.unwrap_or_default())
    }

    pub async fn update_general(
        &self,
        mut input: GeneralSettings,
    ) -> Result<GeneralSettings, CoreError> {
        validate_and_normalize_general_settings(&mut input)?;
        self.config
            .set_json(CONFIG_KEY_GENERAL, &input, SCHEMA_VERSION)
            .await?;
        Ok(input)
    }

    /// Atomically updates `GeneralSettings` while preserving the live persisted `update_branch`
    /// inside a single `write_tx_retry`, preventing lost updates against concurrent
    /// `update_update_branch` writes.
    pub async fn update_general_preserving_branch(
        &self,
        input: GeneralSettings,
    ) -> Result<GeneralSettings, CoreError> {
        self.update_general_preserving_branch_for_actor_with_proxy(input, None, false)
            .await
    }

    /// Atomically updates `GeneralSettings` while preserving `update_branch` and verifying that
    /// clearing `trusted_proxies` (when no env `TRUSTED_PROXIES` fallback is active) cannot lock
    /// out all active Admins relying solely on Forward-Auth.
    pub async fn update_general_preserving_branch_for_actor_with_proxy(
        &self,
        input: GeneralSettings,
        actor_id: Option<marquee_domain::UserId>,
        env_trusted_proxies_configured: bool,
    ) -> Result<GeneralSettings, CoreError> {
        self.update_general_preserving_branch_for_actor_context_with_proxy(
            input,
            actor_id,
            None,
            true,
            false,
            env_trusted_proxies_configured,
        )
        .await
    }

    /// Atomically updates `GeneralSettings` while enforcing live-DB actor permissions (requiring
    /// `system.settings`, plus an interactive effective-Admin session with `system.users` whenever
    /// `public_url`, `trusted_proxies`, or `frame_ancestors` change relative to live persisted state)
    /// and Forward-Auth lockout protection inside a single `write_tx_retry`.
    pub async fn update_general_preserving_branch_for_actor_context_with_proxy(
        &self,
        mut input: GeneralSettings,
        actor_id: Option<marquee_domain::UserId>,
        actor_permissions: Option<&std::collections::BTreeSet<String>>,
        actor_is_session: bool,
        actor_is_scoped_key: bool,
        env_trusted_proxies_configured: bool,
    ) -> Result<GeneralSettings, CoreError> {
        validate_and_normalize_general_settings(&mut input)?;
        let config = self.config.clone();
        let actor_perms_cap = actor_permissions.cloned();
        let need_lockout_locks = actor_id.is_some()
            || (!env_trusted_proxies_configured && input.trusted_proxies.is_empty());
        let persisted = self
            .config
            .db()
            .write_tx_retry(|tx| {
                let config = config.clone();
                let mut next = input.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                Box::pin(async move {
                    let admin_role = if need_lockout_locks {
                        // Canonical PG lock order: Admin role -> settings(auth) -> advisory lock.
                        let ar = crate::iam::anti_escalation::lock_admin_role_tx(tx).await?;
                        let _ = crate::iam::anti_escalation::lock_settings_auth_tx(tx).await?;
                        ar
                    } else {
                        None
                    };
                    let lock_key = format!("setting:{CONFIG_KEY_GENERAL}");
                    acquire_tx_advisory_locks(tx, &[&lock_key]).await?;

                    let existing = config
                        .get_json_tx::<GeneralSettings>(tx, CONFIG_KEY_GENERAL)
                        .await?;
                    let existing_ref = existing.as_ref();
                    let security_fields_changed = match existing_ref {
                        Some(ex) => {
                            next.public_url.trim() != ex.public_url.trim()
                                || next.trusted_proxies != ex.trusted_proxies
                                || next.frame_ancestors.trim() != ex.frame_ancestors.trim()
                        }
                        None => {
                            !next.public_url.trim().is_empty()
                                || !next.trusted_proxies.is_empty()
                                || next.frame_ancestors.trim() != "'self'"
                        }
                    };

                    if let Some(aid) = actor_id {
                        let actor = crate::iam::resolve_actor_context_tx(
                            tx,
                            Some(aid),
                            actor_perms_cap.as_ref(),
                            actor_is_scoped_key,
                        )
                        .await?
                        .ok_or_else(|| {
                            CoreError::Forbidden("Actor account is disabled or missing".into())
                        })?;
                        if !actor.permissions.contains("system.settings") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.settings'".into(),
                            ));
                        }
                        if security_fields_changed
                            && (!actor_is_session
                                || !actor.is_effective_admin
                                || !actor.permissions.contains("system.users"))
                        {
                            return Err(CoreError::Forbidden(
                                "Modifying reverse-proxy or framing security settings requires an interactive Admin session with 'system.users'".into(),
                            ));
                        }
                    }

                    let check_forward_auth_lockout = actor_id.is_some()
                        && !env_trusted_proxies_configured
                        && !next.trusted_proxies.iter().any(|s| !s.trim().is_empty());
                    if check_forward_auth_lockout
                        && let Some(ref ar) = admin_role
                    {
                        let auth_settings: super::AuthSettings = config
                            .get_json_tx(tx, super::CONFIG_KEY_AUTH)
                            .await?
                            .unwrap_or_default();
                        if auth_settings.forward_auth.enabled {
                            super::auth_reconcile::ensure_active_admin_has_usable_login_tx(
                                tx,
                                ar,
                                &auth_settings,
                                false,
                            )
                            .await
                            .map_err(|err| match err {
                                CoreError::Validation { .. } => CoreError::validation(
                                    "Cannot clear trusted_proxies while Forward-Auth is the only usable Admin login method",
                                    Some("trusted_proxies"),
                                ),
                                other => other,
                            })?;
                        }
                    }
                    if let Some(ex) = existing {
                        next.update_branch = ex.update_branch;
                    }
                    config
                        .upsert_json_tx(tx, CONFIG_KEY_GENERAL, &next, SCHEMA_VERSION)
                        .await?;
                    Ok::<GeneralSettings, CoreError>(next)
                })
            })
            .await?;
        self.config.invalidate_key(CONFIG_KEY_GENERAL).await;
        Ok(persisted)
    }

    /// Atomically updates only `update_branch` inside `GeneralSettings` within a single
    /// `write_tx` so concurrent `PUT /settings/general` edits cannot be clobbered.
    pub async fn update_update_branch(&self, branch: &str) -> Result<String, CoreError> {
        let normalized = marquee_integrations::validate_update_branch(branch)
            .map_err(|msg| CoreError::validation(msg, Some("branch")))?;
        let config = self.config.clone();
        let norm_owned = normalized.clone();
        self.config
            .db()
            .write_tx_retry(|tx| {
                let config = config.clone();
                let norm_owned = norm_owned.clone();
                Box::pin(async move {
                    let lock_key = format!("setting:{CONFIG_KEY_GENERAL}");
                    acquire_tx_advisory_locks(tx, &[&lock_key]).await?;
                    let mut general: GeneralSettings = config
                        .get_json_tx(tx, CONFIG_KEY_GENERAL)
                        .await?
                        .unwrap_or_default();
                    general.update_branch = norm_owned;
                    config
                        .upsert_json_tx(tx, CONFIG_KEY_GENERAL, &general, SCHEMA_VERSION)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.config.invalidate_key(CONFIG_KEY_GENERAL).await;
        Ok(normalized)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn general_validator_rejects_mapped_ipv6_wildcard_and_loose_csp() {
        let mut g = GeneralSettings {
            trusted_proxies: vec!["::ffff:0.0.0.0/96".to_string()],
            ..Default::default()
        };
        assert!(validate_and_normalize_general_settings(&mut g).is_err());

        for bad_csp in ["http:", "https:", "http://*", "*:*", "'unsafe-inline'", "https://user:pw@host"] {
            let mut g2 = GeneralSettings {
                frame_ancestors: bad_csp.to_string(),
                ..Default::default()
            };
            assert!(
                validate_and_normalize_general_settings(&mut g2).is_err(),
                "expected CSP rejection for {bad_csp}"
            );
        }

        let mut ok = GeneralSettings {
            public_url: "HTTPS://Example.COM/marquee/".to_string(),
            trusted_proxies: vec!["10.0.0.5/8".to_string()],
            frame_ancestors: "'self' https://dashboard.example.com:8443".to_string(),
            update_branch: "develop".to_string(),
            ..Default::default()
        };
        validate_and_normalize_general_settings(&mut ok).unwrap();
        assert_eq!(ok.public_url, "https://example.com/marquee");
        assert_eq!(ok.trusted_proxies, vec!["10.0.0.0/8"]);

        // Broader IPv6 prefix covering all IPv4-mapped addresses must be rejected.
        let mut g_broad_v6 = GeneralSettings {
            trusted_proxies: vec!["::ffff:0.0.0.0/95".to_string()],
            ..Default::default()
        };
        assert!(validate_and_normalize_general_settings(&mut g_broad_v6).is_err());

        // Protocol-relative / unsafe subpath segments in public_url must be rejected.
        for bad_url in [
            "https://example.com//evil.com",
            "https://example.com/a//b",
            "https://example.com/my%20app",
            "https://example.com/app/..",
        ] {
            assert!(
                parse_public_url_strict(bad_url).is_err(),
                "expected rejection for {bad_url}"
            );
        }
    }

    #[tokio::test]
    async fn update_general_preserving_branch_keeps_concurrent_branch_update() {
        use std::sync::Arc;
        use marquee_db::DbPools;
        use marquee_integrations::http::HttpClientFactory;
        use tempfile::TempDir;
        use crate::config_store::ConfigStore;
        use crate::crypto::SecretKey;

        let dir = TempDir::new().unwrap();
        let url = marquee_db::pools::sqlite_url_for_path(&dir.path().join("gen_branch.sqlite"));
        let db = DbPools::connect_and_migrate(&url).await.unwrap();
        let config = ConfigStore::new(db, Arc::new(SecretKey::ephemeral_for_tests()));
        let svc = SettingsService::new(config, HttpClientFactory::new_default());

        svc.update_update_branch("develop").await.unwrap();

        let stale = GeneralSettings {
            instance_name: "Home Media".to_string(),
            update_branch: "main".to_string(),
            ..Default::default()
        };
        let persisted = svc.update_general_preserving_branch(stale).await.unwrap();
        assert_eq!(persisted.instance_name, "Home Media");
        assert_eq!(persisted.update_branch, "develop");

        let reloaded = svc.get_general().await.unwrap();
        assert_eq!(reloaded.update_branch, "develop");
    }
}

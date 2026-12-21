//! OpenID Connect (OIDC) Authorization Code + PKCE login, discovery, and JWKS signature verification.
//!
//! Owns `oidc_start`, `oidc_callback`, `test_oidc_discovery`, and asymmetric JWS `id_token`
//! validation (with same-`kid` rotation retry, `azp` verification, `email_verified` gating,
//! and issuer-scoped identity resolution).
//! Does *not* own user/role storage (`external_auth::identity`) or HTTP cookie wiring (`marquee-server`).
//! Invariants: binds pending OIDC state to the active configured issuer + `client_id`; blocks
//! cloud-metadata SSRF, HTTP downgrades under HTTPS issuers, embedded credentials in discovered
//! endpoints, HMAC JWS algorithms, and JWKs lacking `"verify"` key_ops.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    errors::ErrorKind as JwtErrorKind,
    jwk::{Jwk, JwkSet, KeyAlgorithm, KeyOperations, PublicKeyUse},
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;

use marquee_integrations::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_urls_in_text, reject_cloud_metadata_url,
    validate_base_url,
};

use crate::auth::{AuditContext, AuthPrincipal};
use crate::crypto::generate_opaque_token;
use crate::error::CoreError;

use super::identity::{IdentityResolutionInput, extract_claim_groups, resolve_mapped_roles};
use super::{
    ExternalAuthService, OidcDiscoveryTestResult, OidcStartResponse, non_empty_trimmed,
    normalize_provider_issuer,
};

#[derive(Clone)]
pub(super) struct PendingOidcState {
    code_verifier: String,
    nonce: String,
    redirect_uri: String,
    client_id: String,
    expected_issuer: String,
    token_endpoint: String,
    userinfo_endpoint: Option<String>,
    jwks_uri: String,
    allow_insecure_tls: bool,
}

#[derive(Deserialize)]
struct OidcDiscoveryDoc {
    #[serde(default)]
    issuer: Option<String>,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    jwks_uri: Option<String>,
}

struct ValidatedOidcDiscovery {
    expected_issuer: String,
    authorization_endpoint: Url,
    token_endpoint: String,
    userinfo_endpoint: Option<String>,
    jwks_uri: String,
}

#[derive(Deserialize)]
struct OidcTokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct OidcClaims {
    sub: String,
    #[serde(default)]
    preferred_username: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_verified: Option<bool>,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

fn resolve_expected_issuer(
    configured_issuer: &str,
    doc_issuer: Option<&str>,
) -> Result<String, CoreError> {
    let normalized_cfg = configured_issuer.trim().trim_end_matches('/');
    match non_empty_trimmed(doc_issuer) {
        Some(raw_doc) => {
            let normalized_doc = raw_doc.trim_end_matches('/');
            if normalized_doc != normalized_cfg {
                return Err(CoreError::External(format!(
                    "OIDC discovery issuer '{normalized_doc}' does not match configured issuer '{normalized_cfg}'"
                )));
            }
            Ok(raw_doc.to_string())
        }
        None => Ok(normalized_cfg.to_string()),
    }
}

fn normalize_oidc_scopes(raw_scopes: &str) -> String {
    let mut parts: Vec<&str> = raw_scopes.split_whitespace().collect();
    if !parts.contains(&"openid") {
        parts.insert(0, "openid");
    }
    parts.join(" ")
}

fn is_empty_claim_value(val: &Value) -> bool {
    match val {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

fn validate_discovered_endpoint(
    raw: &str,
    field: &str,
    require_https: bool,
) -> Result<Url, CoreError> {
    let trimmed = raw.trim();
    reject_cloud_metadata_url(trimmed)
        .map_err(|e| CoreError::External(format!("Invalid OIDC {field}: {e}")))?;
    let parsed = Url::parse(trimmed)
        .map_err(|e| CoreError::External(format!("Invalid OIDC {field}: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::External(format!(
            "OIDC {field} must use http:// or https://"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::External(format!(
            "OIDC {field} must not contain embedded credentials"
        )));
    }
    if require_https && !parsed.scheme().eq_ignore_ascii_case("https") {
        return Err(CoreError::External(format!(
            "OIDC {field} must use https:// when issuer_url uses https://"
        )));
    }
    Ok(parsed)
}

fn validate_oidc_discovery_doc(
    validated_issuer: &str,
    doc: OidcDiscoveryDoc,
) -> Result<ValidatedOidcDiscovery, CoreError> {
    let require_https = Url::parse(validated_issuer)
        .is_ok_and(|u| u.scheme().eq_ignore_ascii_case("https"));

    let authorization_endpoint = validate_discovered_endpoint(
        &doc.authorization_endpoint,
        "authorization_endpoint",
        require_https,
    )?;

    let expected_issuer = resolve_expected_issuer(validated_issuer, doc.issuer.as_deref())?;

    let token_endpoint =
        validate_discovered_endpoint(&doc.token_endpoint, "token_endpoint", require_https)?
            .to_string();

    let raw_jwks = non_empty_trimmed(doc.jwks_uri.as_deref()).ok_or_else(|| {
        CoreError::External(
            "OIDC discovery document missing jwks_uri required to verify id_token".into(),
        )
    })?;
    let jwks_uri =
        validate_discovered_endpoint(raw_jwks, "jwks_uri", require_https)?.to_string();

    let userinfo_endpoint = match non_empty_trimmed(doc.userinfo_endpoint.as_deref()) {
        Some(url) => Some(
            validate_discovered_endpoint(url, "userinfo_endpoint", require_https)?.to_string(),
        ),
        None => None,
    };

    Ok(ValidatedOidcDiscovery {
        expected_issuer,
        authorization_endpoint,
        token_endpoint,
        userinfo_endpoint,
        jwks_uri,
    })
}

impl ExternalAuthService {
    async fn fetch_oidc_discovery(
        &self,
        issuer_url: &str,
        allow_insecure_tls: bool,
        validation_field: &'static str,
    ) -> Result<ValidatedOidcDiscovery, CoreError> {
        let raw_issuer = issuer_url.trim().trim_end_matches('/');
        if raw_issuer.is_empty() {
            return Err(CoreError::validation(
                "OIDC issuer_url is required",
                Some(validation_field),
            ));
        }
        let validated_issuer = validate_base_url(raw_issuer, "")
            .map_err(|e| CoreError::validation(e.to_string(), Some(validation_field)))?;
        let discovery_url = format!("{validated_issuer}/.well-known/openid-configuration");

        let client = self
            .http
            .get_or_build_no_redirects(allow_insecure_tls, None)
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let res = client
            .get(&discovery_url)
            .send()
            .await
            .map_err(|e| {
                CoreError::External(format!("OIDC discovery failed: {}", e.without_url()))
            })?;
        if !res.status().is_success() {
            return Err(CoreError::External(format!(
                "OIDC discovery returned HTTP {}",
                res.status()
            )));
        }
        let doc: OidcDiscoveryDoc = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| CoreError::External(format!("Invalid OIDC discovery document: {e}")))?;

        validate_oidc_discovery_doc(&validated_issuer, doc)
    }

    pub async fn oidc_start(&self, redirect_uri: &str) -> Result<OidcStartResponse, CoreError> {
        let cfg = self.settings.get_auth().await?.settings;
        if !cfg.oidc.enabled {
            return Err(CoreError::Forbidden(
                "OIDC authentication is disabled".into(),
            ));
        }
        let client_id = cfg.oidc.client_id.trim();
        if cfg.oidc.issuer_url.trim().is_empty() || client_id.is_empty() {
            return Err(CoreError::validation(
                "OIDC issuer_url and client_id must be configured",
                Some("oidc"),
            ));
        }

        let discovery = self
            .fetch_oidc_discovery(
                &cfg.oidc.issuer_url,
                cfg.oidc.allow_insecure_tls,
                "oidc.issuer_url",
            )
            .await?;

        let state = generate_opaque_token();
        let nonce = generate_opaque_token();
        let code_verifier = generate_opaque_token();
        let challenge_hash = Sha256::digest(code_verifier.as_bytes());
        let code_challenge = URL_SAFE_NO_PAD.encode(challenge_hash);

        let scopes = normalize_oidc_scopes(&cfg.oidc.scopes);
        let mut auth_url = discovery.authorization_endpoint;
        auth_url
            .query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri.trim())
            .append_pair("scope", &scopes)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &code_challenge)
            .append_pair("code_challenge_method", "S256");

        self.oidc_states
            .insert(
                state.clone(),
                PendingOidcState {
                    code_verifier,
                    nonce,
                    redirect_uri: redirect_uri.trim().to_string(),
                    client_id: client_id.to_string(),
                    expected_issuer: discovery.expected_issuer,
                    token_endpoint: discovery.token_endpoint,
                    userinfo_endpoint: discovery.userinfo_endpoint,
                    jwks_uri: discovery.jwks_uri,
                    allow_insecure_tls: cfg.oidc.allow_insecure_tls,
                },
            )
            .await;

        Ok(OidcStartResponse {
            authorize_url: auth_url.to_string(),
            state,
        })
    }

    pub async fn oidc_callback(
        &self,
        state: &str,
        code: &str,
        audit: AuditContext,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        self.oidc_callback_with_prev(state, code, audit, None).await
    }

    pub async fn oidc_callback_with_prev(
        &self,
        state: &str,
        code: &str,
        audit: AuditContext,
        previous_session_token: Option<&str>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let Some(pending) = self.oidc_states.remove(state).await else {
            self.record_login_failure("oidc", None, &audit, "invalid_or_expired_state")
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid or expired OIDC state".into(),
            ));
        };

        let cfg = self.settings.get_auth().await?.settings;
        if !cfg.oidc.enabled {
            return Err(CoreError::Forbidden(
                "OIDC authentication is disabled".into(),
            ));
        }

        // Reject stale in-flight OIDC flows if the configured issuer, client_id, or TLS mode changed (FED-06).
        let configured_issuer_norm = normalize_provider_issuer(&cfg.oidc.issuer_url);
        let pending_issuer_norm = normalize_provider_issuer(&pending.expected_issuer);
        if configured_issuer_norm != pending_issuer_norm
            || cfg.oidc.client_id.trim() != pending.client_id
            || cfg.oidc.allow_insecure_tls != pending.allow_insecure_tls
        {
            self.record_login_failure("oidc", None, &audit, "oidc_config_changed")
                .await;
            return Err(CoreError::Unauthorized(
                "OIDC configuration changed during login; please try again".into(),
            ));
        }

        let secrets = self.settings.get_auth_secrets().await?;

        reject_cloud_metadata_url(&pending.token_endpoint)
            .map_err(|e| CoreError::External(e.to_string()))?;
        let client = self
            .http
            .get_or_build_no_redirects(pending.allow_insecure_tls, None)
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let mut form: Vec<(&str, &str)> = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", pending.redirect_uri.as_str()),
            ("client_id", pending.client_id.as_str()),
            ("code_verifier", pending.code_verifier.as_str()),
        ];
        if let Some(secret) = secrets.oidc_client_secret.as_deref()
            && !secret.is_empty()
        {
            form.push(("client_secret", secret));
        }

        let token_res = client
            .post(&pending.token_endpoint)
            .form(&form)
            .send()
            .await
            .map_err(|e| {
                CoreError::External(format!("OIDC token exchange failed: {}", e.without_url()))
            })?;
        if !token_res.status().is_success() {
            self.record_login_failure("oidc", None, &audit, "token_endpoint_rejected")
                .await;
            return Err(CoreError::Unauthorized(format!(
                "OIDC token endpoint rejected authorization code (HTTP {})",
                token_res.status()
            )));
        }
        let token: OidcTokenResponse = read_limited_json(token_res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| CoreError::External(format!("Invalid OIDC token response: {e}")))?;

        // Per OpenID Connect Core 1.0 §3.1.3.3, an id_token is required in the Authorization Code
        // flow and must be cryptographically verified (JWKS signature, iss, aud, azp, exp, nbf, nonce).
        let Some(id_tok) = non_empty_trimmed(token.id_token.as_deref()) else {
            self.record_login_failure("oidc", None, &audit, "missing_id_token")
                .await;
            return Err(CoreError::Unauthorized(
                "OIDC provider did not return an id_token".into(),
            ));
        };

        let id_claims = match self
            .verify_oidc_id_token(
                &client,
                &pending.jwks_uri,
                id_tok,
                &pending.expected_issuer,
                &pending.client_id,
                &pending.nonce,
            )
            .await
        {
            Ok(claims) => claims,
            Err(err) => {
                self.record_login_failure("oidc", None, &audit, "id_token_verification_failed")
                    .await;
                return Err(err);
            }
        };

        let claims: OidcClaims = if let Some(ref userinfo_url) = pending.userinfo_endpoint {
            let Some(access_token) = non_empty_trimmed(token.access_token.as_deref()) else {
                self.record_login_failure("oidc", None, &audit, "missing_access_token")
                    .await;
                return Err(CoreError::Unauthorized(
                    "OIDC token response missing access_token for userinfo endpoint".into(),
                ));
            };
            reject_cloud_metadata_url(userinfo_url)
                .map_err(|e| CoreError::External(e.to_string()))?;
            let ui_res = client
                .get(userinfo_url)
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|e| {
                    CoreError::External(format!(
                        "OIDC userinfo request failed: {}",
                        e.without_url()
                    ))
                })?;
            if !ui_res.status().is_success() {
                self.record_login_failure("oidc", None, &audit, "userinfo_rejected")
                    .await;
                return Err(CoreError::Unauthorized(format!(
                    "OIDC userinfo returned HTTP {}",
                    ui_res.status()
                )));
            }
            let mut ui_claims: OidcClaims = read_limited_json(ui_res, DEFAULT_MAX_RESPONSE_BYTES)
                .await
                .map_err(|e| CoreError::External(format!("Invalid OIDC userinfo JSON: {e}")))?;
            if ui_claims.sub.trim() != id_claims.sub.trim() {
                self.record_login_failure("oidc", None, &audit, "userinfo_subject_mismatch")
                    .await;
                return Err(CoreError::Unauthorized(
                    "OIDC userinfo subject does not match verified id_token subject".into(),
                ));
            }
            if non_empty_trimmed(ui_claims.preferred_username.as_deref()).is_none() {
                ui_claims.preferred_username = id_claims.preferred_username;
            }
            if non_empty_trimmed(ui_claims.name.as_deref()).is_none() {
                ui_claims.name = id_claims.name;
            }
            if non_empty_trimmed(ui_claims.email.as_deref()).is_none() {
                ui_claims.email = id_claims.email;
                if ui_claims.email_verified.is_none() {
                    ui_claims.email_verified = id_claims.email_verified;
                }
            } else if ui_claims.email_verified.is_none() && ui_claims.email == id_claims.email {
                ui_claims.email_verified = id_claims.email_verified;
            }
            for (k, v) in id_claims.extra {
                match ui_claims.extra.get(&k) {
                    Some(existing) if !is_empty_claim_value(existing) => {}
                    _ => {
                        ui_claims.extra.insert(k, v);
                    }
                }
            }
            ui_claims
        } else {
            id_claims
        };

        let subject = claims.sub.trim();
        let raw_email = non_empty_trimmed(claims.email.as_deref());
        // Only persist OIDC email onto `users.email` when verified by the IdP (FED-06).
        let verified_email = if claims.email_verified == Some(true) {
            raw_email
        } else {
            None
        };
        let username = non_empty_trimmed(claims.preferred_username.as_deref())
            .or_else(|| non_empty_trimmed(claims.name.as_deref()))
            .or_else(|| raw_email.and_then(|e| non_empty_trimmed(e.split('@').next())))
            .map(str::to_string)
            .unwrap_or_else(|| format!("oidc_{}", subject.chars().take(12).collect::<String>()));

        let oidc_groups = extract_claim_groups(&claims.extra, &cfg.oidc.group_claim);
        let resolved_roles =
            resolve_mapped_roles(&oidc_groups, &cfg.oidc.group_role_map, &cfg.oidc.default_role);

        let user_id = self
            .resolve_or_provision_identity(IdentityResolutionInput {
                provider: "oidc",
                provider_issuer: &pending_issuer_norm,
                subject,
                username_hint: &username,
                email: verified_email,
                auto_provision: cfg.oidc.auto_provision,
                roles: resolved_roles,
                audit: &audit,
            })
            .await?;

        self.auth
            .issue_session_for_user_with_options(
                user_id,
                "oidc",
                Some(subject.to_string()),
                audit.ip_address,
                audit.user_agent,
                Some(cfg.session_lifetime_days),
                previous_session_token,
            )
            .await
    }

    pub async fn test_oidc_discovery(
        &self,
        issuer_url: &str,
        allow_insecure_tls: bool,
    ) -> Result<OidcDiscoveryTestResult, CoreError> {
        let discovery = self
            .fetch_oidc_discovery(issuer_url, allow_insecure_tls, "issuer_url")
            .await?;

        Ok(OidcDiscoveryTestResult {
            issuer: discovery.expected_issuer,
            authorization_endpoint: discovery.authorization_endpoint.to_string(),
        })
    }

    async fn fetch_jwks(
        &self,
        client: &reqwest::Client,
        jwks_uri: &str,
        force_refresh: bool,
    ) -> Result<JwkSet, CoreError> {
        reject_cloud_metadata_url(jwks_uri).map_err(|e| CoreError::External(e.to_string()))?;
        if !force_refresh && let Some(cached) = self.jwks_cache.get(jwks_uri).await {
            return Ok(cached);
        }
        let res = client
            .get(jwks_uri)
            .send()
            .await
            .map_err(|e| {
                CoreError::External(format!("OIDC JWKS fetch failed: {}", e.without_url()))
            })?;
        if !res.status().is_success() {
            return Err(CoreError::External(format!(
                "OIDC JWKS endpoint returned HTTP {}",
                res.status()
            )));
        }
        let jwks: JwkSet = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| CoreError::External(format!("Invalid OIDC JWKS JSON: {e}")))?;
        self.jwks_cache
            .insert(jwks_uri.to_string(), jwks.clone())
            .await;
        Ok(jwks)
    }

    async fn verify_oidc_id_token(
        &self,
        client: &reqwest::Client,
        jwks_uri: &str,
        id_token: &str,
        expected_issuer: &str,
        expected_audience: &str,
        expected_nonce: &str,
    ) -> Result<OidcClaims, CoreError> {
        let header = decode_header(id_token).map_err(|e| {
            CoreError::Unauthorized(format!("Malformed OIDC id_token header: {e}"))
        })?;
        if !is_allowed_asymmetric_jws_alg(header.alg) {
            return Err(CoreError::Unauthorized(format!(
                "Unsupported OIDC id_token algorithm: {:?}",
                header.alg
            )));
        }

        let mut refreshed = false;
        let mut jwks = self.fetch_jwks(client, jwks_uri, false).await?;
        let jwk = match find_matching_jwk(&jwks, header.kid.as_deref(), header.alg) {
            Some(k) => k,
            None => {
                // Key rotation: force a single JWKS refresh and retry lookup.
                refreshed = true;
                jwks = self.fetch_jwks(client, jwks_uri, true).await?;
                find_matching_jwk(&jwks, header.kid.as_deref(), header.alg).ok_or_else(|| {
                    CoreError::Unauthorized("No matching OIDC signing key found in JWKS".into())
                })?
            }
        };

        let mut validation = Validation::new(header.alg);
        validation.set_issuer(&[expected_issuer]);
        validation.set_audience(&[expected_audience]);
        validation.validate_exp = true;
        validation.validate_nbf = true;
        validation.set_required_spec_claims(&["sub", "exp", "iss", "aud"]);

        let decoding_key = DecodingKey::from_jwk(jwk)
            .map_err(|e| CoreError::Unauthorized(format!("Invalid OIDC JWK: {e}")))?;

        let token_data = match decode::<OidcClaims>(id_token, &decoding_key, &validation) {
            Ok(data) => data,
            Err(err) if !refreshed && matches!(err.kind(), JwtErrorKind::InvalidSignature) => {
                // Same-kid key rotation: force a single JWKS refresh and re-verify once (FED-06).
                let fresh_jwks = self.fetch_jwks(client, jwks_uri, true).await?;
                let fresh_jwk = find_matching_jwk(&fresh_jwks, header.kid.as_deref(), header.alg)
                    .ok_or_else(|| {
                        CoreError::Unauthorized("No matching OIDC signing key found in JWKS".into())
                    })?;
                let fresh_key = DecodingKey::from_jwk(fresh_jwk)
                    .map_err(|e| CoreError::Unauthorized(format!("Invalid OIDC JWK: {e}")))?;
                decode::<OidcClaims>(id_token, &fresh_key, &validation).map_err(|e| {
                    CoreError::Unauthorized(format!("OIDC id_token verification failed: {e}"))
                })?
            }
            Err(err) => {
                return Err(CoreError::Unauthorized(format!(
                    "OIDC id_token verification failed: {err}"
                )));
            }
        };

        if token_data.claims.sub.trim().is_empty() {
            return Err(CoreError::Unauthorized(
                "OIDC id_token subject claim is empty".into(),
            ));
        }
        if token_data.claims.nonce.as_deref() != Some(expected_nonce) {
            return Err(CoreError::Unauthorized("OIDC nonce mismatch".into()));
        }
        // OIDC Core §3.1.3.7 rules 4-5:
        // - If `azp` is present at all (single or multi-audience), it must match client_id.
        // - If `aud` contains multiple audiences, `azp` MUST be present and match client_id.
        let azp_claim = token_data.claims.extra.get("azp");
        if let Some(azp_val) = azp_claim
            && azp_val.as_str() != Some(expected_audience)
        {
            return Err(CoreError::Unauthorized(
                "OIDC id_token azp claim does not match client_id".into(),
            ));
        }
        if let Some(Value::Array(auds)) = token_data.claims.extra.get("aud")
            && auds.len() > 1
            && azp_claim.and_then(Value::as_str) != Some(expected_audience)
        {
            return Err(CoreError::Unauthorized(
                "OIDC id_token azp claim does not match client_id for multi-audience token".into(),
            ));
        }

        Ok(token_data.claims)
    }
}

fn is_allowed_asymmetric_jws_alg(alg: Algorithm) -> bool {
    matches!(
        alg,
        Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::ES256
            | Algorithm::ES384
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512
            | Algorithm::EdDSA
    )
}

fn jwk_alg_matches(jwk_alg: KeyAlgorithm, header_alg: Algorithm) -> bool {
    matches!(
        (jwk_alg, header_alg),
        (KeyAlgorithm::RS256, Algorithm::RS256)
            | (KeyAlgorithm::RS384, Algorithm::RS384)
            | (KeyAlgorithm::RS512, Algorithm::RS512)
            | (KeyAlgorithm::ES256, Algorithm::ES256)
            | (KeyAlgorithm::ES384, Algorithm::ES384)
            | (KeyAlgorithm::PS256, Algorithm::PS256)
            | (KeyAlgorithm::PS384, Algorithm::PS384)
            | (KeyAlgorithm::PS512, Algorithm::PS512)
            | (KeyAlgorithm::EdDSA, Algorithm::EdDSA)
    )
}

fn is_compatible_signing_jwk(jwk: &Jwk, header_alg: Algorithm) -> bool {
    let use_ok = matches!(
        jwk.common.public_key_use,
        None | Some(PublicKeyUse::Signature)
    );
    let ops_ok = match jwk.common.key_operations.as_ref() {
        Some(ops) => ops.contains(&KeyOperations::Verify),
        None => true,
    };
    let alg_ok = match jwk.common.key_algorithm {
        Some(ka) => jwk_alg_matches(ka, header_alg),
        None => true,
    };
    use_ok && ops_ok && alg_ok
}

fn find_matching_jwk<'a>(
    jwks: &'a JwkSet,
    kid: Option<&str>,
    header_alg: Algorithm,
) -> Option<&'a Jwk> {
    let mut compatible = jwks
        .keys
        .iter()
        .filter(|k| is_compatible_signing_jwk(k, header_alg));

    if let Some(kid) = kid {
        compatible.find(|k| k.common.key_id.as_deref() == Some(kid))
    } else {
        let first = compatible.next()?;
        // Only allow omitting `kid` when there is a single unambiguous signing key.
        if compatible.next().is_none() {
            Some(first)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolve_expected_issuer_handles_blank_and_trailing_slashes() {
        assert_eq!(
            resolve_expected_issuer("https://idp.example.com/", Some("")).unwrap(),
            "https://idp.example.com"
        );
        assert_eq!(
            resolve_expected_issuer("https://idp.example.com", Some("   ")).unwrap(),
            "https://idp.example.com"
        );
        assert_eq!(
            resolve_expected_issuer("https://idp.example.com", Some("https://idp.example.com/"))
                .unwrap(),
            "https://idp.example.com/"
        );
        assert!(
            resolve_expected_issuer("https://idp.example.com", Some("https://evil.example.com"))
                .is_err()
        );
    }

    #[test]
    fn normalize_oidc_scopes_always_includes_openid() {
        assert_eq!(
            normalize_oidc_scopes("profile email"),
            "openid profile email"
        );
        assert_eq!(
            normalize_oidc_scopes("openid profile groups"),
            "openid profile groups"
        );
        assert_eq!(normalize_oidc_scopes("   "), "openid");
    }

    #[test]
    fn find_matching_jwk_filters_encryption_keys_key_ops_and_alg_mismatches() {
        let jwks: JwkSet = serde_json::from_value(json!({
            "keys": [
                {
                    "kty": "OKP",
                    "crv": "Ed25519",
                    "kid": "enc-key",
                    "use": "enc",
                    "x": "_CaMrINlCa2FlXb3g7oek3YmLnIiNYH1aDogF6Oakck"
                },
                {
                    "kty": "OKP",
                    "crv": "Ed25519",
                    "kid": "encrypt-ops",
                    "key_ops": ["encrypt"],
                    "x": "_CaMrINlCa2FlXb3g7oek3YmLnIiNYH1aDogF6Oakck"
                },
                {
                    "kty": "OKP",
                    "crv": "Ed25519",
                    "kid": "sig-ed",
                    "use": "sig",
                    "alg": "EdDSA",
                    "key_ops": ["verify"],
                    "x": "_CaMrINlCa2FlXb3g7oek3YmLnIiNYH1aDogF6Oakck"
                }
            ]
        }))
        .unwrap();

        assert!(find_matching_jwk(&jwks, Some("enc-key"), Algorithm::EdDSA).is_none());
        assert!(find_matching_jwk(&jwks, Some("encrypt-ops"), Algorithm::EdDSA).is_none());
        assert!(find_matching_jwk(&jwks, Some("sig-ed"), Algorithm::RS256).is_none());
        assert_eq!(
            find_matching_jwk(&jwks, Some("sig-ed"), Algorithm::EdDSA)
                .and_then(|k| k.common.key_id.as_deref()),
            Some("sig-ed")
        );
        assert_eq!(
            find_matching_jwk(&jwks, None, Algorithm::EdDSA)
                .and_then(|k| k.common.key_id.as_deref()),
            Some("sig-ed")
        );
    }

    #[test]
    fn asymmetric_alg_whitelist_rejects_hmac() {
        assert!(is_allowed_asymmetric_jws_alg(Algorithm::RS256));
        assert!(is_allowed_asymmetric_jws_alg(Algorithm::EdDSA));
        assert!(!is_allowed_asymmetric_jws_alg(Algorithm::HS256));
        assert!(!is_allowed_asymmetric_jws_alg(Algorithm::HS512));
    }

    #[test]
    fn discovery_validation_enforces_https_blocks_metadata_and_embedded_creds() {
        let google = OidcDiscoveryDoc {
            issuer: Some("https://accounts.google.com".to_string()),
            authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth".to_string(),
            token_endpoint: "https://oauth2.googleapis.com/token".to_string(),
            userinfo_endpoint: Some(
                "https://openidconnect.googleapis.com/v1/userinfo".to_string(),
            ),
            jwks_uri: Some("https://www.googleapis.com/oauth2/v3/certs".to_string()),
        };
        assert!(validate_oidc_discovery_doc("https://accounts.google.com", google).is_ok());

        // Embedded credentials in any discovered endpoint are rejected (FED-06).
        let embedded_cred = OidcDiscoveryDoc {
            issuer: Some("https://idp.example.com".to_string()),
            authorization_endpoint: "https://idp.example.com/auth".to_string(),
            token_endpoint: "https://user:pass@idp.example.com/token".to_string(),
            userinfo_endpoint: None,
            jwks_uri: Some("https://idp.example.com/jwks".to_string()),
        };
        assert!(validate_oidc_discovery_doc("https://idp.example.com", embedded_cred).is_err());

        // Cloud metadata authorization_endpoint is rejected even under http:// issuer.
        let meta_auth = OidcDiscoveryDoc {
            issuer: Some("http://idp.local:8080".to_string()),
            authorization_endpoint: "http://169.254.169.254/latest/meta-data/".to_string(),
            token_endpoint: "http://idp.local:8080/token".to_string(),
            userinfo_endpoint: None,
            jwks_uri: Some("http://idp.local:8080/jwks".to_string()),
        };
        assert!(validate_oidc_discovery_doc("http://idp.local:8080", meta_auth).is_err());

        // Downgrade to http:// on any discovered endpoint under https:// issuer is rejected.
        let downgrade_cases = [
            OidcDiscoveryDoc {
                issuer: Some("https://idp.example.com".to_string()),
                authorization_endpoint: "http://idp.example.com/auth".to_string(),
                token_endpoint: "https://idp.example.com/token".to_string(),
                userinfo_endpoint: None,
                jwks_uri: Some("https://idp.example.com/jwks".to_string()),
            },
            OidcDiscoveryDoc {
                issuer: Some("https://idp.example.com".to_string()),
                authorization_endpoint: "https://idp.example.com/auth".to_string(),
                token_endpoint: "http://idp.example.com/token".to_string(),
                userinfo_endpoint: None,
                jwks_uri: Some("https://idp.example.com/jwks".to_string()),
            },
            OidcDiscoveryDoc {
                issuer: Some("https://idp.example.com".to_string()),
                authorization_endpoint: "https://idp.example.com/auth".to_string(),
                token_endpoint: "https://idp.example.com/token".to_string(),
                userinfo_endpoint: Some("http://idp.example.com/userinfo".to_string()),
                jwks_uri: Some("https://idp.example.com/jwks".to_string()),
            },
            OidcDiscoveryDoc {
                issuer: Some("https://idp.example.com".to_string()),
                authorization_endpoint: "https://idp.example.com/auth".to_string(),
                token_endpoint: "https://idp.example.com/token".to_string(),
                userinfo_endpoint: None,
                jwks_uri: Some("http://idp.example.com/jwks".to_string()),
            },
        ];
        for doc in downgrade_cases {
            assert!(validate_oidc_discovery_doc("https://idp.example.com", doc).is_err());
        }

        // Local dev HTTP issuer allows HTTP endpoints (non-metadata).
        let local_dev = OidcDiscoveryDoc {
            issuer: Some("http://localhost:8080".to_string()),
            authorization_endpoint: "http://localhost:8080/auth".to_string(),
            token_endpoint: "http://localhost:8080/token".to_string(),
            userinfo_endpoint: Some("http://localhost:8080/userinfo".to_string()),
            jwks_uri: Some("http://localhost:8080/jwks".to_string()),
        };
        assert!(validate_oidc_discovery_doc("http://localhost:8080", local_dev).is_ok());
    }
}

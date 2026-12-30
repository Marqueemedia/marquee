//! OIDC JWKS caching and asymmetric JWS `id_token` verification.
//!
//! Owns `OidcClaims`, `fetch_jwks`, `verify_oidc_id_token`, and JWK key-type/curve matching.
//! Does *not* own discovery document fetching or PKCE state (`external_auth::oidc`).
//! Invariants: keys `jwks_cache` by `{allow_insecure_tls}:{require_public}:{jwks_uri}` and serializes refreshes
//! via `HttpClientFactory::session_lock`; enforces required spec claims `sub, exp, iat, iss, aud`,
//! `azp`, and `nonce`; rejects symmetric algorithms and mismatched key types/curves.

use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    errors::ErrorKind as JwtErrorKind,
    jwk::{AlgorithmParameters, EllipticCurve, Jwk, JwkSet, KeyAlgorithm, KeyOperations, PublicKeyUse},
};
use serde::Deserialize;
use serde_json::Value;

use marquee_integrations::http::reject_cloud_metadata_url;

use crate::error::CoreError;

use super::super::ExternalAuthService;

#[derive(Deserialize)]
pub(super) struct OidcClaims {
    pub sub: String,
    #[serde(default)]
    pub preferred_username: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub email_verified: Option<bool>,
    #[serde(default)]
    pub nonce: Option<String>,
    /// Numeric `iat` claim (optional on `/userinfo` JSON, strictly required on `id_token`s).
    #[serde(default)]
    pub iat: Option<f64>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl ExternalAuthService {
    async fn fetch_jwks(
        &self,
        jwks_uri: &str,
        allow_insecure_tls: bool,
        require_public: bool,
        force_refresh: bool,
    ) -> Result<JwkSet, CoreError> {
        reject_cloud_metadata_url(jwks_uri).map_err(|e| CoreError::External(e.to_string()))?;
        let cache_key = format!("{allow_insecure_tls}:{require_public}:{jwks_uri}");
        if !force_refresh && let Some(cached) = self.jwks_cache.get(&cache_key).await {
            return Ok(cached);
        }
        // Serialize concurrent JWKS refreshes per (allow_insecure_tls, require_public, jwks_uri).
        let lock_arc = self.http.session_lock(&format!("oidc_jwks:{cache_key}")).await;
        let _guard = lock_arc.lock().await;
        if !force_refresh && let Some(cached) = self.jwks_cache.get(&cache_key).await {
            return Ok(cached);
        }
        let jwks_json = self
            .oidc_http
            .fetch_jwks_json(jwks_uri, allow_insecure_tls, require_public)
            .await
            .map_err(|e| CoreError::External(e.to_string()))?;
        let jwks: JwkSet = serde_json::from_value(jwks_json)
            .map_err(|e| CoreError::External(format!("Invalid OIDC JWKS JSON: {e}")))?;
        self.jwks_cache.insert(cache_key, jwks.clone()).await;
        Ok(jwks)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn verify_oidc_id_token(
        &self,
        jwks_uri: &str,
        allow_insecure_tls: bool,
        require_public: bool,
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
        let mut jwks = self
            .fetch_jwks(jwks_uri, allow_insecure_tls, require_public, false)
            .await?;
        let jwk = match find_matching_jwk(&jwks, header.kid.as_deref(), header.alg) {
            Some(k) => k,
            None => {
                // Key rotation: force a single JWKS refresh and retry lookup.
                refreshed = true;
                jwks = self
                    .fetch_jwks(jwks_uri, allow_insecure_tls, require_public, true)
                    .await?;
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
        validation.set_required_spec_claims(&["sub", "exp", "iat", "iss", "aud"]);

        let decoding_key = DecodingKey::from_jwk(jwk)
            .map_err(|e| CoreError::Unauthorized(format!("Invalid OIDC JWK: {e}")))?;

        let token_data = match decode::<OidcClaims>(id_token, &decoding_key, &validation) {
            Ok(data) => data,
            Err(err) if !refreshed && matches!(err.kind(), JwtErrorKind::InvalidSignature) => {
                // Same-kid key rotation: force a single JWKS refresh and re-verify once (FED-06).
                let fresh_jwks = self
                    .fetch_jwks(jwks_uri, allow_insecure_tls, require_public, true)
                    .await?;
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
        let max_iat = (chrono::Utc::now().timestamp() + 300) as f64;
        match token_data.claims.iat {
            Some(iat) if iat.is_finite() && iat >= 0.0 && iat <= max_iat => {}
            _ => {
                return Err(CoreError::Unauthorized(
                    "OIDC id_token iat claim is missing, invalid, or too far in the future".into(),
                ));
            }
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

fn jwk_params_match_alg(params: &AlgorithmParameters, header_alg: Algorithm) -> bool {
    match (params, header_alg) {
        (
            AlgorithmParameters::RSA(_),
            Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512,
        ) => true,
        (AlgorithmParameters::EllipticCurve(ec), Algorithm::ES256) => {
            ec.curve == EllipticCurve::P256
        }
        (AlgorithmParameters::EllipticCurve(ec), Algorithm::ES384) => {
            ec.curve == EllipticCurve::P384
        }
        (AlgorithmParameters::OctetKeyPair(okp), Algorithm::EdDSA) => {
            okp.curve == EllipticCurve::Ed25519
        }
        _ => false,
    }
}

pub(crate) fn is_compatible_signing_jwk(jwk: &Jwk, header_alg: Algorithm) -> bool {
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
    let params_ok = jwk_params_match_alg(&jwk.algorithm, header_alg);
    use_ok && ops_ok && alg_ok && params_ok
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
                },
                {
                    "kty": "EC",
                    "crv": "P-256",
                    "kid": "ec-p256",
                    "use": "sig",
                    "x": "MKBCTNIcKUSDii11ySs3526iDZ8AiTo7Tu6KPAqv7D4",
                    "y": "4Etl6SRW2YiLUrN5vfvVHuhp7x8PxltmWWlbbM4IFyM"
                }
            ]
        }))
        .unwrap();

        assert!(find_matching_jwk(&jwks, Some("enc-key"), Algorithm::EdDSA).is_none());
        assert!(find_matching_jwk(&jwks, Some("encrypt-ops"), Algorithm::EdDSA).is_none());
        assert!(find_matching_jwk(&jwks, Some("sig-ed"), Algorithm::RS256).is_none());
        assert!(find_matching_jwk(&jwks, Some("ec-p256"), Algorithm::ES384).is_none());
        assert!(find_matching_jwk(&jwks, Some("ec-p256"), Algorithm::EdDSA).is_none());
        assert_eq!(
            find_matching_jwk(&jwks, Some("ec-p256"), Algorithm::ES256)
                .and_then(|k| k.common.key_id.as_deref()),
            Some("ec-p256")
        );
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
    fn oidc_claims_iat_deserialization_rejects_strings_and_allows_userinfo_omission() {
        let userinfo: OidcClaims = serde_json::from_value(json!({ "sub": "user-1" })).unwrap();
        assert_eq!(userinfo.iat, None);

        let valid: OidcClaims =
            serde_json::from_value(json!({ "sub": "user-1", "iat": 1_700_000_000 })).unwrap();
        assert_eq!(valid.iat, Some(1_700_000_000.0));

        assert!(
            serde_json::from_value::<OidcClaims>(json!({ "sub": "user-1", "iat": "1700000000" }))
                .is_err()
        );
    }
}

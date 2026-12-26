//! Pure validation and canonicalization helpers for usernames, emails, and identity issuers.
//!
//! Owns `validate_username`, `normalize_and_validate_email`, and `normalize_provider_issuer`.
//! Does *not* perform database lookups or external HTTP calls.
//! Invariants: rejects control characters, enforces length bounds, lowercases emails, and
//! strips default ports, trailing slashes, queries, and fragments from provider issuers.

use crate::error::CoreError;

pub(crate) const MAX_USERNAME_LEN: usize = 64;
const MAX_USERNAME_BYTES: usize = 128;
pub(crate) const MAX_EMAIL_LEN: usize = 254;

pub(crate) fn validate_username(raw: &str, field: &'static str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Username must not contain control characters",
            Some(field),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_USERNAME_LEN
        || trimmed.len() > MAX_USERNAME_BYTES
    {
        return Err(CoreError::validation(
            format!("Username must be between 1 and {MAX_USERNAME_LEN} characters"),
            Some(field),
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn normalize_and_validate_email(
    raw: Option<&str>,
    field: &'static str,
) -> Result<Option<String>, CoreError> {
    let Some(raw_str) = raw else {
        return Ok(None);
    };
    if raw_str.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Email must not contain control characters",
            Some(field),
        ));
    }
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let normalized = trimmed.to_lowercase();
    if normalized.len() > MAX_EMAIL_LEN {
        return Err(CoreError::validation(
            format!("Email must be at most {MAX_EMAIL_LEN} characters"),
            Some(field),
        ));
    }
    if normalized.chars().any(char::is_whitespace) {
        return Err(CoreError::validation(
            "Email must not contain whitespace",
            Some(field),
        ));
    }
    let mut parts = normalized.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(CoreError::validation(
            "Email must be a valid email address",
            Some(field),
        ));
    };
    if local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return Err(CoreError::validation(
            "Email must be a valid email address",
            Some(field),
        ));
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2
        || labels.iter().any(|lbl| {
            lbl.is_empty()
                || lbl.len() > 63
                || lbl.starts_with('-')
                || lbl.ends_with('-')
                || lbl.chars().any(|c| !c.is_alphanumeric() && c != '-')
        })
        || labels.last().is_none_or(|tld| tld.len() < 2)
    {
        return Err(CoreError::validation(
            "Email must be a valid email address",
            Some(field),
        ));
    }
    Ok(Some(normalized))
}

/// Canonicalizes an issuer URL or server origin stored in `user_identities.provider_issuer`.
/// Lowercases scheme and host, omits default ports (`:80` for http, `:443` for https), strips
/// trailing slashes, and drops query/fragment components.
pub(crate) fn normalize_provider_issuer(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        parsed.set_query(None);
        parsed.set_fragment(None);
        let path = parsed.path().trim_end_matches('/').to_string();
        parsed.set_path(&path);
        return parsed.as_str().trim_end_matches('/').to_string();
    }
    trimmed.trim_end_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_username_enforces_length_and_control_chars() {
        assert_eq!(validate_username("  alice  ", "username").unwrap(), "alice");
        assert!(validate_username("   ", "username").is_err());
        assert!(validate_username(&"a".repeat(65), "username").is_err());
        assert!(validate_username("alice\nadmin", "username").is_err());
        assert!(validate_username("alice\0", "username").is_err());
    }

    #[test]
    fn normalize_and_validate_email_enforces_lowercase_syntax_controls_and_length() {
        assert_eq!(
            normalize_and_validate_email(Some("   "), "email").unwrap(),
            None
        );
        assert_eq!(
            normalize_and_validate_email(Some(" Alice@Example.COM "), "email").unwrap(),
            Some("alice@example.com".to_string())
        );
        assert!(normalize_and_validate_email(Some("a@b.com\n"), "email").is_err());
        assert!(normalize_and_validate_email(Some("not-an-email"), "email").is_err());
        assert!(normalize_and_validate_email(Some("alice@localhost"), "email").is_err());
        assert!(normalize_and_validate_email(Some("alice..bob@example.com"), "email").is_err());
        assert!(normalize_and_validate_email(Some("alice@bad domain.com"), "email").is_err());
        let too_long = format!("{}@example.com", "a".repeat(250));
        assert!(normalize_and_validate_email(Some(&too_long), "email").is_err());
    }
}

//! Cryptographic primitives: XChaCha20-Poly1305 AEAD, secret key lifecycle, Argon2id hashing, and token generation.
//!
//! Owns [`SecretKey`] (including optional `MARQUEE_PREVIOUS_SECRET_KEY` decryption fallback for
//! zero-downtime key rotation), Argon2id password hashing, and CSPRNG token helpers.
//! Does *not* own database row re-encryption (`system::backups::rotate_database_secret_key`).

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chacha20poly1305::{
    ChaCha20Poly1305, Nonce, XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use rand::{TryRng, rngs::SysRng};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

const CIPHER_PREFIX_V1: &str = "v1:";
const CIPHER_PREFIX_V2: &str = "v2:";
const NONCE_LEN_V1: usize = 12;
const NONCE_LEN_V2: usize = 24;

/// Upper bound on password byte length to prevent Argon2id CPU/memory DoS.
pub const MAX_PASSWORD_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretKeySource {
    EnvVar,
    File,
    Ephemeral,
}

#[derive(Clone)]
pub struct SecretKey {
    bytes: Arc<Zeroizing<[u8; 32]>>,
    previous: Option<Arc<Zeroizing<[u8; 32]>>>,
    pub source: SecretKeySource,
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretKey")
            .field("source", &self.source)
            .field("has_previous", &self.previous.is_some())
            .field("bytes", &"[REDACTED]")
            .finish()
    }
}

impl SecretKey {
    pub fn load_or_create(env_value: Option<&str>, config_dir: &Path) -> Result<Self> {
        if let Some(raw) = env_value.map(str::trim).filter(|s| !s.is_empty()) {
            let bytes = decode_key_material(raw)
                .context("Invalid MARQUEE_SECRET_KEY (expected 32-byte base64 or 64-char hex)")?;
            return Ok(Self {
                bytes: Arc::new(bytes),
                previous: None,
                source: SecretKeySource::EnvVar,
            });
        }

        if config_dir
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            bail!(
                "CONFIG_DIR must not contain parent-directory ('..') components: {}",
                config_dir.display()
            );
        }
        if let Ok(meta) = std::fs::symlink_metadata(config_dir)
            && meta.file_type().is_symlink()
        {
            bail!(
                "CONFIG_DIR must not be a symbolic link: {}",
                config_dir.display()
            );
        }
        std::fs::create_dir_all(config_dir)
            .with_context(|| format!("Failed to create CONFIG_DIR at {}", config_dir.display()))?;
        let canonical_config_dir = std::fs::canonicalize(config_dir).with_context(|| {
            format!("Failed to canonicalize CONFIG_DIR at {}", config_dir.display())
        })?;

        let key_path = canonical_config_dir.join("secret.key");
        if let Some(loaded) = read_existing_secret_file(&key_path)? {
            return Ok(Self {
                bytes: Arc::new(loaded),
                previous: None,
                source: SecretKeySource::File,
            });
        }

        let mut bytes = Zeroizing::new([0u8; 32]);
        SysRng
            .try_fill_bytes(&mut *bytes)
            .map_err(|e| anyhow::anyhow!("OS CSPRNG failure: {e}"))?;
        let encoded = Zeroizing::new(STANDARD.encode(*bytes));

        match create_secret_file_exclusive(&key_path, encoded.as_str()) {
            Ok(()) => {
                tracing::info!(path = %key_path.display(), "generated new secret.key");
                Ok(Self {
                    bytes: Arc::new(bytes),
                    previous: None,
                    source: SecretKeySource::File,
                })
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let loaded = read_existing_secret_file(&key_path)?
                    .context("secret.key vanished concurrently")?;
                Ok(Self {
                    bytes: Arc::new(loaded),
                    previous: None,
                    source: SecretKeySource::File,
                })
            }
            Err(err) => Err(err).with_context(|| format!("Failed to create {}", key_path.display())),
        }
    }

    /// Parses an explicit 32-byte key string (hex or base64) without touching disk.
    pub fn parse_env_value(raw: &str, label: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            bail!("{label} must not be empty");
        }
        let bytes = decode_key_material(trimmed)
            .with_context(|| format!("Invalid {label} (expected 32-byte base64 or 64-char hex)"))?;
        Ok(Self {
            bytes: Arc::new(bytes),
            previous: None,
            source: SecretKeySource::EnvVar,
        })
    }

    /// Attaches an optional fallback decryption key (`MARQUEE_PREVIOUS_SECRET_KEY`) used only when
    /// decrypting ciphertexts that have not yet been rotated onto the primary key.
    pub fn with_previous_env(mut self, env_value: Option<&str>) -> Result<Self> {
        if let Some(raw) = env_value.map(str::trim).filter(|s| !s.is_empty()) {
            let bytes = decode_key_material(raw).context(
                "Invalid MARQUEE_PREVIOUS_SECRET_KEY (expected 32-byte base64 or 64-char hex)",
            )?;
            self.previous = Some(Arc::new(bytes));
        }
        Ok(self)
    }

    /// Attaches an explicit fallback decryption key (primarily for rotation workflows and tests).
    pub fn with_previous(mut self, previous: SecretKey) -> Self {
        self.previous = Some(previous.bytes);
        self
    }

    pub fn has_previous(&self) -> bool {
        self.previous.is_some()
    }

    pub fn ephemeral_for_tests() -> Self {
        let mut bytes = Zeroizing::new([0u8; 32]);
        SysRng
            .try_fill_bytes(&mut *bytes)
            .expect("OS CSPRNG unavailable");
        Self {
            bytes: Arc::new(bytes),
            previous: None,
            source: SecretKeySource::Ephemeral,
        }
    }

    pub fn from_bytes(bytes: [u8; 32], source: SecretKeySource) -> Self {
        Self {
            bytes: Arc::new(Zeroizing::new(bytes)),
            previous: None,
            source,
        }
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        self.encrypt_with_aad(plaintext, b"")
    }

    pub fn encrypt_with_aad(&self, plaintext: &str, aad: &[u8]) -> Result<String> {
        let cipher = XChaCha20Poly1305::new_from_slice(self.bytes.as_slice())
            .map_err(|_| anyhow::anyhow!("Invalid AEAD key length"))?;
        let mut nonce_bytes = [0u8; NONCE_LEN_V2];
        SysRng
            .try_fill_bytes(&mut nonce_bytes)
            .map_err(|e| anyhow::anyhow!("OS CSPRNG failure: {e}"))?;
        let nonce = XNonce::from(nonce_bytes);

        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext.as_bytes(),
                    aad,
                },
            )
            .map_err(|_| anyhow::anyhow!("AEAD encryption failed"))?;

        let mut payload = Vec::with_capacity(NONCE_LEN_V2 + ciphertext.len());
        payload.extend_from_slice(&nonce_bytes);
        payload.extend_from_slice(&ciphertext);

        Ok(format!("{CIPHER_PREFIX_V2}{}", STANDARD.encode(payload)))
    }

    pub fn encrypt_secret(&self, secret: &SecretString) -> Result<String> {
        self.encrypt(secret.expose_secret())
    }

    pub fn decrypt(&self, encoded: &str) -> Result<SecretString> {
        self.decrypt_with_aad(encoded, b"")
    }

    pub fn decrypt_with_aad(&self, encoded: &str, aad: &[u8]) -> Result<SecretString> {
        match decrypt_with_key_bytes(self.bytes.as_slice(), encoded, aad) {
            Ok(plain) => Ok(plain),
            Err(primary_err) => {
                if let Some(ref prev) = self.previous
                    && let Ok(plain) = decrypt_with_key_bytes(prev.as_slice(), encoded, aad)
                {
                    return Ok(plain);
                }
                Err(primary_err)
            }
        }
    }

    /// Computes a domain-separated `HMAC-SHA256(HMAC-SHA256(key, domain), data)` digest as lowercase hex.
    pub fn derive_domain_hmac_hex(&self, domain: &[u8], data: &[u8]) -> String {
        compute_domain_hmac_hex(self.bytes.as_slice(), domain, data)
    }

    /// Verifies a fixed-length lowercase hex domain-separated HMAC tag against the primary key
    /// or optional `previous` rotation fallback key in constant time.
    pub fn verify_domain_hmac_hex(
        &self,
        domain: &[u8],
        data: &[u8],
        provided_hex: &str,
        hex_len: usize,
    ) -> bool {
        use subtle::ConstantTimeEq;

        if provided_hex.len() != hex_len
            || hex_len == 0
            || hex_len > 64
            || !provided_hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return false;
        }
        let provided_lower = provided_hex.to_ascii_lowercase();
        let primary = compute_domain_hmac_hex(self.bytes.as_slice(), domain, data);
        if bool::from(primary.as_bytes()[..hex_len].ct_eq(provided_lower.as_bytes())) {
            return true;
        }
        if let Some(ref prev) = self.previous {
            let fallback = compute_domain_hmac_hex(prev.as_slice(), domain, data);
            return bool::from(fallback.as_bytes()[..hex_len].ct_eq(provided_lower.as_bytes()));
        }
        false
    }
}

fn compute_domain_hmac_hex(master_key: &[u8], domain: &[u8], data: &[u8]) -> String {
    use hmac::{Hmac, KeyInit, Mac};

    type HmacSha256 = Hmac<Sha256>;
    let mut kdf = HmacSha256::new_from_slice(master_key).expect("HMAC accepts any key length");
    kdf.update(domain);
    let mut subkey = Zeroizing::new([0u8; 32]);
    subkey.copy_from_slice(kdf.finalize().into_bytes().as_slice());

    let mut mac = HmacSha256::new_from_slice(subkey.as_slice()).expect("HMAC accepts any key length");
    mac.update(data);
    hex::encode(mac.finalize().into_bytes())
}

fn decrypt_with_key_bytes(key_bytes: &[u8], encoded: &str, aad: &[u8]) -> Result<SecretString> {
    let plaintext = if let Some(b64) = encoded.strip_prefix(CIPHER_PREFIX_V2) {
        let payload = STANDARD
            .decode(b64)
            .context("Failed to decode base64 ciphertext")?;
        if payload.len() <= NONCE_LEN_V2 {
            bail!("Ciphertext payload too short");
        }
        let (nonce_bytes, ciphertext) = payload.split_at(NONCE_LEN_V2);
        let cipher = XChaCha20Poly1305::new_from_slice(key_bytes)
            .map_err(|_| anyhow::anyhow!("Invalid AEAD key length"))?;
        let nonce = XNonce::try_from(nonce_bytes)
            .map_err(|_| anyhow::anyhow!("Invalid AEAD nonce length"))?;
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| {
                anyhow::anyhow!("AEAD decryption failed (wrong key, AAD, or tampered data)")
            })?
    } else if let Some(b64) = encoded.strip_prefix(CIPHER_PREFIX_V1) {
        let payload = STANDARD
            .decode(b64)
            .context("Failed to decode base64 ciphertext")?;
        if payload.len() <= NONCE_LEN_V1 {
            bail!("Ciphertext payload too short");
        }
        let (nonce_bytes, ciphertext) = payload.split_at(NONCE_LEN_V1);
        let cipher = ChaCha20Poly1305::new_from_slice(key_bytes)
            .map_err(|_| anyhow::anyhow!("Invalid AEAD key length"))?;
        let nonce = Nonce::try_from(nonce_bytes)
            .map_err(|_| anyhow::anyhow!("Invalid AEAD nonce length"))?;
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| {
                anyhow::anyhow!("AEAD decryption failed (wrong key, AAD, or tampered data)")
            })?
    } else {
        bail!("Unsupported ciphertext version prefix");
    };

    let s = String::from_utf8(plaintext).map_err(|err| {
        let mut bytes = err.into_bytes();
        bytes.zeroize();
        anyhow::anyhow!("Decrypted secret is not valid UTF-8")
    })?;
    Ok(SecretString::from(s))
}

fn read_existing_secret_file(key_path: &Path) -> Result<Option<Zeroizing<[u8; 32]>>> {
    use std::io::Read;

    let file = match crate::media_fs::open_regular_file_nofollow(key_path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            #[cfg(unix)]
            if err.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
                bail!(
                    "Refusing to read secret.key through a symbolic link: {}",
                    key_path.display()
                );
            }
            if err.kind() == std::io::ErrorKind::InvalidInput {
                bail!("secret.key is not a regular file: {}", key_path.display());
            }
            return Err(err).with_context(|| format!("Failed to open {}", key_path.display()));
        }
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = file.metadata() {
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                tracing::warn!(
                    path = %key_path.display(),
                    mode = format!("{mode:04o}"),
                    "secret.key permissions are overly permissive; restrict to 0600"
                );
            }
        }
    }

    const MAX_SECRET_FILE_BYTES: u64 = 1024;
    let mut contents = Zeroizing::new(String::new());
    file.take(MAX_SECRET_FILE_BYTES + 1)
        .read_to_string(&mut contents)
        .with_context(|| format!("Failed to read {}", key_path.display()))?;
    if contents.len() as u64 > MAX_SECRET_FILE_BYTES {
        bail!(
            "secret.key exceeds maximum allowed size ({MAX_SECRET_FILE_BYTES} bytes): {}",
            key_path.display()
        );
    }

    let bytes = decode_key_material(contents.trim())
        .with_context(|| format!("Invalid key material in {}", key_path.display()))?;
    Ok(Some(bytes))
}

fn decode_key_material(raw: &str) -> Result<Zeroizing<[u8; 32]>> {
    let trimmed = raw.trim();
    if trimmed.len() == 64
        && let Ok(mut decoded) = hex::decode(trimmed)
        && decoded.len() == 32
    {
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&decoded);
        decoded.zeroize();
        return Ok(out);
    }

    if let Ok(mut decoded) = STANDARD.decode(trimmed)
        && decoded.len() == 32
    {
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&decoded);
        decoded.zeroize();
        return Ok(out);
    }

    if let Ok(mut decoded) = URL_SAFE_NO_PAD.decode(trimmed)
        && decoded.len() == 32
    {
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&decoded);
        decoded.zeroize();
        return Ok(out);
    }

    bail!("Secret key must decode to exactly 32 bytes (base64 or hex)");
}

fn create_secret_file_exclusive(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "secret.key path must not contain '..'",
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canonical_parent = std::fs::canonicalize(parent)?;
    let file_name = path.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "secret.key missing filename")
    })?;
    let target_path = canonical_parent.join(file_name);

    // `tempfile::Builder` creates the staging file with `0600` permissions on Unix and
    // automatically unlinks it on drop if any write/sync/persist step fails.
    let mut tmp = tempfile::Builder::new()
        .prefix(".secret.key.")
        .suffix(".tmp")
        .tempfile_in(&canonical_parent)?;
    tmp.as_file_mut().write_all(content.as_bytes())?;
    tmp.as_file_mut().sync_all()?;

    match tmp.persist_noclobber(&target_path) {
        Ok(_) => {
            let _ = crate::media_fs::sync_parent_dir(&target_path);
            Ok(())
        }
        Err(err)
            if matches!(
                err.error.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            drop(err.file);
            // Some network/FUSE mounts (e.g. SMB/CIFS/Unraid) disallow hard links used by
            // `persist_noclobber`. Fall back to atomic `O_CREAT | O_EXCL` directly on `target_path`.
            let mut opts = std::fs::OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&target_path)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            let _ = crate::media_fs::sync_parent_dir(&target_path);
            Ok(())
        }
        Err(err) => Err(err.error),
    }
}

pub fn hash_password(password: &str) -> Result<String> {
    if password.len() > MAX_PASSWORD_BYTES {
        bail!("Password must not exceed {MAX_PASSWORD_BYTES} bytes");
    }
    let argon2 = Argon2::default();
    let hash = argon2
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow::anyhow!("Password hashing failed: {e}"))?;
    Ok(hash.to_string())
}

pub fn verify_password(password: &str, password_hash: &str) -> bool {
    if password.len() > MAX_PASSWORD_BYTES {
        return false;
    }
    let Ok(parsed) = PasswordHash::new(password_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn generate_opaque_token() -> String {
    let mut buf = Zeroizing::new([0u8; 32]);
    SysRng
        .try_fill_bytes(&mut *buf)
        .expect("OS CSPRNG unavailable");
    URL_SAFE_NO_PAD.encode(*buf)
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_or_create_rejects_parent_dir_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let bad = tmp.path().join("a").join("..").join("b");
        assert!(SecretKey::load_or_create(None, &bad).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn load_or_create_rejects_symlinked_secret_key_and_config_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let real_dir = tmp.path().join("real");
        std::fs::create_dir_all(&real_dir).unwrap();

        let dir_link = tmp.path().join("dir_link");
        std::os::unix::fs::symlink(&real_dir, &dir_link).unwrap();
        assert!(SecretKey::load_or_create(None, &dir_link).is_err());

        let outside_key = tmp.path().join("outside.key");
        std::fs::write(&outside_key, "00".repeat(32)).unwrap();
        std::os::unix::fs::symlink(&outside_key, real_dir.join("secret.key")).unwrap();
        assert!(SecretKey::load_or_create(None, &real_dir).is_err());
    }

    #[test]
    fn previous_secret_key_fallback_decrypts_legacy_and_encrypts_with_primary() {
        let old_key = SecretKey::from_bytes([0x11; 32], SecretKeySource::EnvVar);
        let new_key_only = SecretKey::from_bytes([0x22; 32], SecretKeySource::EnvVar);
        let rotating_key = new_key_only.clone().with_previous(old_key.clone());
        assert!(rotating_key.has_previous());

        let old_ct = old_key
            .encrypt_with_aad("top-secret-token", b"setting:test")
            .unwrap();
        assert!(
            new_key_only
                .decrypt_with_aad(&old_ct, b"setting:test")
                .is_err()
        );
        assert_eq!(
            rotating_key
                .decrypt_with_aad(&old_ct, b"setting:test")
                .unwrap()
                .expose_secret(),
            "top-secret-token"
        );

        let new_ct = rotating_key
            .encrypt_with_aad("fresh-secret", b"setting:test")
            .unwrap();
        assert_eq!(
            new_key_only
                .decrypt_with_aad(&new_ct, b"setting:test")
                .unwrap()
                .expose_secret(),
            "fresh-secret"
        );
        assert!(old_key.decrypt_with_aad(&new_ct, b"setting:test").is_err());
    }

    #[test]
    fn domain_hmac_enforces_domain_separation_and_previous_key_rotation() {
        let old_key = SecretKey::from_bytes([0x33; 32], SecretKeySource::EnvVar);
        let new_key = SecretKey::from_bytes([0x44; 32], SecretKeySource::EnvVar);
        let rotating = new_key.clone().with_previous(old_key.clone());

        let old_tag = old_key.derive_domain_hmac_hex(b"domain-a", b"payload");
        let other_domain = old_key.derive_domain_hmac_hex(b"domain-b", b"payload");
        assert_ne!(old_tag, other_domain);

        assert!(old_key.verify_domain_hmac_hex(b"domain-a", b"payload", &old_tag[..32], 32));
        assert!(!old_key.verify_domain_hmac_hex(b"domain-b", b"payload", &old_tag[..32], 32));
        assert!(!new_key.verify_domain_hmac_hex(b"domain-a", b"payload", &old_tag[..32], 32));
        assert!(rotating.verify_domain_hmac_hex(b"domain-a", b"payload", &old_tag[..32], 32));
        assert!(!rotating.verify_domain_hmac_hex(b"domain-a", b"tampered", &old_tag[..32], 32));
        assert!(!rotating.verify_domain_hmac_hex(b"domain-a", b"payload", &old_tag[..16], 32));
    }
}

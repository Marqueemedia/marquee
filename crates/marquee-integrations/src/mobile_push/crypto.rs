//! Pure-Rust RFC 8291 (`aes128gcm`) end-to-end encryption for mobile push payloads.
//!
//! Owns [`encrypt_web_push`], [`encrypt_web_push_deterministic`], [`validate_p256dh_public_key`],
//! and [`validate_auth_secret`]. Does *not* own HTTP delivery (`mobile_push::unified_push`,
//! `mobile_push::relay`) or secret key-at-rest storage (`marquee-core`).
//! Invariants: 100% pure-Rust `p256` + `hkdf` + `aes-gcm` (zero OpenSSL); rejects plaintext above
//! 2048 bytes and asserts ciphertext <= 3072 bytes; zeroizes intermediate key material.

use aes_gcm::{
    Aes128Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hkdf::Hkdf;
use p256::{PublicKey, SecretKey, ecdh::diffie_hellman, elliptic_curve::sec1::ToEncodedPoint};
use rand::Rng as _;
use sha2::Sha256;
use zeroize::Zeroize;

use super::MobilePushError;

pub const MAX_PUSH_PLAINTEXT_BYTES: usize = 2048;
pub const MAX_PUSH_CIPHERTEXT_BYTES: usize = 3072;
pub const RFC8188_RECORD_SIZE: u32 = 4096;
const HEADER_LEN: usize = 16 + 4 + 1 + 65; // salt + rs + idlen + as_public

/// Decodes and validates a base64url-encoded (no padding) uncompressed P-256 public key (65 bytes, `0x04 || X || Y`).
pub fn validate_p256dh_public_key(b64url: &str) -> Result<[u8; 65], MobilePushError> {
    let trimmed = b64url.trim();
    let decoded = URL_SAFE_NO_PAD
        .decode(trimmed)
        .map_err(|_| MobilePushError::Validation("Invalid base64url e2e_p256dh_b64".into()))?;
    let bytes: [u8; 65] = decoded.try_into().map_err(|_| {
        MobilePushError::Validation("e2e_p256dh_b64 must decode to 65 bytes".into())
    })?;
    if bytes[0] != 0x04 {
        return Err(MobilePushError::Validation(
            "e2e_p256dh_b64 must be an uncompressed SEC1 point starting with 0x04".into(),
        ));
    }
    PublicKey::from_sec1_bytes(&bytes).map_err(|_| {
        MobilePushError::Validation("e2e_p256dh_b64 is not a valid P-256 public key".into())
    })?;
    Ok(bytes)
}

/// Decodes and validates a base64url-encoded (no padding) 16-byte Web Push authentication secret.
pub fn validate_auth_secret(b64url: &str) -> Result<[u8; 16], MobilePushError> {
    let trimmed = b64url.trim();
    let decoded = URL_SAFE_NO_PAD
        .decode(trimmed)
        .map_err(|_| MobilePushError::Validation("Invalid base64url e2e_auth_secret".into()))?;
    decoded.try_into().map_err(|_| {
        MobilePushError::Validation("e2e_auth_secret must decode to exactly 16 bytes".into())
    })
}

/// Encrypts `plaintext` (<= 2048 bytes) for a receiver holding `(ua_public_b64, auth_secret_b64)`
/// using RFC 8291 (`P-256 ECDH` + `HKDF-SHA256` + `aes128gcm`).
pub fn encrypt_web_push(
    ua_public_b64: &str,
    auth_secret_b64: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>, MobilePushError> {
    let ua_public = validate_p256dh_public_key(ua_public_b64)?;
    let auth_secret = validate_auth_secret(auth_secret_b64)?;
    let mut salt = [0u8; 16];
    let mut as_private = [0u8; 32];
    let mut rng = rand::rng();
    rng.fill_bytes(&mut salt);
    loop {
        rng.fill_bytes(&mut as_private);
        if SecretKey::from_slice(&as_private).is_ok() {
            break;
        }
    }
    let result = encrypt_web_push_deterministic(&ua_public, &auth_secret, plaintext, &as_private, &salt);
    as_private.zeroize();
    result
}

/// Deterministic RFC 8291 encryption helper (exposed for Appendix A vector verification).
pub fn encrypt_web_push_deterministic(
    ua_public: &[u8; 65],
    auth_secret: &[u8; 16],
    plaintext: &[u8],
    as_private: &[u8; 32],
    salt: &[u8; 16],
) -> Result<Vec<u8>, MobilePushError> {
    if plaintext.len() > MAX_PUSH_PLAINTEXT_BYTES {
        return Err(MobilePushError::Validation(format!(
            "Push plaintext exceeds {MAX_PUSH_PLAINTEXT_BYTES} bytes"
        )));
    }
    let ua_pk = PublicKey::from_sec1_bytes(ua_public)
        .map_err(|_| MobilePushError::Crypto("Invalid receiver P-256 public key".into()))?;
    let as_sk = SecretKey::from_slice(as_private)
        .map_err(|_| MobilePushError::Crypto("Invalid ephemeral P-256 private key".into()))?;
    let as_pk_encoded = as_sk.public_key().to_encoded_point(false);
    let as_public = as_pk_encoded.as_bytes();
    if as_public.len() != 65 {
        return Err(MobilePushError::Crypto("Unexpected SEC1 key length".into()));
    }

    // 1. ECDH shared secret
    let shared = diffie_hellman(as_sk.to_nonzero_scalar(), ua_pk.as_affine());
    let mut ecdh_secret = [0u8; 32];
    ecdh_secret.copy_from_slice(shared.raw_secret_bytes().as_slice());

    // 2. RFC 8291 IKM = HKDF(salt=auth_secret, ikm=ecdh_secret, info="WebPush: info\0" || ua_public || as_public, L=32)
    let mut ikm_info = [0u8; 14 + 65 + 65];
    ikm_info[..14].copy_from_slice(b"WebPush: info\0");
    ikm_info[14..79].copy_from_slice(ua_public);
    ikm_info[79..144].copy_from_slice(as_public);

    let hk_ikm = Hkdf::<Sha256>::new(Some(auth_secret), &ecdh_secret);
    let mut ikm = [0u8; 32];
    hk_ikm
        .expand(&ikm_info, &mut ikm)
        .map_err(|_| MobilePushError::Crypto("HKDF expand failed for IKM".into()))?;
    ecdh_secret.zeroize();

    // 3. RFC 8188 CEK & nonce derivation
    let hk_cek = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut cek = [0u8; 16];
    let mut nonce_bytes = [0u8; 12];
    hk_cek
        .expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .map_err(|_| MobilePushError::Crypto("HKDF expand failed for CEK".into()))?;
    hk_cek
        .expand(b"Content-Encoding: nonce\0", &mut nonce_bytes)
        .map_err(|_| MobilePushError::Crypto("HKDF expand failed for nonce".into()))?;
    ikm.zeroize();

    // 4. Single final record: plaintext || 0x02 delimiter
    let mut record = Vec::with_capacity(plaintext.len() + 1);
    record.extend_from_slice(plaintext);
    record.push(0x02);

    let cipher = Aes128Gcm::new_from_slice(&cek)
        .map_err(|_| MobilePushError::Crypto("Invalid AES-128-GCM key".into()))?;
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, record.as_slice())
        .map_err(|_| MobilePushError::Crypto("AES-128-GCM encryption failed".into()))?;
    cek.zeroize();
    nonce_bytes.zeroize();
    record.zeroize();

    // 5. RFC 8188 header: salt(16) || rs(4 BE) || idlen(1=65) || as_public(65)
    let mut out = Vec::with_capacity(HEADER_LEN + ciphertext.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(&RFC8188_RECORD_SIZE.to_be_bytes());
    out.push(65u8);
    out.extend_from_slice(as_public);
    out.extend_from_slice(&ciphertext);

    if out.len() > MAX_PUSH_CIPHERTEXT_BYTES {
        return Err(MobilePushError::Validation(format!(
            "Encrypted push payload exceeds {MAX_PUSH_CIPHERTEXT_BYTES} bytes"
        )));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decrypt_web_push_for_tests(
        ua_private: &[u8; 32],
        auth_secret: &[u8; 16],
        payload: &[u8],
    ) -> Vec<u8> {
        assert!(payload.len() >= HEADER_LEN + 17);
        let salt = &payload[0..16];
        let rs = u32::from_be_bytes(payload[16..20].try_into().unwrap());
        assert_eq!(rs, RFC8188_RECORD_SIZE);
        let idlen = payload[20] as usize;
        assert_eq!(idlen, 65);
        let as_public = &payload[21..86];
        let ciphertext = &payload[86..];

        let ua_sk = SecretKey::from_slice(ua_private).unwrap();
        let ua_pk_enc = ua_sk.public_key().to_encoded_point(false);
        let ua_public = ua_pk_enc.as_bytes();
        let as_pk = PublicKey::from_sec1_bytes(as_public).unwrap();

        let shared = diffie_hellman(ua_sk.to_nonzero_scalar(), as_pk.as_affine());
        let mut ikm_info = [0u8; 14 + 65 + 65];
        ikm_info[..14].copy_from_slice(b"WebPush: info\0");
        ikm_info[14..79].copy_from_slice(ua_public);
        ikm_info[79..144].copy_from_slice(as_public);

        let hk_ikm = Hkdf::<Sha256>::new(Some(auth_secret), shared.raw_secret_bytes().as_slice());
        let mut ikm = [0u8; 32];
        hk_ikm.expand(&ikm_info, &mut ikm).unwrap();

        let hk_cek = Hkdf::<Sha256>::new(Some(salt), &ikm);
        let mut cek = [0u8; 16];
        let mut nonce = [0u8; 12];
        hk_cek.expand(b"Content-Encoding: aes128gcm\0", &mut cek).unwrap();
        hk_cek.expand(b"Content-Encoding: nonce\0", &mut nonce).unwrap();

        let cipher = Aes128Gcm::new_from_slice(&cek).unwrap();
        let mut plain = cipher.decrypt(Nonce::from_slice(&nonce), ciphertext).unwrap();
        assert_eq!(plain.pop(), Some(0x02));
        plain
    }

    #[test]
    fn rfc8291_appendix_a_deterministic_roundtrip_and_header() {
        let ua_pub: [u8; 65] = URL_SAFE_NO_PAD
            .decode("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4")
            .unwrap()
            .try_into()
            .unwrap();
        let ua_priv: [u8; 32] = URL_SAFE_NO_PAD
            .decode("q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94")
            .unwrap()
            .try_into()
            .unwrap();
        let auth: [u8; 16] = URL_SAFE_NO_PAD
            .decode("BTBZMqHH6r4Tts7J_aSIgg")
            .unwrap()
            .try_into()
            .unwrap();
        let as_priv: [u8; 32] = URL_SAFE_NO_PAD
            .decode("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")
            .unwrap()
            .try_into()
            .unwrap();
        let salt: [u8; 16] = URL_SAFE_NO_PAD
            .decode("DGv6ra1nlYgDCS1FRnbzlw")
            .unwrap()
            .try_into()
            .unwrap();
        let msg = b"When I grow up, I want to be a watermelon";

        let encrypted =
            encrypt_web_push_deterministic(&ua_pub, &auth, msg, &as_priv, &salt).unwrap();
        assert_eq!(encrypted.len(), 86 + msg.len() + 1 + 16);
        let expected_header = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
        let expected_ciphertext = "8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEsbI_0LpXMuGvnzQ";
        assert_eq!(URL_SAFE_NO_PAD.encode(&encrypted[..86]), expected_header);
        assert_eq!(URL_SAFE_NO_PAD.encode(&encrypted[86..]), expected_ciphertext);
        let decrypted = decrypt_web_push_for_tests(&ua_priv, &auth, &encrypted);
        assert_eq!(decrypted, msg);
    }

    #[test]
    fn random_encrypt_roundtrips_and_validates_inputs() {
        let mut ua_priv = [0u8; 32];
        ua_priv[31] = 7;
        let ua_sk = SecretKey::from_slice(&ua_priv).unwrap();
        let ua_pub_b64 = URL_SAFE_NO_PAD.encode(ua_sk.public_key().to_encoded_point(false).as_bytes());
        let auth = [9u8; 16];
        let auth_b64 = URL_SAFE_NO_PAD.encode(auth);

        for body in [&b""[..], &b"{\"title\":\"Dune\"}"[..], &vec![b'A'; MAX_PUSH_PLAINTEXT_BYTES][..]] {
            let ct = encrypt_web_push(&ua_pub_b64, &auth_b64, body).unwrap();
            assert!(ct.len() <= MAX_PUSH_CIPHERTEXT_BYTES);
            assert_eq!(decrypt_web_push_for_tests(&ua_priv, &auth, &ct), body);
        }

        // Reject invalid inputs
        assert!(encrypt_web_push(&ua_pub_b64, &auth_b64, &vec![b'A'; MAX_PUSH_PLAINTEXT_BYTES + 1]).is_err());
        assert!(validate_p256dh_public_key(&URL_SAFE_NO_PAD.encode([0u8; 65])).is_err());
        assert!(validate_p256dh_public_key(&URL_SAFE_NO_PAD.encode([0x04u8; 65])).is_err());
        assert!(validate_auth_secret(&URL_SAFE_NO_PAD.encode([1u8; 15])).is_err());
        assert!(validate_auth_secret(&URL_SAFE_NO_PAD.encode([1u8; 17])).is_err());
    }
}

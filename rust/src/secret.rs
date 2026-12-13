//! AES-256-GCM at-rest encryption for API keys stored in user_data JSON files (tmdb.json, translation.json).
//!
//! The 256-bit key is unwrapped from Android Keystore in Kotlin (SecretStore.kt) and passed once at startup
//! via server::Config::secret_key (base64). Encrypted fields use the `"enc:v1:<base64(nonce||ct||tag)>"` format.

use base64::Engine as _;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};

const PREFIX: &str = "enc:v1:";
const NONCE_LEN: usize = 12;

/// Decodes a base64-encoded 32-byte key. Returns `None` if empty or invalid.
pub fn decode_key(b64: &str) -> Option<[u8; 32]> {
    let trimmed = b64.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw = base64::engine::general_purpose::STANDARD.decode(trimmed).ok()?;
    let arr: [u8; 32] = raw.try_into().ok()?;
    Some(arr)
}

/// Encrypts `plaintext` with AES-256-GCM when `key` is available.
/// Empty strings stay empty; if `key` is `None` (e.g. PC CLI tests), returns `plaintext` unchanged.
pub fn seal(key: Option<&[u8; 32]>, plaintext: &str) -> String {
    if plaintext.is_empty() {
        return String::new();
    }
    let Some(key_bytes) = key else {
        return plaintext.to_string();
    };
    let Ok(unbound) = UnboundKey::new(&AES_256_GCM, key_bytes) else {
        return plaintext.to_string();
    };
    let aead = LessSafeKey::new(unbound);
    let rng = SystemRandom::new();
    let mut nonce_bytes = [0u8; NONCE_LEN];
    if rng.fill(&mut nonce_bytes).is_err() {
        return plaintext.to_string();
    }
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut in_out = plaintext.as_bytes().to_vec();
    if aead.seal_in_place_append_tag(nonce, Aad::empty(), &mut in_out).is_err() {
        return plaintext.to_string();
    }
    let mut combined = Vec::with_capacity(NONCE_LEN + in_out.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&in_out);
    format!("{PREFIX}{}", base64::engine::general_purpose::STANDARD.encode(combined))
}

/// Decrypts a stored value. Returns `(plaintext, needs_migration)`.
/// - `"enc:v1:..."`: decrypts with `key` (returns `("", false)` if decryption fails or key is missing).
/// - Non-empty plaintext without prefix: returns `(stored, key.is_some())` so callers can transparently migrate it.
pub fn unseal(key: Option<&[u8; 32]>, stored: &str) -> (String, bool) {
    let trimmed = stored.trim();
    if trimmed.is_empty() {
        return (String::new(), false);
    }
    let Some(encoded) = trimmed.strip_prefix(PREFIX) else {
        return (trimmed.to_string(), key.is_some());
    };
    let Some(key_bytes) = key else {
        log::warn!("[secret] encrypted value present but no decryption key configured");
        return (String::new(), false);
    };
    let Ok(mut raw) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
        log::warn!("[secret] invalid base64 in encrypted value");
        return (String::new(), false);
    };
    if raw.len() <= NONCE_LEN {
        return (String::new(), false);
    }
    let nonce_bytes: [u8; NONCE_LEN] = match raw[..NONCE_LEN].try_into() {
        Ok(b) => b,
        Err(_) => return (String::new(), false),
    };
    let Ok(unbound) = UnboundKey::new(&AES_256_GCM, key_bytes) else {
        return (String::new(), false);
    };
    let aead = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let plain = match aead.open_in_place(nonce, Aad::empty(), &mut raw[NONCE_LEN..]) {
        Ok(p) => p,
        Err(_) => {
            log::warn!("[secret] failed to decrypt stored API key (key mismatch or corrupted)");
            return (String::new(), false);
        }
    };
    match std::str::from_utf8(plain) {
        Ok(s) => (s.trim().to_string(), false),
        Err(_) => (String::new(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_migration() {
        let key = [0x42u8; 32];
        let b64 = base64::engine::general_purpose::STANDARD.encode(key);
        assert_eq!(decode_key(&b64), Some(key));
        assert_eq!(decode_key(""), None);

        let sealed = seal(Some(&key), "sk-test-12345");
        assert!(sealed.starts_with(PREFIX));
        assert!(!sealed.contains("sk-test-12345"));
        let (plain, migrate) = unseal(Some(&key), &sealed);
        assert_eq!(plain, "sk-test-12345");
        assert!(!migrate);

        // Random nonce produces distinct ciphertexts
        assert_ne!(sealed, seal(Some(&key), "sk-test-12345"));

        // Wrong key fails safely to empty string
        let wrong = [0x99u8; 32];
        assert_eq!(unseal(Some(&wrong), &sealed), (String::new(), false));

        // Legacy plaintext is returned and flagged for migration
        assert_eq!(unseal(Some(&key), "legacy-plain-key"), ("legacy-plain-key".into(), true));
        assert_eq!(unseal(None, "legacy-plain-key"), ("legacy-plain-key".into(), false));
        assert_eq!(seal(Some(&key), ""), "");
    }
}

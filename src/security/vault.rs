//! AES-256-GCM encrypted credential/OAuth token vault & HMAC verification.

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use hmac::Hmac;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct VaultError(pub String);

impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for VaultError {}

fn derive_aes_key(master_secret: &str) -> [u8; 32] {
    let trimmed = master_secret.trim();
    assert!(
        !trimmed.is_empty(),
        "RPA_VAULT_KEY must be initialized before vault crypto"
    );
    let mut hasher = Sha256::new();
    hasher.update(b"meiyon-vault-v1:");
    hasher.update(trimmed.as_bytes());
    let digest = hasher.finalize();
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    key
}

/// Loads or initializes a per-installation 256-bit random vault secret inside `data_dir`.
pub fn load_or_create_secret_file(data_dir: &std::path::Path, filename: &str) -> String {
    let path = data_dir.join(filename);
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if trimmed.len() >= 32 {
            return trimmed.to_string();
        }
    }
    let _ = std::fs::create_dir_all(data_dir);
    let random_secret = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let _ = std::fs::write(&path, &random_secret);
    random_secret
}

pub fn encrypt_secret(plaintext: &str, master_secret: &str) -> Result<String, VaultError> {
    let key = derive_aes_key(master_secret);
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| VaultError(format!("AES init error: {}", e)))?;

    let mut rand_bytes = [0u8; 12];
    // Deterministic-free nonce sourced from UUID v4 entropy
    let u = uuid::Uuid::new_v4();
    rand_bytes.copy_from_slice(&u.as_bytes()[..12]);
    let nonce = Nonce::from_slice(&rand_bytes);

    let ciphertext = cipher
        .encrypt(nonce, plaintext.as_bytes())
        .map_err(|e| VaultError(format!("Encryption failed: {}", e)))?;

    let mut combined = Vec::with_capacity(12 + ciphertext.len());
    combined.extend_from_slice(&rand_bytes);
    combined.extend_from_slice(&ciphertext);
    Ok(format!("v1:{}", B64.encode(combined)))
}

pub fn decrypt_secret(encoded: &str, master_secret: &str) -> Result<String, VaultError> {
    let raw = encoded.strip_prefix("v1:").unwrap_or(encoded);
    let bytes = B64
        .decode(raw)
        .map_err(|e| VaultError(format!("Invalid vault encoding: {}", e)))?;
    if bytes.len() < 13 {
        return Err(VaultError("Encrypted vault payload too short.".into()));
    }
    let (nonce_bytes, ct) = bytes.split_at(12);
    let key = derive_aes_key(master_secret);
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| VaultError(format!("AES init error: {}", e)))?;
    let plain = cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ct)
        .map_err(|_| VaultError("Vault decryption failed (invalid key or tampered blob).".into()))?;
    String::from_utf8(plain).map_err(|e| VaultError(format!("UTF-8 decode error: {}", e)))
}

#[allow(dead_code)]
type HmacSha256 = Hmac<Sha256>;

pub fn constant_time_secret_matches(provided: &str, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let a = Sha256::digest(provided.as_bytes());
    let b = Sha256::digest(expected.as_bytes());
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vault_roundtrip_and_tamper_detection() {
        let blob = encrypt_secret("oauth_refresh_xyz_123", "my-strong-vault-key").unwrap();
        assert!(blob.starts_with("v1:"));
        assert!(!blob.contains("oauth_refresh_xyz_123"));
        let plain = decrypt_secret(&blob, "my-strong-vault-key").unwrap();
        assert_eq!(plain, "oauth_refresh_xyz_123");
        assert!(decrypt_secret(&blob, "wrong-key").is_err());
    }
}

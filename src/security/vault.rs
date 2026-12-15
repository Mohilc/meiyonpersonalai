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

/// Pure-Rust RFC 3174 SHA-1 + HMAC-SHA1 strictly for Twilio webhook `X-Twilio-Signature` validation.
fn sha1_digest(msg: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;
    let mut data = msg.to_vec();
    let bit_len = (data.len() as u64) * 8;
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in data.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, h) in [h0, h1, h2, h3, h4].iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&h.to_be_bytes());
    }
    out
}

pub fn verify_twilio_signature(
    auth_token: &str,
    request_url: &str,
    sorted_params: &[(&str, &str)],
    provided_sig_b64: &str,
) -> bool {
    let mut payload = request_url.to_string();
    for (k, v) in sorted_params {
        payload.push_str(k);
        payload.push_str(v);
    }
    let key_bytes = auth_token.as_bytes();
    let mut key_block = [0u8; 64];
    if key_bytes.len() > 64 {
        key_block[..20].copy_from_slice(&sha1_digest(key_bytes));
    } else {
        key_block[..key_bytes.len()].copy_from_slice(key_bytes);
    }
    let mut o_pad = [0x5Cu8; 64];
    let mut i_pad = [0x36u8; 64];
    for i in 0..64 {
        o_pad[i] ^= key_block[i];
        i_pad[i] ^= key_block[i];
    }
    let mut inner = Vec::with_capacity(64 + payload.len());
    inner.extend_from_slice(&i_pad);
    inner.extend_from_slice(payload.as_bytes());
    let inner_hash = sha1_digest(&inner);
    let mut outer = Vec::with_capacity(64 + 20);
    outer.extend_from_slice(&o_pad);
    outer.extend_from_slice(&inner_hash);
    let expected = B64.encode(sha1_digest(&outer));
    constant_time_secret_matches(provided_sig_b64.trim(), &expected)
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

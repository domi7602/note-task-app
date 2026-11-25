//! Pure-Rust vault encryption using Argon2id key derivation, ChaCha20-Poly1305 AEAD,
//! and explicit memory zeroization.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Nonce,
};
use std::fmt;
use zeroize::{Zeroize, Zeroizing};

pub const ENC_PREFIX: &str = "enc:v1:";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const VERIFIER_MAGIC: &str = "vaultnotes:verifier:v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    InvalidPassphrase,
    InvalidSalt,
    KeyDerivationFailed(String),
    RandomFailed(String),
    InvalidCiphertext,
    EncryptionFailed,
    DecryptionFailed,
    Locked,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CryptoError::InvalidPassphrase => write!(f, "Invalid or empty passphrase"),
            CryptoError::InvalidSalt => write!(f, "Invalid KDF salt"),
            CryptoError::KeyDerivationFailed(msg) => write!(f, "Key derivation failed: {msg}"),
            CryptoError::RandomFailed(msg) => write!(f, "CSPRNG failure: {msg}"),
            CryptoError::InvalidCiphertext => write!(f, "Malformed encrypted payload"),
            CryptoError::EncryptionFailed => write!(f, "Encryption failed"),
            CryptoError::DecryptionFailed => write!(f, "Decryption or authentication failed"),
            CryptoError::Locked => write!(f, "Vault crypto key is locked"),
        }
    }
}

impl std::error::Error for CryptoError {}

#[derive(Clone)]
pub struct VaultCrypto {
    key: Option<Zeroizing<[u8; KEY_LEN]>>,
}

impl fmt::Debug for VaultCrypto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultCrypto")
            .field("locked", &self.is_locked())
            .finish()
    }
}

impl Drop for VaultCrypto {
    fn drop(&mut self) {
        self.lock();
    }
}

impl VaultCrypto {
    /// Generates a cryptographically secure 16-byte random salt.
    pub fn generate_salt() -> Result<Vec<u8>, CryptoError> {
        let mut salt = vec![0u8; SALT_LEN];
        getrandom::getrandom(&mut salt).map_err(|e| CryptoError::RandomFailed(e.to_string()))?;
        Ok(salt)
    }

    /// Generates a base64-encoded 16-byte random salt for persistent SQLite storage.
    pub fn generate_salt_b64() -> Result<String, CryptoError> {
        let salt = Self::generate_salt()?;
        Ok(B64.encode(salt))
    }

    /// Derives a 256-bit ChaCha20-Poly1305 key from `passphrase` and `salt` via Argon2id.
    pub fn derive_key(passphrase: &str, salt: &[u8]) -> Result<Self, CryptoError> {
        // OWASP baseline Argon2id parameters (19 MiB, 2 iterations, 1 lane).
        let params = Params::new(19_456, 2, 1, Some(KEY_LEN))
            .map_err(|e| CryptoError::KeyDerivationFailed(e.to_string()))?;
        Self::derive_key_with_params(passphrase, salt, params)
    }

    /// Derives a key using a base64-encoded salt.
    pub fn derive_key_b64(passphrase: &str, salt_b64: &str) -> Result<Self, CryptoError> {
        let salt = B64
            .decode(salt_b64.trim())
            .map_err(|_| CryptoError::InvalidSalt)?;
        Self::derive_key(passphrase, &salt)
    }

    fn derive_key_with_params(
        passphrase: &str,
        salt: &[u8],
        params: Params,
    ) -> Result<Self, CryptoError> {
        if passphrase.is_empty() {
            return Err(CryptoError::InvalidPassphrase);
        }
        if salt.len() < 8 {
            return Err(CryptoError::InvalidSalt);
        }
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        argon2
            .hash_password_into(passphrase.as_bytes(), salt, &mut *key)
            .map_err(|e| CryptoError::KeyDerivationFailed(e.to_string()))?;
        Ok(Self { key: Some(key) })
    }

    /// Creates an authenticated verifier token for later passphrase validation without storing the key.
    pub fn create_verifier(&self) -> Result<String, CryptoError> {
        self.encrypt_str(VERIFIER_MAGIC)
    }

    /// Checks whether `verifier_token` decrypts to the expected magic marker under this key.
    pub fn verify_verifier(&self, verifier_token: &str) -> bool {
        if !Self::is_encrypted(verifier_token) {
            return false;
        }
        match self.decrypt_str(verifier_token) {
            Ok(plain) => plain == VERIFIER_MAGIC,
            Err(_) => false,
        }
    }

    /// Derives a key from `passphrase` and `salt`, and validates it against `verifier_token`.
    pub fn verify_passphrase(
        passphrase: &str,
        salt: &[u8],
        verifier_token: &str,
    ) -> Result<Self, CryptoError> {
        let crypto = Self::derive_key(passphrase, salt)?;
        if crypto.verify_verifier(verifier_token) {
            Ok(crypto)
        } else {
            Err(CryptoError::InvalidPassphrase)
        }
    }

    /// Base64-salt convenience wrapper for `verify_passphrase`.
    pub fn verify_passphrase_b64(
        passphrase: &str,
        salt_b64: &str,
        verifier_token: &str,
    ) -> Result<Self, CryptoError> {
        let crypto = Self::derive_key_b64(passphrase, salt_b64)?;
        if crypto.verify_verifier(verifier_token) {
            Ok(crypto)
        } else {
            Err(CryptoError::InvalidPassphrase)
        }
    }

    /// Returns `true` if `value` has a structurally valid `enc:v1:` envelope.
    pub fn is_encrypted(value: &str) -> bool {
        let Some(rest) = value.strip_prefix(ENC_PREFIX) else {
            return false;
        };
        let Some((nonce_b64, ciphertext_b64)) = rest.split_once(':') else {
            return false;
        };
        if ciphertext_b64.contains(':') {
            return false;
        }
        let nonce_ok = B64
            .decode(nonce_b64)
            .map(|bytes| bytes.len() == NONCE_LEN)
            .unwrap_or(false);
        let ciphertext_ok = B64
            .decode(ciphertext_b64)
            .map(|bytes| bytes.len() >= 16)
            .unwrap_or(false);
        nonce_ok && ciphertext_ok
    }

    /// Returns `true` if the key has been cleared from memory via `lock()`.
    pub fn is_locked(&self) -> bool {
        self.key.is_none()
    }

    /// Explicitly zeroizes and clears the in-memory key.
    pub fn lock(&mut self) {
        if let Some(mut key) = self.key.take() {
            key.zeroize();
        }
    }

    /// Encrypts `plain` as `enc:v1:<base64-nonce>:<base64-ciphertext>`.
    pub fn encrypt_str(&self, plain: &str) -> Result<String, CryptoError> {
        let key = self.key.as_ref().ok_or(CryptoError::Locked)?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        getrandom::getrandom(&mut nonce_bytes)
            .map_err(|e| CryptoError::RandomFailed(e.to_string()))?;

        let cipher =
            ChaCha20Poly1305::new_from_slice(&**key).map_err(|_| CryptoError::EncryptionFailed)?;
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plain.as_bytes())
            .map_err(|_| CryptoError::EncryptionFailed)?;

        Ok(format!(
            "{ENC_PREFIX}{}:{}",
            B64.encode(nonce_bytes),
            B64.encode(ciphertext)
        ))
    }

    /// Decrypts an `enc:v1:<base64-nonce>:<base64-ciphertext>` string.
    /// Plaintext strings without the `enc:v1:` prefix pass through unchanged for backward compatibility.
    pub fn decrypt_str(&self, value: &str) -> Result<String, CryptoError> {
        if self.key.is_none() {
            return Err(CryptoError::Locked);
        }
        let Some(rest) = value.strip_prefix(ENC_PREFIX) else {
            return Ok(value.to_string());
        };
        let key = self.key.as_ref().ok_or(CryptoError::Locked)?;
        let Some((nonce_b64, ct_b64)) = rest.split_once(':') else {
            return Err(CryptoError::InvalidCiphertext);
        };
        if ct_b64.contains(':') {
            return Err(CryptoError::InvalidCiphertext);
        }

        let nonce_bytes = B64
            .decode(nonce_b64)
            .map_err(|_| CryptoError::InvalidCiphertext)?;
        if nonce_bytes.len() != NONCE_LEN {
            return Err(CryptoError::InvalidCiphertext);
        }
        let ciphertext = B64
            .decode(ct_b64)
            .map_err(|_| CryptoError::InvalidCiphertext)?;

        let cipher =
            ChaCha20Poly1305::new_from_slice(&**key).map_err(|_| CryptoError::DecryptionFailed)?;
        let nonce = Nonce::from_slice(&nonce_bytes);
        let plaintext_bytes = Zeroizing::new(
            cipher
                .decrypt(nonce, ciphertext.as_ref())
                .map_err(|_| CryptoError::DecryptionFailed)?,
        );
        let plaintext = String::from_utf8(plaintext_bytes.to_vec())
            .map_err(|_| CryptoError::DecryptionFailed)?;
        Ok(plaintext)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fast_params() -> Params {
        Params::new(256, 1, 1, Some(KEY_LEN)).unwrap()
    }

    #[test]
    fn test_encrypt_decrypt_roundtrip_and_nonce_uniqueness() {
        let salt = VaultCrypto::generate_salt().unwrap();
        assert_eq!(salt.len(), 16);
        let crypto = VaultCrypto::derive_key_with_params("hunter2!", &salt, fast_params()).unwrap();

        let msg = "Secret [[WikiLink]] 📝 äöüß";
        let ct1 = crypto.encrypt_str(msg).unwrap();
        let ct2 = crypto.encrypt_str(msg).unwrap();
        assert!(VaultCrypto::is_encrypted(&ct1));
        assert!(VaultCrypto::is_encrypted(&ct2));
        assert_ne!(
            ct1, ct2,
            "Fresh random nonces must yield distinct ciphertexts"
        );

        assert_eq!(crypto.decrypt_str(&ct1).unwrap(), msg);
        assert_eq!(crypto.decrypt_str(&ct2).unwrap(), msg);

        // Empty string round-trip
        let ct_empty = crypto.encrypt_str("").unwrap();
        assert!(VaultCrypto::is_encrypted(&ct_empty));
        assert_eq!(crypto.decrypt_str(&ct_empty).unwrap(), "");
    }

    #[test]
    fn test_transparent_plaintext_compatibility() {
        let salt = VaultCrypto::generate_salt().unwrap();
        let crypto = VaultCrypto::derive_key_with_params("pass", &salt, fast_params()).unwrap();

        assert!(!VaultCrypto::is_encrypted("Plain note text"));
        assert_eq!(
            crypto.decrypt_str("Plain note text").unwrap(),
            "Plain note text"
        );
    }

    #[test]
    fn test_verifier_and_real_argon2id_kdf() {
        let salt_b64 = VaultCrypto::generate_salt_b64().unwrap();
        let crypto = VaultCrypto::derive_key(
            "correct horse battery staple",
            &B64.decode(&salt_b64).unwrap(),
        )
        .unwrap();
        let verifier = crypto.create_verifier().unwrap();

        assert!(crypto.verify_verifier(&verifier));
        let verified = VaultCrypto::verify_passphrase_b64(
            "correct horse battery staple",
            &salt_b64,
            &verifier,
        )
        .unwrap();
        assert!(!verified.is_locked());

        let wrong = VaultCrypto::verify_passphrase_b64("wrong password", &salt_b64, &verifier);
        assert_eq!(wrong.unwrap_err(), CryptoError::InvalidPassphrase);
    }

    #[test]
    fn test_tampered_ciphertext_and_lock() {
        let salt = VaultCrypto::generate_salt().unwrap();
        let mut crypto =
            VaultCrypto::derive_key_with_params("secret", &salt, fast_params()).unwrap();
        let ct = crypto.encrypt_str("hello vault").unwrap();

        // Corrupt the ciphertext portion
        let mut bad = ct.clone();
        let last = bad.pop().unwrap();
        bad.push(if last == 'A' { 'B' } else { 'A' });
        assert!(crypto.decrypt_str(&bad).is_err());

        // Malformed envelopes
        assert_eq!(
            crypto.decrypt_str("enc:v1:onlyone").unwrap_err(),
            CryptoError::InvalidCiphertext
        );
        assert_eq!(
            crypto.decrypt_str("enc:v1:short:abc").unwrap_err(),
            CryptoError::InvalidCiphertext
        );

        // Lock clears key and rejects operations
        crypto.lock();
        assert!(crypto.is_locked());
        assert_eq!(crypto.encrypt_str("x").unwrap_err(), CryptoError::Locked);
        assert_eq!(crypto.decrypt_str(&ct).unwrap_err(), CryptoError::Locked);
    }

    #[test]
    fn test_debug_redacts_key_and_rejects_empty_passphrase() {
        let salt = VaultCrypto::generate_salt().unwrap();
        assert_eq!(
            VaultCrypto::derive_key("", &salt).unwrap_err(),
            CryptoError::InvalidPassphrase
        );
        assert_eq!(
            VaultCrypto::derive_key("ok", b"short").unwrap_err(),
            CryptoError::InvalidSalt
        );
        let crypto = VaultCrypto::derive_key_with_params("ok", &salt, fast_params()).unwrap();
        let dbg = format!("{crypto:?}");
        assert!(dbg.contains("locked: false"));
        assert!(!dbg.contains("[0"));
    }
}

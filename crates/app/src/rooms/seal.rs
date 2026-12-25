use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::Rng;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

const KEY_CHECK_PLAINTEXT: &[u8] = b"openedu-room";

#[derive(Zeroize, ZeroizeOnDrop)]
pub struct RoomKey([u8; 32]);

impl std::fmt::Debug for RoomKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RoomKey([REDACTED])")
    }
}

impl RoomKey {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn key_check(&self) -> [u8; 28] {
        let cipher = Aes256Gcm::new_from_slice(&self.0).expect("32-byte key");
        let nonce = [0u8; 12];
        let ct = cipher
            .encrypt(&Nonce::from(nonce), KEY_CHECK_PLAINTEXT)
            .expect("key_check encrypt");
        let mut out = [0u8; 28];
        out.copy_from_slice(&ct);
        out
    }

    pub fn verify_key_check(&self, expected: &[u8]) -> bool {
        if expected.len() != 28 {
            return false;
        }
        let cipher = Aes256Gcm::new_from_slice(&self.0).expect("32-byte key");
        let nonce = [0u8; 12];
        cipher
            .decrypt(&Nonce::from(nonce), expected)
            .map(|pt| pt == KEY_CHECK_PLAINTEXT)
            .unwrap_or(false)
    }

    pub fn seal_json<T: Serialize>(
        &self,
        aad: &[u8],
        value: &T,
    ) -> Result<([u8; 12], Vec<u8>), String> {
        let mut plaintext = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        let mut nonce = [0u8; 12];
        rand::rng().fill_bytes(&mut nonce);
        let cipher = Aes256Gcm::new_from_slice(&self.0).expect("32-byte key");
        let ct = cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &plaintext,
                    aad,
                },
            )
            .map_err(|_| "seal failed".to_string());
        plaintext.zeroize();
        Ok((nonce, ct?))
    }

    pub fn open_json<T: DeserializeOwned>(
        &self,
        aad: &[u8],
        nonce: &[u8],
        ct: &[u8],
    ) -> Result<T, String> {
        let nonce_arr: [u8; 12] = nonce
            .try_into()
            .map_err(|_| "invalid nonce length".to_string())?;
        let cipher = Aes256Gcm::new_from_slice(&self.0).expect("32-byte key");
        let mut pt = cipher
            .decrypt(&Nonce::from(nonce_arr), Payload { msg: ct, aad })
            .map_err(|_| "decryption failed (wrong key or tampered aad)".to_string())?;
        let parsed = serde_json::from_slice::<T>(&pt).map_err(|e| e.to_string());
        pt.zeroize();
        parsed
    }
}

pub fn generate_participant_token() -> (String, [u8; 32]) {
    let mut raw = [0u8; 24];
    rand::rng().fill_bytes(&mut raw);
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let hash = hash_token(&token);
    (token, hash)
}

pub fn hash_token(token: &str) -> [u8; 32] {
    let digest = Sha256::digest(token.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

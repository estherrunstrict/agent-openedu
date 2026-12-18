use std::fmt;
use std::fmt::Write;

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::KeyInit;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::token::UnixSeconds;

const KEY_ID_DOMAIN: &[u8] = b"agent-openedu:vk-id:v1\0";
const LOCAL_ATTEST_DOMAIN: &[u8] = b"agent-openedu:local-attestation:v1\0";
const ATTESTATION_VERSION: u8 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyId([u8; 8]);

impl KeyId {
    pub fn from_verifying_key(vk: &VerifyingKey) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(KEY_ID_DOMAIN);
        hasher.update(vk.as_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&digest[..8]);
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 8] {
        &self.0
    }

    pub fn to_hex(self) -> String {
        encode_hex(&self.0)
    }

    pub fn parse_hex(s: &str) -> Option<Self> {
        decode_hex(s).map(Self)
    }
}

impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for KeyId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for KeyId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse_hex(&s).ok_or_else(|| serde::de::Error::custom("invalid key_id"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    InvalidKeyFile,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyError::InvalidKeyFile => f.write_str("invalid_key_file"),
        }
    }
}

impl std::error::Error for KeyError {}

#[derive(ZeroizeOnDrop)]
pub struct EnclaveKeys {
    #[zeroize(skip)]
    key_id: KeyId,
    signing: SigningKey,
    cipher: Aes256Gcm,
}

impl fmt::Debug for EnclaveKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnclaveKeys")
            .field("key_id", &self.key_id)
            .finish()
    }
}

impl EnclaveKeys {
    pub fn ephemeral() -> Self {
        let mut signing = Zeroizing::new([0u8; 32]);
        let mut sealing = Zeroizing::new([0u8; 32]);
        rand::fill(&mut *signing);
        rand::fill(&mut *sealing);
        Self::from_seeds(signing, sealing)
    }

    pub fn from_seeds(signing: Zeroizing<[u8; 32]>, sealing: Zeroizing<[u8; 32]>) -> Self {
        let signing_key = SigningKey::from_bytes(&signing);
        let key_id = KeyId::from_verifying_key(&signing_key.verifying_key());
        let cipher = Aes256Gcm::new((&*sealing).into());
        Self {
            key_id,
            signing: signing_key,
            cipher,
        }
    }

    // Accepts an already-read slice so crates/enclave never opens files.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, KeyError> {
        #[derive(Deserialize, Zeroize)]
        #[serde(deny_unknown_fields)]
        struct RawKeyFile {
            signing_key: String,
            sealing_key: String,
        }
        let mut raw: RawKeyFile =
            serde_json::from_slice(bytes).map_err(|_| KeyError::InvalidKeyFile)?;
        let signing = decode_hex::<32>(&raw.signing_key).map(Zeroizing::new);
        let sealing = decode_hex::<32>(&raw.sealing_key).map(Zeroizing::new);
        raw.zeroize();
        match (signing, sealing) {
            (Some(signing), Some(sealing)) => Ok(Self::from_seeds(signing, sealing)),
            _ => Err(KeyError::InvalidKeyFile),
        }
    }

    pub fn key_id(&self) -> KeyId {
        self.key_id
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing.verifying_key()
    }

    pub fn pinned(&self) -> PinnedKey {
        PinnedKey {
            key_id: self.key_id,
            verifying_key: self.signing.verifying_key(),
        }
    }

    pub fn attest_local(&self, nonce: &AttestationNonce, now: UnixSeconds) -> AttestationDocument {
        let vk = self.signing.verifying_key();
        let preimage = local_attestation_preimage(
            ATTESTATION_VERSION,
            self.key_id,
            vk.as_bytes(),
            nonce.as_bytes(),
            now,
        );
        let sig = self.sign(&preimage);
        AttestationDocument::Local {
            version: ATTESTATION_VERSION,
            key_id: self.key_id,
            verifying_key: URL_SAFE_NO_PAD.encode(vk.as_bytes()),
            nonce: nonce.to_hex(),
            issued_at: now,
            signature: URL_SAFE_NO_PAD.encode(sig),
        }
    }

    pub(crate) fn sign(&self, msg: &[u8]) -> [u8; 64] {
        self.signing.sign(msg).to_bytes()
    }

    pub(crate) fn cipher(&self) -> &Aes256Gcm {
        &self.cipher
    }
}

pub struct KeyRing {
    active: EnclaveKeys,
    previous: Vec<EnclaveKeys>,
}

impl fmt::Debug for KeyRing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyRing")
            .field("active", &self.active.key_id())
            .field("previous_count", &self.previous.len())
            .finish()
    }
}

impl KeyRing {
    pub fn single(active: EnclaveKeys) -> Self {
        Self {
            active,
            previous: Vec::new(),
        }
    }

    pub fn with_previous(active: EnclaveKeys, previous: Vec<EnclaveKeys>) -> Self {
        Self { active, previous }
    }

    pub fn active(&self) -> &EnclaveKeys {
        &self.active
    }

    pub fn get(&self, id: KeyId) -> Option<&EnclaveKeys> {
        if self.active.key_id() == id {
            return Some(&self.active);
        }
        self.previous.iter().find(|k| k.key_id() == id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AttestationNonce([u8; 32]);

impl fmt::Debug for AttestationNonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AttestationNonce(..)")
    }
}

impl AttestationNonce {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::fill(&mut bytes);
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_hex(self) -> String {
        encode_hex(&self.0)
    }

    pub fn parse_hex(s: &str) -> Option<Self> {
        decode_hex(s).map(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttestationDocument {
    Local {
        version: u8,
        key_id: KeyId,
        verifying_key: String,
        nonce: String,
        issued_at: UnixSeconds,
        signature: String,
    },
    Nitro {
        cose_document: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedPcrs {
    pub pcr0: [u8; 48],
    pub pcr1: [u8; 48],
    pub pcr2: [u8; 48],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttestationPolicy {
    Local,
    Nitro(Option<PinnedPcrs>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedKey {
    key_id: KeyId,
    verifying_key: VerifyingKey,
}

impl PinnedKey {
    pub fn from_verifying_key(verifying_key: VerifyingKey) -> Self {
        Self {
            key_id: KeyId::from_verifying_key(&verifying_key),
            verifying_key,
        }
    }

    pub fn from_base64url(encoded: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
        let arr: [u8; 32] = bytes.try_into().ok()?;
        let vk = VerifyingKey::from_bytes(&arr).ok()?;
        Some(Self::from_verifying_key(vk))
    }

    pub fn key_id(&self) -> KeyId {
        self.key_id
    }

    pub fn verifying_key(&self) -> &VerifyingKey {
        &self.verifying_key
    }

    pub fn to_base64url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.verifying_key.as_bytes())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttestationError {
    PolicyMismatch,
    NonceMismatch,
    KeyIdMismatch,
    InvalidEncoding,
    InvalidSignature,
    NitroUnsupported,
}

impl fmt::Display for AttestationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            AttestationError::PolicyMismatch => "attestation_policy_mismatch",
            AttestationError::NonceMismatch => "attestation_nonce_mismatch",
            AttestationError::KeyIdMismatch => "attestation_key_id_mismatch",
            AttestationError::InvalidEncoding => "attestation_invalid_encoding",
            AttestationError::InvalidSignature => "attestation_invalid_signature",
            AttestationError::NitroUnsupported => "nitro_attestation_not_enabled",
        })
    }
}

impl std::error::Error for AttestationError {}

pub fn verify_attestation(
    doc: &AttestationDocument,
    policy: &AttestationPolicy,
    expected_nonce: &AttestationNonce,
) -> Result<PinnedKey, AttestationError> {
    match (policy, doc) {
        (
            AttestationPolicy::Local,
            AttestationDocument::Local {
                version,
                key_id,
                verifying_key,
                nonce,
                issued_at,
                signature,
            },
        ) => {
            if *version != ATTESTATION_VERSION {
                return Err(AttestationError::InvalidEncoding);
            }
            let echoed =
                AttestationNonce::parse_hex(nonce).ok_or(AttestationError::NonceMismatch)?;
            if echoed != *expected_nonce {
                return Err(AttestationError::NonceMismatch);
            }
            let vk_bytes: [u8; 32] = URL_SAFE_NO_PAD
                .decode(verifying_key)
                .map_err(|_| AttestationError::InvalidEncoding)?
                .try_into()
                .map_err(|_| AttestationError::InvalidEncoding)?;
            let vk = VerifyingKey::from_bytes(&vk_bytes)
                .map_err(|_| AttestationError::InvalidEncoding)?;
            let derived_id = KeyId::from_verifying_key(&vk);
            if derived_id != *key_id {
                return Err(AttestationError::KeyIdMismatch);
            }
            let sig_bytes: [u8; 64] = URL_SAFE_NO_PAD
                .decode(signature)
                .map_err(|_| AttestationError::InvalidEncoding)?
                .try_into()
                .map_err(|_| AttestationError::InvalidEncoding)?;
            let sig = Signature::from_bytes(&sig_bytes);
            let preimage = local_attestation_preimage(
                *version,
                *key_id,
                vk.as_bytes(),
                echoed.as_bytes(),
                *issued_at,
            );
            vk.verify_strict(&preimage, &sig)
                .map_err(|_| AttestationError::InvalidSignature)?;
            Ok(PinnedKey {
                key_id: derived_id,
                verifying_key: vk,
            })
        }
        (AttestationPolicy::Nitro(_), AttestationDocument::Local { .. })
        | (AttestationPolicy::Local, AttestationDocument::Nitro { .. }) => {
            Err(AttestationError::PolicyMismatch)
        }
        (AttestationPolicy::Nitro(_), AttestationDocument::Nitro { .. }) => {
            Err(AttestationError::NitroUnsupported)
        }
    }
}

fn local_attestation_preimage(
    version: u8,
    key_id: KeyId,
    vk_bytes: &[u8; 32],
    nonce: &[u8; 32],
    issued_at: UnixSeconds,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(LOCAL_ATTEST_DOMAIN.len() + 1 + 8 + 32 + 32 + 8);
    buf.extend_from_slice(LOCAL_ATTEST_DOMAIN);
    buf.push(version);
    buf.extend_from_slice(key_id.as_bytes());
    buf.extend_from_slice(vk_bytes);
    buf.extend_from_slice(nonce);
    buf.extend_from_slice(&issued_at.0.to_be_bytes());
    buf
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

pub(crate) fn decode_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; N];
    let (pairs, _) = s.as_bytes().as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        let text = std::str::from_utf8(pair).ok()?;
        *slot = u8::from_str_radix(text, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enclave_keys_implement_zeroize_on_drop() {
        fn assert_zeroize_on_drop<T: zeroize::ZeroizeOnDrop>() {}
        assert_zeroize_on_drop::<Aes256Gcm>();
        assert_zeroize_on_drop::<SigningKey>();
        assert_zeroize_on_drop::<EnclaveKeys>();
    }
}

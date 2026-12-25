use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyId([u8; 8]);

impl KeyId {
    pub fn from_verifying_key(vk: &VerifyingKey) -> Self {
        let hash = Sha256::digest(vk.to_bytes());
        let mut id = [0u8; 8];
        id.copy_from_slice(&hash[..8]);
        Self(id)
    }

    pub fn to_hex(self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnclaveError {
    BadSignature,
    BadEncoding,
    BadAttestation,
    Expired,
    Mismatch(&'static str),
    CapacityExceeded,
    NotFound,
}

impl std::fmt::Display for EnclaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for EnclaveError {}

#[derive(ZeroizeOnDrop)]
pub struct EnclaveKeys {
    #[zeroize(skip)]
    key_id: KeyId,
    signing: SigningKey,
    aes_key: [u8; 32],
}

impl EnclaveKeys {
    pub fn generate_ephemeral() -> Self {
        let mut sk_bytes = [0u8; 32];
        let mut aes_key = [0u8; 32];
        rand::rng().fill_bytes(&mut sk_bytes);
        rand::rng().fill_bytes(&mut aes_key);
        let signing = SigningKey::from_bytes(&sk_bytes);
        sk_bytes.zeroize();
        let key_id = KeyId::from_verifying_key(&signing.verifying_key());
        Self {
            key_id,
            signing,
            aes_key,
        }
    }

    pub fn key_id(&self) -> KeyId {
        self.key_id
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing.verifying_key()
    }

    pub fn aes_key(&self) -> &[u8; 32] {
        &self.aes_key
    }

    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        self.signing.sign(msg).to_bytes()
    }

    pub fn attest_local(&self, nonce: &str) -> AttestationDocument {
        let vk_b64 = URL_SAFE_NO_PAD.encode(self.verifying_key().to_bytes());
        let payload = format!("local:{nonce}:{vk_b64}");
        let sig = self.sign(payload.as_bytes());
        AttestationDocument::Local {
            key_id: self.key_id,
            verifying_key_b64: vk_b64,
            nonce: nonce.to_string(),
            signature_b64: URL_SAFE_NO_PAD.encode(sig),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AttestationDocument {
    Local {
        key_id: KeyId,
        verifying_key_b64: String,
        nonce: String,
        signature_b64: String,
    },
    Nitro {
        key_id: KeyId,
        verifying_key_b64: String,
        nonce: String,
        cose_doc_b64: String,
    },
}

pub fn verify_attestation(
    doc: &AttestationDocument,
    allow_local: bool,
    expected_nonce: &str,
) -> Result<VerifyingKey, EnclaveError> {
    match doc {
        AttestationDocument::Local {
            verifying_key_b64,
            nonce,
            signature_b64,
            ..
        } => {
            if !allow_local {
                return Err(EnclaveError::BadAttestation);
            }
            if nonce != expected_nonce {
                return Err(EnclaveError::Mismatch("nonce"));
            }
            let vk_bytes = URL_SAFE_NO_PAD
                .decode(verifying_key_b64)
                .map_err(|_| EnclaveError::BadEncoding)?;
            let vk_arr: [u8; 32] = vk_bytes.try_into().map_err(|_| EnclaveError::BadEncoding)?;
            let vk = VerifyingKey::from_bytes(&vk_arr).map_err(|_| EnclaveError::BadAttestation)?;
            let sig_bytes = URL_SAFE_NO_PAD
                .decode(signature_b64)
                .map_err(|_| EnclaveError::BadEncoding)?;
            let sig_arr: [u8; 64] = sig_bytes
                .try_into()
                .map_err(|_| EnclaveError::BadEncoding)?;
            let sig = Signature::from_bytes(&sig_arr);
            let payload = format!("local:{nonce}:{verifying_key_b64}");
            vk.verify(payload.as_bytes(), &sig)
                .map_err(|_| EnclaveError::BadSignature)?;
            Ok(vk)
        }
        AttestationDocument::Nitro { .. } => Err(EnclaveError::BadAttestation),
    }
}

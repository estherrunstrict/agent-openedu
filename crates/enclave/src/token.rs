use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use engine::{CheckKind, MatchReport, VerificationLevel};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::keys::{EnclaveError, EnclaveKeys};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyTokenPayload {
    pub k: String,
    pub room_id: String,
    pub side: String,
    pub level: VerificationLevel,
    pub passed_checks: BTreeSet<CheckKind>,
    pub flagged_checks: BTreeSet<CheckKind>,
    pub exp_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyToken {
    pub payload_b64: String,
    pub signature_b64: String,
}

impl PartyToken {
    pub fn mint(
        keys: &EnclaveKeys,
        room_id: String,
        side: String,
        level: VerificationLevel,
        passed_checks: BTreeSet<CheckKind>,
        flagged_checks: BTreeSet<CheckKind>,
        exp_unix: i64,
    ) -> Result<Self, EnclaveError> {
        let payload = PartyTokenPayload {
            k: "v1:party".to_string(),
            room_id,
            side,
            level,
            passed_checks,
            flagged_checks,
            exp_unix,
        };
        let bytes = serde_json::to_vec(&payload).map_err(|_| EnclaveError::BadEncoding)?;
        let payload_b64 = URL_SAFE_NO_PAD.encode(&bytes);
        let sig = keys.sign(payload_b64.as_bytes());
        Ok(Self {
            payload_b64,
            signature_b64: URL_SAFE_NO_PAD.encode(sig),
        })
    }
}

/// Verifies Ed25519 signature strictly over raw base64 payload bytes BEFORE parsing JSON.
pub fn verify_party_token(
    vk: &VerifyingKey,
    token: &PartyToken,
    now_unix: i64,
) -> Result<PartyTokenPayload, EnclaveError> {
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(&token.signature_b64)
        .map_err(|_| EnclaveError::BadEncoding)?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| EnclaveError::BadEncoding)?;
    let sig = Signature::from_bytes(&sig_arr);
    vk.verify(token.payload_b64.as_bytes(), &sig)
        .map_err(|_| EnclaveError::BadSignature)?;

    let raw = URL_SAFE_NO_PAD
        .decode(&token.payload_b64)
        .map_err(|_| EnclaveError::BadEncoding)?;
    let payload: PartyTokenPayload =
        serde_json::from_slice(&raw).map_err(|_| EnclaveError::BadEncoding)?;
    if payload.k != "v1:party" {
        return Err(EnclaveError::Mismatch("token_kind"));
    }
    if payload.exp_unix < now_unix {
        return Err(EnclaveError::Expired);
    }
    Ok(payload)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchTokenPayload {
    pub k: String,
    pub room_id: String,
    pub report: MatchReport,
    pub exp_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchToken {
    pub payload_b64: String,
    pub signature_b64: String,
}

impl MatchToken {
    pub fn mint(
        keys: &EnclaveKeys,
        room_id: String,
        report: MatchReport,
        exp_unix: i64,
    ) -> Result<Self, EnclaveError> {
        let payload = MatchTokenPayload {
            k: "v1:match".to_string(),
            room_id,
            report,
            exp_unix,
        };
        let bytes = serde_json::to_vec(&payload).map_err(|_| EnclaveError::BadEncoding)?;
        let payload_b64 = URL_SAFE_NO_PAD.encode(&bytes);
        let sig = keys.sign(payload_b64.as_bytes());
        Ok(Self {
            payload_b64,
            signature_b64: URL_SAFE_NO_PAD.encode(sig),
        })
    }
}

pub fn verify_match_token(
    vk: &VerifyingKey,
    token: &MatchToken,
    now_unix: i64,
) -> Result<MatchTokenPayload, EnclaveError> {
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(&token.signature_b64)
        .map_err(|_| EnclaveError::BadEncoding)?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| EnclaveError::BadEncoding)?;
    let sig = Signature::from_bytes(&sig_arr);
    vk.verify(token.payload_b64.as_bytes(), &sig)
        .map_err(|_| EnclaveError::BadSignature)?;

    let raw = URL_SAFE_NO_PAD
        .decode(&token.payload_b64)
        .map_err(|_| EnclaveError::BadEncoding)?;
    let payload: MatchTokenPayload =
        serde_json::from_slice(&raw).map_err(|_| EnclaveError::BadEncoding)?;
    if payload.k != "v1:match" {
        return Err(EnclaveError::Mismatch("token_kind"));
    }
    if payload.exp_unix < now_unix {
        return Err(EnclaveError::Expired);
    }
    Ok(payload)
}

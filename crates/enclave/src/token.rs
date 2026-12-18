use std::collections::BTreeSet;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, Payload};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::Signature;
use engine::{
    CheckKind, CheckStatus, CredentialChecks, FeeBand, MatchReport, SeekerConstraints,
    TutorConstraints, coarse_fee,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::keys::{EnclaveKeys, KeyId, KeyRing, PinnedKey, decode_hex, encode_hex};
use crate::provider::verify_record::{PartyConstraints, validate_contact_channel};
use crate::secret::Secret;

pub const TOKEN_VERSION: u8 = 1;
const PARTY_KIND: &str = "v1:party";
const MATCH_KIND: &str = "v1:match";
const PARTY_AAD_DOMAIN: &[u8] = b"agent-openedu:party-body:v1\0";
const PARTY_SIG_DOMAIN: &[u8] = b"agent-openedu:party-token:v1\0";
const MATCH_SIG_DOMAIN: &[u8] = b"agent-openedu:match-token:v1\0";
const NONCE_BYTES: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UnixSeconds(pub i64);

impl UnixSeconds {
    pub fn now() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        Self(secs)
    }

    pub fn checked_add_secs(self, secs: i64) -> Option<Self> {
        self.0.checked_add(secs).map(Self)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomId([u8; 16]);

impl RoomId {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 16];
        rand::fill(&mut bytes);
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Self(bytes)
    }

    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    pub fn parse(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() != 36 || b[8] != b'-' || b[13] != b'-' || b[18] != b'-' || b[23] != b'-' {
            return None;
        }
        let mut compact = String::with_capacity(32);
        compact.push_str(&s[0..8]);
        compact.push_str(&s[9..13]);
        compact.push_str(&s[14..18]);
        compact.push_str(&s[19..23]);
        compact.push_str(&s[24..36]);
        decode_hex::<16>(&compact).map(Self)
    }

    pub fn to_hyphenated(self) -> String {
        let hex = encode_hex(&self.0);
        format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        )
    }
}

impl fmt::Display for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hyphenated())
    }
}

impl fmt::Debug for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hyphenated())
    }
}

impl Serialize for RoomId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hyphenated())
    }
}

impl<'de> Deserialize<'de> for RoomId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).ok_or_else(|| serde::de::Error::custom("invalid room_id"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Seeker,
    Tutor,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Seeker => "seeker",
            Side::Tutor => "tutor",
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VerificationLevel {
    SelfDeclared,
    Verified { checks: BTreeSet<CheckKind> },
}

impl VerificationLevel {
    pub fn self_declared() -> Self {
        Self::SelfDeclared
    }

    pub fn all_checks() -> Self {
        Self::Verified {
            checks: CheckKind::ALL.into_iter().collect(),
        }
    }

    pub fn with_checks(checks: impl IntoIterator<Item = CheckKind>) -> Self {
        Self::Verified {
            checks: checks.into_iter().collect(),
        }
    }

    pub fn checks(&self) -> BTreeSet<CheckKind> {
        match self {
            VerificationLevel::SelfDeclared => BTreeSet::new(),
            VerificationLevel::Verified { checks } => checks.clone(),
        }
    }

    pub fn canonical_checks(&self) -> Vec<CheckKind> {
        let requested = self.checks();
        CheckKind::ALL
            .into_iter()
            .filter(|k| requested.contains(k))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisclosureChoice {
    Hold,
    Disclose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoarseError {
    MissingRequiredCheck(CheckKind),
}

impl fmt::Display for CoarseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoarseError::MissingRequiredCheck(_) => f.write_str("missing_check"),
        }
    }
}

impl std::error::Error for CoarseError {}

// Holds constraints whose fee is snapped onto the 20,000-won grid and whose checks match the room level.
pub struct CoarsePartyInput(PartyConstraints);

impl fmt::Debug for CoarsePartyInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CoarsePartyInput(..)")
    }
}

impl CoarsePartyInput {
    pub fn from_verified(
        constraints: PartyConstraints,
        requested_checks: &BTreeSet<CheckKind>,
    ) -> Result<Self, CoarseError> {
        let resolve = |kind: CheckKind, actual: CheckStatus| -> Result<CheckStatus, CoarseError> {
            if requested_checks.contains(&kind) {
                match actual {
                    CheckStatus::Clear | CheckStatus::Found => Ok(actual),
                    CheckStatus::NotChecked => Err(CoarseError::MissingRequiredCheck(kind)),
                }
            } else {
                Ok(CheckStatus::NotChecked)
            }
        };

        let raw_checks = constraints.credential_checks();
        let masked_checks = CredentialChecks {
            identity: resolve(CheckKind::Identity, raw_checks.identity)?,
            business_registration: resolve(
                CheckKind::BusinessRegistration,
                raw_checks.business_registration,
            )?,
            personal_tutor_registration: resolve(
                CheckKind::PersonalTutorRegistration,
                raw_checks.personal_tutor_registration,
            )?,
        };

        let coarsened = match constraints {
            PartyConstraints::Seeker(s) => PartyConstraints::Seeker(SeekerConstraints {
                max_budget_won: coarse_fee(s.max_budget_won).min_won,
                learner_profile: s.learner_profile,
                goal_track: s.goal_track,
                slot_mask: s.slot_mask,
                modality: s.modality,
                district_band: s.district_band,
                age_band: s.age_band,
                credential_checks: masked_checks,
            }),
            PartyConstraints::Tutor(t) => PartyConstraints::Tutor(TutorConstraints {
                min_floor_won: coarse_fee(t.min_floor_won).min_won,
                tutor_archetype: t.tutor_archetype,
                supported_tracks: t.supported_tracks,
                supported_age_bands: t.supported_age_bands,
                slot_mask: t.slot_mask,
                modality: t.modality,
                district_band: t.district_band,
                open_edu_affiliated: t.open_edu_affiliated,
                credential_checks: masked_checks,
            }),
        };

        Ok(Self(coarsened))
    }

    pub fn constraints(&self) -> &PartyConstraints {
        &self.0
    }

    pub fn side(&self) -> Side {
        self.0.side()
    }

    pub fn own_fee_band(&self) -> FeeBand {
        match &self.0 {
            PartyConstraints::Seeker(s) => coarse_fee(s.max_budget_won),
            PartyConstraints::Tutor(t) => coarse_fee(t.min_floor_won),
        }
    }

    pub fn failed_checks(&self) -> Vec<CheckKind> {
        self.0.credential_checks().failed()
    }

    pub fn checked(&self) -> Vec<CheckKind> {
        self.0.credential_checks().checked()
    }

    pub(crate) fn into_constraints(self) -> PartyConstraints {
        self.0
    }

    pub(crate) fn from_sealed(
        constraints: PartyConstraints,
        expected_side: Side,
        expected_checks: &BTreeSet<CheckKind>,
    ) -> Result<Self, TokenError> {
        if constraints.side() != expected_side {
            return Err(TokenError::Malformed);
        }
        let actual: BTreeSet<CheckKind> = constraints
            .credential_checks()
            .checked()
            .into_iter()
            .collect();
        if actual != *expected_checks {
            return Err(TokenError::CheckMismatch);
        }
        match &constraints {
            PartyConstraints::Seeker(s) => {
                if s.max_budget_won != coarse_fee(s.max_budget_won).min_won {
                    return Err(TokenError::Malformed);
                }
            }
            PartyConstraints::Tutor(t) => {
                if t.min_floor_won != coarse_fee(t.min_floor_won).min_won {
                    return Err(TokenError::Malformed);
                }
            }
        }
        Ok(Self(constraints))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartyHeader {
    pub version: u8,
    pub room_id: RoomId,
    pub side: Side,
    pub level: VerificationLevel,
    pub issued_at: UnixSeconds,
    pub expires_at: UnixSeconds,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartyBodyWire {
    constraints: PartyConstraints,
    contact_channel: String,
    disclosure: DisclosureChoice,
}

#[derive(Serialize)]
struct PartyBodyRef<'a> {
    constraints: &'a PartyConstraints,
    contact_channel: &'a str,
    disclosure: DisclosureChoice,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartyEnvelopeWire {
    k: String,
    kid: KeyId,
    h: String,
    n: String,
    c: String,
    s: String,
}

pub struct OpenedPartyToken {
    pub key_id: KeyId,
    pub header: PartyHeader,
    pub input: CoarsePartyInput,
    pub contact_channel: Secret<String>,
    pub disclosure: DisclosureChoice,
}

impl fmt::Debug for OpenedPartyToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OpenedPartyToken(..)")
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PartyToken(String);

impl fmt::Debug for PartyToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PartyToken(..)")
    }
}

impl PartyToken {
    pub fn from_wire(raw: String) -> Self {
        Self(raw)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn seal(
        keys: &EnclaveKeys,
        header: &PartyHeader,
        input: &CoarsePartyInput,
        contact_channel: &Secret<String>,
        disclosure: DisclosureChoice,
    ) -> Result<Self, TokenError> {
        if header.version != TOKEN_VERSION
            || header.side != input.side()
            || header.issued_at >= header.expires_at
        {
            return Err(TokenError::Malformed);
        }
        validate_contact_channel(contact_channel.expose()).map_err(|_| TokenError::Malformed)?;
        let actual_checks: BTreeSet<CheckKind> = input.checked().into_iter().collect();
        if actual_checks != header.level.checks() {
            return Err(TokenError::CheckMismatch);
        }

        let h_bytes = serde_json::to_vec(header).map_err(|_| TokenError::Malformed)?;
        let body = PartyBodyRef {
            constraints: input.constraints(),
            contact_channel: contact_channel.expose().as_str(),
            disclosure,
        };
        let plaintext =
            Zeroizing::new(serde_json::to_vec(&body).map_err(|_| TokenError::Malformed)?);
        let mut nonce = [0u8; NONCE_BYTES];
        rand::fill(&mut nonce);
        let aad = build_party_aad(keys.key_id(), &h_bytes);
        let ciphertext = keys
            .cipher()
            .encrypt(
                &nonce.into(),
                Payload {
                    msg: &plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| TokenError::Malformed)?;
        drop(plaintext);

        let preimage = build_party_sig_preimage(keys.key_id(), &h_bytes, &nonce, &ciphertext);
        let sig = keys.sign(&preimage);
        let envelope = PartyEnvelopeWire {
            k: PARTY_KIND.to_owned(),
            kid: keys.key_id(),
            h: URL_SAFE_NO_PAD.encode(&h_bytes),
            n: URL_SAFE_NO_PAD.encode(nonce),
            c: URL_SAFE_NO_PAD.encode(&ciphertext),
            s: URL_SAFE_NO_PAD.encode(sig),
        };
        let json = serde_json::to_vec(&envelope).map_err(|_| TokenError::Malformed)?;
        Ok(Self(URL_SAFE_NO_PAD.encode(json)))
    }

    pub fn verify_header(
        &self,
        pinned: &PinnedKey,
        now: UnixSeconds,
    ) -> Result<PartyHeader, TokenError> {
        let decoded = self.decode_envelope()?;
        if decoded.kid != pinned.key_id() {
            return Err(TokenError::UnknownKey);
        }
        let preimage = build_party_sig_preimage(
            decoded.kid,
            &decoded.h_bytes,
            &decoded.nonce,
            &decoded.c_bytes,
        );
        pinned
            .verifying_key()
            .verify_strict(&preimage, &decoded.signature)
            .map_err(|_| TokenError::InvalidSignature)?;
        let header: PartyHeader =
            serde_json::from_slice(&decoded.h_bytes).map_err(|_| TokenError::Malformed)?;
        if header.version != TOKEN_VERSION || header.issued_at >= header.expires_at {
            return Err(TokenError::Malformed);
        }
        if now >= header.expires_at {
            return Err(TokenError::Expired);
        }
        Ok(header)
    }

    pub fn open(&self, ring: &KeyRing, now: UnixSeconds) -> Result<OpenedPartyToken, TokenError> {
        let decoded = self.decode_envelope()?;
        let keys = ring.get(decoded.kid).ok_or(TokenError::UnknownKey)?;
        let preimage = build_party_sig_preimage(
            decoded.kid,
            &decoded.h_bytes,
            &decoded.nonce,
            &decoded.c_bytes,
        );
        keys.verifying_key()
            .verify_strict(&preimage, &decoded.signature)
            .map_err(|_| TokenError::InvalidSignature)?;
        let aad = build_party_aad(decoded.kid, &decoded.h_bytes);
        let plaintext = Zeroizing::new(
            keys.cipher()
                .decrypt(
                    &decoded.nonce.into(),
                    Payload {
                        msg: &decoded.c_bytes,
                        aad: &aad,
                    },
                )
                .map_err(|_| TokenError::DecryptFailed)?,
        );
        let header: PartyHeader =
            serde_json::from_slice(&decoded.h_bytes).map_err(|_| TokenError::Malformed)?;
        if header.version != TOKEN_VERSION || header.issued_at >= header.expires_at {
            return Err(TokenError::Malformed);
        }
        if now >= header.expires_at {
            return Err(TokenError::Expired);
        }
        let body: PartyBodyWire =
            serde_json::from_slice(&plaintext).map_err(|_| TokenError::Malformed)?;
        drop(plaintext);
        validate_contact_channel(&body.contact_channel).map_err(|_| TokenError::Malformed)?;
        let input =
            CoarsePartyInput::from_sealed(body.constraints, header.side, &header.level.checks())?;
        Ok(OpenedPartyToken {
            key_id: decoded.kid,
            header,
            input,
            contact_channel: Secret::new(body.contact_channel),
            disclosure: body.disclosure,
        })
    }

    fn decode_envelope(&self) -> Result<DecodedPartyEnvelope, TokenError> {
        let outer = URL_SAFE_NO_PAD
            .decode(self.0.as_bytes())
            .map_err(|_| TokenError::Malformed)?;
        let wire: PartyEnvelopeWire =
            serde_json::from_slice(&outer).map_err(|_| TokenError::Malformed)?;
        if wire.k != PARTY_KIND {
            return Err(TokenError::WrongKind);
        }
        let h_bytes = URL_SAFE_NO_PAD
            .decode(wire.h.as_bytes())
            .map_err(|_| TokenError::Malformed)?;
        let nonce = decode_nonce(&wire.n)?;
        let c_bytes = URL_SAFE_NO_PAD
            .decode(wire.c.as_bytes())
            .map_err(|_| TokenError::Malformed)?;
        let sig_bytes = decode_signature(&wire.s)?;
        Ok(DecodedPartyEnvelope {
            kid: wire.kid,
            h_bytes,
            nonce,
            c_bytes,
            signature: Signature::from_bytes(&sig_bytes),
        })
    }
}

struct DecodedPartyEnvelope {
    kid: KeyId,
    h_bytes: Vec<u8>,
    nonce: [u8; NONCE_BYTES],
    c_bytes: Vec<u8>,
    signature: Signature,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactRelease {
    pub seeker_contact: String,
    pub tutor_contact: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MatchTokenOutcome {
    Connected {
        report: Box<MatchReport>,
        contact_release: ContactRelease,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        disclosed_checks: Vec<CheckKind>,
    },
    Held,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchPayload {
    pub version: u8,
    pub room_id: RoomId,
    pub level: VerificationLevel,
    pub outcome: MatchTokenOutcome,
    pub issued_at: UnixSeconds,
    pub expires_at: UnixSeconds,
}

impl MatchPayload {
    pub fn is_held(&self) -> bool {
        matches!(self.outcome, MatchTokenOutcome::Held)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MatchEnvelopeWire {
    k: String,
    kid: KeyId,
    p: String,
    s: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MatchToken(String);

impl fmt::Debug for MatchToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MatchToken(..)")
    }
}

impl MatchToken {
    pub fn from_wire(raw: String) -> Self {
        Self(raw)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn sign(keys: &EnclaveKeys, payload: &MatchPayload) -> Result<Self, TokenError> {
        if payload.version != TOKEN_VERSION || payload.issued_at >= payload.expires_at {
            return Err(TokenError::Malformed);
        }
        let p_bytes = serde_json::to_vec(payload).map_err(|_| TokenError::Malformed)?;
        let preimage = build_match_sig_preimage(keys.key_id(), &p_bytes);
        let sig = keys.sign(&preimage);
        let envelope = MatchEnvelopeWire {
            k: MATCH_KIND.to_owned(),
            kid: keys.key_id(),
            p: URL_SAFE_NO_PAD.encode(&p_bytes),
            s: URL_SAFE_NO_PAD.encode(sig),
        };
        let json = serde_json::to_vec(&envelope).map_err(|_| TokenError::Malformed)?;
        Ok(Self(URL_SAFE_NO_PAD.encode(json)))
    }

    pub fn verify(&self, pinned: &PinnedKey, now: UnixSeconds) -> Result<MatchPayload, TokenError> {
        let decoded = self.decode_envelope()?;
        if decoded.kid != pinned.key_id() {
            return Err(TokenError::UnknownKey);
        }
        let preimage = build_match_sig_preimage(decoded.kid, &decoded.p_bytes);
        pinned
            .verifying_key()
            .verify_strict(&preimage, &decoded.signature)
            .map_err(|_| TokenError::InvalidSignature)?;
        let payload: MatchPayload =
            serde_json::from_slice(&decoded.p_bytes).map_err(|_| TokenError::Malformed)?;
        if payload.version != TOKEN_VERSION || payload.issued_at >= payload.expires_at {
            return Err(TokenError::Malformed);
        }
        if now >= payload.expires_at {
            return Err(TokenError::Expired);
        }
        Ok(payload)
    }

    pub fn verify_for_refresh(&self, ring: &KeyRing) -> Result<MatchPayload, TokenError> {
        let decoded = self.decode_envelope()?;
        let keys = ring.get(decoded.kid).ok_or(TokenError::UnknownKey)?;
        let preimage = build_match_sig_preimage(decoded.kid, &decoded.p_bytes);
        keys.verifying_key()
            .verify_strict(&preimage, &decoded.signature)
            .map_err(|_| TokenError::InvalidSignature)?;
        let payload: MatchPayload =
            serde_json::from_slice(&decoded.p_bytes).map_err(|_| TokenError::Malformed)?;
        if payload.version != TOKEN_VERSION || payload.issued_at >= payload.expires_at {
            return Err(TokenError::Malformed);
        }
        Ok(payload)
    }

    fn decode_envelope(&self) -> Result<DecodedMatchEnvelope, TokenError> {
        let outer = URL_SAFE_NO_PAD
            .decode(self.0.as_bytes())
            .map_err(|_| TokenError::Malformed)?;
        let wire: MatchEnvelopeWire =
            serde_json::from_slice(&outer).map_err(|_| TokenError::Malformed)?;
        if wire.k != MATCH_KIND {
            return Err(TokenError::WrongKind);
        }
        let p_bytes = URL_SAFE_NO_PAD
            .decode(wire.p.as_bytes())
            .map_err(|_| TokenError::Malformed)?;
        let sig_bytes = decode_signature(&wire.s)?;
        Ok(DecodedMatchEnvelope {
            kid: wire.kid,
            p_bytes,
            signature: Signature::from_bytes(&sig_bytes),
        })
    }
}

struct DecodedMatchEnvelope {
    kid: KeyId,
    p_bytes: Vec<u8>,
    signature: Signature,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenError {
    Malformed,
    WrongKind,
    UnknownKey,
    InvalidSignature,
    DecryptFailed,
    Expired,
    CheckMismatch,
}

impl TokenError {
    pub fn code(self) -> &'static str {
        match self {
            TokenError::Malformed | TokenError::WrongKind => "invalid_token",
            TokenError::UnknownKey => "unknown_key",
            TokenError::InvalidSignature => "invalid_signature",
            TokenError::DecryptFailed => "invalid_ciphertext",
            TokenError::Expired => "token_expired",
            TokenError::CheckMismatch => "level_mismatch",
        }
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for TokenError {}

fn decode_nonce(encoded: &str) -> Result<[u8; NONCE_BYTES], TokenError> {
    if encoded.len() != 16 {
        return Err(TokenError::Malformed);
    }
    let mut buf = [0u8; NONCE_BYTES];
    let n = URL_SAFE_NO_PAD
        .decode_slice(encoded.as_bytes(), &mut buf)
        .map_err(|_| TokenError::Malformed)?;
    if n != NONCE_BYTES {
        return Err(TokenError::Malformed);
    }
    Ok(buf)
}

fn decode_signature(encoded: &str) -> Result<[u8; 64], TokenError> {
    if encoded.len() != 86 {
        return Err(TokenError::Malformed);
    }
    let mut buf = [0u8; 66];
    let n = URL_SAFE_NO_PAD
        .decode_slice(encoded.as_bytes(), &mut buf)
        .map_err(|_| TokenError::Malformed)?;
    if n != 64 {
        return Err(TokenError::Malformed);
    }
    Ok(buf[..64].try_into().expect("64 bytes checked"))
}

fn build_party_aad(kid: KeyId, h_bytes: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(PARTY_AAD_DOMAIN.len() + 8 + 4 + h_bytes.len());
    aad.extend_from_slice(PARTY_AAD_DOMAIN);
    aad.extend_from_slice(kid.as_bytes());
    aad.extend_from_slice(&(h_bytes.len() as u32).to_be_bytes());
    aad.extend_from_slice(h_bytes);
    aad
}

fn build_party_sig_preimage(
    kid: KeyId,
    h_bytes: &[u8],
    nonce: &[u8; NONCE_BYTES],
    c_bytes: &[u8],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(
        PARTY_SIG_DOMAIN.len() + 8 + 4 + h_bytes.len() + NONCE_BYTES + 4 + c_bytes.len(),
    );
    buf.extend_from_slice(PARTY_SIG_DOMAIN);
    buf.extend_from_slice(kid.as_bytes());
    buf.extend_from_slice(&(h_bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(h_bytes);
    buf.extend_from_slice(nonce);
    buf.extend_from_slice(&(c_bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(c_bytes);
    buf
}

fn build_match_sig_preimage(kid: KeyId, p_bytes: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(MATCH_SIG_DOMAIN.len() + 8 + 4 + p_bytes.len());
    buf.extend_from_slice(MATCH_SIG_DOMAIN);
    buf.extend_from_slice(kid.as_bytes());
    buf.extend_from_slice(&(p_bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(p_bytes);
    buf
}

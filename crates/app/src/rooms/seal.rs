//! Room key, participant tokens, and AES-256-GCM sealing for private constraints.

use std::fmt;
use std::fmt::Write;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub const KEY_BYTES: usize = 32;
pub const NONCE_BYTES: usize = 12;
pub const TAG_BYTES: usize = 16;
pub const KEY_CHECK_BYTES: usize = NONCE_BYTES + TAG_BYTES;
const TOKEN_BYTES: usize = 32;

/// Unstored 32-byte AES-256-GCM key that seals a room's private constraints.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct RoomKey([u8; KEY_BYTES]);

impl RoomKey {
    pub fn generate() -> Self {
        let mut bytes = [0u8; KEY_BYTES];
        rand::fill(&mut bytes);
        Self(bytes)
    }

    pub fn cipher(&self) -> RoomCipher {
        RoomCipher(Aes256Gcm::new(&Key::<Aes256Gcm>::from(self.0)))
    }

    pub fn to_hex(&self) -> String {
        hex(&self.0)
    }

    pub fn parse(s: &str) -> Option<Self> {
        unhex(s).map(Self)
    }
}

impl fmt::Debug for RoomKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RoomKey(..)")
    }
}

#[derive(ZeroizeOnDrop)]
pub struct RoomCipher(Aes256Gcm);

impl RoomCipher {
    pub fn seal(&self, aad: &[u8], plaintext: &[u8]) -> Sealed {
        let mut nonce = [0u8; NONCE_BYTES];
        rand::fill(&mut nonce);
        let ciphertext = self
            .0
            .encrypt(
                &nonce.into(),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .expect("AES-256-GCM rejects only plaintexts larger than 64 GiB");
        Sealed { nonce, ciphertext }
    }

    pub fn open(&self, aad: &[u8], sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>, OpenError> {
        self.0
            .decrypt(
                &sealed.nonce.into(),
                Payload {
                    msg: &sealed.ciphertext,
                    aad,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| OpenError)
    }

    pub fn seal_packed(&self, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        self.seal(aad, plaintext).to_bytes()
    }

    pub fn open_packed(&self, aad: &[u8], packed: &[u8]) -> Result<Zeroizing<Vec<u8>>, OpenError> {
        let (nonce, ciphertext) = packed.split_at_checked(NONCE_BYTES).ok_or(OpenError)?;
        if ciphertext.len() < TAG_BYTES {
            return Err(OpenError);
        }
        let nonce: [u8; NONCE_BYTES] = nonce.try_into().map_err(|_| OpenError)?;
        self.0
            .decrypt(
                &nonce.into(),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| OpenError)
    }

    pub fn verify_key_check(&self, aad: &[u8], check: &[u8]) -> Result<(), OpenError> {
        self.open_packed(aad, check).map(|_| ())
    }
}

/// Bearer token authorizing one side of a room. Only its SHA-256 digest is persisted.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct ParticipantToken([u8; TOKEN_BYTES]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenHash([u8; 32]);

impl TokenHash {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl ParticipantToken {
    pub fn generate() -> Self {
        let mut bytes = [0u8; TOKEN_BYTES];
        rand::fill(&mut bytes);
        Self(bytes)
    }

    pub fn to_hex(&self) -> String {
        hex(&self.0)
    }

    pub fn parse(s: &str) -> Option<Self> {
        unhex(s).map(Self)
    }

    pub fn hash(&self) -> TokenHash {
        TokenHash(Sha256::digest(self.0).into())
    }
}

impl fmt::Debug for ParticipantToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ParticipantToken(..)")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Sealed {
    pub nonce: [u8; NONCE_BYTES],
    pub ciphertext: Vec<u8>,
}

impl Sealed {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(NONCE_BYTES + self.ciphertext.len());
        out.extend_from_slice(&self.nonce);
        out.extend_from_slice(&self.ciphertext);
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, OpenError> {
        let (nonce, ciphertext) = bytes.split_at_checked(NONCE_BYTES).ok_or(OpenError)?;
        if ciphertext.len() < TAG_BYTES {
            return Err(OpenError);
        }
        Ok(Self {
            nonce: nonce.try_into().map_err(|_| OpenError)?,
            ciphertext: ciphertext.to_vec(),
        })
    }
}

impl fmt::Debug for Sealed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sealed({} bytes)", self.ciphertext.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the room key does not open the sealed input")]
pub struct OpenError;

pub fn seal(key: &RoomKey, aad: &[u8], plaintext: &[u8]) -> Sealed {
    key.cipher().seal(aad, plaintext)
}

pub fn open(key: &RoomKey, aad: &[u8], sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>, OpenError> {
    key.cipher().open(aad, sealed)
}

pub fn key_check(key: &RoomKey, aad: &[u8]) -> Vec<u8> {
    key.cipher().seal_packed(aad, b"")
}

pub fn verify_key_check(key: &RoomKey, aad: &[u8], check: &[u8]) -> Result<(), OpenError> {
    key.cipher().verify_key_check(aad, check)
}

pub fn seal_packed(key: &RoomKey, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    key.cipher().seal_packed(aad, plaintext)
}

pub fn open_packed(
    key: &RoomKey,
    aad: &[u8],
    packed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, OpenError> {
    key.cipher().open_packed(aad, packed)
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut bytes = [0u8; N];
    for (byte, pair) in bytes.iter_mut().zip(s.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_input_opens_with_matching_key_and_aad() {
        let key = RoomKey::generate();
        let sealed = seal(&key, b"room:seeker", b"{\"max_budget_won\":95000}");
        assert_eq!(
            open(&key, b"room:seeker", &sealed).unwrap().as_slice(),
            b"{\"max_budget_won\":95000}"
        );
    }

    #[test]
    fn wrong_key_or_wrong_aad_fails_open() {
        let key = RoomKey::generate();
        let sealed = seal(&key, b"room:seeker", b"secret");
        let mut flipped = key.0;
        flipped[0] ^= 1;
        assert_eq!(
            open(&RoomKey(flipped), b"room:seeker", &sealed),
            Err(OpenError)
        );
        assert_eq!(open(&key, b"room:tutor", &sealed), Err(OpenError));
    }

    #[test]
    fn ciphertext_hides_plaintext() {
        let key = RoomKey::generate();
        let sealed = seal(&key, b"aad", b"95000_contact_handle");
        assert!(
            !sealed
                .ciphertext
                .windows(20)
                .any(|w| w == b"95000_contact_handle")
        );
    }

    #[test]
    fn key_check_is_28_bytes_and_bound_to_key_and_aad() {
        let key = RoomKey::generate();
        let check = key_check(&key, b"room-1");
        assert_eq!(check.len(), KEY_CHECK_BYTES);
        assert_eq!(verify_key_check(&key, b"room-1", &check), Ok(()));
        assert_eq!(verify_key_check(&key, b"room-2", &check), Err(OpenError));
        let mut other = key.0;
        other[31] ^= 0x80;
        assert_eq!(
            verify_key_check(&RoomKey(other), b"room-1", &check),
            Err(OpenError)
        );
        assert_eq!(
            verify_key_check(&key, b"room-1", &check[..5]),
            Err(OpenError)
        );
    }

    #[test]
    fn key_and_token_redacted_and_zeroize_on_drop() {
        fn assert_zeroize<T: ZeroizeOnDrop>() {}
        assert_zeroize::<RoomKey>();
        assert_zeroize::<RoomCipher>();
        assert_zeroize::<ParticipantToken>();

        let key = RoomKey::generate();
        assert_eq!(RoomKey::parse(&key.to_hex()), Some(key.clone()));
        assert_eq!(RoomKey::parse(&key.to_hex().to_uppercase()), None);
        assert_eq!(format!("{key:?}"), "RoomKey(..)");

        let token = ParticipantToken::parse(&"00".repeat(32)).unwrap();
        assert_eq!(
            hex(token.hash().as_bytes()),
            "66687aadf862bd776c8fc18b8e9f8e20089714856ee233b3902a591d0d5f2925"
        );
        assert_eq!(format!("{token:?}"), "ParticipantToken(..)");
    }
}

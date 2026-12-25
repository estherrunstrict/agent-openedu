#![forbid(unsafe_code)]

pub mod credential_pdf;
pub mod keys;
pub mod provider;
pub mod secret;
pub mod session;
pub mod token;

pub use credential_pdf::{CredentialPdfCheck, inspect_credential_pdf_bytes};
pub use keys::{AttestationDocument, EnclaveError, EnclaveKeys, KeyId, verify_attestation};
pub use provider::{
    AuthMethod, CredentialProvider, FakeProvider, ProviderError, VerificationResult,
};
pub use secret::Secret;
pub use session::{DEFAULT_MAX_SESSIONS, SessionId, SessionState, SessionStore};
pub use token::{MatchToken, PartyToken, verify_match_token, verify_party_token};

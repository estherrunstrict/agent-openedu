#![forbid(unsafe_code)]

pub mod combine;
pub mod keys;
pub mod provider;
pub mod secret;
pub mod session;
pub mod token;

pub use combine::{
    CombineError, CombineOutput, DEFAULT_MATCH_TTL_SECS, Disclosures, combine, refresh,
};
pub use engine::{
    CheckKind, CheckStatus, CredentialChecks, FeeBand, MatchOutcome, MatchReport, PrivateAdvice,
    SeekerConstraints, TutorConstraints,
};
pub use keys::{
    AttestationDocument, AttestationError, AttestationNonce, AttestationPolicy, EnclaveKeys,
    KeyError, KeyId, KeyRing, PinnedKey, PinnedPcrs, verify_attestation,
};
pub use provider::fake::{DEFAULT_TIMEOUT, FakeProvider, NAME_PREFIX, PERSONAS};
pub use provider::verify_record::{
    ConvertError, MAX_CONTACT_LEN, PartyAnswers, PartyConstraints, SeekerSubmission,
    TutorSubmission, VerifyRecord, to_party_constraints,
};
pub use provider::{AuthMethod, BoxFuture, CredentialProvider, Handle, Pending, ProviderError};
pub use secret::{BirthDate, Carrier, Identity, Secret};
pub use session::{
    AuthPoll, Clock, DEFAULT_MAX_SESSIONS, DEFAULT_SESSION_TTL_SECS, FinishPreview, SessionError,
    SessionId, SessionLimits, SessionPhase, SessionSnapshot, SessionSpec, SessionStore,
    SystemClock,
};
pub use token::{
    CoarseError, CoarsePartyInput, ContactRelease, DisclosureChoice, MatchPayload, MatchToken,
    MatchTokenOutcome, OpenedPartyToken, PartyHeader, PartyToken, RoomId, Side, TOKEN_VERSION,
    TokenError, UnixSeconds, VerificationLevel,
};

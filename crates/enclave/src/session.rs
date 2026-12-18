use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use engine::{CheckKind, FeeBand};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::keys::{EnclaveKeys, decode_hex, encode_hex};
use crate::provider::verify_record::{
    ConvertError, PartyAnswers, PartyConstraints, VerifyRecord, to_party_constraints,
};
use crate::provider::{AuthMethod, CredentialProvider, Handle, ProviderError};
use crate::secret::{Identity, Secret};
use crate::token::{
    CoarseError, CoarsePartyInput, DisclosureChoice, PartyHeader, PartyToken, RoomId, Side,
    TOKEN_VERSION, TokenError, UnixSeconds, VerificationLevel,
};

pub const DEFAULT_SESSION_TTL_SECS: i64 = 10 * 60;
pub const DEFAULT_MAX_SESSIONS: usize = 4_096;

pub trait Clock: Send + Sync {
    fn now(&self) -> UnixSeconds;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> UnixSeconds {
        UnixSeconds::now()
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SessionId([u8; 32]);

impl SessionId {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::fill(&mut bytes);
        Self(bytes)
    }

    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }

    pub fn parse_hex(s: &str) -> Option<Self> {
        decode_hex::<32>(s).map(Self)
    }
}

impl fmt::Debug for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionId(..)")
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for SessionId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for SessionId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse_hex(&s).ok_or_else(|| serde::de::Error::custom("invalid session_id"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSpec {
    pub room_id: RoomId,
    pub side: Side,
    pub level: VerificationLevel,
    pub room_expires_at: UnixSeconds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLimits {
    pub session_ttl_secs: i64,
    pub max_sessions: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthPoll {
    Pending,
    Approved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    Open,
    Authing,
    Collecting { approved: bool },
    Finishing,
    AwaitingDisclosure,
    ReadyToMint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub side: Side,
    pub level: VerificationLevel,
    pub phase: SessionPhase,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishPreview {
    pub side: Side,
    pub own_fee_band: FeeBand,
    pub checked: Vec<CheckKind>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_checks: Vec<CheckKind>,
    pub requires_disclosure: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionError {
    NotFound,
    Expired,
    RoomExpired,
    CapacityReached,
    AlreadyStarted,
    AuthNotStarted,
    AnswersRequired,
    SideMismatch,
    AlreadyFinished,
    DisclosureRequired,
    NotFlagged,
    InvalidState,
    InvalidSpec,
    Provider(ProviderError),
    Convert(ConvertError),
    Coarse(CoarseError),
    Token(TokenError),
}

impl SessionError {
    pub fn code(self) -> &'static str {
        match self {
            SessionError::NotFound => "session_not_found",
            SessionError::Expired => "session_expired",
            SessionError::RoomExpired => "room_expired",
            SessionError::CapacityReached => "enclave_busy",
            SessionError::AlreadyStarted => "already_started",
            SessionError::AuthNotStarted => "auth_not_started",
            SessionError::AnswersRequired => "answers_required",
            SessionError::SideMismatch => "side_mismatch",
            SessionError::AlreadyFinished => "already_finished",
            SessionError::DisclosureRequired => "disclosure_required",
            SessionError::NotFlagged => "not_flagged",
            SessionError::InvalidState => "invalid_state",
            SessionError::InvalidSpec => "invalid_request",
            SessionError::Provider(err) => err.code(),
            SessionError::Convert(_) => "invalid_answers",
            SessionError::Coarse(CoarseError::MissingRequiredCheck(_)) => "missing_check",
            SessionError::Token(err) => err.code(),
        }
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for SessionError {}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// Serialized private answers stored in Zeroizing bytes so dropping an abandoned session clears heap memory.
struct ZeroizedAnswers {
    bytes: Zeroizing<Vec<u8>>,
}

impl ZeroizedAnswers {
    fn pack(answers: &PartyAnswers) -> Result<Self, SessionError> {
        let bytes =
            Zeroizing::new(serde_json::to_vec(answers).map_err(|_| SessionError::InvalidSpec)?);
        Ok(Self { bytes })
    }

    fn unpack(&self) -> Result<PartyAnswers, SessionError> {
        serde_json::from_slice(&self.bytes).map_err(|_| SessionError::InvalidSpec)
    }
}

#[derive(Serialize, Deserialize)]
struct SealedSessionParty {
    constraints: PartyConstraints,
    contact_channel: String,
}

struct ZeroizedCoarseParty {
    bytes: Zeroizing<Vec<u8>>,
}

impl ZeroizedCoarseParty {
    fn pack(
        input: &CoarsePartyInput,
        contact_channel: &Secret<String>,
    ) -> Result<Self, TokenError> {
        let wire = SealedSessionParty {
            constraints: input.constraints().clone(),
            contact_channel: contact_channel.expose().clone(),
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&wire).map_err(|_| TokenError::Malformed)?);
        Ok(Self { bytes })
    }

    fn unpack(
        &self,
        expected_side: Side,
        expected_checks: &BTreeSet<CheckKind>,
    ) -> Result<(CoarsePartyInput, Secret<String>), TokenError> {
        let wire: SealedSessionParty =
            serde_json::from_slice(&self.bytes).map_err(|_| TokenError::Malformed)?;
        let coarse =
            CoarsePartyInput::from_sealed(wire.constraints, expected_side, expected_checks)?;
        Ok((coarse, Secret::new(wire.contact_channel)))
    }

    fn clone_zeroized(&self) -> Self {
        Self {
            bytes: Zeroizing::new(self.bytes.as_slice().to_vec()),
        }
    }
}

enum FetchOutcome {
    Ready(Result<VerifyRecord, ProviderError>),
    Expired,
}

enum FetchSlot {
    Pending {
        fetch_rx: oneshot::Receiver<FetchOutcome>,
        _fetch_task: AbortOnDrop,
    },
    Ready(VerifyRecord),
}

enum SessionState {
    Open,
    Authing,
    Collecting {
        fetch: FetchSlot,
    },
    Finishing,
    AwaitingDisclosure {
        party: ZeroizedCoarseParty,
    },
    ReadyToMint {
        party: ZeroizedCoarseParty,
        disclosure: DisclosureChoice,
        flagged: bool,
    },
}

struct SessionEntry {
    spec: SessionSpec,
    expires_at: UnixSeconds,
    answers: Option<ZeroizedAnswers>,
    state: SessionState,
}

#[derive(Default)]
struct SessionMap {
    entries: HashMap<SessionId, SessionEntry>,
}

impl SessionMap {
    fn evict_expired(&mut self, now: UnixSeconds) -> usize {
        let before = self.entries.len();
        self.entries.retain(|_, entry| now < entry.expires_at);
        before - self.entries.len()
    }

    fn get_live_mut(
        &mut self,
        id: &SessionId,
        now: UnixSeconds,
    ) -> Result<&mut SessionEntry, SessionError> {
        let expired = match self.entries.get(id) {
            None => return Err(SessionError::NotFound),
            Some(entry) => now >= entry.expires_at,
        };
        if expired {
            self.entries.remove(id);
            return Err(SessionError::Expired);
        }
        Ok(self.entries.get_mut(id).expect("checked present"))
    }
}

struct RemoveOnDrop<'a> {
    store: &'a SessionStore,
    id: SessionId,
    armed: bool,
}

impl<'a> RemoveOnDrop<'a> {
    fn arm(store: &'a SessionStore, id: SessionId) -> Self {
        Self {
            store,
            id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.store.lock().entries.remove(&self.id);
        }
    }
}

pub struct SessionStore {
    provider: Arc<dyn CredentialProvider>,
    limits: SessionLimits,
    clock: Arc<dyn Clock>,
    map: Mutex<SessionMap>,
}

impl SessionStore {
    pub const DEFAULT_LIMITS: SessionLimits = SessionLimits {
        session_ttl_secs: DEFAULT_SESSION_TTL_SECS,
        max_sessions: DEFAULT_MAX_SESSIONS,
    };

    pub fn new(provider: Arc<dyn CredentialProvider>, limits: SessionLimits) -> Self {
        Self::with_clock(provider, limits, Arc::new(SystemClock))
    }

    pub fn with_clock(
        provider: Arc<dyn CredentialProvider>,
        limits: SessionLimits,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            provider,
            limits,
            clock,
            map: Mutex::new(SessionMap::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, SessionMap> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn create(&self, spec: SessionSpec) -> Result<(SessionId, UnixSeconds), SessionError> {
        let now = self.clock.now();
        if self.limits.session_ttl_secs <= 0 {
            return Err(SessionError::InvalidSpec);
        }
        if spec.room_expires_at <= now {
            return Err(SessionError::RoomExpired);
        }
        let expires_at = now
            .checked_add_secs(self.limits.session_ttl_secs)
            .ok_or(SessionError::InvalidSpec)?;

        let mut map = self.lock();
        if map.entries.len() >= self.limits.max_sessions {
            map.evict_expired(now);
            if map.entries.len() >= self.limits.max_sessions {
                return Err(SessionError::CapacityReached);
            }
        }
        let id = SessionId::generate();
        map.entries.insert(
            id.clone(),
            SessionEntry {
                spec,
                expires_at,
                answers: None,
                state: SessionState::Open,
            },
        );
        Ok((id, expires_at))
    }

    pub async fn start_auth(
        &self,
        id: &SessionId,
        identity: Secret<Identity>,
        method: AuthMethod,
    ) -> Result<Handle, SessionError> {
        let now_before = self.clock.now();
        let expires_at = {
            let mut map = self.lock();
            let entry = map.get_live_mut(id, now_before)?;
            match entry.state {
                SessionState::Open => {
                    entry.state = SessionState::Authing;
                    entry.expires_at
                }
                _ => return Err(SessionError::AlreadyStarted),
            }
        };

        let mut cleanup = RemoveOnDrop::arm(self, id.clone());
        let pending = match self.provider.start(&identity, method).await {
            Ok(pending) => {
                drop(identity);
                pending
            }
            Err(err) => {
                drop(identity);
                let now_err = self.clock.now();
                let expired = {
                    let mut map = self.lock();
                    match map.get_live_mut(id, now_err) {
                        Ok(entry) if matches!(entry.state, SessionState::Authing) => {
                            entry.state = SessionState::Open;
                            cleanup.disarm();
                            false
                        }
                        Err(SessionError::Expired) => {
                            cleanup.disarm();
                            true
                        }
                        _ => false,
                    }
                };
                if expired {
                    return Err(SessionError::Expired);
                }
                return Err(SessionError::Provider(err));
            }
        };

        let now_after = self.clock.now();
        let remaining_secs = expires_at.0.saturating_sub(now_after.0);
        if remaining_secs <= 0 {
            return Err(SessionError::Expired);
        }
        let remaining = Duration::from_secs(remaining_secs as u64);
        let handle = pending.handle().clone();
        let (tx, rx) = oneshot::channel();
        let provider = Arc::clone(&self.provider);
        let task = AbortOnDrop(tokio::spawn(async move {
            let outcome = match tokio::time::timeout(remaining, provider.fetch(pending)).await {
                Ok(res) => FetchOutcome::Ready(res),
                Err(_) => FetchOutcome::Expired,
            };
            let _ = tx.send(outcome);
        }));

        let res = {
            let mut map = self.lock();
            match map.get_live_mut(id, now_after) {
                Ok(entry) if matches!(entry.state, SessionState::Authing) => {
                    entry.state = SessionState::Collecting {
                        fetch: FetchSlot::Pending {
                            fetch_rx: rx,
                            _fetch_task: task,
                        },
                    };
                    Ok(())
                }
                Ok(_) => Err(SessionError::InvalidState),
                Err(err) => Err(err),
            }
        };
        res?;
        cleanup.disarm();
        Ok(handle)
    }

    pub fn inspect(&self, id: &SessionId) -> Result<SessionSnapshot, SessionError> {
        let now = self.clock.now();
        let mut map = self.lock();
        let entry = map.get_live_mut(id, now)?;
        let phase = match &entry.state {
            SessionState::Open => SessionPhase::Open,
            SessionState::Authing => SessionPhase::Authing,
            SessionState::Collecting { fetch } => SessionPhase::Collecting {
                approved: matches!(fetch, FetchSlot::Ready(_)),
            },
            SessionState::Finishing => SessionPhase::Finishing,
            SessionState::AwaitingDisclosure { .. } => SessionPhase::AwaitingDisclosure,
            SessionState::ReadyToMint { .. } => SessionPhase::ReadyToMint,
        };
        Ok(SessionSnapshot {
            side: entry.spec.side,
            level: entry.spec.level.clone(),
            phase,
        })
    }

    pub fn poll_auth(&self, id: &SessionId) -> Result<AuthPoll, SessionError> {
        let now = self.clock.now();
        let mut map = self.lock();
        let outcome = {
            let entry = map.get_live_mut(id, now)?;
            match &mut entry.state {
                SessionState::Open => return Err(SessionError::AuthNotStarted),
                SessionState::Authing => return Ok(AuthPoll::Pending),
                SessionState::Finishing
                | SessionState::AwaitingDisclosure { .. }
                | SessionState::ReadyToMint { .. } => return Ok(AuthPoll::Approved),
                SessionState::Collecting { fetch } => match fetch {
                    FetchSlot::Ready(_) => return Ok(AuthPoll::Approved),
                    FetchSlot::Pending { fetch_rx, .. } => match fetch_rx.try_recv() {
                        Err(oneshot::error::TryRecvError::Empty) => return Ok(AuthPoll::Pending),
                        Ok(FetchOutcome::Ready(Ok(record))) => {
                            *fetch = FetchSlot::Ready(record);
                            return Ok(AuthPoll::Approved);
                        }
                        Ok(FetchOutcome::Ready(Err(err))) => Err(SessionError::Provider(err)),
                        Ok(FetchOutcome::Expired) => Err(SessionError::Expired),
                        Err(oneshot::error::TryRecvError::Closed) => {
                            Err(SessionError::Provider(ProviderError::Unavailable))
                        }
                    },
                },
            }
        };
        map.entries.remove(id);
        outcome
    }

    pub fn set_answers(&self, id: &SessionId, answers: PartyAnswers) -> Result<(), SessionError> {
        answers.validate().map_err(SessionError::Convert)?;
        let now = self.clock.now();
        let mut map = self.lock();
        let entry = map.get_live_mut(id, now)?;
        if answers.side() != entry.spec.side {
            return Err(SessionError::SideMismatch);
        }
        match entry.state {
            SessionState::Open | SessionState::Authing | SessionState::Collecting { .. } => {
                entry.answers = Some(ZeroizedAnswers::pack(&answers)?);
                Ok(())
            }
            SessionState::Finishing
            | SessionState::AwaitingDisclosure { .. }
            | SessionState::ReadyToMint { .. } => Err(SessionError::AlreadyFinished),
        }
    }

    pub async fn finish(&self, id: &SessionId) -> Result<FinishPreview, SessionError> {
        let now_before = self.clock.now();
        let (fetch, answers, requested_checks, expires_at) = {
            let mut map = self.lock();
            let entry = map.get_live_mut(id, now_before)?;
            match &entry.state {
                SessionState::Open | SessionState::Authing => {
                    return Err(SessionError::AuthNotStarted);
                }
                SessionState::Finishing
                | SessionState::AwaitingDisclosure { .. }
                | SessionState::ReadyToMint { .. } => {
                    return Err(SessionError::AlreadyFinished);
                }
                SessionState::Collecting { .. } => {}
            }
            let Some(secret_answers) = entry.answers.as_ref() else {
                return Err(SessionError::AnswersRequired);
            };
            let answers = secret_answers.unpack()?;
            let requested_checks = entry.spec.level.checks();
            let expires_at = entry.expires_at;
            let old = std::mem::replace(&mut entry.state, SessionState::Finishing);
            let SessionState::Collecting { fetch } = old else {
                unreachable!("matched Collecting above");
            };
            (fetch, answers, requested_checks, expires_at)
        };

        let mut cleanup = RemoveOnDrop::arm(self, id.clone());
        let record = match fetch {
            FetchSlot::Ready(record) => record,
            FetchSlot::Pending {
                fetch_rx,
                _fetch_task,
            } => {
                let remaining_secs = expires_at.0.saturating_sub(now_before.0);
                if remaining_secs <= 0 {
                    return Err(SessionError::Expired);
                }
                match tokio::time::timeout(Duration::from_secs(remaining_secs as u64), fetch_rx)
                    .await
                {
                    Ok(Ok(FetchOutcome::Ready(Ok(record)))) => record,
                    Ok(Ok(FetchOutcome::Ready(Err(err)))) => {
                        return Err(SessionError::Provider(err));
                    }
                    Ok(Ok(FetchOutcome::Expired)) => return Err(SessionError::Expired),
                    Ok(Err(_)) => return Err(SessionError::Provider(ProviderError::Unavailable)),
                    Err(_) => return Err(SessionError::Expired),
                }
            }
        };

        let now_after = self.clock.now();
        if now_after >= expires_at {
            drop(record);
            return Err(SessionError::Expired);
        }

        let (constraints, contact_channel) =
            to_party_constraints(record, answers).map_err(SessionError::Convert)?;
        let coarse = CoarsePartyInput::from_verified(constraints, &requested_checks)
            .map_err(SessionError::Coarse)?;
        let preview = build_preview(&coarse);
        let flagged = preview.requires_disclosure;
        let packed =
            ZeroizedCoarseParty::pack(&coarse, &contact_channel).map_err(SessionError::Token)?;
        drop(contact_channel);
        drop(coarse);

        let res = {
            let mut map = self.lock();
            match map.get_live_mut(id, now_after) {
                Ok(entry) if matches!(entry.state, SessionState::Finishing) => {
                    entry.answers = None;
                    entry.state = if flagged {
                        SessionState::AwaitingDisclosure { party: packed }
                    } else {
                        SessionState::ReadyToMint {
                            party: packed,
                            disclosure: DisclosureChoice::Hold,
                            flagged: false,
                        }
                    };
                    Ok(())
                }
                Ok(_) => Err(SessionError::InvalidState),
                Err(SessionError::NotFound) if now_after >= expires_at => {
                    Err(SessionError::Expired)
                }
                Err(err) => Err(err),
            }
        };
        res?;
        cleanup.disarm();
        Ok(preview)
    }

    pub fn preview(&self, id: &SessionId) -> Result<FinishPreview, SessionError> {
        let now = self.clock.now();
        let (packed, side, expected_checks) = {
            let mut map = self.lock();
            let entry = map.get_live_mut(id, now)?;
            match &entry.state {
                SessionState::AwaitingDisclosure { party }
                | SessionState::ReadyToMint { party, .. } => (
                    party.clone_zeroized(),
                    entry.spec.side,
                    entry.spec.level.checks(),
                ),
                _ => return Err(SessionError::InvalidState),
            }
        };
        let (coarse, contact_channel) = packed
            .unpack(side, &expected_checks)
            .map_err(SessionError::Token)?;
        let preview = build_preview(&coarse);
        drop(contact_channel);
        drop(coarse);
        Ok(preview)
    }

    pub fn set_disclosure(
        &self,
        id: &SessionId,
        choice: DisclosureChoice,
    ) -> Result<(), SessionError> {
        let now = self.clock.now();
        let mut map = self.lock();
        let entry = map.get_live_mut(id, now)?;
        let next = match std::mem::replace(&mut entry.state, SessionState::Finishing) {
            SessionState::AwaitingDisclosure { party } => SessionState::ReadyToMint {
                party,
                disclosure: choice,
                flagged: true,
            },
            SessionState::ReadyToMint {
                party,
                flagged: true,
                ..
            } => SessionState::ReadyToMint {
                party,
                disclosure: choice,
                flagged: true,
            },
            SessionState::ReadyToMint {
                party,
                disclosure,
                flagged: false,
            } => {
                entry.state = SessionState::ReadyToMint {
                    party,
                    disclosure,
                    flagged: false,
                };
                return Err(SessionError::NotFlagged);
            }
            other => {
                entry.state = other;
                return Err(SessionError::InvalidState);
            }
        };
        entry.state = next;
        Ok(())
    }

    pub fn issue_token(
        &self,
        id: &SessionId,
        keys: &EnclaveKeys,
    ) -> Result<(PartyToken, PartyHeader), SessionError> {
        let now = self.clock.now();
        let entry = {
            let mut map = self.lock();
            let entry = map.get_live_mut(id, now)?;
            match &entry.state {
                SessionState::ReadyToMint { .. } => {}
                SessionState::AwaitingDisclosure { .. } => {
                    return Err(SessionError::DisclosureRequired);
                }
                _ => return Err(SessionError::InvalidState),
            }
            if now >= entry.spec.room_expires_at {
                map.entries.remove(id);
                return Err(SessionError::RoomExpired);
            }
            map.entries.remove(id).expect("checked present")
        };

        let SessionState::ReadyToMint {
            party, disclosure, ..
        } = entry.state
        else {
            unreachable!("checked ReadyToMint before removing");
        };
        let (coarse, contact_channel) = party
            .unpack(entry.spec.side, &entry.spec.level.checks())
            .map_err(SessionError::Token)?;
        let header = PartyHeader {
            version: TOKEN_VERSION,
            room_id: entry.spec.room_id,
            side: entry.spec.side,
            level: entry.spec.level,
            issued_at: now,
            expires_at: entry.spec.room_expires_at,
        };
        let token = PartyToken::seal(keys, &header, &coarse, &contact_channel, disclosure)
            .map_err(SessionError::Token)?;
        drop(contact_channel);
        drop(coarse);
        Ok((token, header))
    }

    pub fn evict_expired(&self) -> usize {
        let now = self.clock.now();
        self.lock().evict_expired(now)
    }

    pub fn active_count(&self) -> usize {
        self.lock().entries.len()
    }
}

fn build_preview(coarse: &CoarsePartyInput) -> FinishPreview {
    let failed_checks = coarse.failed_checks();
    let requires_disclosure = !failed_checks.is_empty();
    FinishPreview {
        side: coarse.side(),
        own_fee_band: coarse.own_fee_band(),
        checked: coarse.checked(),
        failed_checks,
        requires_disclosure,
    }
}

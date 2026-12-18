use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::oneshot;
use zeroize::{Zeroize, ZeroizeOnDrop};

use super::verify_record::VerifyRecord;
use super::{AuthMethod, BoxFuture, CredentialProvider, Handle, Pending, ProviderError};
use crate::secret::{Identity, Secret};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
pub const NAME_PREFIX: &str = "테스트 ";

pub const PERSONAS: [(&str, &str); 8] = [
    (
        "verified-native",
        include_str!("../../../../fixtures/provider/verified-native.json"),
    ),
    (
        "verified-bilingual",
        include_str!("../../../../fixtures/provider/verified-bilingual.json"),
    ),
    (
        "openedu-staff",
        include_str!("../../../../fixtures/provider/openedu-staff.json"),
    ),
    (
        "unregistered-tutor",
        include_str!("../../../../fixtures/provider/unregistered-tutor.json"),
    ),
    (
        "expired-visa",
        include_str!("../../../../fixtures/provider/expired-visa.json"),
    ),
    (
        "seeker-verified",
        include_str!("../../../../fixtures/provider/seeker-verified.json"),
    ),
    (
        "cancel",
        include_str!("../../../../fixtures/provider/cancel.json"),
    ),
    (
        "timeout",
        include_str!("../../../../fixtures/provider/timeout.json"),
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Approval {
    Approve,
    Cancel,
    Never,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Approve,
    Cancel,
}

#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct Persona {
    #[allow(dead_code)]
    name: String,
    #[zeroize(skip)]
    approval: Approval,
    checks: PersonaChecks,
    open_edu_staff: bool,
}

#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct PersonaChecks {
    identity_flagged: Option<bool>,
    business_registration_flagged: Option<bool>,
    personal_tutor_registration_flagged: Option<bool>,
}

impl Persona {
    fn parse(text: &str) -> Result<Self, ProviderError> {
        serde_json::from_str(text).map_err(|_| ProviderError::Malformed { field: "fixture" })
    }

    fn verify_record(&self) -> VerifyRecord {
        VerifyRecord {
            identity_flagged: self.checks.identity_flagged,
            business_registration_flagged: self.checks.business_registration_flagged,
            personal_tutor_registration_flagged: self.checks.personal_tutor_registration_flagged,
            open_edu_staff: self.open_edu_staff,
        }
    }
}

struct Waiting {
    persona: Persona,
    decision: oneshot::Receiver<Decision>,
}

#[derive(Default)]
struct Sessions {
    next: u64,
    waiting: HashMap<Handle, Waiting>,
    phones: HashMap<Handle, oneshot::Sender<Decision>>,
    silent: HashMap<Handle, oneshot::Sender<Decision>>,
}

pub struct FakeProvider {
    timeout: Duration,
    seed: RandomState,
    personas: HashMap<String, String>,
    sessions: Mutex<Sessions>,
}

impl Default for FakeProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeProvider {
    pub fn new() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            seed: RandomState::new(),
            personas: PERSONAS
                .iter()
                .map(|(key, text)| ((*key).to_owned(), (*text).to_owned()))
                .collect(),
            sessions: Mutex::new(Sessions::default()),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_persona(mut self, key: &str, fixture: &str) -> Result<Self, ProviderError> {
        Persona::parse(fixture)?;
        self.personas.insert(key.to_owned(), fixture.to_owned());
        Ok(self)
    }

    pub fn approve(&self, handle: &Handle) -> bool {
        self.answer(handle, Decision::Approve)
    }

    pub fn cancel(&self, handle: &Handle) -> bool {
        self.answer(handle, Decision::Cancel)
    }

    fn answer(&self, handle: &Handle, decision: Decision) -> bool {
        let phone = self.sessions().phones.remove(handle);
        phone.is_some_and(|phone| phone.send(decision).is_ok())
    }

    fn sessions(&self) -> MutexGuard<'_, Sessions> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(&self, identity: &Identity) -> Result<Pending, ProviderError> {
        let key = identity
            .name
            .strip_prefix(NAME_PREFIX)
            .ok_or(ProviderError::NotFound)?;
        let text = self.personas.get(key).ok_or(ProviderError::NotFound)?;
        let persona = Persona::parse(text)?;
        let (phone, decision) = oneshot::channel();
        let approval = persona.approval;
        let mut sessions = self.sessions();
        sessions.next += 1;
        let handle = Handle::new(format!(
            "fake-{:016x}{:016x}",
            self.seed.hash_one((sessions.next, 0_u8)),
            self.seed.hash_one((sessions.next, 1_u8))
        ));
        sessions
            .waiting
            .insert(handle.clone(), Waiting { persona, decision });
        match approval {
            Approval::Approve => {
                sessions.phones.insert(handle.clone(), phone);
            }
            Approval::Cancel => {
                let _ = phone.send(Decision::Cancel);
            }
            Approval::Never => {
                sessions.silent.insert(handle.clone(), phone);
            }
        }
        Ok(Pending::new(handle))
    }

    async fn wait(&self, pending: Pending) -> Result<VerifyRecord, ProviderError> {
        let handle = pending.handle;
        let Waiting { persona, decision } = self
            .sessions()
            .waiting
            .remove(&handle)
            .ok_or(ProviderError::NotFound)?;
        let _forget = Forget {
            provider: self,
            handle: &handle,
        };
        let outcome = tokio::time::timeout(self.timeout, decision).await;
        match outcome {
            Ok(Ok(Decision::Approve)) => Ok(persona.verify_record()),
            Ok(Ok(Decision::Cancel)) | Ok(Err(_)) => Err(ProviderError::Cancelled),
            Err(_) => Err(ProviderError::TimedOut),
        }
    }
}

struct Forget<'a> {
    provider: &'a FakeProvider,
    handle: &'a Handle,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        let mut sessions = self.provider.sessions();
        sessions.phones.remove(self.handle);
        sessions.silent.remove(self.handle);
    }
}

impl CredentialProvider for FakeProvider {
    fn start<'a>(
        &'a self,
        identity: &'a Secret<Identity>,
        _method: AuthMethod,
    ) -> BoxFuture<'a, Result<Pending, ProviderError>> {
        Box::pin(async move { self.open(identity.expose()) })
    }

    fn fetch(&self, pending: Pending) -> BoxFuture<'_, Result<VerifyRecord, ProviderError>> {
        Box::pin(self.wait(pending))
    }
}

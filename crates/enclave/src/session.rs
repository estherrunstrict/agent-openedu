use std::collections::HashMap;
use std::time::{Duration, Instant};

use rand::Rng;
use tokio::sync::Mutex;

use crate::keys::EnclaveError;

pub const DEFAULT_MAX_SESSIONS: usize = 4096;
pub const DEFAULT_SESSION_TTL: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionId(String);

impl SessionId {
    pub fn random() -> Self {
        let mut bytes = [0u8; 16];
        rand::rng().fill_bytes(&mut bytes);
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Self(hex)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    Pending,
    Approved,
    Flagged,
    Cancelled,
}

struct Entry {
    state: SessionState,
    created_at: Instant,
}

pub struct SessionStore {
    max_sessions: usize,
    ttl: Duration,
    inner: Mutex<HashMap<SessionId, Entry>>,
}

impl SessionStore {
    pub fn new(max_sessions: usize, ttl: Duration) -> Self {
        Self {
            max_sessions,
            ttl,
            inner: Mutex::new(HashMap::new()),
        }
    }

    pub async fn create(&self) -> Result<SessionId, EnclaveError> {
        let mut map = self.inner.lock().await;
        map.retain(|_, v| v.created_at.elapsed() < self.ttl);
        if map.len() >= self.max_sessions {
            return Err(EnclaveError::CapacityExceeded);
        }
        let id = SessionId::random();
        map.insert(
            id.clone(),
            Entry {
                state: SessionState::Pending,
                created_at: Instant::now(),
            },
        );
        Ok(id)
    }

    pub async fn set_state(&self, id: &SessionId, state: SessionState) -> Result<(), EnclaveError> {
        let mut map = self.inner.lock().await;
        let entry = map.get_mut(id).ok_or(EnclaveError::NotFound)?;
        if entry.created_at.elapsed() >= self.ttl {
            map.remove(id);
            return Err(EnclaveError::Expired);
        }
        entry.state = state;
        Ok(())
    }

    pub async fn take(&self, id: &SessionId) -> Result<SessionState, EnclaveError> {
        let mut map = self.inner.lock().await;
        let entry = map.remove(id).ok_or(EnclaveError::NotFound)?;
        if entry.created_at.elapsed() >= self.ttl {
            return Err(EnclaveError::Expired);
        }
        Ok(entry.state)
    }
}

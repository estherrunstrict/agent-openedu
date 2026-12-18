pub mod fake;
pub mod verify_record;

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};

use crate::secret::{Identity, Secret};
pub use verify_record::VerifyRecord;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait CredentialProvider: Send + Sync {
    fn start<'a>(
        &'a self,
        identity: &'a Secret<Identity>,
        method: AuthMethod,
    ) -> BoxFuture<'a, Result<Pending, ProviderError>>;

    fn fetch(&self, pending: Pending) -> BoxFuture<'_, Result<VerifyRecord, ProviderError>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    Kakao,
    Naver,
    Pass,
    Toss,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Pending {
    handle: Handle,
}

impl Pending {
    pub(crate) fn new(handle: Handle) -> Self {
        Self { handle }
    }

    pub fn handle(&self) -> &Handle {
        &self.handle
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Handle(String);

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Handle(..)")
    }
}

impl Handle {
    pub(crate) fn new(id: String) -> Self {
        Self(id)
    }

    pub fn parse(id: &str) -> Option<Self> {
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        Some(Self(id.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderError {
    Cancelled,
    TimedOut,
    NotFound,
    Unavailable,
    Malformed { field: &'static str },
}

impl ProviderError {
    pub fn code(self) -> &'static str {
        match self {
            ProviderError::Cancelled => "cancelled",
            ProviderError::TimedOut => "timed_out",
            ProviderError::NotFound => "not_found",
            ProviderError::Unavailable => "unavailable",
            ProviderError::Malformed { .. } => "malformed",
        }
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderError::Malformed { field } => write!(f, "malformed: {field}"),
            other => f.write_str(other.code()),
        }
    }
}

impl std::error::Error for ProviderError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_print_only_code_and_field() {
        assert_eq!(ProviderError::Cancelled.to_string(), "cancelled");
        assert_eq!(
            ProviderError::Malformed { field: "fixture" }.to_string(),
            "malformed: fixture"
        );
    }
}

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use engine::{
    MatchError, MatchReport, PrivateAdvice, SeekerConstraints, TutorConstraints, evaluate_match,
};
use time::OffsetDateTime;
use zeroize::Zeroizing;

use super::repo::RoomId;
use super::state::{Disclosures, Side, VerificationLevel};

pub const MAX_INPUT_BYTES: usize = 16 * 1024;
pub const COMBINE_TIMEOUT: Duration = Duration::from_secs(5);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InputError {
    #[error("the input exceeds {MAX_INPUT_BYTES} bytes")]
    TooLarge,
    #[error("the input is not a valid constraint payload")]
    Invalid,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SeekerInput(SeekerConstraints);

impl SeekerInput {
    pub fn new(constraints: SeekerConstraints) -> Self {
        Self(constraints)
    }

    pub fn from_json(value: serde_json::Value) -> Result<Self, InputError> {
        serde_json::from_value(value)
            .map(Self)
            .map_err(|_| InputError::Invalid)
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self, InputError> {
        if bytes.len() > MAX_INPUT_BYTES {
            return Err(InputError::TooLarge);
        }
        serde_json::from_slice(bytes)
            .map(Self)
            .map_err(|_| InputError::Invalid)
    }

    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(serde_json::to_vec(&self.0).unwrap_or_default())
    }

    pub fn engine(&self) -> &SeekerConstraints {
        &self.0
    }
}

impl fmt::Debug for SeekerInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SeekerInput(..)")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct TutorInput(TutorConstraints);

impl TutorInput {
    pub fn new(constraints: TutorConstraints) -> Self {
        Self(constraints)
    }

    pub fn from_json(value: serde_json::Value) -> Result<Self, InputError> {
        serde_json::from_value(value)
            .map(Self)
            .map_err(|_| InputError::Invalid)
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self, InputError> {
        if bytes.len() > MAX_INPUT_BYTES {
            return Err(InputError::TooLarge);
        }
        serde_json::from_slice(bytes)
            .map(Self)
            .map_err(|_| InputError::Invalid)
    }

    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(serde_json::to_vec(&self.0).unwrap_or_default())
    }

    pub fn engine(&self) -> &TutorConstraints {
        &self.0
    }
}

impl fmt::Debug for TutorInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TutorInput(..)")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum SideInput {
    Seeker(Box<SeekerInput>),
    Tutor(Box<TutorInput>),
}

impl SideInput {
    pub fn side(&self) -> Side {
        match self {
            SideInput::Seeker(_) => Side::Seeker,
            SideInput::Tutor(_) => Side::Tutor,
        }
    }

    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        match self {
            SideInput::Seeker(input) => input.to_bytes(),
            SideInput::Tutor(input) => input.to_bytes(),
        }
    }
}

impl fmt::Debug for SideInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SideInput::Seeker(_) => f.write_str("SideInput::Seeker(..)"),
            SideInput::Tutor(_) => f.write_str("SideInput::Tutor(..)"),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Submission {
    pub level: VerificationLevel,
    pub input: SideInput,
}

impl Submission {
    pub fn seeker(level: VerificationLevel, input: SeekerInput) -> Self {
        Self {
            level,
            input: SideInput::Seeker(Box::new(input)),
        }
    }

    pub fn tutor(level: VerificationLevel, input: TutorInput) -> Self {
        Self {
            level,
            input: SideInput::Tutor(Box::new(input)),
        }
    }

    pub fn side(&self) -> Side {
        self.input.side()
    }

    pub(crate) fn to_seal_bytes(&self) -> Zeroizing<Vec<u8>> {
        self.input.to_bytes()
    }

    pub(crate) fn from_sealed_bytes(
        side: Side,
        level: &VerificationLevel,
        bytes: &[u8],
    ) -> Result<Self, String> {
        let input = match side {
            Side::Seeker => SideInput::Seeker(Box::new(
                SeekerInput::from_slice(bytes)
                    .map_err(|_| "waiting seeker input could not be decoded".to_owned())?,
            )),
            Side::Tutor => SideInput::Tutor(Box::new(
                TutorInput::from_slice(bytes)
                    .map_err(|_| "waiting tutor input could not be decoded".to_owned())?,
            )),
        };
        Ok(Self {
            level: level.clone(),
            input,
        })
    }
}

impl fmt::Debug for Submission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Submission({}, ..)", self.side())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckContext {
    pub room_id: RoomId,
    pub side: Side,
    pub now: OffsetDateTime,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ComputedMatch {
    pub report: MatchReport,
    pub seeker_private: PrivateAdvice,
    pub tutor_private: PrivateAdvice,
}

impl fmt::Debug for ComputedMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ComputedMatch(..)")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Outcome {
    Negotiate(ComputedMatch),
    Held {
        flagged: BTreeSet<Side>,
        disclosed: Vec<Side>,
        seeker_private: PrivateAdvice,
        tutor_private: PrivateAdvice,
    },
}

impl fmt::Debug for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Negotiate(_) => f.write_str("Outcome::Negotiate(..)"),
            Outcome::Held { .. } => f.write_str("Outcome::Held(..)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ComputeError {
    #[error("submission payload does not match the participating side")]
    SideMismatch,
    #[error("seeker and tutor verification check sets do not match")]
    CredentialChecksMismatch,
    #[error("match evaluation timed out")]
    TimedOut,
    #[error("match evaluation failed: {0}")]
    Other(&'static str),
}

impl From<MatchError> for ComputeError {
    fn from(err: MatchError) -> Self {
        match err {
            MatchError::CredentialChecksMismatch { .. } => ComputeError::CredentialChecksMismatch,
        }
    }
}

pub trait Compute: Send + Sync {
    fn check(
        &self,
        submission: &Submission,
        ctx: &CheckContext,
    ) -> Result<VerificationLevel, ComputeError>;

    fn compute<'a>(
        &'a self,
        seeker: &'a Submission,
        tutor: &'a Submission,
        disclosures: Disclosures,
    ) -> BoxFuture<'a, Result<Outcome, ComputeError>>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct EngineCompute;

impl EngineCompute {
    pub fn new() -> Self {
        Self
    }
}

impl Compute for EngineCompute {
    fn check(
        &self,
        submission: &Submission,
        ctx: &CheckContext,
    ) -> Result<VerificationLevel, ComputeError> {
        if submission.side() != ctx.side {
            return Err(ComputeError::SideMismatch);
        }
        Ok(submission.level.clone())
    }

    fn compute<'a>(
        &'a self,
        seeker: &'a Submission,
        tutor: &'a Submission,
        disclosures: Disclosures,
    ) -> BoxFuture<'a, Result<Outcome, ComputeError>> {
        let result = match (&seeker.input, &tutor.input) {
            (SideInput::Seeker(s), SideInput::Tutor(t)) => evaluate_match(s.engine(), t.engine())
                .map_err(ComputeError::from)
                .map(|out| {
                    let mut flagged = BTreeSet::new();
                    if !out.seeker_private.failed_checks.is_empty() {
                        flagged.insert(Side::Seeker);
                    }
                    if !out.tutor_private.failed_checks.is_empty() {
                        flagged.insert(Side::Tutor);
                    }
                    let has_undisclosed = flagged.iter().any(|side| !disclosures.for_side(*side));
                    if seeker.level.is_verified() && has_undisclosed {
                        let disclosed = flagged
                            .iter()
                            .copied()
                            .filter(|side| disclosures.for_side(*side))
                            .collect();
                        Outcome::Held {
                            flagged,
                            disclosed,
                            seeker_private: out.seeker_private,
                            tutor_private: out.tutor_private,
                        }
                    } else {
                        Outcome::Negotiate(ComputedMatch {
                            report: out.report,
                            seeker_private: out.seeker_private,
                            tutor_private: out.tutor_private,
                        })
                    }
                }),
            _ => Err(ComputeError::SideMismatch),
        };
        Box::pin(async move { result })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_input_does_not_quote_values_and_debug_is_redacted() {
        let bad = br#"{"max_budget_won": -9999999}"#;
        let err = SeekerInput::from_slice(bad).unwrap_err();
        assert_eq!(err, InputError::Invalid);
        assert!(!err.to_string().contains("9999999"));

        let oversized = vec![b' '; MAX_INPUT_BYTES + 1];
        assert_eq!(
            SeekerInput::from_slice(&oversized),
            Err(InputError::TooLarge)
        );
        assert_eq!(
            TutorInput::from_slice(&oversized),
            Err(InputError::TooLarge)
        );
    }
}

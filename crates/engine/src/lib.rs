#![forbid(unsafe_code)]

pub mod band;
pub mod match_eval;
pub mod rank;
pub mod taxonomy;
pub mod types;

pub use band::{FeeBand, FeeCompatibility, NARROWEST_FEE_BAND, coarse_fee, compare_fee_bands};
pub use match_eval::{
    EngineError, FitTier, MatchOutcome, MatchReport, PrivateAdvice, PublicTutorCard,
    SeekerConstraints, TutorConstraints, VerificationSummary, evaluate_match, project_public_card,
};
pub use rank::{RankedCandidate, SearchQuery, rank_candidates};
pub use taxonomy::{
    AnxietyBand, GoalTrack, LearnerArchetype, LearnerProfile, TutorArchetype, WtcBand,
};
pub use types::{
    AgeBand, CheckKind, CredentialChecks, DistrictBand, MAX_HOURLY_WON, Modality, SlotMask,
    TutorCategory, VerificationLevel, VerificationTrack, Won,
};

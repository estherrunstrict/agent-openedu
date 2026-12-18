#![forbid(unsafe_code)]

pub mod band;
pub mod match_eval;
pub mod rank;
pub mod taxonomy;
pub mod types;

pub use band::{FeeBand, FeeCompatibility, NARROWEST_FEE_BAND, coarse_fee};
pub use match_eval::{
    CurriculumFitBand, FitTier, MatchError, MatchOutcome, MatchReport, NegotiationGuidance,
    PrivateAdvice, PublicTutorCard, SeekerConstraints, TutorConstraints, VerificationSummary,
    evaluate_match, project_public_card,
};
pub use rank::{
    DiscoveryQuery, IndexedTutorCard, PUBLISHED_WEIGHTS, RankedCandidate, RankingWeights,
    VerificationBadge, rank_candidates,
};
pub use taxonomy::{
    AnxietyBand, DimensionScore, DimensionScores, GoalTrack, LearnerArchetype, LearnerProfile,
    TutorArchetype, WtcBand,
};
pub use types::{
    AgeBand, AvailabilityDensity, CheckKind, CheckStatus, CredentialChecks, DistrictBand,
    InputError, MAX_HOURLY_WON, Modality, SLOTS_PER_WEEK, SlotMask, Won,
};

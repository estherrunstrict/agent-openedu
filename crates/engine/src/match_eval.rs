use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::band::{FeeBand, FeeCompatibility, coarse_fee, compare_fee_bands};
use crate::taxonomy::{GoalTrack, LearnerProfile, TutorArchetype, archetype_fit_score};
use crate::types::{
    AgeBand, CredentialChecks, DistrictBand, Modality, SlotDensityBand, SlotMask, TutorCategory,
    VerificationLevel, VerificationTrack, Won,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    InvalidField(&'static str),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::InvalidField(field) => write!(f, "invalid field: {field}"),
        }
    }
}

impl std::error::Error for EngineError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeekerConstraints {
    pub max_budget_won: Won,
    pub learner: LearnerProfile,
    pub age_band: AgeBand,
    pub goal_track: GoalTrack,
    pub slot_mask: SlotMask,
    pub modality: Modality,
    pub district_band: DistrictBand,
    #[serde(default)]
    pub checks: CredentialChecks,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TutorConstraints {
    pub min_floor_won: Won,
    pub archetype: TutorArchetype,
    pub supported_tracks: Vec<GoalTrack>,
    pub supported_ages: Vec<AgeBand>,
    pub slot_mask: SlotMask,
    pub modality: Modality,
    pub district_band: DistrictBand,
    pub open_edu_affiliated: bool,
    pub verification_level: VerificationLevel,
    #[serde(default)]
    pub tutor_category: TutorCategory,
    #[serde(default)]
    pub checks: CredentialChecks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitTier {
    StrongFit,
    GoodFit,
    PartialFit,
    NoFit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurriculumFitBand {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationSummary {
    SelfDeclared,
    AllClear,
    PendingHold,
}

/// Shared banded report safe to expose to both parties and external agents.
/// Contains NO exact budget ceiling, NO exact rate floor, and NO per-party failure details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchReport {
    pub fit_tier: FitTier,
    pub fee_compatibility: FeeCompatibility,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_fee_band: Option<FeeBand>,
    pub overlapping_slot_count: u32,
    pub curriculum_fit_band: CurriculumFitBand,
    pub open_edu_affiliated: bool,
    pub verification_summary: VerificationSummary,
}

/// Private guidance returned only to its own party.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivateAdvice {
    pub own_fee_band: FeeBand,
    pub notes: Vec<String>,
    pub flagged_checks: BTreeSet<crate::types::CheckKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchOutcome {
    pub report: MatchReport,
    pub seeker_private: PrivateAdvice,
    pub tutor_private: PrivateAdvice,
}

/// Public card safe for directory listing and external A2A/MCP discovery.
/// Omits `min_floor_won` and exact open slot bitmask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicTutorCard {
    pub archetype: TutorArchetype,
    pub supported_tracks: Vec<GoalTrack>,
    pub supported_ages: Vec<AgeBand>,
    pub modality: Modality,
    pub district_band: DistrictBand,
    pub fee_band: FeeBand,
    pub slot_density: SlotDensityBand,
    pub open_edu_affiliated: bool,
    pub verification_badge: String,
    #[serde(default)]
    pub tutor_category: TutorCategory,
    #[serde(default)]
    pub verification_track: VerificationTrack,
}

fn verification_track_for(category: TutorCategory, level: &VerificationLevel) -> VerificationTrack {
    if !level.is_verified() {
        return VerificationTrack::SelfDeclared;
    }
    match category {
        TutorCategory::KoreanNational => VerificationTrack::DomesticVerified,
        TutorCategory::ForeignResidentKorea => VerificationTrack::ForeignResidentVerified,
        TutorCategory::OverseasForeign => VerificationTrack::OverseasVerified,
    }
}

pub fn project_public_card(tutor: &TutorConstraints) -> Result<PublicTutorCard, EngineError> {
    tutor
        .min_floor_won
        .validate("min_floor_won")
        .map_err(EngineError::InvalidField)?;
    if tutor.tutor_category == TutorCategory::OverseasForeign && tutor.modality != Modality::Online
    {
        return Err(EngineError::InvalidField(
            "overseas_foreign tutors must use online modality",
        ));
    }

    Ok(PublicTutorCard {
        archetype: tutor.archetype,
        supported_tracks: tutor.supported_tracks.clone(),
        supported_ages: tutor.supported_ages.clone(),
        modality: tutor.modality,
        district_band: tutor.district_band,
        fee_band: coarse_fee(tutor.min_floor_won),
        slot_density: tutor.slot_mask.density_band(),
        open_edu_affiliated: tutor.open_edu_affiliated,
        verification_badge: tutor.verification_level.label().to_string(),
        tutor_category: tutor.tutor_category,
        verification_track: verification_track_for(tutor.tutor_category, &tutor.verification_level),
    })
}

/// Pure, deterministic match evaluator.
/// `open_edu_affiliated` is passed through transparently and NEVER affects scoring.
pub fn evaluate_match(
    seeker: &SeekerConstraints,
    tutor: &TutorConstraints,
) -> Result<MatchOutcome, EngineError> {
    seeker
        .max_budget_won
        .validate("max_budget_won")
        .map_err(EngineError::InvalidField)?;
    tutor
        .min_floor_won
        .validate("min_floor_won")
        .map_err(EngineError::InvalidField)?;
    seeker
        .learner
        .validate()
        .map_err(EngineError::InvalidField)?;

    let (fee_compatibility, suggested_fee_band) =
        compare_fee_bands(seeker.max_budget_won, tutor.min_floor_won);
    let overlapping_slot_count = seeker.slot_mask.overlap_count(tutor.slot_mask);
    let modality_ok = seeker.modality.compatible_with(tutor.modality);
    let district_ok = seeker.modality == Modality::Online
        || tutor.modality == Modality::Online
        || seeker.district_band == DistrictBand::AnyOnline
        || tutor.district_band == DistrictBand::AnyOnline
        || seeker.district_band == tutor.district_band;
    let track_ok = tutor.supported_tracks.contains(&seeker.goal_track);
    let age_ok = tutor.supported_ages.contains(&seeker.age_band);
    let archetype_score = archetype_fit_score(&seeker.learner, tutor.archetype);

    let curriculum_fit_band = match (track_ok, age_ok, archetype_score) {
        (true, true, s) if s >= 85 => CurriculumFitBand::High,
        (true, true, _) => CurriculumFitBand::Medium,
        _ => CurriculumFitBand::Low,
    };

    let verification_summary = match tutor.verification_level {
        VerificationLevel::SelfDeclared => VerificationSummary::SelfDeclared,
        VerificationLevel::Verified { .. } => {
            if seeker.checks.flagged.is_empty() && tutor.checks.flagged.is_empty() {
                VerificationSummary::AllClear
            } else {
                VerificationSummary::PendingHold
            }
        }
    };

    let fit_tier = if overlapping_slot_count == 0
        || !modality_ok
        || !district_ok
        || fee_compatibility == FeeCompatibility::OutOfRange
    {
        FitTier::NoFit
    } else if curriculum_fit_band == CurriculumFitBand::High
        && fee_compatibility == FeeCompatibility::StrongOverlap
        && overlapping_slot_count >= 2
    {
        FitTier::StrongFit
    } else if matches!(
        fee_compatibility,
        FeeCompatibility::StrongOverlap | FeeCompatibility::TightOverlap
    ) && track_ok
        && age_ok
    {
        FitTier::GoodFit
    } else {
        FitTier::PartialFit
    };

    let mut seeker_notes = Vec::new();
    let mut tutor_notes = Vec::new();

    if overlapping_slot_count == 0 {
        seeker_notes.push("No overlapping weekly slots found.".to_string());
        tutor_notes.push("No overlapping weekly slots found.".to_string());
    }
    if fee_compatibility == FeeCompatibility::OutOfRange {
        seeker_notes.push("Hourly budget band is below this tutor's fee band.".to_string());
        tutor_notes.push("Lead budget band is below your minimum fee band.".to_string());
    }
    if !seeker.checks.flagged.is_empty() {
        seeker_notes.push("One or more verification checks need your private review.".to_string());
    }
    if !tutor.checks.flagged.is_empty() {
        tutor_notes.push("One or more verification checks need your private review.".to_string());
    }

    Ok(MatchOutcome {
        report: MatchReport {
            fit_tier,
            fee_compatibility,
            suggested_fee_band,
            overlapping_slot_count,
            curriculum_fit_band,
            open_edu_affiliated: tutor.open_edu_affiliated,
            verification_summary,
        },
        seeker_private: PrivateAdvice {
            own_fee_band: coarse_fee(seeker.max_budget_won),
            notes: seeker_notes,
            flagged_checks: seeker.checks.flagged.clone(),
        },
        tutor_private: PrivateAdvice {
            own_fee_band: coarse_fee(tutor.min_floor_won),
            notes: tutor_notes,
            flagged_checks: tutor.checks.flagged.clone(),
        },
    })
}

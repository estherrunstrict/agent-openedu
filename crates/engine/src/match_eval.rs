use std::fmt;

use serde::{Deserialize, Serialize};

use crate::band::{FeeBand, FeeCompatibility, coarse_fee, evaluate_fee};
use crate::taxonomy::{
    DimensionScores, GoalTrack, LearnerArchetype, LearnerProfile, TutorArchetype,
};
use crate::types::{
    AgeBand, AvailabilityDensity, CheckKind, CheckStatus, CredentialChecks, DistrictBand, Modality,
    SlotMask, Won,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeekerConstraints {
    pub max_budget_won: Won,
    pub learner_profile: LearnerProfile,
    pub goal_track: GoalTrack,
    pub slot_mask: SlotMask,
    pub modality: Modality,
    pub district_band: DistrictBand,
    pub age_band: AgeBand,
    pub credential_checks: CredentialChecks,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TutorConstraints {
    pub min_floor_won: Won,
    pub tutor_archetype: TutorArchetype,
    pub supported_tracks: Vec<GoalTrack>,
    pub supported_age_bands: Vec<AgeBand>,
    pub slot_mask: SlotMask,
    pub modality: Modality,
    pub district_band: DistrictBand,
    pub open_edu_affiliated: bool,
    pub credential_checks: CredentialChecks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitTier {
    StrongFit,
    GoodFit,
    PartialFit,
    NoFit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurriculumFitBand {
    Strong,
    Good,
    Partial,
    NoMatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationSummary {
    pub checked: Vec<CheckKind>,
    pub all_clear: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchReport {
    pub fit_tier: FitTier,
    pub fee_compatibility: FeeCompatibility,
    pub suggested_fee_band: Option<FeeBand>,
    pub overlapping_slot_count: u16,
    pub curriculum_fit_band: CurriculumFitBand,
    pub open_edu_affiliated: bool,
    pub verification_summary: VerificationSummary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NegotiationGuidance {
    ReadyToPropose,
    NarrowMargin,
    AdjustFeeExpectation,
    NoScheduleOverlap,
    NoScopeMatch,
    ResolveVerificationHold,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivateAdvice {
    pub own_fee_band: FeeBand,
    pub negotiation_guidance: NegotiationGuidance,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_checks: Vec<CheckKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchOutcome {
    pub report: MatchReport,
    pub seeker_private: PrivateAdvice,
    pub tutor_private: PrivateAdvice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicTutorCard {
    pub tutor_archetype: TutorArchetype,
    pub supported_tracks: Vec<GoalTrack>,
    pub supported_age_bands: Vec<AgeBand>,
    pub modality: Modality,
    pub district_band: DistrictBand,
    pub fee_band: FeeBand,
    pub availability_density: AvailabilityDensity,
    pub open_edu_affiliated: bool,
    pub verification_checked: Vec<CheckKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchError {
    CredentialChecksMismatch { differ: Vec<CheckKind> },
}

impl fmt::Display for MatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MatchError::CredentialChecksMismatch { differ } => {
                let names: Vec<String> = differ.iter().map(ToString::to_string).collect();
                write!(
                    f,
                    "seeker and tutor credential check sets differ on: {}",
                    names.join(", ")
                )
            }
        }
    }
}

impl std::error::Error for MatchError {}

pub fn evaluate_match(
    seeker: &SeekerConstraints,
    tutor: &TutorConstraints,
) -> Result<MatchOutcome, MatchError> {
    let verification_summary =
        verify_symmetric_checks(&seeker.credential_checks, &tutor.credential_checks)?;

    let (fee_compatibility, suggested_fee_band) =
        evaluate_fee(seeker.max_budget_won, tutor.min_floor_won);
    let overlapping_slot_count = seeker.slot_mask.overlap_count(tutor.slot_mask);
    let modality_ok = modalities_compatible(
        seeker.modality,
        seeker.district_band,
        tutor.modality,
        tutor.district_band,
    );
    let track_supported = tutor.supported_tracks.contains(&seeker.goal_track);
    let age_supported = tutor.supported_age_bands.contains(&seeker.age_band);

    let curriculum_fit_band = if track_supported && age_supported {
        curriculum_fit(
            &seeker.learner_profile,
            seeker.goal_track,
            tutor.tutor_archetype,
        )
    } else {
        CurriculumFitBand::NoMatch
    };

    let fit_tier = compute_fit_tier(
        overlapping_slot_count,
        modality_ok,
        curriculum_fit_band,
        fee_compatibility,
    );

    let report = MatchReport {
        fit_tier,
        fee_compatibility,
        suggested_fee_band,
        overlapping_slot_count,
        curriculum_fit_band,
        open_edu_affiliated: tutor.open_edu_affiliated,
        verification_summary,
    };

    let seeker_failed = seeker.credential_checks.failed();
    let tutor_failed = tutor.credential_checks.failed();

    let seeker_private = PrivateAdvice {
        own_fee_band: coarse_fee(seeker.max_budget_won),
        negotiation_guidance: guidance_for(
            &seeker_failed,
            overlapping_slot_count,
            modality_ok && track_supported && age_supported,
            fee_compatibility,
        ),
        failed_checks: seeker_failed,
    };

    let tutor_private = PrivateAdvice {
        own_fee_band: coarse_fee(tutor.min_floor_won),
        negotiation_guidance: guidance_for(
            &tutor_failed,
            overlapping_slot_count,
            modality_ok && track_supported && age_supported,
            fee_compatibility,
        ),
        failed_checks: tutor_failed,
    };

    Ok(MatchOutcome {
        report,
        seeker_private,
        tutor_private,
    })
}

pub fn project_public_card(tutor: &TutorConstraints) -> PublicTutorCard {
    let mut supported_tracks = tutor.supported_tracks.clone();
    supported_tracks.sort_unstable();
    supported_tracks.dedup();

    let mut supported_age_bands = tutor.supported_age_bands.clone();
    supported_age_bands.sort_unstable();
    supported_age_bands.dedup();

    PublicTutorCard {
        tutor_archetype: tutor.tutor_archetype,
        supported_tracks,
        supported_age_bands,
        modality: tutor.modality,
        district_band: tutor.district_band,
        fee_band: coarse_fee(tutor.min_floor_won),
        availability_density: tutor.slot_mask.availability_density(),
        open_edu_affiliated: tutor.open_edu_affiliated,
        verification_checked: tutor.credential_checks.checked(),
    }
}

fn verify_symmetric_checks(
    seeker: &CredentialChecks,
    tutor: &CredentialChecks,
) -> Result<VerificationSummary, MatchError> {
    let checked = seeker.checked();
    if checked != tutor.checked() {
        let differ = CheckKind::ALL
            .into_iter()
            .filter(|kind| {
                (seeker.get(*kind) == CheckStatus::NotChecked)
                    != (tutor.get(*kind) == CheckStatus::NotChecked)
            })
            .collect();
        return Err(MatchError::CredentialChecksMismatch { differ });
    }
    let all_clear = seeker.failed().is_empty() && tutor.failed().is_empty();
    Ok(VerificationSummary { checked, all_clear })
}

fn modalities_compatible(
    seeker_mod: Modality,
    seeker_district: DistrictBand,
    tutor_mod: Modality,
    tutor_district: DistrictBand,
) -> bool {
    match (seeker_mod, tutor_mod) {
        (Modality::Online, Modality::Online)
        | (Modality::Online, Modality::Hybrid)
        | (Modality::Hybrid, Modality::Online)
        | (Modality::Hybrid, Modality::Hybrid) => true,
        (Modality::Online, Modality::InPerson) | (Modality::InPerson, Modality::Online) => false,
        (Modality::InPerson, Modality::InPerson)
        | (Modality::InPerson, Modality::Hybrid)
        | (Modality::Hybrid, Modality::InPerson) => {
            seeker_district != DistrictBand::OnlineOnly
                && tutor_district != DistrictBand::OnlineOnly
                && seeker_district == tutor_district
        }
    }
}

fn curriculum_fit(
    learner: &LearnerProfile,
    track: GoalTrack,
    tutor: TutorArchetype,
) -> CurriculumFitBand {
    let score = archetype_affinity(learner.archetype, tutor)
        + track_affinity(track, tutor)
        + dimension_affinity(&learner.dimensions, tutor);
    if score >= 85 {
        CurriculumFitBand::Strong
    } else if score >= 65 {
        CurriculumFitBand::Good
    } else {
        CurriculumFitBand::Partial
    }
}

const fn archetype_affinity(learner: LearnerArchetype, tutor: TutorArchetype) -> u16 {
    match (learner, tutor) {
        (LearnerArchetype::IdealCommunicator, TutorArchetype::TypeBAcademic) => 40,
        (LearnerArchetype::IdealCommunicator, TutorArchetype::TypeCMentoring) => 30,
        (LearnerArchetype::IdealCommunicator, TutorArchetype::TypeAWarm) => 25,

        (LearnerArchetype::ConfidentLearner, TutorArchetype::TypeBAcademic) => 40,
        (LearnerArchetype::ConfidentLearner, TutorArchetype::TypeCMentoring) => 35,
        (LearnerArchetype::ConfidentLearner, TutorArchetype::TypeAWarm) => 30,

        (LearnerArchetype::RelaxedObserver, TutorArchetype::TypeAWarm) => 40,
        (LearnerArchetype::RelaxedObserver, TutorArchetype::TypeCMentoring) => 35,
        (LearnerArchetype::RelaxedObserver, TutorArchetype::TypeBAcademic) => 20,

        (LearnerArchetype::BraveChallenger, TutorArchetype::TypeCMentoring) => 40,
        (LearnerArchetype::BraveChallenger, TutorArchetype::TypeBAcademic) => 35,
        (LearnerArchetype::BraveChallenger, TutorArchetype::TypeAWarm) => 30,

        (LearnerArchetype::CautiousParticipant, TutorArchetype::TypeCMentoring) => 40,
        (LearnerArchetype::CautiousParticipant, TutorArchetype::TypeAWarm) => 35,
        (LearnerArchetype::CautiousParticipant, TutorArchetype::TypeBAcademic) => 25,

        (LearnerArchetype::HesitantLearner, TutorArchetype::TypeAWarm) => 40,
        (LearnerArchetype::HesitantLearner, TutorArchetype::TypeCMentoring) => 35,
        (LearnerArchetype::HesitantLearner, TutorArchetype::TypeBAcademic) => 20,

        (LearnerArchetype::StrugglingWarrior, TutorArchetype::TypeCMentoring) => 40,
        (LearnerArchetype::StrugglingWarrior, TutorArchetype::TypeAWarm) => 35,
        (LearnerArchetype::StrugglingWarrior, TutorArchetype::TypeBAcademic) => 20,

        (LearnerArchetype::SupportNeededLearner, TutorArchetype::TypeAWarm) => 40,
        (LearnerArchetype::SupportNeededLearner, TutorArchetype::TypeCMentoring) => 40,
        (LearnerArchetype::SupportNeededLearner, TutorArchetype::TypeBAcademic) => 15,
    }
}

const fn track_affinity(track: GoalTrack, tutor: TutorArchetype) -> u16 {
    match (track, tutor) {
        (GoalTrack::FluencyFirst, TutorArchetype::TypeAWarm) => 35,
        (GoalTrack::FluencyFirst, TutorArchetype::TypeCMentoring) => 30,
        (GoalTrack::FluencyFirst, TutorArchetype::TypeBAcademic) => 20,

        (GoalTrack::AcademicLearner, TutorArchetype::TypeBAcademic) => 35,
        (GoalTrack::AcademicLearner, TutorArchetype::TypeCMentoring) => 30,
        (GoalTrack::AcademicLearner, TutorArchetype::TypeAWarm) => 15,

        (GoalTrack::Balanced, TutorArchetype::TypeCMentoring) => 35,
        (GoalTrack::Balanced, TutorArchetype::TypeAWarm) => 30,
        (GoalTrack::Balanced, TutorArchetype::TypeBAcademic) => 30,

        (GoalTrack::DaechiLevelTest, TutorArchetype::TypeBAcademic) => 35,
        (GoalTrack::DaechiLevelTest, TutorArchetype::TypeCMentoring) => 25,
        (GoalTrack::DaechiLevelTest, TutorArchetype::TypeAWarm) => 15,

        (GoalTrack::BusinessConversation, TutorArchetype::TypeBAcademic) => 35,
        (GoalTrack::BusinessConversation, TutorArchetype::TypeCMentoring) => 30,
        (GoalTrack::BusinessConversation, TutorArchetype::TypeAWarm) => 25,

        (GoalTrack::Presentation, TutorArchetype::TypeBAcademic) => 35,
        (GoalTrack::Presentation, TutorArchetype::TypeCMentoring) => 30,
        (GoalTrack::Presentation, TutorArchetype::TypeAWarm) => 20,

        (GoalTrack::ToeicSpeaking, TutorArchetype::TypeBAcademic) => 35,
        (GoalTrack::ToeicSpeaking, TutorArchetype::TypeAWarm) => 25,
        (GoalTrack::ToeicSpeaking, TutorArchetype::TypeCMentoring) => 25,

        (GoalTrack::Opic, TutorArchetype::TypeAWarm) => 35,
        (GoalTrack::Opic, TutorArchetype::TypeBAcademic) => 30,
        (GoalTrack::Opic, TutorArchetype::TypeCMentoring) => 25,
    }
}

const fn dimension_affinity(dimensions: &DimensionScores, tutor: TutorArchetype) -> u16 {
    let total = match tutor {
        TutorArchetype::TypeAWarm => {
            dimensions.expression.get()
                + dimensions.creative.get()
                + (6 - dimensions.resilience.get())
        }
        TutorArchetype::TypeBAcademic => {
            dimensions.logical.get() + dimensions.inquiry.get() + dimensions.resilience.get()
        }
        TutorArchetype::TypeCMentoring => {
            dimensions.inquiry.get() + dimensions.resilience.get() + dimensions.expression.get()
        }
    };
    if total >= 12 {
        25
    } else if total >= 9 {
        18
    } else {
        10
    }
}

const fn compute_fit_tier(
    overlapping_slot_count: u16,
    modality_ok: bool,
    curriculum_fit_band: CurriculumFitBand,
    fee_compatibility: FeeCompatibility,
) -> FitTier {
    if overlapping_slot_count == 0
        || !modality_ok
        || matches!(curriculum_fit_band, CurriculumFitBand::NoMatch)
        || matches!(fee_compatibility, FeeCompatibility::OutOfRange)
    {
        return FitTier::NoFit;
    }

    if matches!(fee_compatibility, FeeCompatibility::SmallGap) {
        return FitTier::PartialFit;
    }

    if matches!(curriculum_fit_band, CurriculumFitBand::Strong)
        && matches!(fee_compatibility, FeeCompatibility::StrongOverlap)
        && overlapping_slot_count >= 3
    {
        FitTier::StrongFit
    } else if matches!(
        curriculum_fit_band,
        CurriculumFitBand::Strong | CurriculumFitBand::Good
    ) && overlapping_slot_count >= 2
    {
        FitTier::GoodFit
    } else {
        FitTier::PartialFit
    }
}

fn guidance_for(
    own_failed_checks: &[CheckKind],
    overlapping_slot_count: u16,
    scope_ok: bool,
    fee_compatibility: FeeCompatibility,
) -> NegotiationGuidance {
    if !own_failed_checks.is_empty() {
        return NegotiationGuidance::ResolveVerificationHold;
    }
    if overlapping_slot_count == 0 {
        return NegotiationGuidance::NoScheduleOverlap;
    }
    if !scope_ok {
        return NegotiationGuidance::NoScopeMatch;
    }
    match fee_compatibility {
        FeeCompatibility::StrongOverlap => NegotiationGuidance::ReadyToPropose,
        FeeCompatibility::TightOverlap => NegotiationGuidance::NarrowMargin,
        FeeCompatibility::SmallGap | FeeCompatibility::OutOfRange => {
            NegotiationGuidance::AdjustFeeExpectation
        }
    }
}

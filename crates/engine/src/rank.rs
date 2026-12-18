use std::fmt;

use serde::{Deserialize, Serialize};

use crate::band::FeeBand;
use crate::match_eval::PublicTutorCard;
use crate::taxonomy::{GoalTrack, LearnerArchetype, TutorArchetype};
use crate::types::{AgeBand, AvailabilityDensity, DistrictBand, Modality, Won};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationBadge {
    SelfDeclared,
    Verified,
}

impl VerificationBadge {
    pub const ALL: [Self; 2] = [Self::SelfDeclared, Self::Verified];
}

impl fmt::Display for VerificationBadge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SelfDeclared => "self_declared",
            Self::Verified => "verified",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RankingWeights {
    pub goal_track_supported: u16,
    pub goal_track_archetype_primary: u16,
    pub goal_track_archetype_secondary: u16,
    pub goal_track_archetype_tertiary: u16,
    pub learner_archetype_strong: u16,
    pub learner_archetype_good: u16,
    pub learner_archetype_moderate: u16,
    pub learner_archetype_low: u16,
    pub modality_exact: u16,
    pub modality_compatible: u16,
    pub district_exact: u16,
    pub fee_strong_overlap: u16,
    pub fee_tight_overlap: u16,
    pub density_wide: u16,
    pub density_open: u16,
    pub density_moderate: u16,
    pub density_limited: u16,
    pub verification_verified: u16,
}

pub const PUBLISHED_WEIGHTS: RankingWeights = RankingWeights {
    goal_track_supported: 20,
    goal_track_archetype_primary: 5,
    goal_track_archetype_secondary: 3,
    goal_track_archetype_tertiary: 1,
    learner_archetype_strong: 25,
    learner_archetype_good: 20,
    learner_archetype_moderate: 15,
    learner_archetype_low: 10,
    modality_exact: 12,
    modality_compatible: 9,
    district_exact: 8,
    fee_strong_overlap: 15,
    fee_tight_overlap: 10,
    density_wide: 10,
    density_open: 8,
    density_moderate: 5,
    density_limited: 2,
    verification_verified: 5,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryQuery {
    #[serde(default)]
    pub goal_track: Option<GoalTrack>,
    #[serde(default)]
    pub learner_archetype: Option<LearnerArchetype>,
    #[serde(default)]
    pub age_band: Option<AgeBand>,
    #[serde(default)]
    pub modality: Option<Modality>,
    #[serde(default)]
    pub district_band: Option<DistrictBand>,
    #[serde(default)]
    pub max_fee_band_won: Option<Won>,
    #[serde(default)]
    pub min_density: Option<AvailabilityDensity>,
    #[serde(default)]
    pub verified_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexedTutorCard {
    pub tutor_id: String,
    pub card: PublicTutorCard,
    pub verification_badge: VerificationBadge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RankedCandidate {
    pub tutor_id: String,
    pub score: u16,
    pub card: PublicTutorCard,
    pub verification_badge: VerificationBadge,
}

// Excludes open_edu_affiliated by construction so affiliation can never influence filtering or score (decision 8).
struct ScoringInput<'a> {
    tutor_archetype: TutorArchetype,
    supported_tracks: &'a [GoalTrack],
    supported_age_bands: &'a [AgeBand],
    modality: Modality,
    district_band: DistrictBand,
    fee_band: FeeBand,
    availability_density: AvailabilityDensity,
    verification_badge: VerificationBadge,
}

pub fn rank_candidates(query: &DiscoveryQuery, cards: &[IndexedTutorCard]) -> Vec<RankedCandidate> {
    let mut ranked: Vec<RankedCandidate> = cards
        .iter()
        .filter_map(|indexed| {
            let input = ScoringInput {
                tutor_archetype: indexed.card.tutor_archetype,
                supported_tracks: &indexed.card.supported_tracks,
                supported_age_bands: &indexed.card.supported_age_bands,
                modality: indexed.card.modality,
                district_band: indexed.card.district_band,
                fee_band: indexed.card.fee_band,
                availability_density: indexed.card.availability_density,
                verification_badge: indexed.verification_badge,
            };
            let score = score_candidate(query, &input)?;
            Some(RankedCandidate {
                tutor_id: indexed.tutor_id.clone(),
                score,
                card: indexed.card.clone(),
                verification_badge: indexed.verification_badge,
            })
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.tutor_id.cmp(&b.tutor_id))
    });
    ranked
}

fn score_candidate(query: &DiscoveryQuery, input: &ScoringInput<'_>) -> Option<u16> {
    if query.verified_only && input.verification_badge != VerificationBadge::Verified {
        return None;
    }

    if let Some(age_band) = query.age_band
        && !input.supported_age_bands.contains(&age_band)
    {
        return None;
    }

    if let Some(min_density) = query.min_density
        && input.availability_density < min_density
    {
        return None;
    }

    let track_score = match query.goal_track {
        Some(track) => {
            if !input.supported_tracks.contains(&track) {
                return None;
            }
            PUBLISHED_WEIGHTS.goal_track_supported
                + track_archetype_bonus(track, input.tutor_archetype)
        }
        None => 0,
    };

    let archetype_score = match query.learner_archetype {
        Some(learner) => learner_archetype_score(learner, input.tutor_archetype),
        None => 0,
    };

    let modality_score = match query.modality {
        Some(req_mod) => modality_compatibility_score(req_mod, input.modality)?,
        None => 0,
    };

    let district_score = match query.district_band {
        Some(req_district) => {
            if input.district_band != req_district {
                return None;
            }
            if query.modality == Some(Modality::InPerson)
                && req_district == DistrictBand::OnlineOnly
            {
                return None;
            }
            PUBLISHED_WEIGHTS.district_exact
        }
        None => 0,
    };

    let fee_score = match query.max_fee_band_won {
        Some(max_won) => {
            if input.fee_band.min_won > max_won {
                return None;
            }
            if input.fee_band.max_won <= max_won {
                PUBLISHED_WEIGHTS.fee_strong_overlap
            } else {
                PUBLISHED_WEIGHTS.fee_tight_overlap
            }
        }
        None => 0,
    };

    let density_score = density_score(input.availability_density);
    let badge_score = match input.verification_badge {
        VerificationBadge::Verified => PUBLISHED_WEIGHTS.verification_verified,
        VerificationBadge::SelfDeclared => 0,
    };

    Some(
        track_score
            + archetype_score
            + modality_score
            + district_score
            + fee_score
            + density_score
            + badge_score,
    )
}

const fn modality_compatibility_score(requested: Modality, offered: Modality) -> Option<u16> {
    match (requested, offered) {
        (Modality::Online, Modality::Online)
        | (Modality::InPerson, Modality::InPerson)
        | (Modality::Hybrid, Modality::Hybrid) => Some(PUBLISHED_WEIGHTS.modality_exact),
        (Modality::Online, Modality::Hybrid)
        | (Modality::InPerson, Modality::Hybrid)
        | (Modality::Hybrid, Modality::Online)
        | (Modality::Hybrid, Modality::InPerson) => Some(PUBLISHED_WEIGHTS.modality_compatible),
        (Modality::Online, Modality::InPerson) | (Modality::InPerson, Modality::Online) => None,
    }
}

const fn density_score(density: AvailabilityDensity) -> u16 {
    match density {
        AvailabilityDensity::Wide => PUBLISHED_WEIGHTS.density_wide,
        AvailabilityDensity::Open => PUBLISHED_WEIGHTS.density_open,
        AvailabilityDensity::Moderate => PUBLISHED_WEIGHTS.density_moderate,
        AvailabilityDensity::Limited => PUBLISHED_WEIGHTS.density_limited,
        AvailabilityDensity::None => 0,
    }
}

const fn track_archetype_bonus(track: GoalTrack, tutor: TutorArchetype) -> u16 {
    let w = PUBLISHED_WEIGHTS;
    match (track, tutor) {
        (GoalTrack::FluencyFirst, TutorArchetype::TypeAWarm) => w.goal_track_archetype_primary,
        (GoalTrack::FluencyFirst, TutorArchetype::TypeCMentoring) => {
            w.goal_track_archetype_secondary
        }
        (GoalTrack::FluencyFirst, TutorArchetype::TypeBAcademic) => w.goal_track_archetype_tertiary,

        (GoalTrack::AcademicLearner, TutorArchetype::TypeBAcademic) => {
            w.goal_track_archetype_primary
        }
        (GoalTrack::AcademicLearner, TutorArchetype::TypeCMentoring) => {
            w.goal_track_archetype_secondary
        }
        (GoalTrack::AcademicLearner, TutorArchetype::TypeAWarm) => w.goal_track_archetype_tertiary,

        (GoalTrack::Balanced, TutorArchetype::TypeCMentoring) => w.goal_track_archetype_primary,
        (GoalTrack::Balanced, TutorArchetype::TypeAWarm) => w.goal_track_archetype_secondary,
        (GoalTrack::Balanced, TutorArchetype::TypeBAcademic) => w.goal_track_archetype_secondary,

        (GoalTrack::DaechiLevelTest, TutorArchetype::TypeBAcademic) => {
            w.goal_track_archetype_primary
        }
        (GoalTrack::DaechiLevelTest, TutorArchetype::TypeCMentoring) => {
            w.goal_track_archetype_secondary
        }
        (GoalTrack::DaechiLevelTest, TutorArchetype::TypeAWarm) => w.goal_track_archetype_tertiary,

        (GoalTrack::BusinessConversation, TutorArchetype::TypeBAcademic) => {
            w.goal_track_archetype_primary
        }
        (GoalTrack::BusinessConversation, TutorArchetype::TypeCMentoring) => {
            w.goal_track_archetype_secondary
        }
        (GoalTrack::BusinessConversation, TutorArchetype::TypeAWarm) => {
            w.goal_track_archetype_tertiary
        }

        (GoalTrack::Presentation, TutorArchetype::TypeBAcademic) => w.goal_track_archetype_primary,
        (GoalTrack::Presentation, TutorArchetype::TypeCMentoring) => {
            w.goal_track_archetype_secondary
        }
        (GoalTrack::Presentation, TutorArchetype::TypeAWarm) => w.goal_track_archetype_tertiary,

        (GoalTrack::ToeicSpeaking, TutorArchetype::TypeBAcademic) => w.goal_track_archetype_primary,
        (GoalTrack::ToeicSpeaking, TutorArchetype::TypeAWarm) => w.goal_track_archetype_secondary,
        (GoalTrack::ToeicSpeaking, TutorArchetype::TypeCMentoring) => {
            w.goal_track_archetype_secondary
        }

        (GoalTrack::Opic, TutorArchetype::TypeAWarm) => w.goal_track_archetype_primary,
        (GoalTrack::Opic, TutorArchetype::TypeBAcademic) => w.goal_track_archetype_secondary,
        (GoalTrack::Opic, TutorArchetype::TypeCMentoring) => w.goal_track_archetype_tertiary,
    }
}

const fn learner_archetype_score(learner: LearnerArchetype, tutor: TutorArchetype) -> u16 {
    let w = PUBLISHED_WEIGHTS;
    match (learner, tutor) {
        (LearnerArchetype::IdealCommunicator, TutorArchetype::TypeBAcademic) => {
            w.learner_archetype_strong
        }
        (LearnerArchetype::IdealCommunicator, TutorArchetype::TypeCMentoring) => {
            w.learner_archetype_moderate
        }
        (LearnerArchetype::IdealCommunicator, TutorArchetype::TypeAWarm) => w.learner_archetype_low,

        (LearnerArchetype::ConfidentLearner, TutorArchetype::TypeBAcademic) => {
            w.learner_archetype_strong
        }
        (LearnerArchetype::ConfidentLearner, TutorArchetype::TypeCMentoring) => {
            w.learner_archetype_good
        }
        (LearnerArchetype::ConfidentLearner, TutorArchetype::TypeAWarm) => {
            w.learner_archetype_moderate
        }

        (LearnerArchetype::RelaxedObserver, TutorArchetype::TypeAWarm) => {
            w.learner_archetype_strong
        }
        (LearnerArchetype::RelaxedObserver, TutorArchetype::TypeCMentoring) => {
            w.learner_archetype_good
        }
        (LearnerArchetype::RelaxedObserver, TutorArchetype::TypeBAcademic) => {
            w.learner_archetype_low
        }

        (LearnerArchetype::BraveChallenger, TutorArchetype::TypeCMentoring) => {
            w.learner_archetype_strong
        }
        (LearnerArchetype::BraveChallenger, TutorArchetype::TypeBAcademic) => {
            w.learner_archetype_good
        }
        (LearnerArchetype::BraveChallenger, TutorArchetype::TypeAWarm) => {
            w.learner_archetype_moderate
        }

        (LearnerArchetype::CautiousParticipant, TutorArchetype::TypeCMentoring) => {
            w.learner_archetype_strong
        }
        (LearnerArchetype::CautiousParticipant, TutorArchetype::TypeAWarm) => {
            w.learner_archetype_good
        }
        (LearnerArchetype::CautiousParticipant, TutorArchetype::TypeBAcademic) => {
            w.learner_archetype_low
        }

        (LearnerArchetype::HesitantLearner, TutorArchetype::TypeAWarm) => {
            w.learner_archetype_strong
        }
        (LearnerArchetype::HesitantLearner, TutorArchetype::TypeCMentoring) => {
            w.learner_archetype_good
        }
        (LearnerArchetype::HesitantLearner, TutorArchetype::TypeBAcademic) => {
            w.learner_archetype_low
        }

        (LearnerArchetype::StrugglingWarrior, TutorArchetype::TypeCMentoring) => {
            w.learner_archetype_strong
        }
        (LearnerArchetype::StrugglingWarrior, TutorArchetype::TypeAWarm) => {
            w.learner_archetype_good
        }
        (LearnerArchetype::StrugglingWarrior, TutorArchetype::TypeBAcademic) => {
            w.learner_archetype_low
        }

        (LearnerArchetype::SupportNeededLearner, TutorArchetype::TypeAWarm) => {
            w.learner_archetype_strong
        }
        (LearnerArchetype::SupportNeededLearner, TutorArchetype::TypeCMentoring) => {
            w.learner_archetype_strong
        }
        (LearnerArchetype::SupportNeededLearner, TutorArchetype::TypeBAcademic) => {
            w.learner_archetype_low
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_card(
        tutor_id: &str,
        archetype: TutorArchetype,
        affiliated: bool,
        badge: VerificationBadge,
    ) -> IndexedTutorCard {
        IndexedTutorCard {
            tutor_id: tutor_id.to_string(),
            card: PublicTutorCard {
                tutor_archetype: archetype,
                supported_tracks: vec![GoalTrack::FluencyFirst, GoalTrack::BusinessConversation],
                supported_age_bands: vec![AgeBand::AdultExec, AgeBand::High],
                modality: Modality::Online,
                district_band: DistrictBand::GangnamSeocho,
                fee_band: FeeBand {
                    min_won: Won::new(60_000).unwrap(),
                    max_won: Won::new(80_000).unwrap(),
                },
                availability_density: AvailabilityDensity::Open,
                open_edu_affiliated: affiliated,
                verification_checked: vec![],
            },
            verification_badge: badge,
        }
    }

    #[test]
    fn open_edu_affiliation_never_changes_score_or_relative_order() {
        let query = DiscoveryQuery {
            goal_track: Some(GoalTrack::FluencyFirst),
            learner_archetype: Some(LearnerArchetype::HesitantLearner),
            age_band: Some(AgeBand::AdultExec),
            modality: Some(Modality::Online),
            district_band: Some(DistrictBand::GangnamSeocho),
            max_fee_band_won: Some(Won::new(80_000).unwrap()),
            min_density: Some(AvailabilityDensity::Moderate),
            verified_only: false,
        };
        let cards = vec![
            sample_card(
                "tutor-b",
                TutorArchetype::TypeAWarm,
                true,
                VerificationBadge::Verified,
            ),
            sample_card(
                "tutor-a",
                TutorArchetype::TypeAWarm,
                false,
                VerificationBadge::Verified,
            ),
        ];

        let ranked = rank_candidates(&query, &cards);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].score, ranked[1].score);
        assert_eq!(ranked[0].tutor_id, "tutor-a");
        assert!(!ranked[0].card.open_edu_affiliated);
        assert_eq!(ranked[1].tutor_id, "tutor-b");
        assert!(ranked[1].card.open_edu_affiliated);
    }

    #[test]
    fn published_weights_sum_to_100_at_maximum() {
        let query = DiscoveryQuery {
            goal_track: Some(GoalTrack::FluencyFirst),
            learner_archetype: Some(LearnerArchetype::HesitantLearner),
            age_band: Some(AgeBand::AdultExec),
            modality: Some(Modality::Online),
            district_band: Some(DistrictBand::GangnamSeocho),
            max_fee_band_won: Some(Won::new(80_000).unwrap()),
            min_density: Some(AvailabilityDensity::Wide),
            verified_only: true,
        };
        let mut ideal = sample_card(
            "tutor-ideal",
            TutorArchetype::TypeAWarm,
            false,
            VerificationBadge::Verified,
        );
        ideal.card.availability_density = AvailabilityDensity::Wide;

        let ranked = rank_candidates(&query, &[ideal]);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].score, 100);
    }

    #[test]
    fn hard_filters_exclude_incompatible_candidates() {
        let mut online_only = sample_card(
            "tutor-online",
            TutorArchetype::TypeAWarm,
            false,
            VerificationBadge::SelfDeclared,
        );
        online_only.card.modality = Modality::Online;

        let mut expensive = sample_card(
            "tutor-expensive",
            TutorArchetype::TypeBAcademic,
            true,
            VerificationBadge::Verified,
        );
        expensive.card.fee_band = FeeBand {
            min_won: Won::new(120_000).unwrap(),
            max_won: Won::new(140_000).unwrap(),
        };

        let mut matching = sample_card(
            "tutor-match",
            TutorArchetype::TypeCMentoring,
            false,
            VerificationBadge::Verified,
        );
        matching.card.modality = Modality::Hybrid;

        let query = DiscoveryQuery {
            goal_track: Some(GoalTrack::BusinessConversation),
            modality: Some(Modality::InPerson),
            district_band: Some(DistrictBand::GangnamSeocho),
            max_fee_band_won: Some(Won::new(80_000).unwrap()),
            verified_only: true,
            ..DiscoveryQuery::default()
        };

        let ranked = rank_candidates(&query, &[online_only, expensive, matching]);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].tutor_id, "tutor-match");
    }
}

use serde::{Deserialize, Serialize};

use crate::band::FeeBand;
use crate::match_eval::PublicTutorCard;
use crate::taxonomy::{GoalTrack, TutorArchetype};
use crate::types::{AgeBand, DistrictBand, Modality, SlotDensityBand, TutorCategory};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SearchQuery {
    pub goal_track: Option<GoalTrack>,
    pub age_band: Option<AgeBand>,
    pub modality: Option<Modality>,
    pub district_band: Option<DistrictBand>,
    pub preferred_archetype: Option<TutorArchetype>,
    pub tutor_category: Option<TutorCategory>,
    pub max_fee_band: Option<FeeBand>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RankedCandidate {
    pub id: String,
    pub score: u32,
    pub card: PublicTutorCard,
}

/// Deterministic, neutral candidate ranker.
/// Explicitly excludes `open_edu_affiliated` from scoring.
pub fn rank_candidates(
    query: &SearchQuery,
    cards: &[(String, PublicTutorCard)],
) -> Vec<RankedCandidate> {
    let mut ranked: Vec<RankedCandidate> = cards
        .iter()
        .filter(|(_, card)| {
            if let Some(track) = query.goal_track
                && !card.supported_tracks.contains(&track)
            {
                return false;
            }
            if let Some(age) = query.age_band
                && !card.supported_ages.contains(&age)
            {
                return false;
            }
            if let Some(category) = query.tutor_category
                && card.tutor_category != category
            {
                return false;
            }
            if let Some(modality) = query.modality
                && !modality.compatible_with(card.modality)
            {
                return false;
            }
            if let Some(district) = query.district_band
                && query.modality != Some(Modality::Online)
                && card.modality != Modality::Online
                && district != DistrictBand::AnyOnline
                && card.district_band != DistrictBand::AnyOnline
                && card.district_band != district
            {
                return false;
            }
            true
        })
        .map(|(id, card)| {
            let mut score = 0u32;

            if query
                .goal_track
                .is_some_and(|t| card.supported_tracks.contains(&t))
            {
                score += 30;
            }
            if query
                .preferred_archetype
                .is_some_and(|a| card.archetype == a)
            {
                score += 25;
            }
            if let Some(max_band) = query.max_fee_band {
                if card.fee_band.min_won.0 <= max_band.min_won.0 {
                    score += 20;
                } else if card.fee_band.min_won.0 <= max_band.max_won.0 {
                    score += 10;
                }
            } else {
                score += 10;
            }
            score += match card.slot_density {
                SlotDensityBand::Flexible => 15,
                SlotDensityBand::Moderate => 10,
                SlotDensityBand::Limited => 5,
            };
            if card.verification_badge == "verified" {
                score += 10;
            }

            RankedCandidate {
                id: id.clone(),
                score,
                card: card.clone(),
            }
        })
        .collect();

    ranked.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    ranked
}

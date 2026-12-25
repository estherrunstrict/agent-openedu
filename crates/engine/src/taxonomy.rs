use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnxietyBand {
    Low,
    Moderate,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WtcBand {
    Low,
    Moderate,
    High,
}

/// Eight FLCAS/WTC learner archetypes from Open Edu's assessment model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearnerArchetype {
    ConfidentExplorer,
    SteadyBuilder,
    ShyThinker,
    TestDrivenSprinter,
    AnxiousPerfectionist,
    SilentObserver,
    SocialStoryteller,
    StructuredPlanner,
}

/// Three tutor archetypes from Open Edu's matching taxonomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TutorArchetype {
    TypeAWarm,
    TypeBAcademic,
    TypeCMentoring,
}

/// Goal tracks (adult/corporate English launch first in Phase 0; K-12 unlocks after Gate G4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalTrack {
    FluencyFirst,
    AcademicLearner,
    Balanced,
    DaechiLevelTest,
    BusinessConversation,
    Presentation,
    ToeicSpeaking,
    Opic,
}

impl GoalTrack {
    pub fn is_adult_phase0(self) -> bool {
        matches!(
            self,
            GoalTrack::BusinessConversation
                | GoalTrack::Presentation
                | GoalTrack::ToeicSpeaking
                | GoalTrack::Opic
                | GoalTrack::FluencyFirst
                | GoalTrack::Balanced
        )
    }

    pub fn parse_slug(s: &str) -> Option<Self> {
        match s {
            "fluency_first" => Some(Self::FluencyFirst),
            "academic_learner" => Some(Self::AcademicLearner),
            "balanced" => Some(Self::Balanced),
            "daechi_level_test" => Some(Self::DaechiLevelTest),
            "business_conversation" => Some(Self::BusinessConversation),
            "presentation" => Some(Self::Presentation),
            "toeic_speaking" => Some(Self::ToeicSpeaking),
            "opic" => Some(Self::Opic),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnerProfile {
    pub anxiety_band: AnxietyBand,
    pub wtc_band: WtcBand,
    /// Five FLCAS/WTC dimension scores in `1..=5`.
    pub dimension_scores: [u8; 5],
    pub archetype: LearnerArchetype,
}

impl LearnerProfile {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.dimension_scores.iter().any(|&s| !(1..=5).contains(&s)) {
            return Err("dimension_scores must be in 1..=5");
        }
        Ok(())
    }
}

/// Deterministic compatibility score (0..=100) between a learner profile and tutor archetype.
pub fn archetype_fit_score(learner: &LearnerProfile, tutor: TutorArchetype) -> u32 {
    let base = match (learner.archetype, tutor) {
        (
            LearnerArchetype::AnxiousPerfectionist | LearnerArchetype::SilentObserver,
            TutorArchetype::TypeAWarm,
        ) => 95,
        (LearnerArchetype::ShyThinker, TutorArchetype::TypeAWarm) => 90,
        (LearnerArchetype::ShyThinker, TutorArchetype::TypeCMentoring) => 85,
        (
            LearnerArchetype::TestDrivenSprinter | LearnerArchetype::StructuredPlanner,
            TutorArchetype::TypeBAcademic,
        ) => 95,
        (
            LearnerArchetype::ConfidentExplorer | LearnerArchetype::SocialStoryteller,
            TutorArchetype::TypeCMentoring,
        ) => 92,
        (LearnerArchetype::SteadyBuilder, TutorArchetype::TypeCMentoring) => 88,
        (LearnerArchetype::SteadyBuilder, TutorArchetype::TypeBAcademic) => 84,
        (_, TutorArchetype::TypeAWarm) if learner.anxiety_band == AnxietyBand::High => 88,
        _ => 70,
    };

    if learner.wtc_band == WtcBand::Low && tutor == TutorArchetype::TypeAWarm {
        base.max(90)
    } else {
        base
    }
}

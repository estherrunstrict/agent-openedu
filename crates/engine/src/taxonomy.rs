use std::fmt;

use serde::{Deserialize, Serialize};

use crate::types::InputError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct DimensionScore(u8);

impl DimensionScore {
    pub const fn new(score: u8) -> Result<Self, InputError> {
        if score >= 1 && score <= 5 {
            Ok(Self(score))
        } else {
            Err(InputError::OutOfRange {
                field: "dimension_score",
                value: score as i64,
                min: 1,
                max: 5,
            })
        }
    }

    pub const fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for DimensionScore {
    type Error = InputError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<DimensionScore> for u8 {
    fn from(value: DimensionScore) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DimensionScores {
    pub logical: DimensionScore,
    pub creative: DimensionScore,
    pub inquiry: DimensionScore,
    pub resilience: DimensionScore,
    pub expression: DimensionScore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnxietyBand {
    Low,
    Moderate,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WtcBand {
    Low,
    Moderate,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearnerArchetype {
    IdealCommunicator,
    ConfidentLearner,
    RelaxedObserver,
    BraveChallenger,
    CautiousParticipant,
    HesitantLearner,
    StrugglingWarrior,
    SupportNeededLearner,
}

impl LearnerArchetype {
    pub const ALL: [Self; 8] = [
        Self::IdealCommunicator,
        Self::ConfidentLearner,
        Self::RelaxedObserver,
        Self::BraveChallenger,
        Self::CautiousParticipant,
        Self::HesitantLearner,
        Self::StrugglingWarrior,
        Self::SupportNeededLearner,
    ];

    pub const fn from_bands(anxiety: AnxietyBand, wtc: WtcBand) -> Self {
        match (anxiety, wtc) {
            (AnxietyBand::Low, WtcBand::High) => Self::IdealCommunicator,
            (AnxietyBand::Low, WtcBand::Moderate) => Self::ConfidentLearner,
            (AnxietyBand::Low, WtcBand::Low) => Self::RelaxedObserver,
            (AnxietyBand::Moderate, WtcBand::High) => Self::BraveChallenger,
            (AnxietyBand::Moderate, WtcBand::Moderate) => Self::CautiousParticipant,
            (AnxietyBand::Moderate, WtcBand::Low) => Self::HesitantLearner,
            (AnxietyBand::High, WtcBand::High | WtcBand::Moderate) => Self::StrugglingWarrior,
            (AnxietyBand::High, WtcBand::Low) => Self::SupportNeededLearner,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LearnerProfile {
    pub anxiety_band: AnxietyBand,
    pub wtc_band: WtcBand,
    pub dimensions: DimensionScores,
    pub archetype: LearnerArchetype,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TutorArchetype {
    TypeAWarm,
    TypeBAcademic,
    TypeCMentoring,
}

impl TutorArchetype {
    pub const ALL: [Self; 3] = [Self::TypeAWarm, Self::TypeBAcademic, Self::TypeCMentoring];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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
    pub const ALL: [Self; 8] = [
        Self::FluencyFirst,
        Self::AcademicLearner,
        Self::Balanced,
        Self::DaechiLevelTest,
        Self::BusinessConversation,
        Self::Presentation,
        Self::ToeicSpeaking,
        Self::Opic,
    ];
}

impl fmt::Display for GoalTrack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::FluencyFirst => "fluency_first",
            Self::AcademicLearner => "academic_learner",
            Self::Balanced => "balanced",
            Self::DaechiLevelTest => "daechi_level_test",
            Self::BusinessConversation => "business_conversation",
            Self::Presentation => "presentation",
            Self::ToeicSpeaking => "toeic_speaking",
            Self::Opic => "opic",
        })
    }
}

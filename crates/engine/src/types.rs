use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

pub const MAX_HOURLY_WON: i64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Won(pub i64);

impl Won {
    pub fn validate(self, field: &'static str) -> Result<Self, &'static str> {
        if self.0 < 0 || self.0 > MAX_HOURLY_WON {
            return Err(field);
        }
        Ok(self)
    }

    pub fn value(self) -> i64 {
        self.0
    }
}

/// 168 hourly slots in a week (7 days x 24 hours).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct SlotMask(pub [u64; 3]);

impl SlotMask {
    pub fn overlap_count(self, other: SlotMask) -> u32 {
        (self.0[0] & other.0[0]).count_ones()
            + (self.0[1] & other.0[1]).count_ones()
            + (self.0[2] & other.0[2]).count_ones()
    }

    pub fn open_count(self) -> u32 {
        self.0[0].count_ones() + self.0[1].count_ones() + self.0[2].count_ones()
    }

    pub fn density_band(self) -> SlotDensityBand {
        match self.open_count() {
            0..=5 => SlotDensityBand::Limited,
            6..=15 => SlotDensityBand::Moderate,
            _ => SlotDensityBand::Flexible,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotDensityBand {
    Limited,
    Moderate,
    Flexible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Online,
    InPerson,
    Hybrid,
}

impl Modality {
    pub fn compatible_with(self, other: Modality) -> bool {
        matches!(
            (self, other),
            (Modality::Online, Modality::Online)
                | (Modality::Online, Modality::Hybrid)
                | (Modality::Hybrid, Modality::Online)
                | (Modality::InPerson, Modality::InPerson)
                | (Modality::InPerson, Modality::Hybrid)
                | (Modality::Hybrid, Modality::InPerson)
                | (Modality::Hybrid, Modality::Hybrid)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistrictBand {
    AnyOnline,
    GangnamSeocho,
    SongpaGangdong,
    MapoYongsan,
    BundangPangyo,
    OtherSeoul,
    OtherMetro,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgeBand {
    ElemLower,
    ElemUpper,
    Middle,
    High,
    AdultExec,
}

/// Distinguishes tutor nationality/residency so verification requirements match reality
/// (many foreign tutors are not registered as Korean `개인과외교습자` and do not hold PASS/Kakao).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TutorCategory {
    #[default]
    KoreanNational,
    ForeignResidentKorea,
    OverseasForeign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationTrack {
    #[default]
    SelfDeclared,
    DomesticVerified,
    ForeignResidentVerified,
    OverseasVerified,
}

impl VerificationTrack {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SelfDeclared => "self_declared",
            Self::DomesticVerified => "domestic_verified",
            Self::ForeignResidentVerified => "foreign_resident_verified",
            Self::OverseasVerified => "overseas_verified",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    IdentityPassKakao,
    BusinessRegistrationNts,
    PrivateTutorRegistration,
    PassportGlobalIdentity,
    VisaWorkEligibility,
    CredentialDocumentPdf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum VerificationLevel {
    SelfDeclared,
    Verified { checks: BTreeSet<CheckKind> },
}

impl VerificationLevel {
    pub fn is_verified(&self) -> bool {
        matches!(self, VerificationLevel::Verified { .. })
    }

    pub fn label(&self) -> &'static str {
        match self {
            VerificationLevel::SelfDeclared => "self_declared",
            VerificationLevel::Verified { .. } => "verified",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CredentialChecks {
    pub passed: BTreeSet<CheckKind>,
    pub flagged: BTreeSet<CheckKind>,
}

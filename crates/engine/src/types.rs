use std::fmt;

use serde::{Deserialize, Serialize};

pub const MAX_HOURLY_WON: i64 = 1_000_000;
pub const SLOTS_PER_WEEK: usize = 168;
const TOP_WORD_VALID_MASK: u64 = (1u64 << 40) - 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    OutOfRange {
        field: &'static str,
        value: i64,
        min: i64,
        max: i64,
    },
    InvalidSlotMask {
        extra_bits: u64,
    },
    InvalidSlotIndex {
        slot: u8,
    },
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InputError::OutOfRange {
                field,
                value,
                min,
                max,
            } => write!(f, "{field} {value} is outside {min}..={max}"),
            InputError::InvalidSlotMask { extra_bits } => write!(
                f,
                "slot_mask has bits set past slot 167 (extra bits: {extra_bits:#x})"
            ),
            InputError::InvalidSlotIndex { slot } => {
                write!(f, "slot index {slot} is outside 0..{SLOTS_PER_WEEK}")
            }
        }
    }
}

impl std::error::Error for InputError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "i64", into = "i64")]
pub struct Won(i64);

impl Won {
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self(MAX_HOURLY_WON);

    pub const fn new(won: i64) -> Result<Self, InputError> {
        if won >= 0 && won <= MAX_HOURLY_WON {
            Ok(Self(won))
        } else {
            Err(InputError::OutOfRange {
                field: "hourly_won",
                value: won,
                min: 0,
                max: MAX_HOURLY_WON,
            })
        }
    }

    pub const fn get(self) -> i64 {
        self.0
    }
}

impl TryFrom<i64> for Won {
    type Error = InputError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Won> for i64 {
    fn from(value: Won) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "[u64; 3]", into = "[u64; 3]")]
pub struct SlotMask([u64; 3]);

impl SlotMask {
    pub const EMPTY: Self = Self([0, 0, 0]);

    pub const fn new(words: [u64; 3]) -> Result<Self, InputError> {
        let extra_bits = words[2] & !TOP_WORD_VALID_MASK;
        if extra_bits != 0 {
            Err(InputError::InvalidSlotMask { extra_bits })
        } else {
            Ok(Self(words))
        }
    }

    pub fn from_slots(slots: &[u8]) -> Result<Self, InputError> {
        let mut words = [0u64; 3];
        for &slot in slots {
            if usize::from(slot) >= SLOTS_PER_WEEK {
                return Err(InputError::InvalidSlotIndex { slot });
            }
            let word = usize::from(slot) / 64;
            let bit = usize::from(slot) % 64;
            words[word] |= 1u64 << bit;
        }
        Ok(Self(words))
    }

    pub const fn words(self) -> [u64; 3] {
        self.0
    }

    pub const fn overlap(self, other: Self) -> Self {
        Self([
            self.0[0] & other.0[0],
            self.0[1] & other.0[1],
            self.0[2] & other.0[2],
        ])
    }

    pub const fn count(self) -> u16 {
        (self.0[0].count_ones() + self.0[1].count_ones() + self.0[2].count_ones()) as u16
    }

    pub const fn overlap_count(self, other: Self) -> u16 {
        self.overlap(other).count()
    }

    pub const fn availability_density(self) -> AvailabilityDensity {
        match self.count() {
            0 => AvailabilityDensity::None,
            1..=5 => AvailabilityDensity::Limited,
            6..=15 => AvailabilityDensity::Moderate,
            16..=35 => AvailabilityDensity::Open,
            _ => AvailabilityDensity::Wide,
        }
    }
}

impl TryFrom<[u64; 3]> for SlotMask {
    type Error = InputError;

    fn try_from(words: [u64; 3]) -> Result<Self, Self::Error> {
        Self::new(words)
    }
}

impl From<SlotMask> for [u64; 3] {
    fn from(mask: SlotMask) -> Self {
        mask.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AvailabilityDensity {
    None,
    Limited,
    Moderate,
    Open,
    Wide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Online,
    InPerson,
    Hybrid,
}

impl Modality {
    pub const ALL: [Self; 3] = [Self::Online, Self::InPerson, Self::Hybrid];
}

impl fmt::Display for Modality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Online => "online",
            Self::InPerson => "in_person",
            Self::Hybrid => "hybrid",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistrictBand {
    GangnamSeocho,
    SongpaGangdong,
    YongsanMapo,
    JongnoJung,
    MokdongYangcheon,
    NowonJunggye,
    SeoulOther,
    BundangPangyo,
    GyeonggiIncheon,
    RegionalOther,
    OnlineOnly,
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

impl AgeBand {
    pub const ALL: [Self; 5] = [
        Self::ElemLower,
        Self::ElemUpper,
        Self::Middle,
        Self::High,
        Self::AdultExec,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    Identity,
    BusinessRegistration,
    PersonalTutorRegistration,
}

impl CheckKind {
    pub const ALL: [Self; 3] = [
        Self::Identity,
        Self::BusinessRegistration,
        Self::PersonalTutorRegistration,
    ];
}

impl fmt::Display for CheckKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Identity => "identity",
            Self::BusinessRegistration => "business_registration",
            Self::PersonalTutorRegistration => "personal_tutor_registration",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Clear,
    Found,
    NotChecked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialChecks {
    pub identity: CheckStatus,
    pub business_registration: CheckStatus,
    pub personal_tutor_registration: CheckStatus,
}

impl CredentialChecks {
    pub const NONE: Self = Self {
        identity: CheckStatus::NotChecked,
        business_registration: CheckStatus::NotChecked,
        personal_tutor_registration: CheckStatus::NotChecked,
    };

    pub const fn get(&self, kind: CheckKind) -> CheckStatus {
        match kind {
            CheckKind::Identity => self.identity,
            CheckKind::BusinessRegistration => self.business_registration,
            CheckKind::PersonalTutorRegistration => self.personal_tutor_registration,
        }
    }

    pub fn checked(&self) -> Vec<CheckKind> {
        CheckKind::ALL
            .into_iter()
            .filter(|kind| self.get(*kind) != CheckStatus::NotChecked)
            .collect()
    }

    pub fn failed(&self) -> Vec<CheckKind> {
        CheckKind::ALL
            .into_iter()
            .filter(|kind| self.get(*kind) == CheckStatus::Found)
            .collect()
    }
}

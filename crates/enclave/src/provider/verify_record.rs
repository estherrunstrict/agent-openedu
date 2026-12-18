use std::fmt;

use engine::{
    AgeBand, CheckStatus, CredentialChecks, DistrictBand, GoalTrack, LearnerProfile, Modality,
    SeekerConstraints, SlotMask, TutorArchetype, TutorConstraints, Won,
};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::secret::Secret;
use crate::token::Side;

pub const MAX_CONTACT_LEN: usize = 128;

#[derive(Zeroize, ZeroizeOnDrop)]
pub struct VerifyRecord {
    pub identity_flagged: Option<bool>,
    pub business_registration_flagged: Option<bool>,
    pub personal_tutor_registration_flagged: Option<bool>,
    pub open_edu_staff: bool,
}

impl fmt::Debug for VerifyRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VerifyRecord(..)")
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeekerSubmission {
    pub max_budget_won: Won,
    pub learner_profile: LearnerProfile,
    pub goal_track: GoalTrack,
    pub slot_mask: SlotMask,
    pub modality: Modality,
    pub district_band: DistrictBand,
    pub age_band: AgeBand,
    pub contact_channel: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TutorSubmission {
    pub min_floor_won: Won,
    pub tutor_archetype: TutorArchetype,
    pub supported_tracks: Vec<GoalTrack>,
    pub supported_age_bands: Vec<AgeBand>,
    pub slot_mask: SlotMask,
    pub modality: Modality,
    pub district_band: DistrictBand,
    pub open_edu_affiliated: bool,
    pub contact_channel: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "side", rename_all = "snake_case")]
pub enum PartyAnswers {
    Seeker(SeekerSubmission),
    Tutor(TutorSubmission),
}

impl fmt::Debug for PartyAnswers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PartyAnswers(..)")
    }
}

impl PartyAnswers {
    pub fn side(&self) -> Side {
        match self {
            PartyAnswers::Seeker(_) => Side::Seeker,
            PartyAnswers::Tutor(_) => Side::Tutor,
        }
    }

    pub fn validate(&self) -> Result<(), ConvertError> {
        let contact = match self {
            PartyAnswers::Seeker(s) => &s.contact_channel,
            PartyAnswers::Tutor(t) => {
                if t.supported_tracks.is_empty() {
                    return Err(ConvertError::Invalid {
                        field: "supported_tracks",
                    });
                }
                if t.supported_age_bands.is_empty() {
                    return Err(ConvertError::Invalid {
                        field: "supported_age_bands",
                    });
                }
                &t.contact_channel
            }
        };
        validate_contact_channel(contact)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "side", rename_all = "snake_case")]
pub enum PartyConstraints {
    Seeker(SeekerConstraints),
    Tutor(TutorConstraints),
}

impl fmt::Debug for PartyConstraints {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PartyConstraints(..)")
    }
}

impl PartyConstraints {
    pub fn side(&self) -> Side {
        match self {
            PartyConstraints::Seeker(_) => Side::Seeker,
            PartyConstraints::Tutor(_) => Side::Tutor,
        }
    }

    pub fn credential_checks(&self) -> &CredentialChecks {
        match self {
            PartyConstraints::Seeker(s) => &s.credential_checks,
            PartyConstraints::Tutor(t) => &t.credential_checks,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertError {
    Invalid { field: &'static str },
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConvertError::Invalid { field } => write!(f, "invalid {field}"),
        }
    }
}

impl std::error::Error for ConvertError {}

fn check_from_flag(flag: Option<bool>) -> CheckStatus {
    match flag {
        Some(false) => CheckStatus::Clear,
        Some(true) => CheckStatus::Found,
        None => CheckStatus::NotChecked,
    }
}

pub(crate) fn validate_contact_channel(contact: &str) -> Result<(), ConvertError> {
    let trimmed = contact.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_CONTACT_LEN
        || trimmed.bytes().any(|b| b.is_ascii_control())
    {
        return Err(ConvertError::Invalid {
            field: "contact_channel",
        });
    }
    Ok(())
}

// Consumes and zeroizes `record` before returning so scraped flags never outlive conversion.
pub fn to_party_constraints(
    record: VerifyRecord,
    answers: PartyAnswers,
) -> Result<(PartyConstraints, Secret<String>), ConvertError> {
    let converted = convert(&record, answers);
    drop(record);
    converted
}

fn convert(
    record: &VerifyRecord,
    answers: PartyAnswers,
) -> Result<(PartyConstraints, Secret<String>), ConvertError> {
    answers.validate()?;
    let credential_checks = CredentialChecks {
        identity: check_from_flag(record.identity_flagged),
        business_registration: check_from_flag(record.business_registration_flagged),
        personal_tutor_registration: check_from_flag(record.personal_tutor_registration_flagged),
    };
    match answers {
        PartyAnswers::Seeker(s) => {
            let contact = Secret::new(s.contact_channel.trim().to_owned());
            let constraints = PartyConstraints::Seeker(SeekerConstraints {
                max_budget_won: s.max_budget_won,
                learner_profile: s.learner_profile,
                goal_track: s.goal_track,
                slot_mask: s.slot_mask,
                modality: s.modality,
                district_band: s.district_band,
                age_band: s.age_band,
                credential_checks,
            });
            Ok((constraints, contact))
        }
        PartyAnswers::Tutor(t) => {
            let contact = Secret::new(t.contact_channel.trim().to_owned());
            let constraints = PartyConstraints::Tutor(TutorConstraints {
                min_floor_won: t.min_floor_won,
                tutor_archetype: t.tutor_archetype,
                supported_tracks: t.supported_tracks,
                supported_age_bands: t.supported_age_bands,
                slot_mask: t.slot_mask,
                modality: t.modality,
                district_band: t.district_band,
                open_edu_affiliated: t.open_edu_affiliated || record.open_edu_staff,
                credential_checks,
            });
            Ok((constraints, contact))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_verify_record_and_zeroize_clears_flags() {
        let mut rec = VerifyRecord {
            identity_flagged: Some(false),
            business_registration_flagged: Some(true),
            personal_tutor_registration_flagged: None,
            open_edu_staff: true,
        };
        assert_eq!(format!("{rec:?}"), "VerifyRecord(..)");
        rec.zeroize();
        assert!(rec.identity_flagged.is_none());
        assert!(rec.business_registration_flagged.is_none());
        assert!(rec.personal_tutor_registration_flagged.is_none());
        assert!(!rec.open_edu_staff);
    }

    #[test]
    fn contact_channel_rejects_empty_control_and_overlong() {
        assert!(validate_contact_channel("kakao:openedu_tutor").is_ok());
        assert_eq!(
            validate_contact_channel("   "),
            Err(ConvertError::Invalid {
                field: "contact_channel"
            })
        );
        assert_eq!(
            validate_contact_channel("kakao:\nline"),
            Err(ConvertError::Invalid {
                field: "contact_channel"
            })
        );
        assert_eq!(
            validate_contact_channel(&"a".repeat(MAX_CONTACT_LEN + 1)),
            Err(ConvertError::Invalid {
                field: "contact_channel"
            })
        );
    }
}

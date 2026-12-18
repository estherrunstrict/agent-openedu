use std::fmt;

use engine::{CheckKind, MatchError, PrivateAdvice, evaluate_match};
use serde::{Deserialize, Serialize};

use crate::keys::KeyRing;
use crate::provider::verify_record::PartyConstraints;
use crate::token::{
    ContactRelease, DisclosureChoice, MatchPayload, MatchToken, MatchTokenOutcome, PartyToken,
    Side, TOKEN_VERSION, TokenError, UnixSeconds,
};

pub const DEFAULT_MATCH_TTL_SECS: i64 = 24 * 60 * 60;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disclosures {
    #[serde(default)]
    pub seeker: bool,
    #[serde(default)]
    pub tutor: bool,
}

impl Disclosures {
    pub const NONE: Self = Self {
        seeker: false,
        tutor: false,
    };
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombineOutput {
    pub held: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_token: Option<MatchToken>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_token: Option<MatchToken>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flagged: Vec<Side>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disclosed: Vec<Side>,
    pub seeker_private: PrivateAdvice,
    pub tutor_private: PrivateAdvice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CombineError {
    Token(TokenError),
    RoomMismatch,
    SameSide,
    LevelMismatch,
    NotFlagged,
    HeldNotRefreshable,
    InvalidTtl,
}

impl CombineError {
    pub fn code(self) -> &'static str {
        match self {
            CombineError::Token(err) => err.code(),
            CombineError::RoomMismatch => "room_mismatch",
            CombineError::SameSide => "same_side",
            CombineError::LevelMismatch => "level_mismatch",
            CombineError::NotFlagged => "not_flagged",
            CombineError::HeldNotRefreshable => "token_held",
            CombineError::InvalidTtl => "invalid_ttl",
        }
    }
}

impl fmt::Display for CombineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for CombineError {}

impl From<TokenError> for CombineError {
    fn from(err: TokenError) -> Self {
        CombineError::Token(err)
    }
}

pub fn combine(
    ring: &KeyRing,
    first: &PartyToken,
    second: &PartyToken,
    disclosures: Disclosures,
    match_ttl_secs: i64,
    now: UnixSeconds,
) -> Result<CombineOutput, CombineError> {
    if match_ttl_secs <= 0 {
        return Err(CombineError::InvalidTtl);
    }
    let expires_at = now
        .checked_add_secs(match_ttl_secs)
        .ok_or(CombineError::InvalidTtl)?;

    let t1 = first.open(ring, now)?;
    let t2 = second.open(ring, now)?;

    if t1.header.room_id != t2.header.room_id {
        return Err(CombineError::RoomMismatch);
    }
    if t1.header.side == t2.header.side {
        return Err(CombineError::SameSide);
    }
    if t1.header.level != t2.header.level {
        return Err(CombineError::LevelMismatch);
    }

    let (seeker_tok, tutor_tok) = match t1.header.side {
        Side::Seeker => (t1, t2),
        Side::Tutor => (t2, t1),
    };

    let room_id = seeker_tok.header.room_id;
    let level = seeker_tok.header.level;
    let seeker_disclosure = seeker_tok.disclosure;
    let tutor_disclosure = tutor_tok.disclosure;
    let seeker_contact = seeker_tok.contact_channel;
    let tutor_contact = tutor_tok.contact_channel;

    let PartyConstraints::Seeker(seeker_constraints) = seeker_tok.input.into_constraints() else {
        return Err(CombineError::Token(TokenError::Malformed));
    };
    let PartyConstraints::Tutor(tutor_constraints) = tutor_tok.input.into_constraints() else {
        return Err(CombineError::Token(TokenError::Malformed));
    };

    let evaluated =
        evaluate_match(&seeker_constraints, &tutor_constraints).map_err(|err| match err {
            MatchError::CredentialChecksMismatch { .. } => CombineError::LevelMismatch,
        })?;

    let seeker_flagged = !evaluated.seeker_private.failed_checks.is_empty();
    let tutor_flagged = !evaluated.tutor_private.failed_checks.is_empty();

    if (disclosures.seeker && !seeker_flagged) || (disclosures.tutor && !tutor_flagged) {
        return Err(CombineError::NotFlagged);
    }

    let mut flagged = Vec::with_capacity(2);
    if seeker_flagged {
        flagged.push(Side::Seeker);
    }
    if tutor_flagged {
        flagged.push(Side::Tutor);
    }

    let seeker_disclosed =
        seeker_flagged && (seeker_disclosure == DisclosureChoice::Disclose || disclosures.seeker);
    let tutor_disclosed =
        tutor_flagged && (tutor_disclosure == DisclosureChoice::Disclose || disclosures.tutor);
    let seeker_ready = !seeker_flagged || seeker_disclosed;
    let tutor_ready = !tutor_flagged || tutor_disclosed;
    let held = !(seeker_ready && tutor_ready);

    let mut disclosed = Vec::new();
    if held {
        if seeker_disclosed {
            disclosed.push(Side::Seeker);
        }
        if tutor_disclosed {
            disclosed.push(Side::Tutor);
        }
    }

    if held {
        drop(seeker_contact);
        drop(tutor_contact);
        let payload = MatchPayload {
            version: TOKEN_VERSION,
            room_id,
            level,
            outcome: MatchTokenOutcome::Held,
            issued_at: now,
            expires_at,
        };
        let hold_token = MatchToken::sign(ring.active(), &payload)?;
        Ok(CombineOutput {
            held: true,
            match_token: None,
            hold_token: Some(hold_token),
            flagged,
            disclosed,
            seeker_private: evaluated.seeker_private,
            tutor_private: evaluated.tutor_private,
        })
    } else {
        let disclosed_checks: Vec<CheckKind> = CheckKind::ALL
            .into_iter()
            .filter(|k| {
                evaluated.seeker_private.failed_checks.contains(k)
                    || evaluated.tutor_private.failed_checks.contains(k)
            })
            .collect();
        let payload = MatchPayload {
            version: TOKEN_VERSION,
            room_id,
            level,
            outcome: MatchTokenOutcome::Connected {
                report: Box::new(evaluated.report),
                contact_release: ContactRelease {
                    seeker_contact: seeker_contact.expose().clone(),
                    tutor_contact: tutor_contact.expose().clone(),
                },
                disclosed_checks,
            },
            issued_at: now,
            expires_at,
        };
        drop(seeker_contact);
        drop(tutor_contact);
        let match_token = MatchToken::sign(ring.active(), &payload)?;
        Ok(CombineOutput {
            held: false,
            match_token: Some(match_token),
            hold_token: None,
            flagged,
            disclosed,
            seeker_private: evaluated.seeker_private,
            tutor_private: evaluated.tutor_private,
        })
    }
}

pub fn refresh(
    ring: &KeyRing,
    token: &MatchToken,
    match_ttl_secs: i64,
    now: UnixSeconds,
) -> Result<MatchToken, CombineError> {
    if match_ttl_secs <= 0 {
        return Err(CombineError::InvalidTtl);
    }
    let expires_at = now
        .checked_add_secs(match_ttl_secs)
        .ok_or(CombineError::InvalidTtl)?;
    let existing = token.verify_for_refresh(ring)?;
    if existing.is_held() {
        return Err(CombineError::HeldNotRefreshable);
    }
    let refreshed = MatchPayload {
        version: TOKEN_VERSION,
        room_id: existing.room_id,
        level: existing.level,
        outcome: existing.outcome,
        issued_at: now,
        expires_at,
    };
    Ok(MatchToken::sign(ring.active(), &refreshed)?)
}

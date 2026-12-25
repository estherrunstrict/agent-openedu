use engine::VerificationLevel;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MAX_PROPOSAL_ROUNDS: i32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Seeker,
    Tutor,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Seeker => "seeker",
            Side::Tutor => "tutor",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomStatus {
    Created,
    WaitingForCounterparty,
    Negotiating,
    AwaitingHumanConsent,
    PendingPayment,
    Held,
    Connected,
    Declined,
    Expired,
}

impl RoomStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RoomStatus::Created => "created",
            RoomStatus::WaitingForCounterparty => "waiting_for_counterparty",
            RoomStatus::Negotiating => "negotiating",
            RoomStatus::AwaitingHumanConsent => "awaiting_human_consent",
            RoomStatus::PendingPayment => "pending_payment",
            RoomStatus::Held => "held",
            RoomStatus::Connected => "connected",
            RoomStatus::Declined => "declined",
            RoomStatus::Expired => "expired",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "created" => Some(Self::Created),
            "waiting_for_counterparty" => Some(Self::WaitingForCounterparty),
            "negotiating" => Some(Self::Negotiating),
            "awaiting_human_consent" => Some(Self::AwaitingHumanConsent),
            "pending_payment" => Some(Self::PendingPayment),
            "held" => Some(Self::Held),
            "connected" => Some(Self::Connected),
            "declined" => Some(Self::Declined),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Connected | Self::Declined | Self::Expired)
    }

    pub fn a2a_task_state(self) -> &'static str {
        match self {
            Self::Created | Self::WaitingForCounterparty => "submitted",
            Self::Negotiating | Self::PendingPayment => "working",
            Self::AwaitingHumanConsent | Self::Held => "auth_required",
            Self::Connected => "completed",
            Self::Declined | Self::Expired => "canceled",
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TransitionError {
    #[error("invalid transition from {from:?} on {event}")]
    Invalid {
        from: RoomStatus,
        event: &'static str,
    },
    #[error("verification level mismatch")]
    LevelMismatch,
    #[error("proposal round limit exceeded (max {MAX_PROPOSAL_ROUNDS})")]
    RoundLimitExceeded,
}

#[derive(Debug, Clone)]
pub struct RoomSnapshot {
    pub status: RoomStatus,
    pub verification_level: VerificationLevel,
    pub proposal_round: i32,
    pub seeker_consented: bool,
    pub tutor_consented: bool,
    pub deposit_required: bool,
}

#[derive(Debug, Clone)]
pub enum RoomEvent {
    FirstSubmit { level: VerificationLevel },
    SecondSubmit { level: VerificationLevel },
    ProposeRound,
    AcceptProposal,
    HumanConsent { side: Side },
    PaymentConfirmed,
    HoldFlagged,
    Decline,
    Expire,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionOutcome {
    pub next_status: RoomStatus,
    pub delete_sealed_inputs: bool,
}

pub fn transition(
    room: &RoomSnapshot,
    event: &RoomEvent,
) -> Result<TransitionOutcome, TransitionError> {
    match (room.status, event) {
        (RoomStatus::Created, RoomEvent::FirstSubmit { level }) => {
            if *level != room.verification_level {
                return Err(TransitionError::LevelMismatch);
            }
            Ok(TransitionOutcome {
                next_status: RoomStatus::WaitingForCounterparty,
                delete_sealed_inputs: false,
            })
        }
        (RoomStatus::WaitingForCounterparty, RoomEvent::SecondSubmit { level }) => {
            if *level != room.verification_level {
                return Err(TransitionError::LevelMismatch);
            }
            Ok(TransitionOutcome {
                next_status: RoomStatus::Negotiating,
                delete_sealed_inputs: false,
            })
        }
        (RoomStatus::Negotiating, RoomEvent::ProposeRound) => {
            if room.proposal_round >= MAX_PROPOSAL_ROUNDS {
                return Err(TransitionError::RoundLimitExceeded);
            }
            Ok(TransitionOutcome {
                next_status: RoomStatus::Negotiating,
                delete_sealed_inputs: false,
            })
        }
        (RoomStatus::Negotiating, RoomEvent::AcceptProposal) => Ok(TransitionOutcome {
            next_status: RoomStatus::AwaitingHumanConsent,
            delete_sealed_inputs: false,
        }),
        (RoomStatus::AwaitingHumanConsent, RoomEvent::HoldFlagged) => Ok(TransitionOutcome {
            next_status: RoomStatus::Held,
            delete_sealed_inputs: false,
        }),
        (RoomStatus::AwaitingHumanConsent, RoomEvent::HumanConsent { side }) => {
            let seeker_ok = room.seeker_consented || *side == Side::Seeker;
            let tutor_ok = room.tutor_consented || *side == Side::Tutor;
            if seeker_ok && tutor_ok {
                if room.deposit_required {
                    Ok(TransitionOutcome {
                        next_status: RoomStatus::PendingPayment,
                        delete_sealed_inputs: false,
                    })
                } else {
                    Ok(TransitionOutcome {
                        next_status: RoomStatus::Connected,
                        delete_sealed_inputs: true,
                    })
                }
            } else {
                Ok(TransitionOutcome {
                    next_status: RoomStatus::AwaitingHumanConsent,
                    delete_sealed_inputs: false,
                })
            }
        }
        (RoomStatus::PendingPayment, RoomEvent::PaymentConfirmed) => Ok(TransitionOutcome {
            next_status: RoomStatus::Connected,
            delete_sealed_inputs: true,
        }),
        (s, RoomEvent::Decline) if !s.is_terminal() => Ok(TransitionOutcome {
            next_status: RoomStatus::Declined,
            delete_sealed_inputs: true,
        }),
        (s, RoomEvent::Expire) if !s.is_terminal() => Ok(TransitionOutcome {
            next_status: RoomStatus::Expired,
            delete_sealed_inputs: true,
        }),
        (from, ev) => Err(TransitionError::Invalid {
            from,
            event: match ev {
                RoomEvent::FirstSubmit { .. } => "first_submit",
                RoomEvent::SecondSubmit { .. } => "second_submit",
                RoomEvent::ProposeRound => "propose_round",
                RoomEvent::AcceptProposal => "accept_proposal",
                RoomEvent::HumanConsent { .. } => "human_consent",
                RoomEvent::PaymentConfirmed => "payment_confirmed",
                RoomEvent::HoldFlagged => "hold_flagged",
                RoomEvent::Decline => "decline",
                RoomEvent::Expire => "expire",
            },
        }),
    }
}

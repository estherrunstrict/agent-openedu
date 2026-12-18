//! Pure room state machine: no clock, no database, no input values.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use engine::CheckKind;
use time::{Duration, OffsetDateTime};

pub const ROOM_TTL: Duration = Duration::days(7);
pub const MAX_PROPOSAL_ROUNDS: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomStatus {
    PendingPayment,
    Created,
    WaitingForCounterparty,
    Held,
    Negotiating,
    AwaitingHumanConsent,
    Connected,
    Declined,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    Seeker,
    Tutor,
}

impl Side {
    pub fn other(self) -> Self {
        match self {
            Side::Seeker => Side::Tutor,
            Side::Tutor => Side::Seeker,
        }
    }
}

pub fn parse_check_kind(raw: &str) -> Result<CheckKind, String> {
    match raw {
        "identity" => Ok(CheckKind::Identity),
        "business_registration" => Ok(CheckKind::BusinessRegistration),
        "personal_tutor_registration" => Ok(CheckKind::PersonalTutorRegistration),
        other => Err(format!(
            "{other:?} is not one of [identity, business_registration, personal_tutor_registration]"
        )),
    }
}

pub fn check_kind_str(kind: CheckKind) -> &'static str {
    match kind {
        CheckKind::Identity => "identity",
        CheckKind::BusinessRegistration => "business_registration",
        CheckKind::PersonalTutorRegistration => "personal_tutor_registration",
    }
}

/// Fixed at room creation (brief decision 6). Every submit and re-verify must match exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationLevel {
    SelfDeclared,
    Verified(BTreeSet<CheckKind>),
}

impl VerificationLevel {
    pub fn self_declared() -> Self {
        Self::SelfDeclared
    }

    pub fn verified(checks: impl IntoIterator<Item = CheckKind>) -> Self {
        Self::Verified(checks.into_iter().collect())
    }

    pub fn verified_all_checks() -> Self {
        Self::verified(CheckKind::ALL)
    }

    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified(_))
    }

    pub fn base_str(&self) -> &'static str {
        match self {
            Self::SelfDeclared => "SELF_DECLARED",
            Self::Verified(_) => "VERIFIED",
        }
    }

    pub fn check_names(&self) -> Vec<&'static str> {
        match self {
            Self::SelfDeclared => Vec::new(),
            Self::Verified(checks) => CheckKind::ALL
                .into_iter()
                .filter(|kind| checks.contains(kind))
                .map(check_kind_str)
                .collect(),
        }
    }

    pub fn from_parts(base: &str, checks: &[String]) -> Result<Self, String> {
        match base {
            "SELF_DECLARED" => {
                if !checks.is_empty() {
                    return Err("SELF_DECLARED level cannot include verification checks".into());
                }
                Ok(Self::SelfDeclared)
            }
            "VERIFIED" => {
                let parsed: BTreeSet<CheckKind> = checks
                    .iter()
                    .map(|raw| parse_check_kind(raw))
                    .collect::<Result<_, _>>()?;
                Ok(Self::Verified(parsed))
            }
            other => Err(format!("{other:?} is not one of [SELF_DECLARED, VERIFIED]")),
        }
    }
}

impl fmt::Display for VerificationLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.base_str())?;
        let names = self.check_names();
        if !names.is_empty() {
            write!(f, "({})", names.join(","))?;
        }
        Ok(())
    }
}

impl FromStr for VerificationLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "SELF_DECLARED" {
            return Ok(Self::SelfDeclared);
        }
        if s == "VERIFIED" {
            return Ok(Self::Verified(BTreeSet::new()));
        }
        if let Some(inner) = s
            .strip_prefix("VERIFIED(")
            .and_then(|v| v.strip_suffix(')'))
        {
            if inner.is_empty() {
                return Ok(Self::Verified(BTreeSet::new()));
            }
            let checks: Vec<String> = inner
                .split(',')
                .map(|part| part.trim().to_owned())
                .collect();
            return Self::from_parts("VERIFIED", &checks);
        }
        Err(format!(
            "{s:?} is not SELF_DECLARED, VERIFIED, or VERIFIED(check,...)"
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideHold {
    Clear,
    Flagged,
    Disclosed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Disclosures {
    pub seeker: bool,
    pub tutor: bool,
}

impl Disclosures {
    pub const NONE: Self = Self {
        seeker: false,
        tutor: false,
    };

    pub fn for_side(self, side: Side) -> bool {
        match side {
            Side::Seeker => self.seeker,
            Side::Tutor => self.tutor,
        }
    }

    pub fn set(&mut self, side: Side, value: bool) {
        match side {
            Side::Seeker => self.seeker = value,
            Side::Tutor => self.tutor = value,
        }
    }
}

/// Reachable hold combinations for a two-party room.
/// Enum variants make non-flagged hold combinations unrepresentable at compile time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldState {
    FlaggedSeeker,
    FlaggedTutor,
    FlaggedBoth,
    DisclosedSeeker,
    DisclosedTutor,
}

impl HoldState {
    pub fn new(seeker: SideHold, tutor: SideHold) -> Option<Self> {
        match (seeker, tutor) {
            (SideHold::Flagged, SideHold::Clear) => Some(Self::FlaggedSeeker),
            (SideHold::Clear, SideHold::Flagged) => Some(Self::FlaggedTutor),
            (SideHold::Flagged, SideHold::Flagged) => Some(Self::FlaggedBoth),
            (SideHold::Disclosed, SideHold::Flagged) => Some(Self::DisclosedSeeker),
            (SideHold::Flagged, SideHold::Disclosed) => Some(Self::DisclosedTutor),
            _ => None,
        }
    }

    pub fn for_side(self, side: Side) -> SideHold {
        match (self, side) {
            (Self::FlaggedSeeker, Side::Seeker) => SideHold::Flagged,
            (Self::FlaggedSeeker, Side::Tutor) => SideHold::Clear,
            (Self::FlaggedTutor, Side::Seeker) => SideHold::Clear,
            (Self::FlaggedTutor, Side::Tutor) => SideHold::Flagged,
            (Self::FlaggedBoth, _) => SideHold::Flagged,
            (Self::DisclosedSeeker, Side::Seeker) => SideHold::Disclosed,
            (Self::DisclosedSeeker, Side::Tutor) => SideHold::Flagged,
            (Self::DisclosedTutor, Side::Seeker) => SideHold::Flagged,
            (Self::DisclosedTutor, Side::Tutor) => SideHold::Disclosed,
        }
    }

    pub fn is_flagged(self, side: Side) -> bool {
        !matches!(self.for_side(side), SideHold::Clear)
    }

    pub fn disclosures(self) -> Disclosures {
        Disclosures {
            seeker: self.for_side(Side::Seeker) == SideHold::Disclosed,
            tutor: self.for_side(Side::Tutor) == SideHold::Disclosed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomPhase {
    PendingPayment,
    Created,
    WaitingForCounterparty {
        sealed_by: Side,
    },
    Held(HoldState),
    Negotiating {
        round: u8,
        last_proposer: Option<Side>,
    },
    AwaitingHumanConsent {
        consented_by: BTreeSet<Side>,
    },
    Connected,
    Declined,
    Expired,
}

impl RoomPhase {
    pub fn status(&self) -> RoomStatus {
        match self {
            RoomPhase::PendingPayment => RoomStatus::PendingPayment,
            RoomPhase::Created => RoomStatus::Created,
            RoomPhase::WaitingForCounterparty { .. } => RoomStatus::WaitingForCounterparty,
            RoomPhase::Held(_) => RoomStatus::Held,
            RoomPhase::Negotiating { .. } => RoomStatus::Negotiating,
            RoomPhase::AwaitingHumanConsent { .. } => RoomStatus::AwaitingHumanConsent,
            RoomPhase::Connected => RoomStatus::Connected,
            RoomPhase::Declined => RoomStatus::Declined,
            RoomPhase::Expired => RoomStatus::Expired,
        }
    }

    pub fn sealed_by(&self) -> BTreeSet<Side> {
        match self {
            RoomPhase::WaitingForCounterparty { sealed_by } => BTreeSet::from([*sealed_by]),
            RoomPhase::Held(_) => BTreeSet::from([Side::Seeker, Side::Tutor]),
            RoomPhase::PendingPayment
            | RoomPhase::Created
            | RoomPhase::Negotiating { .. }
            | RoomPhase::AwaitingHumanConsent { .. }
            | RoomPhase::Connected
            | RoomPhase::Declined
            | RoomPhase::Expired => BTreeSet::new(),
        }
    }

    pub fn hold_state(&self) -> Option<HoldState> {
        match self {
            RoomPhase::Held(hold) => Some(*hold),
            _ => None,
        }
    }

    pub fn from_db(
        level: &VerificationLevel,
        status: RoomStatus,
        sealed_by: BTreeSet<Side>,
        hold_state: Option<HoldState>,
        proposal_count: u8,
        last_proposer: Option<Side>,
        consented_by: BTreeSet<Side>,
    ) -> Result<Self, String> {
        match (status, hold_state) {
            (RoomStatus::PendingPayment, None)
                if sealed_by.is_empty() && proposal_count == 0 && consented_by.is_empty() =>
            {
                Ok(RoomPhase::PendingPayment)
            }
            (RoomStatus::Created, None)
                if sealed_by.is_empty() && proposal_count == 0 && consented_by.is_empty() =>
            {
                Ok(RoomPhase::Created)
            }
            (RoomStatus::WaitingForCounterparty, None)
                if sealed_by.len() == 1 && proposal_count == 0 && consented_by.is_empty() =>
            {
                let side = *sealed_by.iter().next().expect("len == 1");
                Ok(RoomPhase::WaitingForCounterparty { sealed_by: side })
            }
            (RoomStatus::Held, Some(hold))
                if level.is_verified()
                    && sealed_by.len() == 2
                    && proposal_count == 0
                    && consented_by.is_empty() =>
            {
                Ok(RoomPhase::Held(hold))
            }
            (RoomStatus::Negotiating, None)
                if sealed_by.is_empty()
                    && proposal_count <= MAX_PROPOSAL_ROUNDS
                    && (proposal_count == 0) == last_proposer.is_none()
                    && consented_by.is_empty() =>
            {
                Ok(RoomPhase::Negotiating {
                    round: proposal_count,
                    last_proposer,
                })
            }
            (RoomStatus::AwaitingHumanConsent, None)
                if sealed_by.is_empty()
                    && (1..=MAX_PROPOSAL_ROUNDS).contains(&proposal_count)
                    && consented_by.len() < 2 =>
            {
                Ok(RoomPhase::AwaitingHumanConsent { consented_by })
            }
            (RoomStatus::Connected, None) if sealed_by.is_empty() => Ok(RoomPhase::Connected),
            (RoomStatus::Declined, None) if sealed_by.is_empty() => Ok(RoomPhase::Declined),
            (RoomStatus::Expired, None) if sealed_by.is_empty() => Ok(RoomPhase::Expired),
            _ => Err(format!(
                "inconsistent room state: level={level} status={status} sealed={} hold={hold_state:?} proposals={proposal_count} consented={}",
                sealed_by.len(),
                consented_by.len(),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    pub level: VerificationLevel,
    pub phase: RoomPhase,
}

impl Room {
    pub fn status(&self) -> RoomStatus {
        self.phase.status()
    }

    pub fn sealed_by(&self) -> BTreeSet<Side> {
        self.phase.sealed_by()
    }

    pub fn hold_state(&self) -> Option<HoldState> {
        self.phase.hold_state()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomEvent {
    PaymentConfirmed,
    FirstSubmitted { by: Side, level: VerificationLevel },
    SecondSubmitted { by: Side, level: VerificationLevel },
    Disclosed { by: Side },
    Reverified { by: Side, level: VerificationLevel },
    ProposalSubmitted { by: Side },
    ProposalAccepted { by: Side },
    HumanConsented { by: Side },
    Declined { by: Side },
    TtlExpired,
}

impl RoomEvent {
    pub fn kind(&self) -> EventKind {
        match self {
            RoomEvent::PaymentConfirmed => EventKind::PaymentConfirmed,
            RoomEvent::FirstSubmitted { .. } => EventKind::FirstSubmitted,
            RoomEvent::SecondSubmitted { .. } => EventKind::SecondSubmitted,
            RoomEvent::Disclosed { .. } => EventKind::Disclosed,
            RoomEvent::Reverified { .. } => EventKind::Reverified,
            RoomEvent::ProposalSubmitted { .. } => EventKind::ProposalSubmitted,
            RoomEvent::ProposalAccepted { .. } => EventKind::ProposalAccepted,
            RoomEvent::HumanConsented { .. } => EventKind::HumanConsented,
            RoomEvent::Declined { .. } => EventKind::RoomDeclined,
            RoomEvent::TtlExpired => EventKind::TtlExpired,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    RoomCreated,
    PaymentConfirmed,
    FirstSubmitted,
    SecondSubmitted,
    HoldRequired,
    Disclosed,
    Reverified,
    ProposalSubmitted,
    ProposalAccepted,
    HumanConsented,
    RoomDeclined,
    TtlExpired,
    Refunded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedEvent {
    pub event: EventKind,
    pub from: RoomStatus,
    pub to: RoomStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    SetPaidAt,
    SealInput,
    StoreMatchResults,
    StoreHoldNotices,
    RecordProposal { round: u8, by: Side },
    AcceptProposal { round: u8, by: Side },
    RecordConsent { by: Side },
    SetConnectedAt,
    DeleteSealedInputs,
    ClearNotices,
    MarkRefundDue,
    RecordEvent(RecordedEvent),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CombineDecision {
    Negotiate,
    Held { flagged: BTreeSet<Side> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CombineOrigin {
    SecondSubmit,
    Disclose,
    Reverify,
}

/// Linear proof token constructible only by `transition`. Carries the exact `Disclosures` for
/// evaluation and resolves a `CombineDecision` into the next legal `RoomPhase` and `Effect`s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCombine {
    from: RoomStatus,
    is_verified: bool,
    origin: CombineOrigin,
    disclosures: Disclosures,
}

impl PendingCombine {
    pub fn from_status(&self) -> RoomStatus {
        self.from
    }

    pub fn disclosures(&self) -> Disclosures {
        self.disclosures
    }

    pub fn seals_input_before_combine(&self) -> bool {
        match self.origin {
            CombineOrigin::SecondSubmit => self.is_verified,
            CombineOrigin::Reverify => true,
            CombineOrigin::Disclose => false,
        }
    }

    pub fn resolve(
        self,
        decision: CombineDecision,
    ) -> Result<(RoomPhase, Vec<Effect>), TransitionError> {
        let origin_event = match self.origin {
            CombineOrigin::SecondSubmit => EventKind::SecondSubmitted,
            CombineOrigin::Disclose => EventKind::Disclosed,
            CombineOrigin::Reverify => EventKind::Reverified,
        };
        match decision {
            CombineDecision::Negotiate => Ok((
                RoomPhase::Negotiating {
                    round: 0,
                    last_proposer: None,
                },
                vec![
                    Effect::StoreMatchResults,
                    Effect::DeleteSealedInputs,
                    Effect::RecordEvent(RecordedEvent {
                        event: origin_event,
                        from: self.from,
                        to: RoomStatus::Negotiating,
                    }),
                ],
            )),
            CombineDecision::Held { flagged } => {
                if !self.is_verified {
                    return Err(TransitionError::InvalidCombineOutcome);
                }
                let side_hold = |side: Side| -> SideHold {
                    if !flagged.contains(&side) {
                        SideHold::Clear
                    } else if self.disclosures.for_side(side) {
                        SideHold::Disclosed
                    } else {
                        SideHold::Flagged
                    }
                };
                let hold = HoldState::new(side_hold(Side::Seeker), side_hold(Side::Tutor))
                    .ok_or(TransitionError::InvalidCombineOutcome)?;

                let mut effects = vec![Effect::StoreHoldNotices];
                match self.origin {
                    CombineOrigin::SecondSubmit => {
                        effects.push(Effect::RecordEvent(RecordedEvent {
                            event: EventKind::SecondSubmitted,
                            from: RoomStatus::WaitingForCounterparty,
                            to: RoomStatus::WaitingForCounterparty,
                        }));
                        effects.push(Effect::RecordEvent(RecordedEvent {
                            event: EventKind::HoldRequired,
                            from: RoomStatus::WaitingForCounterparty,
                            to: RoomStatus::Held,
                        }));
                    }
                    CombineOrigin::Disclose | CombineOrigin::Reverify => {
                        effects.push(Effect::RecordEvent(RecordedEvent {
                            event: origin_event,
                            from: RoomStatus::Held,
                            to: RoomStatus::Held,
                        }));
                    }
                }
                Ok((RoomPhase::Held(hold), effects))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transition {
    Direct {
        next: RoomPhase,
        effects: Vec<Effect>,
    },
    NeedsCombine(PendingCombine),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransitionError {
    #[error("{event} is not allowed in {from}")]
    NotAllowed { from: RoomStatus, event: EventKind },
    #[error("this room asks for level {room}, and the submit completed {submitted}")]
    LevelMismatch {
        room: VerificationLevel,
        submitted: VerificationLevel,
    },
    #[error("proposal round limit of {max} exceeded")]
    RoundLimitExceeded { max: u8 },
    #[error("combine returned an outcome that does not match the room state")]
    InvalidCombineOutcome,
}

/// Classifies an initial submit (`Created` or `WaitingForCounterparty`) as first or second.
pub fn submit_event(room: &Room, by: Side, level: VerificationLevel) -> RoomEvent {
    match room.phase {
        RoomPhase::WaitingForCounterparty { sealed_by } if sealed_by != by => {
            RoomEvent::SecondSubmitted { by, level }
        }
        _ => RoomEvent::FirstSubmitted { by, level },
    }
}

pub fn transition(room: &Room, event: &RoomEvent) -> Result<Transition, TransitionError> {
    if let RoomEvent::FirstSubmitted { level, .. }
    | RoomEvent::SecondSubmitted { level, .. }
    | RoomEvent::Reverified { level, .. } = event
        && *level != room.level
    {
        return Err(TransitionError::LevelMismatch {
            room: room.level.clone(),
            submitted: level.clone(),
        });
    }

    let from = room.status();
    let not_allowed = || TransitionError::NotAllowed {
        from,
        event: event.kind(),
    };

    match (&room.phase, event) {
        (RoomPhase::PendingPayment, RoomEvent::PaymentConfirmed) => Ok(Transition::Direct {
            next: RoomPhase::Created,
            effects: vec![
                Effect::SetPaidAt,
                Effect::RecordEvent(RecordedEvent {
                    event: EventKind::PaymentConfirmed,
                    from: RoomStatus::PendingPayment,
                    to: RoomStatus::Created,
                }),
            ],
        }),
        (RoomPhase::Created, RoomEvent::FirstSubmitted { by, .. }) => Ok(Transition::Direct {
            next: RoomPhase::WaitingForCounterparty { sealed_by: *by },
            effects: vec![
                Effect::SealInput,
                Effect::RecordEvent(RecordedEvent {
                    event: EventKind::FirstSubmitted,
                    from: RoomStatus::Created,
                    to: RoomStatus::WaitingForCounterparty,
                }),
            ],
        }),
        (RoomPhase::WaitingForCounterparty { sealed_by }, RoomEvent::FirstSubmitted { by, .. })
            if *sealed_by == *by && !room.level.is_verified() =>
        {
            Ok(Transition::Direct {
                next: RoomPhase::WaitingForCounterparty { sealed_by: *by },
                effects: vec![Effect::SealInput],
            })
        }
        (
            RoomPhase::WaitingForCounterparty { sealed_by },
            RoomEvent::SecondSubmitted { by, .. },
        ) if *sealed_by != *by => Ok(Transition::NeedsCombine(PendingCombine {
            from: RoomStatus::WaitingForCounterparty,
            is_verified: room.level.is_verified(),
            origin: CombineOrigin::SecondSubmit,
            disclosures: Disclosures::NONE,
        })),
        (RoomPhase::Held(hold), RoomEvent::Disclosed { by }) if room.level.is_verified() => {
            match hold.for_side(*by) {
                SideHold::Clear => Err(not_allowed()),
                SideHold::Disclosed => Ok(Transition::Direct {
                    next: RoomPhase::Held(*hold),
                    effects: vec![],
                }),
                SideHold::Flagged => {
                    let mut disclosures = hold.disclosures();
                    disclosures.set(*by, true);
                    Ok(Transition::NeedsCombine(PendingCombine {
                        from: RoomStatus::Held,
                        is_verified: true,
                        origin: CombineOrigin::Disclose,
                        disclosures,
                    }))
                }
            }
        }
        (RoomPhase::Held(hold), RoomEvent::Reverified { by, .. })
            if room.level.is_verified() && hold.is_flagged(*by) =>
        {
            let mut disclosures = hold.disclosures();
            disclosures.set(*by, false);
            Ok(Transition::NeedsCombine(PendingCombine {
                from: RoomStatus::Held,
                is_verified: true,
                origin: CombineOrigin::Reverify,
                disclosures,
            }))
        }
        (RoomPhase::Negotiating { round, .. }, RoomEvent::ProposalSubmitted { by }) => {
            if *round >= MAX_PROPOSAL_ROUNDS {
                return Err(TransitionError::RoundLimitExceeded {
                    max: MAX_PROPOSAL_ROUNDS,
                });
            }
            let next_round = *round + 1;
            Ok(Transition::Direct {
                next: RoomPhase::Negotiating {
                    round: next_round,
                    last_proposer: Some(*by),
                },
                effects: vec![
                    Effect::RecordProposal {
                        round: next_round,
                        by: *by,
                    },
                    Effect::RecordEvent(RecordedEvent {
                        event: EventKind::ProposalSubmitted,
                        from: RoomStatus::Negotiating,
                        to: RoomStatus::Negotiating,
                    }),
                ],
            })
        }
        (
            RoomPhase::Negotiating {
                round,
                last_proposer: Some(proposer),
            },
            RoomEvent::ProposalAccepted { by },
        ) if *round >= 1 && *proposer != *by => Ok(Transition::Direct {
            next: RoomPhase::AwaitingHumanConsent {
                consented_by: BTreeSet::new(),
            },
            effects: vec![
                Effect::AcceptProposal {
                    round: *round,
                    by: *by,
                },
                Effect::RecordEvent(RecordedEvent {
                    event: EventKind::ProposalAccepted,
                    from: RoomStatus::Negotiating,
                    to: RoomStatus::AwaitingHumanConsent,
                }),
            ],
        }),
        (RoomPhase::AwaitingHumanConsent { consented_by }, RoomEvent::HumanConsented { by }) => {
            if consented_by.contains(by) {
                return Ok(Transition::Direct {
                    next: RoomPhase::AwaitingHumanConsent {
                        consented_by: consented_by.clone(),
                    },
                    effects: vec![],
                });
            }
            let mut next_consented = consented_by.clone();
            next_consented.insert(*by);
            if next_consented.len() == 2 {
                Ok(Transition::Direct {
                    next: RoomPhase::Connected,
                    effects: vec![
                        Effect::RecordConsent { by: *by },
                        Effect::DeleteSealedInputs,
                        Effect::SetConnectedAt,
                        Effect::RecordEvent(RecordedEvent {
                            event: EventKind::HumanConsented,
                            from: RoomStatus::AwaitingHumanConsent,
                            to: RoomStatus::Connected,
                        }),
                    ],
                })
            } else {
                Ok(Transition::Direct {
                    next: RoomPhase::AwaitingHumanConsent {
                        consented_by: next_consented,
                    },
                    effects: vec![
                        Effect::RecordConsent { by: *by },
                        Effect::RecordEvent(RecordedEvent {
                            event: EventKind::HumanConsented,
                            from: RoomStatus::AwaitingHumanConsent,
                            to: RoomStatus::AwaitingHumanConsent,
                        }),
                    ],
                })
            }
        }
        (
            RoomPhase::PendingPayment
            | RoomPhase::Created
            | RoomPhase::WaitingForCounterparty { .. }
            | RoomPhase::Held(_)
            | RoomPhase::Negotiating { .. }
            | RoomPhase::AwaitingHumanConsent { .. },
            RoomEvent::Declined { .. },
        ) => {
            let mut effects = vec![Effect::DeleteSealedInputs, Effect::ClearNotices];
            if from != RoomStatus::PendingPayment {
                effects.push(Effect::MarkRefundDue);
            }
            effects.push(Effect::RecordEvent(RecordedEvent {
                event: EventKind::RoomDeclined,
                from,
                to: RoomStatus::Declined,
            }));
            Ok(Transition::Direct {
                next: RoomPhase::Declined,
                effects,
            })
        }
        (
            RoomPhase::PendingPayment
            | RoomPhase::Created
            | RoomPhase::WaitingForCounterparty { .. }
            | RoomPhase::Held(_)
            | RoomPhase::Negotiating { .. }
            | RoomPhase::AwaitingHumanConsent { .. },
            RoomEvent::TtlExpired,
        ) => {
            let mut effects = vec![Effect::DeleteSealedInputs, Effect::ClearNotices];
            if from != RoomStatus::PendingPayment {
                effects.push(Effect::MarkRefundDue);
            }
            effects.push(Effect::RecordEvent(RecordedEvent {
                event: EventKind::TtlExpired,
                from,
                to: RoomStatus::Expired,
            }));
            Ok(Transition::Direct {
                next: RoomPhase::Expired,
                effects,
            })
        }
        _ => Err(not_allowed()),
    }
}

pub fn is_expirable(status: RoomStatus) -> bool {
    matches!(
        status,
        RoomStatus::PendingPayment
            | RoomStatus::Created
            | RoomStatus::WaitingForCounterparty
            | RoomStatus::Held
            | RoomStatus::Negotiating
            | RoomStatus::AwaitingHumanConsent
    )
}

pub fn is_overdue(anchor: OffsetDateTime, now: OffsetDateTime) -> bool {
    now >= anchor + ROOM_TTL
}

macro_rules! named {
    ($ty:ident { $($variant:ident => $name:literal),* $(,)? }) => {
        impl $ty {
            pub const ALL: &[$ty] = &[$($ty::$variant),*];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($ty::$variant => $name),*
                }
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $ty {
            type Err = String;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::ALL.iter().copied().find(|v| v.as_str() == s).ok_or_else(|| {
                    let names: Vec<_> = Self::ALL.iter().map(|v| v.as_str()).collect();
                    format!("{s:?} is not one of [{}]", names.join(", "))
                })
            }
        }
    };
}

named!(RoomStatus {
    PendingPayment => "PENDING_PAYMENT",
    Created => "CREATED",
    WaitingForCounterparty => "WAITING_FOR_COUNTERPARTY",
    Held => "HELD",
    Negotiating => "NEGOTIATING",
    AwaitingHumanConsent => "AWAITING_HUMAN_CONSENT",
    Connected => "CONNECTED",
    Declined => "DECLINED",
    Expired => "EXPIRED",
});

named!(Side {
    Seeker => "seeker",
    Tutor => "tutor",
});

named!(HoldState {
    FlaggedSeeker => "FLAGGED_SEEKER",
    FlaggedTutor => "FLAGGED_TUTOR",
    FlaggedBoth => "FLAGGED_BOTH",
    DisclosedSeeker => "DISCLOSED_SEEKER",
    DisclosedTutor => "DISCLOSED_TUTOR",
});

named!(EventKind {
    RoomCreated => "ROOM_CREATED",
    PaymentConfirmed => "PAYMENT_CONFIRMED",
    FirstSubmitted => "FIRST_SUBMITTED",
    SecondSubmitted => "SECOND_SUBMITTED",
    HoldRequired => "HOLD_REQUIRED",
    Disclosed => "DISCLOSED",
    Reverified => "REVERIFIED",
    ProposalSubmitted => "PROPOSAL_SUBMITTED",
    ProposalAccepted => "PROPOSAL_ACCEPTED",
    HumanConsented => "HUMAN_CONSENTED",
    RoomDeclined => "ROOM_DECLINED",
    TtlExpired => "TTL_EXPIRED",
    Refunded => "REFUNDED",
});

#[cfg(test)]
mod tests {
    use super::*;

    fn room(level: VerificationLevel, phase: RoomPhase) -> Room {
        Room { level, phase }
    }

    fn verified_identity() -> VerificationLevel {
        VerificationLevel::verified([CheckKind::Identity])
    }

    #[test]
    fn happy_path_self_declared_reaches_connected() {
        let level = VerificationLevel::self_declared();
        let r = room(level.clone(), RoomPhase::Created);

        let Transition::Direct { next, effects } = transition(
            &r,
            &RoomEvent::FirstSubmitted {
                by: Side::Seeker,
                level: level.clone(),
            },
        )
        .unwrap() else {
            panic!("first submit must be direct");
        };
        assert_eq!(
            next,
            RoomPhase::WaitingForCounterparty {
                sealed_by: Side::Seeker
            }
        );
        assert!(effects.contains(&Effect::SealInput));

        let r = room(level.clone(), next);
        let Transition::NeedsCombine(pending) = transition(
            &r,
            &RoomEvent::SecondSubmitted {
                by: Side::Tutor,
                level: level.clone(),
            },
        )
        .unwrap() else {
            panic!("second submit must require combine");
        };
        assert!(!pending.seals_input_before_combine());
        let (next, effects) = pending.resolve(CombineDecision::Negotiate).unwrap();
        assert_eq!(
            next,
            RoomPhase::Negotiating {
                round: 0,
                last_proposer: None,
            }
        );
        assert!(effects.contains(&Effect::StoreMatchResults));
        assert!(effects.contains(&Effect::DeleteSealedInputs));

        let r = room(level.clone(), next);
        let Transition::Direct { next, effects } =
            transition(&r, &RoomEvent::ProposalSubmitted { by: Side::Seeker }).unwrap()
        else {
            panic!("proposal must be direct");
        };
        assert_eq!(
            next,
            RoomPhase::Negotiating {
                round: 1,
                last_proposer: Some(Side::Seeker),
            }
        );
        assert!(effects.contains(&Effect::RecordProposal {
            round: 1,
            by: Side::Seeker,
        }));

        let r = room(level.clone(), next);
        let Transition::Direct { next, effects } =
            transition(&r, &RoomEvent::ProposalAccepted { by: Side::Tutor }).unwrap()
        else {
            panic!("accept must be direct");
        };
        assert_eq!(
            next,
            RoomPhase::AwaitingHumanConsent {
                consented_by: BTreeSet::new(),
            }
        );
        assert!(effects.contains(&Effect::AcceptProposal {
            round: 1,
            by: Side::Tutor,
        }));

        let r = room(level.clone(), next);
        let Transition::Direct { next, .. } =
            transition(&r, &RoomEvent::HumanConsented { by: Side::Seeker }).unwrap()
        else {
            panic!("first consent must be direct");
        };
        assert_eq!(
            next,
            RoomPhase::AwaitingHumanConsent {
                consented_by: BTreeSet::from([Side::Seeker]),
            }
        );

        let r = room(level.clone(), next);
        let Transition::Direct { next, effects } =
            transition(&r, &RoomEvent::HumanConsented { by: Side::Seeker }).unwrap()
        else {
            panic!("duplicate consent must be idempotent");
        };
        assert!(effects.is_empty());
        assert_eq!(next.status(), RoomStatus::AwaitingHumanConsent);

        let r = room(level, next);
        let Transition::Direct { next, effects } =
            transition(&r, &RoomEvent::HumanConsented { by: Side::Tutor }).unwrap()
        else {
            panic!("second consent must connect");
        };
        assert_eq!(next, RoomPhase::Connected);
        assert!(effects.contains(&Effect::DeleteSealedInputs));
        assert!(effects.contains(&Effect::SetConnectedAt));
    }

    #[test]
    fn payment_confirmed_advances_pending_payment_to_created() {
        let r = room(verified_identity(), RoomPhase::PendingPayment);
        let Transition::Direct { next, effects } =
            transition(&r, &RoomEvent::PaymentConfirmed).unwrap()
        else {
            panic!("payment confirmation must be direct");
        };
        assert_eq!(next, RoomPhase::Created);
        assert!(effects.contains(&Effect::SetPaidAt));

        let err = transition(
            &room(verified_identity(), RoomPhase::Created),
            &RoomEvent::PaymentConfirmed,
        )
        .unwrap_err();
        assert_eq!(
            err,
            TransitionError::NotAllowed {
                from: RoomStatus::Created,
                event: EventKind::PaymentConfirmed,
            }
        );
    }

    #[test]
    fn level_mismatch_rejected_on_every_submit_and_reverify() {
        let verified = verified_identity();
        let self_declared = VerificationLevel::self_declared();
        let broader =
            VerificationLevel::verified([CheckKind::Identity, CheckKind::BusinessRegistration]);

        let err = transition(
            &room(verified.clone(), RoomPhase::Created),
            &RoomEvent::FirstSubmitted {
                by: Side::Seeker,
                level: self_declared.clone(),
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            TransitionError::LevelMismatch {
                room: verified.clone(),
                submitted: self_declared.clone(),
            }
        );

        let err = transition(
            &room(
                verified.clone(),
                RoomPhase::WaitingForCounterparty {
                    sealed_by: Side::Seeker,
                },
            ),
            &RoomEvent::SecondSubmitted {
                by: Side::Tutor,
                level: broader.clone(),
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            TransitionError::LevelMismatch {
                room: verified.clone(),
                submitted: broader,
            }
        );

        let err = transition(
            &room(verified.clone(), RoomPhase::Held(HoldState::FlaggedTutor)),
            &RoomEvent::Reverified {
                by: Side::Tutor,
                level: self_declared.clone(),
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            TransitionError::LevelMismatch {
                room: verified,
                submitted: self_declared,
            }
        );
    }

    #[test]
    fn proposals_cap_at_five_rounds_and_require_counterparty_accept() {
        let level = VerificationLevel::self_declared();
        let mut phase = RoomPhase::Negotiating {
            round: 0,
            last_proposer: None,
        };

        assert!(matches!(
            transition(
                &room(level.clone(), phase.clone()),
                &RoomEvent::ProposalAccepted { by: Side::Tutor }
            ),
            Err(TransitionError::NotAllowed {
                from: RoomStatus::Negotiating,
                event: EventKind::ProposalAccepted,
            })
        ));

        for round in 1..=MAX_PROPOSAL_ROUNDS {
            let side = if round % 2 == 1 {
                Side::Seeker
            } else {
                Side::Tutor
            };
            let Transition::Direct { next, .. } = transition(
                &room(level.clone(), phase),
                &RoomEvent::ProposalSubmitted { by: side },
            )
            .unwrap() else {
                panic!("proposal must be direct");
            };
            assert_eq!(
                next,
                RoomPhase::Negotiating {
                    round,
                    last_proposer: Some(side),
                }
            );
            assert!(matches!(
                transition(
                    &room(level.clone(), next.clone()),
                    &RoomEvent::ProposalAccepted { by: side }
                ),
                Err(TransitionError::NotAllowed {
                    from: RoomStatus::Negotiating,
                    event: EventKind::ProposalAccepted,
                })
            ));
            phase = next;
        }

        let err = transition(
            &room(level.clone(), phase.clone()),
            &RoomEvent::ProposalSubmitted { by: Side::Tutor },
        )
        .unwrap_err();
        assert_eq!(
            err,
            TransitionError::RoundLimitExceeded {
                max: MAX_PROPOSAL_ROUNDS,
            }
        );

        let Transition::Direct { next, .. } = transition(
            &room(level, phase),
            &RoomEvent::ProposalAccepted { by: Side::Tutor },
        )
        .unwrap() else {
            panic!("round 5 proposal can still be accepted");
        };
        assert_eq!(next.status(), RoomStatus::AwaitingHumanConsent);
    }

    #[test]
    fn hold_state_invariants_and_disclosure_reverify_flow() {
        assert_eq!(HoldState::new(SideHold::Clear, SideHold::Clear), None);
        assert_eq!(HoldState::new(SideHold::Disclosed, SideHold::Clear), None);
        assert_eq!(HoldState::new(SideHold::Clear, SideHold::Disclosed), None);
        assert_eq!(
            HoldState::new(SideHold::Disclosed, SideHold::Disclosed),
            None
        );

        for hold in HoldState::ALL {
            let roundtrip: HoldState = hold.as_str().parse().unwrap();
            assert_eq!(roundtrip, *hold);
            assert!(
                hold.for_side(Side::Seeker) == SideHold::Flagged
                    || hold.for_side(Side::Tutor) == SideHold::Flagged,
                "every HoldState must have at least one Flagged side"
            );
        }

        let self_level = VerificationLevel::self_declared();
        let r = room(
            self_level.clone(),
            RoomPhase::WaitingForCounterparty {
                sealed_by: Side::Seeker,
            },
        );
        let Transition::NeedsCombine(pending) = transition(
            &r,
            &RoomEvent::SecondSubmitted {
                by: Side::Tutor,
                level: self_level,
            },
        )
        .unwrap() else {
            panic!("needs combine");
        };
        assert_eq!(
            pending.resolve(CombineDecision::Held {
                flagged: BTreeSet::from([Side::Tutor]),
            }),
            Err(TransitionError::InvalidCombineOutcome)
        );

        let verified = verified_identity();
        let r = room(
            verified.clone(),
            RoomPhase::WaitingForCounterparty {
                sealed_by: Side::Seeker,
            },
        );
        let Transition::NeedsCombine(pending) = transition(
            &r,
            &RoomEvent::SecondSubmitted {
                by: Side::Tutor,
                level: verified.clone(),
            },
        )
        .unwrap() else {
            panic!("needs combine");
        };
        assert!(pending.seals_input_before_combine());
        let (held_phase, effects) = pending
            .resolve(CombineDecision::Held {
                flagged: BTreeSet::from([Side::Seeker, Side::Tutor]),
            })
            .unwrap();
        assert_eq!(held_phase, RoomPhase::Held(HoldState::FlaggedBoth));
        assert!(effects.contains(&Effect::StoreHoldNotices));

        let r = room(verified.clone(), held_phase);
        let Transition::NeedsCombine(pending) =
            transition(&r, &RoomEvent::Disclosed { by: Side::Seeker }).unwrap()
        else {
            panic!("disclosure needs combine");
        };
        assert_eq!(
            pending.disclosures(),
            Disclosures {
                seeker: true,
                tutor: false,
            }
        );
        let (held_phase, _) = pending
            .resolve(CombineDecision::Held {
                flagged: BTreeSet::from([Side::Seeker, Side::Tutor]),
            })
            .unwrap();
        assert_eq!(held_phase, RoomPhase::Held(HoldState::DisclosedSeeker));

        let r = room(verified.clone(), held_phase);
        let Transition::Direct { effects, .. } =
            transition(&r, &RoomEvent::Disclosed { by: Side::Seeker }).unwrap()
        else {
            panic!("repeat disclose is idempotent");
        };
        assert!(effects.is_empty());

        let Transition::NeedsCombine(pending) = transition(
            &r,
            &RoomEvent::Reverified {
                by: Side::Tutor,
                level: verified.clone(),
            },
        )
        .unwrap() else {
            panic!("reverify needs combine");
        };
        assert!(pending.seals_input_before_combine());
        let (negotiating, effects) = pending.resolve(CombineDecision::Negotiate).unwrap();
        assert_eq!(negotiating.status(), RoomStatus::Negotiating);
        assert!(effects.contains(&Effect::DeleteSealedInputs));

        let r = room(verified, RoomPhase::Held(HoldState::FlaggedTutor));
        assert!(matches!(
            transition(&r, &RoomEvent::Disclosed { by: Side::Seeker }),
            Err(TransitionError::NotAllowed { .. })
        ));
    }

    #[test]
    fn decline_and_expire_delete_sealed_inputs_and_terminal_states_reject_all_events() {
        let level = VerificationLevel::self_declared();
        let active_phases = [
            RoomPhase::PendingPayment,
            RoomPhase::Created,
            RoomPhase::WaitingForCounterparty {
                sealed_by: Side::Seeker,
            },
            RoomPhase::Negotiating {
                round: 2,
                last_proposer: Some(Side::Seeker),
            },
            RoomPhase::AwaitingHumanConsent {
                consented_by: BTreeSet::from([Side::Seeker]),
            },
        ];

        for phase in active_phases {
            let r = room(level.clone(), phase);
            let from = r.status();
            assert!(is_expirable(from));

            let Transition::Direct { next, effects } =
                transition(&r, &RoomEvent::Declined { by: Side::Seeker }).unwrap()
            else {
                panic!("decline must be direct");
            };
            assert_eq!(next, RoomPhase::Declined);
            assert!(effects.contains(&Effect::DeleteSealedInputs));

            let Transition::Direct { next, effects } =
                transition(&r, &RoomEvent::TtlExpired).unwrap()
            else {
                panic!("expire must be direct");
            };
            assert_eq!(next, RoomPhase::Expired);
            assert!(effects.contains(&Effect::DeleteSealedInputs));
            assert_eq!(
                effects.contains(&Effect::MarkRefundDue),
                from != RoomStatus::PendingPayment
            );
        }

        let terminal_phases = [
            RoomPhase::Connected,
            RoomPhase::Declined,
            RoomPhase::Expired,
        ];
        let events = [
            RoomEvent::PaymentConfirmed,
            RoomEvent::FirstSubmitted {
                by: Side::Seeker,
                level: level.clone(),
            },
            RoomEvent::SecondSubmitted {
                by: Side::Tutor,
                level: level.clone(),
            },
            RoomEvent::Disclosed { by: Side::Seeker },
            RoomEvent::Reverified {
                by: Side::Seeker,
                level: level.clone(),
            },
            RoomEvent::ProposalSubmitted { by: Side::Seeker },
            RoomEvent::ProposalAccepted { by: Side::Tutor },
            RoomEvent::HumanConsented { by: Side::Seeker },
            RoomEvent::Declined { by: Side::Seeker },
            RoomEvent::TtlExpired,
        ];

        for phase in terminal_phases {
            assert!(!is_expirable(phase.status()));
            let r = room(level.clone(), phase);
            for event in &events {
                assert!(
                    matches!(
                        transition(&r, event),
                        Err(TransitionError::NotAllowed { .. })
                    ),
                    "terminal {:?} must reject {:?}",
                    r.status(),
                    event.kind()
                );
            }
        }
    }

    #[test]
    fn ttl_boundary_is_exact_at_seven_days() {
        let created = OffsetDateTime::UNIX_EPOCH;
        assert!(!is_overdue(
            created,
            created + Duration::days(7) - Duration::seconds(1)
        ));
        assert!(is_overdue(created, created + Duration::days(7)));
    }
}

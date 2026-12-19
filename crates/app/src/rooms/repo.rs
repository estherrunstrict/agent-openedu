//! Match rooms in Postgres. Every state transition runs inside one transaction holding a
//! `FOR UPDATE` row lock on `match_rooms`.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use engine::{
    FeeBand, MAX_HOURLY_WON, MatchReport, Modality, NARROWEST_FEE_BAND, PrivateAdvice,
    SLOTS_PER_WEEK, Won,
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use super::compute::{
    COMBINE_TIMEOUT, CheckContext, Compute, ComputeError, InputError, Outcome, Submission,
};
use super::seal::{self, NONCE_BYTES, OpenError, ParticipantToken, RoomCipher, RoomKey, Sealed};
use super::state::{
    CombineDecision, Effect, EventKind, HoldState, ROOM_TTL, Room, RoomEvent, RoomPhase,
    RoomStatus, Side, Transition, TransitionError, VerificationLevel, is_expirable, is_overdue,
    submit_event, transition,
};

const SWEEP_BATCH_SIZE: i64 = 500;
pub const MIN_TRIAL_DURATION_MINUTES: u16 = 15;
pub const MAX_TRIAL_DURATION_MINUTES: u16 = 180;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RoomId(pub Uuid);

#[derive(Debug)]
pub struct Invite {
    pub room_id: RoomId,
    pub key: RoomKey,
    pub token_seeker: ParticipantToken,
    pub token_tutor: ParticipantToken,
    pub status: RoomStatus,
    pub level: VerificationLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionOutcome {
    pub from: RoomStatus,
    pub to: RoomStatus,
    pub round: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalTerms {
    pub slot_index: u8,
    pub duration_minutes: u16,
    pub modality: Modality,
    pub fee_band: FeeBand,
}

impl ProposalTerms {
    pub fn validate(&self) -> Result<(), RoomError> {
        if usize::from(self.slot_index) >= SLOTS_PER_WEEK {
            return Err(RoomError::InvalidProposal("slot_index must be in 0..168"));
        }
        if !(MIN_TRIAL_DURATION_MINUTES..=MAX_TRIAL_DURATION_MINUTES)
            .contains(&self.duration_minutes)
        {
            return Err(RoomError::InvalidProposal(
                "duration_minutes must be in 15..=180",
            ));
        }
        let min = self.fee_band.min_won.get();
        let max = self.fee_band.max_won.get();
        if min < 0
            || max > MAX_HOURLY_WON
            || max <= min
            || min % NARROWEST_FEE_BAND != 0
            || max % NARROWEST_FEE_BAND != 0
        {
            return Err(RoomError::InvalidProposal(
                "fee_band must align on the 20,000 KRW coarse grid with min < max",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalRecord {
    pub round: u8,
    pub proposed_by: String,
    pub terms: ProposalTerms,
    pub accepted_by: Option<String>,
    pub accepted_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRow {
    pub event: EventKind,
    pub from: Option<RoomStatus>,
    pub to: RoomStatus,
    pub at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomView {
    pub id: RoomId,
    pub tutor_id: Option<Uuid>,
    pub status: RoomStatus,
    pub level: VerificationLevel,
    pub hold_state: Option<HoldState>,
    pub sealed_by: BTreeSet<Side>,
    pub proposal_count: u8,
    pub last_proposer: Option<Side>,
    pub accepted_round: Option<u8>,
    pub consented_by: BTreeSet<Side>,
    pub match_report: Option<MatchReport>,
    pub proposals: Vec<ProposalRecord>,
    pub created_at: OffsetDateTime,
    pub paid_at: Option<OffsetDateTime>,
    pub connected_at: Option<OffsetDateTime>,
    pub events: Vec<EventRow>,
}

#[derive(Debug, thiserror::Error)]
pub enum RoomError {
    #[error("no room has this participant token for this side")]
    UnknownToken,
    #[error("this is not the room's key")]
    WrongKey,
    #[error("the room expired before this action")]
    Expired,
    #[error("the room is already {0}")]
    Closed(RoomStatus),
    #[error("invalid proposal: {0}")]
    InvalidProposal(&'static str),
    #[error("rejected: {0}")]
    Rejected(#[from] TransitionError),
    #[error(transparent)]
    Compute(#[from] ComputeError),
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("a stored room row could not be read: {0}")]
    Unreadable(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

impl From<OpenError> for RoomError {
    fn from(_: OpenError) -> Self {
        RoomError::WrongKey
    }
}

struct Submitter<'a> {
    side: Side,
    cipher: &'a RoomCipher,
    submission: &'a Submission,
}

#[derive(Clone, Copy)]
struct RoomRef<'a> {
    id: RoomId,
    room: &'a Room,
    now: OffsetDateTime,
}

#[derive(Clone)]
pub struct RoomStore {
    pool: PgPool,
    compute: Arc<dyn Compute>,
    combine_timeout: Duration,
}

impl RoomStore {
    pub fn new(pool: PgPool, compute: Arc<dyn Compute>) -> Self {
        Self {
            pool,
            compute,
            combine_timeout: COMBINE_TIMEOUT,
        }
    }

    pub fn with_combine_timeout(mut self, timeout: Duration) -> Self {
        self.combine_timeout = timeout;
        self
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn create(&self, level: &VerificationLevel) -> Result<Invite, RoomError> {
        self.create_with_options(level, None, false).await
    }

    pub async fn create_with_options(
        &self,
        level: &VerificationLevel,
        tutor_id: Option<Uuid>,
        requires_payment: bool,
    ) -> Result<Invite, RoomError> {
        let room_id = RoomId(Uuid::new_v4());
        let key = RoomKey::generate();
        let token_seeker = ParticipantToken::generate();
        let token_tutor = ParticipantToken::generate();
        let initial_status = if requires_payment {
            RoomStatus::PendingPayment
        } else {
            RoomStatus::Created
        };
        let now = OffsetDateTime::now_utc();

        sqlx::query(
            "WITH ins_room AS (
                 INSERT INTO match_rooms (
                     id, tutor_id, status, base_level, checks, key_check, created_at, updated_at
                 )
                 VALUES ($1, $2, $3, $4, $5, $6, $9, $9)
                 RETURNING id
             ),
             ins_parties AS (
                 INSERT INTO room_parties (room_id, side, token_hash)
                 SELECT id, v.side, v.token_hash
                 FROM ins_room
                 CROSS JOIN (VALUES ('seeker', $7), ('tutor', $8)) AS v(side, token_hash)
             )
             INSERT INTO room_events (room_id, event, from_status, to_status, created_at)
             SELECT id, 'ROOM_CREATED', NULL, $3, $9
             FROM ins_room",
        )
        .bind(room_id.0)
        .bind(tutor_id)
        .bind(initial_status.as_str())
        .bind(level.base_str())
        .bind(level.check_names())
        .bind(seal::key_check(&key, &key_check_aad(room_id)))
        .bind(token_seeker.hash().as_bytes())
        .bind(token_tutor.hash().as_bytes())
        .bind(now)
        .execute(&self.pool)
        .await?;

        tracing::debug!(
            room = %room_id.0,
            level = %level,
            status = %initial_status,
            "match room created"
        );

        Ok(Invite {
            room_id,
            key,
            token_seeker,
            token_tutor,
            status: initial_status,
            level: level.clone(),
        })
    }

    pub async fn confirm_payment(&self, room_id: RoomId) -> Result<TransitionOutcome, RoomError> {
        let now = OffsetDateTime::now_utc();
        let mut tx = self.pool.begin().await?;
        let (room, ttl_anchor, _) = lock_room(&mut tx, room_id).await?;
        if expire_if_overdue(&mut tx, room_id, &room, ttl_anchor, now).await? {
            tx.commit().await?;
            return Err(RoomError::Expired);
        }
        let outcome = apply_direct_in(
            &mut tx,
            RoomRef {
                id: room_id,
                room: &room,
                now,
            },
            &RoomEvent::PaymentConfirmed,
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(outcome)
    }

    pub async fn submit(
        &self,
        room_id: RoomId,
        side: Side,
        token: &ParticipantToken,
        key: &RoomKey,
        submission: &Submission,
    ) -> Result<TransitionOutcome, RoomError> {
        let now = OffsetDateTime::now_utc();
        let cipher = key.cipher();
        let mut tx = self.pool.begin().await?;

        verify_party(&mut tx, room_id, side, token).await?;
        let (room, ttl_anchor, key_check) = lock_room(&mut tx, room_id).await?;
        cipher.verify_key_check(&key_check_aad(room_id), &key_check)?;

        if expire_if_overdue(&mut tx, room_id, &room, ttl_anchor, now).await? {
            tx.commit().await?;
            return Err(RoomError::Expired);
        }
        if matches!(
            room.status(),
            RoomStatus::Held
                | RoomStatus::Negotiating
                | RoomStatus::AwaitingHumanConsent
                | RoomStatus::Connected
                | RoomStatus::Declined
                | RoomStatus::Expired
        ) {
            return Err(RoomError::Closed(room.status()));
        }
        if room.status() == RoomStatus::PendingPayment {
            return Err(RoomError::Rejected(TransitionError::NotAllowed {
                from: RoomStatus::PendingPayment,
                event: EventKind::FirstSubmitted,
            }));
        }

        let ctx = CheckContext { room_id, side, now };
        let submitted_level = self.compute.check(submission, &ctx)?;
        let event = submit_event(&room, side, submitted_level);
        let submitter = Submitter {
            side,
            cipher: &cipher,
            submission,
        };
        let outcome = self
            .run_event(
                &mut tx,
                RoomRef {
                    id: room_id,
                    room: &room,
                    now,
                },
                &event,
                Some(submitter),
                &cipher,
            )
            .await?;
        tx.commit().await?;
        tracing::debug!(
            room = %room_id.0,
            side = %side,
            from = %outcome.from,
            to = %outcome.to,
            "sealed input submitted"
        );
        Ok(outcome)
    }

    pub async fn disclose(
        &self,
        room_id: RoomId,
        side: Side,
        token: &ParticipantToken,
        key: &RoomKey,
    ) -> Result<TransitionOutcome, RoomError> {
        let now = OffsetDateTime::now_utc();
        let cipher = key.cipher();
        let mut tx = self.pool.begin().await?;

        verify_party(&mut tx, room_id, side, token).await?;
        let (room, ttl_anchor, key_check) = lock_room(&mut tx, room_id).await?;
        cipher.verify_key_check(&key_check_aad(room_id), &key_check)?;

        if expire_if_overdue(&mut tx, room_id, &room, ttl_anchor, now).await? {
            tx.commit().await?;
            return Err(RoomError::Expired);
        }
        if is_terminal(room.status()) {
            return Err(RoomError::Closed(room.status()));
        }

        let outcome = self
            .run_event(
                &mut tx,
                RoomRef {
                    id: room_id,
                    room: &room,
                    now,
                },
                &RoomEvent::Disclosed { by: side },
                None,
                &cipher,
            )
            .await?;
        tx.commit().await?;
        Ok(outcome)
    }

    pub async fn reverify(
        &self,
        room_id: RoomId,
        side: Side,
        token: &ParticipantToken,
        key: &RoomKey,
        submission: &Submission,
    ) -> Result<TransitionOutcome, RoomError> {
        let now = OffsetDateTime::now_utc();
        let cipher = key.cipher();
        let mut tx = self.pool.begin().await?;

        verify_party(&mut tx, room_id, side, token).await?;
        let (room, ttl_anchor, key_check) = lock_room(&mut tx, room_id).await?;
        cipher.verify_key_check(&key_check_aad(room_id), &key_check)?;

        if expire_if_overdue(&mut tx, room_id, &room, ttl_anchor, now).await? {
            tx.commit().await?;
            return Err(RoomError::Expired);
        }
        if is_terminal(room.status()) {
            return Err(RoomError::Closed(room.status()));
        }

        let ctx = CheckContext { room_id, side, now };
        let submitted_level = self.compute.check(submission, &ctx)?;
        let submitter = Submitter {
            side,
            cipher: &cipher,
            submission,
        };
        let outcome = self
            .run_event(
                &mut tx,
                RoomRef {
                    id: room_id,
                    room: &room,
                    now,
                },
                &RoomEvent::Reverified {
                    by: side,
                    level: submitted_level,
                },
                Some(submitter),
                &cipher,
            )
            .await?;
        tx.commit().await?;
        Ok(outcome)
    }

    pub async fn propose(
        &self,
        room_id: RoomId,
        side: Side,
        token: &ParticipantToken,
        terms: ProposalTerms,
    ) -> Result<TransitionOutcome, RoomError> {
        terms.validate()?;
        let now = OffsetDateTime::now_utc();
        let mut tx = self.pool.begin().await?;

        verify_party(&mut tx, room_id, side, token).await?;
        let (room, ttl_anchor, _) = lock_room(&mut tx, room_id).await?;
        if expire_if_overdue(&mut tx, room_id, &room, ttl_anchor, now).await? {
            tx.commit().await?;
            return Err(RoomError::Expired);
        }
        if is_terminal(room.status()) {
            return Err(RoomError::Closed(room.status()));
        }

        let outcome = apply_direct_in(
            &mut tx,
            RoomRef {
                id: room_id,
                room: &room,
                now,
            },
            &RoomEvent::ProposalSubmitted { by: side },
            Some(terms),
        )
        .await?;
        tx.commit().await?;
        tracing::debug!(
            room = %room_id.0,
            side = %side,
            round = ?outcome.round,
            "proposal round recorded"
        );
        Ok(outcome)
    }

    pub async fn accept(
        &self,
        room_id: RoomId,
        side: Side,
        token: &ParticipantToken,
    ) -> Result<TransitionOutcome, RoomError> {
        let now = OffsetDateTime::now_utc();
        let mut tx = self.pool.begin().await?;

        verify_party(&mut tx, room_id, side, token).await?;
        let (room, ttl_anchor, _) = lock_room(&mut tx, room_id).await?;
        if expire_if_overdue(&mut tx, room_id, &room, ttl_anchor, now).await? {
            tx.commit().await?;
            return Err(RoomError::Expired);
        }
        if is_terminal(room.status()) {
            return Err(RoomError::Closed(room.status()));
        }

        let outcome = apply_direct_in(
            &mut tx,
            RoomRef {
                id: room_id,
                room: &room,
                now,
            },
            &RoomEvent::ProposalAccepted { by: side },
            None,
        )
        .await?;
        tx.commit().await?;
        tracing::debug!(
            room = %room_id.0,
            side = %side,
            from = %outcome.from,
            to = %outcome.to,
            "proposal accepted"
        );
        Ok(outcome)
    }

    pub async fn consent(
        &self,
        room_id: RoomId,
        side: Side,
        token: &ParticipantToken,
    ) -> Result<TransitionOutcome, RoomError> {
        let now = OffsetDateTime::now_utc();
        let mut tx = self.pool.begin().await?;

        verify_party(&mut tx, room_id, side, token).await?;
        let (room, ttl_anchor, _) = lock_room(&mut tx, room_id).await?;
        if expire_if_overdue(&mut tx, room_id, &room, ttl_anchor, now).await? {
            tx.commit().await?;
            return Err(RoomError::Expired);
        }
        if is_terminal(room.status()) {
            return Err(RoomError::Closed(room.status()));
        }

        let outcome = apply_direct_in(
            &mut tx,
            RoomRef {
                id: room_id,
                room: &room,
                now,
            },
            &RoomEvent::HumanConsented { by: side },
            None,
        )
        .await?;
        tx.commit().await?;
        tracing::debug!(
            room = %room_id.0,
            side = %side,
            from = %outcome.from,
            to = %outcome.to,
            "human consent recorded"
        );
        Ok(outcome)
    }

    pub async fn decline(
        &self,
        room_id: RoomId,
        side: Side,
        token: &ParticipantToken,
    ) -> Result<TransitionOutcome, RoomError> {
        let now = OffsetDateTime::now_utc();
        let mut tx = self.pool.begin().await?;

        verify_party(&mut tx, room_id, side, token).await?;
        let (room, ttl_anchor, _) = lock_room(&mut tx, room_id).await?;
        if expire_if_overdue(&mut tx, room_id, &room, ttl_anchor, now).await? {
            tx.commit().await?;
            return Err(RoomError::Expired);
        }
        if is_terminal(room.status()) {
            return Err(RoomError::Closed(room.status()));
        }

        let outcome = apply_direct_in(
            &mut tx,
            RoomRef {
                id: room_id,
                room: &room,
                now,
            },
            &RoomEvent::Declined { by: side },
            None,
        )
        .await?;
        tx.commit().await?;
        tracing::debug!(
            room = %room_id.0,
            side = %side,
            from = %outcome.from,
            to = %outcome.to,
            "match room declined"
        );
        Ok(outcome)
    }

    pub async fn expire_due(&self, now: OffsetDateTime) -> Result<u64, RoomError> {
        let cutoff = now - ROOM_TTL;
        let mut total = 0u64;
        loop {
            let mut tx = self.pool.begin().await?;
            let due: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT id, status
                 FROM match_rooms
                 WHERE status IN (
                     'PENDING_PAYMENT',
                     'CREATED',
                     'WAITING_FOR_COUNTERPARTY',
                     'HELD',
                     'NEGOTIATING',
                     'AWAITING_HUMAN_CONSENT'
                 )
                   AND coalesce(paid_at, created_at) <= $1
                 ORDER BY coalesce(paid_at, created_at)
                 LIMIT $2
                 FOR UPDATE SKIP LOCKED",
            )
            .bind(cutoff)
            .bind(SWEEP_BATCH_SIZE)
            .fetch_all(&mut *tx)
            .await?;

            if due.is_empty() {
                break;
            }
            let batch_len = due.len();
            let ids: Vec<Uuid> = due.iter().map(|(id, _)| *id).collect();
            let from_statuses: Vec<String> = due.into_iter().map(|(_, s)| s).collect();

            sqlx::query("DELETE FROM sealed_inputs WHERE room_id = ANY($1)")
                .bind(&ids)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM room_sealed_party_handoffs WHERE room_id = ANY($1)")
                .bind(&ids)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM room_sealed_match_handoffs WHERE room_id = ANY($1)")
                .bind(&ids)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE room_parties
                 SET private_advice = NULL
                 WHERE room_id = ANY($1) AND private_advice IS NOT NULL",
            )
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE match_rooms
                 SET status = 'EXPIRED', hold_state = NULL, updated_at = $2
                 WHERE id = ANY($1)",
            )
            .bind(&ids)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE payments
                 SET status = 'REFUND_DUE', updated_at = $2
                 WHERE room_id = ANY($1) AND status = 'CONFIRMED'",
            )
            .bind(&ids)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO room_events (room_id, event, from_status, to_status, created_at)
                 SELECT id, 'TTL_EXPIRED', from_status, 'EXPIRED', $3
                 FROM unnest($1::uuid[], $2::text[]) AS t(id, from_status)",
            )
            .bind(&ids)
            .bind(&from_statuses)
            .bind(now)
            .execute(&mut *tx)
            .await?;

            tx.commit().await?;
            total += batch_len as u64;
            if (batch_len as i64) < SWEEP_BATCH_SIZE {
                break;
            }
        }
        Ok(total)
    }

    pub async fn sweep_retention(
        &self,
        now: OffsetDateTime,
        retention: time::Duration,
    ) -> Result<u64, RoomError> {
        let mut total = 0u64;
        let cutoff = now - retention;
        loop {
            let mut tx = self.pool.begin().await?;
            let due: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM match_rooms
                 WHERE status = 'CONNECTED'
                   AND coalesce(connected_at, updated_at) <= $1
                   AND match_report IS NOT NULL
                 ORDER BY coalesce(connected_at, updated_at)
                 LIMIT $2
                 FOR UPDATE SKIP LOCKED",
            )
            .bind(cutoff)
            .bind(SWEEP_BATCH_SIZE)
            .fetch_all(&mut *tx)
            .await?;
            if due.is_empty() {
                break;
            }
            let batch_len = due.len();
            sqlx::query(
                "UPDATE match_rooms
                 SET match_report = NULL, updated_at = $2
                 WHERE id = ANY($1)",
            )
            .bind(&due)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE room_parties
                 SET private_advice = NULL
                 WHERE room_id = ANY($1) AND private_advice IS NOT NULL",
            )
            .bind(&due)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM room_sealed_party_handoffs WHERE room_id = ANY($1)")
                .bind(&due)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM room_sealed_match_handoffs WHERE room_id = ANY($1)")
                .bind(&due)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            total += batch_len as u64;
            if (batch_len as i64) < SWEEP_BATCH_SIZE {
                break;
            }
        }
        loop {
            let mut tx = self.pool.begin().await?;
            let due: Vec<Uuid> = sqlx::query_scalar(
                "SELECT r.id
                 FROM (
                     SELECT DISTINCT room_id FROM room_parties
                     WHERE private_advice IS NOT NULL
                 ) p
                 JOIN match_rooms r ON r.id = p.room_id
                 WHERE r.status = 'CONNECTED'
                   AND coalesce(r.connected_at, r.updated_at) <= $1
                 ORDER BY r.id
                 LIMIT $2
                 FOR UPDATE OF r SKIP LOCKED",
            )
            .bind(cutoff)
            .bind(SWEEP_BATCH_SIZE)
            .fetch_all(&mut *tx)
            .await?;
            if due.is_empty() {
                break;
            }
            let batch_len = due.len();
            sqlx::query(
                "UPDATE room_parties
                 SET private_advice = NULL
                 WHERE room_id = ANY($1) AND private_advice IS NOT NULL",
            )
            .bind(&due)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM room_sealed_party_handoffs WHERE room_id = ANY($1)")
                .bind(&due)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM room_sealed_match_handoffs WHERE room_id = ANY($1)")
                .bind(&due)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            total += batch_len as u64;
            if (batch_len as i64) < SWEEP_BATCH_SIZE {
                break;
            }
        }
        loop {
            let mut tx = self.pool.begin().await?;
            let due: Vec<Uuid> = sqlx::query_scalar(
                "SELECT r.id
                 FROM (
                     SELECT room_id FROM room_sealed_match_handoffs
                     UNION
                     SELECT room_id FROM room_sealed_party_handoffs
                 ) h
                 JOIN match_rooms r ON r.id = h.room_id
                 WHERE r.status = 'CONNECTED'
                   AND coalesce(r.connected_at, r.updated_at) <= $1
                 ORDER BY r.id
                 LIMIT $2
                 FOR UPDATE OF r SKIP LOCKED",
            )
            .bind(cutoff)
            .bind(SWEEP_BATCH_SIZE)
            .fetch_all(&mut *tx)
            .await?;
            if due.is_empty() {
                break;
            }
            let batch_len = due.len();
            sqlx::query("DELETE FROM room_sealed_party_handoffs WHERE room_id = ANY($1)")
                .bind(&due)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM room_sealed_match_handoffs WHERE room_id = ANY($1)")
                .bind(&due)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            total += batch_len as u64;
            if (batch_len as i64) < SWEEP_BATCH_SIZE {
                break;
            }
        }
        Ok(total)
    }

    pub async fn read_private_advice(
        &self,
        room_id: RoomId,
        side: Side,
        token: &ParticipantToken,
    ) -> Result<Option<PrivateAdvice>, RoomError> {
        let row: Option<(Option<sqlx::types::Json<PrivateAdvice>>,)> = sqlx::query_as(
            "SELECT private_advice
             FROM room_parties
             WHERE room_id = $1 AND side = $2 AND token_hash = $3",
        )
        .bind(room_id.0)
        .bind(side.as_str())
        .bind(token.hash().as_bytes())
        .fetch_optional(&self.pool)
        .await?;

        let Some((advice,)) = row else {
            return Err(RoomError::UnknownToken);
        };
        Ok(advice.map(|j| j.0))
    }

    pub async fn inspect(&self, room_id: RoomId) -> Result<Option<RoomView>, RoomError> {
        let row: Option<InspectRow> = sqlx::query_as(
            "SELECT tutor_id, status, base_level, checks, hold_state, match_report,
                    proposal_count, last_proposer, accepted_round,
                    created_at, paid_at, connected_at,
                    COALESCE(
                        ARRAY(SELECT side FROM sealed_inputs WHERE room_id = match_rooms.id),
                        ARRAY[]::text[]
                    ) AS sealed_sides,
                    COALESCE(
                        ARRAY(
                            SELECT side FROM room_parties
                            WHERE room_id = match_rooms.id AND consented_at IS NOT NULL
                        ),
                        ARRAY[]::text[]
                    ) AS consented_sides
             FROM match_rooms
             WHERE id = $1",
        )
        .bind(room_id.0)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };

        let proposal_rows: Vec<ProposalDbRow> = sqlx::query_as(
            "SELECT round, proposed_by, slot_index, duration_minutes, modality,
                    fee_band_min_won, fee_band_max_won, accepted_by, accepted_at, created_at
             FROM proposal_rounds
             WHERE room_id = $1
             ORDER BY round",
        )
        .bind(room_id.0)
        .fetch_all(&self.pool)
        .await?;

        let proposals = proposal_rows
            .into_iter()
            .map(decode_proposal)
            .collect::<Result<Vec<_>, _>>()?;

        let event_rows: Vec<(String, Option<String>, String, OffsetDateTime)> = sqlx::query_as(
            "SELECT event, from_status, to_status, created_at
             FROM room_events
             WHERE room_id = $1
             ORDER BY id",
        )
        .bind(room_id.0)
        .fetch_all(&self.pool)
        .await?;

        let events = event_rows
            .into_iter()
            .map(|(event, from, to, at)| {
                Ok(EventRow {
                    event: decode(&event)?,
                    from: from.as_deref().map(decode).transpose()?,
                    to: decode(&to)?,
                    at,
                })
            })
            .collect::<Result<Vec<_>, RoomError>>()?;

        let sealed_by = row
            .sealed_sides
            .iter()
            .map(|s| decode(s))
            .collect::<Result<BTreeSet<Side>, _>>()?;
        let consented_by = row
            .consented_sides
            .iter()
            .map(|s| decode(s))
            .collect::<Result<BTreeSet<Side>, _>>()?;
        let proposal_count = u8::try_from(row.proposal_count)
            .map_err(|_| RoomError::Unreadable("proposal_count out of range".into()))?;
        let accepted_round = row
            .accepted_round
            .map(|r| {
                u8::try_from(r)
                    .map_err(|_| RoomError::Unreadable("accepted_round out of range".into()))
            })
            .transpose()?;

        Ok(Some(RoomView {
            id: room_id,
            tutor_id: row.tutor_id,
            status: decode(&row.status)?,
            level: VerificationLevel::from_parts(&row.base_level, &row.checks)
                .map_err(RoomError::Unreadable)?,
            hold_state: row.hold_state.as_deref().map(decode).transpose()?,
            sealed_by,
            proposal_count,
            last_proposer: row.last_proposer.as_deref().map(decode).transpose()?,
            accepted_round,
            consented_by,
            match_report: row.match_report.map(|j| j.0),
            proposals,
            created_at: row.created_at,
            paid_at: row.paid_at,
            connected_at: row.connected_at,
            events,
        }))
    }

    async fn run_event(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        target: RoomRef<'_>,
        event: &RoomEvent,
        submitter: Option<Submitter<'_>>,
        cipher: &RoomCipher,
    ) -> Result<TransitionOutcome, RoomError> {
        let RoomRef {
            id: room_id, room, ..
        } = target;
        match transition(room, event)? {
            Transition::Direct { next, effects } => {
                apply_effects_and_update_in(tx, target, &next, &effects, submitter, None, None)
                    .await
            }
            Transition::NeedsCombine(pending) => {
                if pending.seals_input_before_combine() {
                    let s = submitter.as_ref().ok_or_else(|| {
                        RoomError::Unreadable("seal before combine ran without a submitter".into())
                    })?;
                    let sealed = s.cipher.seal(
                        &sealed_input_aad(room_id, s.side, &room.level),
                        &s.submission.to_seal_bytes(),
                    );
                    store_sealed(tx, room_id, s.side, &sealed).await?;
                }

                let (sub_seeker, sub_tutor) = match submitter.as_ref() {
                    Some(s) => {
                        let other_side = s.side.other();
                        let other_sealed = load_sealed(tx, room_id, other_side).await?;
                        let other_bytes = cipher.open(
                            &sealed_input_aad(room_id, other_side, &room.level),
                            &other_sealed,
                        )?;
                        let other =
                            Submission::from_sealed_bytes(other_side, &room.level, &other_bytes)
                                .map_err(RoomError::Unreadable)?;
                        match s.side {
                            Side::Seeker => (s.submission.clone(), other),
                            Side::Tutor => (other, s.submission.clone()),
                        }
                    }
                    None => {
                        let sealed_seeker = load_sealed(tx, room_id, Side::Seeker).await?;
                        let sealed_tutor = load_sealed(tx, room_id, Side::Tutor).await?;
                        let bytes_seeker = cipher.open(
                            &sealed_input_aad(room_id, Side::Seeker, &room.level),
                            &sealed_seeker,
                        )?;
                        let bytes_tutor = cipher.open(
                            &sealed_input_aad(room_id, Side::Tutor, &room.level),
                            &sealed_tutor,
                        )?;
                        let seeker =
                            Submission::from_sealed_bytes(Side::Seeker, &room.level, &bytes_seeker)
                                .map_err(RoomError::Unreadable)?;
                        let tutor =
                            Submission::from_sealed_bytes(Side::Tutor, &room.level, &bytes_tutor)
                                .map_err(RoomError::Unreadable)?;
                        (seeker, tutor)
                    }
                };

                let outcome = tokio::time::timeout(
                    self.combine_timeout,
                    self.compute
                        .compute(&sub_seeker, &sub_tutor, pending.disclosures()),
                )
                .await
                .map_err(|_| RoomError::Compute(ComputeError::TimedOut))??;

                let decision = match &outcome {
                    Outcome::Negotiate(_) => CombineDecision::Negotiate,
                    Outcome::Held { flagged, .. } => CombineDecision::Held {
                        flagged: flagged.clone(),
                    },
                };
                let (next, effects) = pending.resolve(decision)?;
                apply_effects_and_update_in(
                    tx,
                    target,
                    &next,
                    &effects,
                    submitter,
                    Some(&outcome),
                    None,
                )
                .await
            }
        }
    }
}

fn is_terminal(status: RoomStatus) -> bool {
    matches!(
        status,
        RoomStatus::Connected | RoomStatus::Declined | RoomStatus::Expired
    )
}

pub(crate) async fn transition_pending_payment_in(
    tx: &mut Transaction<'_, Postgres>,
    room_id: RoomId,
    level: &VerificationLevel,
    event: &RoomEvent,
    now: OffsetDateTime,
) -> Result<TransitionOutcome, RoomError> {
    let room = Room {
        level: level.clone(),
        phase: RoomPhase::PendingPayment,
    };
    apply_direct_in(
        tx,
        RoomRef {
            id: room_id,
            room: &room,
            now,
        },
        event,
        None,
    )
    .await
}

pub(crate) async fn expire_active_locked_room_in(
    tx: &mut Transaction<'_, Postgres>,
    room_id: RoomId,
    from_status: RoomStatus,
    now: OffsetDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM sealed_inputs WHERE room_id = $1")
        .bind(room_id.0)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM room_sealed_party_handoffs WHERE room_id = $1")
        .bind(room_id.0)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM room_sealed_match_handoffs WHERE room_id = $1")
        .bind(room_id.0)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE room_parties
         SET private_advice = NULL
         WHERE room_id = $1 AND private_advice IS NOT NULL",
    )
    .bind(room_id.0)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE match_rooms
         SET status = 'EXPIRED', hold_state = NULL, updated_at = $2
         WHERE id = $1",
    )
    .bind(room_id.0)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO room_events (room_id, event, from_status, to_status, created_at)
         VALUES ($1, 'TTL_EXPIRED', $2, 'EXPIRED', $3)
         ON CONFLICT (room_id, event)
             WHERE event IN (
                 'ROOM_CREATED',
                 'PAYMENT_CONFIRMED',
                 'SECOND_SUBMITTED',
                 'PROPOSAL_ACCEPTED',
                 'ROOM_DECLINED',
                 'TTL_EXPIRED'
             )
             DO NOTHING",
    )
    .bind(room_id.0)
    .bind(from_status.as_str())
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn expire_room_in(
    tx: &mut Transaction<'_, Postgres>,
    room_id: RoomId,
    now: OffsetDateTime,
) -> Result<bool, RoomError> {
    let (room, ttl_anchor, _) = lock_room(tx, room_id).await?;
    if !is_expirable(room.status()) || !is_overdue(ttl_anchor, now) {
        return Ok(false);
    }
    apply_direct_in(
        tx,
        RoomRef {
            id: room_id,
            room: &room,
            now,
        },
        &RoomEvent::TtlExpired,
        None,
    )
    .await?;
    Ok(true)
}

pub async fn record_refund_event_once_in(
    tx: &mut Transaction<'_, Postgres>,
    room_id: RoomId,
    now: OffsetDateTime,
) -> Result<(), sqlx::Error> {
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM match_rooms
         WHERE id = $1 AND status IN ('EXPIRED', 'DECLINED') AND paid_at IS NOT NULL",
    )
    .bind(room_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(status) = status else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO room_events (room_id, event, from_status, to_status, created_at)
         VALUES ($1, 'REFUNDED', $2, $2, $3)
         ON CONFLICT (room_id, event) WHERE event = 'REFUNDED' DO NOTHING",
    )
    .bind(room_id.0)
    .bind(&status)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn expire_if_overdue(
    tx: &mut Transaction<'_, Postgres>,
    room_id: RoomId,
    room: &Room,
    ttl_anchor: OffsetDateTime,
    now: OffsetDateTime,
) -> Result<bool, RoomError> {
    if is_expirable(room.status()) && is_overdue(ttl_anchor, now) {
        apply_direct_in(
            tx,
            RoomRef {
                id: room_id,
                room,
                now,
            },
            &RoomEvent::TtlExpired,
            None,
        )
        .await?;
        Ok(true)
    } else {
        Ok(false)
    }
}

async fn apply_direct_in(
    tx: &mut Transaction<'_, Postgres>,
    target: RoomRef<'_>,
    event: &RoomEvent,
    proposal_terms: Option<ProposalTerms>,
) -> Result<TransitionOutcome, RoomError> {
    let Transition::Direct { next, effects } = transition(target.room, event)? else {
        return Err(RoomError::Unreadable(
            "expected direct room transition".into(),
        ));
    };
    apply_effects_and_update_in(tx, target, &next, &effects, None, None, proposal_terms).await
}

async fn apply_effects_and_update_in(
    tx: &mut Transaction<'_, Postgres>,
    target: RoomRef<'_>,
    next: &RoomPhase,
    effects: &[Effect],
    submitter: Option<Submitter<'_>>,
    combine_result: Option<&Outcome>,
    proposal_terms: Option<ProposalTerms>,
) -> Result<TransitionOutcome, RoomError> {
    let RoomRef {
        id: room_id,
        room,
        now,
    } = target;
    let from = room.status();
    let to = next.status();

    let mut set_paid_at = false;
    let mut set_connected_at = false;
    let mut new_match_report: Option<&MatchReport> = None;
    let mut accepted_round: Option<i16> = None;
    let mut outcome_round: Option<u8> = None;

    for effect in effects {
        match effect {
            Effect::SetPaidAt => set_paid_at = true,
            Effect::SetConnectedAt => set_connected_at = true,
            Effect::SealInput => {
                let s = submitter.as_ref().ok_or_else(|| {
                    RoomError::Unreadable("SealInput effect without submitter".into())
                })?;
                let sealed = s.cipher.seal(
                    &sealed_input_aad(room_id, s.side, &room.level),
                    &s.submission.to_seal_bytes(),
                );
                store_sealed(tx, room_id, s.side, &sealed).await?;
            }
            Effect::StoreMatchResults => {
                let Some(Outcome::Negotiate(computed)) = combine_result else {
                    return Err(RoomError::Unreadable(
                        "StoreMatchResults effect without negotiated outcome".into(),
                    ));
                };
                new_match_report = Some(&computed.report);
                store_private_advice(
                    tx,
                    room_id,
                    &computed.seeker_private,
                    &computed.tutor_private,
                )
                .await?;
            }
            Effect::StoreHoldNotices => {
                let Some(Outcome::Held {
                    seeker_private,
                    tutor_private,
                    ..
                }) = combine_result
                else {
                    return Err(RoomError::Unreadable(
                        "StoreHoldNotices effect without held outcome".into(),
                    ));
                };
                store_private_advice(tx, room_id, seeker_private, tutor_private).await?;
            }
            Effect::RecordProposal { round, by } => {
                let terms = proposal_terms.ok_or_else(|| {
                    RoomError::Unreadable("RecordProposal effect without proposal terms".into())
                })?;
                outcome_round = Some(*round);
                sqlx::query(
                    "INSERT INTO proposal_rounds (
                         room_id, round, proposed_by, slot_index, duration_minutes,
                         modality, fee_band_min_won, fee_band_max_won, created_at
                     )
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                )
                .bind(room_id.0)
                .bind(i16::from(*round))
                .bind(by.as_str())
                .bind(i16::from(terms.slot_index))
                .bind(
                    i16::try_from(terms.duration_minutes)
                        .map_err(|_| RoomError::InvalidProposal("duration_minutes out of range"))?,
                )
                .bind(terms.modality.to_string())
                .bind(terms.fee_band.min_won.get())
                .bind(terms.fee_band.max_won.get())
                .bind(now)
                .execute(&mut **tx)
                .await?;
            }
            Effect::AcceptProposal { round, by } => {
                outcome_round = Some(*round);
                accepted_round = Some(i16::from(*round));
                sqlx::query(
                    "UPDATE proposal_rounds
                     SET accepted_by = $3, accepted_at = $4
                     WHERE room_id = $1 AND round = $2",
                )
                .bind(room_id.0)
                .bind(i16::from(*round))
                .bind(by.as_str())
                .bind(now)
                .execute(&mut **tx)
                .await?;
            }
            Effect::RecordConsent { by } => {
                sqlx::query(
                    "UPDATE room_parties
                     SET consented_at = $3
                     WHERE room_id = $1 AND side = $2 AND consented_at IS NULL",
                )
                .bind(room_id.0)
                .bind(by.as_str())
                .bind(now)
                .execute(&mut **tx)
                .await?;
            }
            Effect::DeleteSealedInputs => {
                sqlx::query("DELETE FROM sealed_inputs WHERE room_id = $1")
                    .bind(room_id.0)
                    .execute(&mut **tx)
                    .await?;
                if matches!(to, RoomStatus::Declined | RoomStatus::Expired) {
                    sqlx::query("DELETE FROM room_sealed_party_handoffs WHERE room_id = $1")
                        .bind(room_id.0)
                        .execute(&mut **tx)
                        .await?;
                    sqlx::query("DELETE FROM room_sealed_match_handoffs WHERE room_id = $1")
                        .bind(room_id.0)
                        .execute(&mut **tx)
                        .await?;
                }
            }
            Effect::ClearNotices => {
                sqlx::query(
                    "UPDATE room_parties
                     SET private_advice = NULL
                     WHERE room_id = $1 AND private_advice IS NOT NULL",
                )
                .bind(room_id.0)
                .execute(&mut **tx)
                .await?;
            }
            Effect::MarkRefundDue => {
                sqlx::query(
                    "UPDATE payments
                     SET status = 'REFUND_DUE', updated_at = $2
                     WHERE room_id = $1 AND status = 'CONFIRMED'",
                )
                .bind(room_id.0)
                .bind(now)
                .execute(&mut **tx)
                .await?;
            }
            Effect::RecordEvent(_) => {}
        }
    }

    let (proposal_count_opt, last_proposer_opt): (Option<i16>, Option<&'static str>) = match next {
        RoomPhase::Negotiating {
            round,
            last_proposer,
        } => (Some(i16::from(*round)), last_proposer.map(Side::as_str)),
        _ => (None, None),
    };

    sqlx::query(
        "UPDATE match_rooms
         SET status = $2,
             hold_state = $3,
             match_report = COALESCE($4, match_report),
             proposal_count = COALESCE($5, proposal_count),
             last_proposer = COALESCE($6, last_proposer),
             accepted_round = COALESCE($7, accepted_round),
             paid_at = CASE WHEN $8 THEN $10 ELSE paid_at END,
             connected_at = CASE WHEN $9 THEN $10 ELSE connected_at END,
             updated_at = $10
         WHERE id = $1",
    )
    .bind(room_id.0)
    .bind(to.as_str())
    .bind(next.hold_state().map(HoldState::as_str))
    .bind(new_match_report.map(sqlx::types::Json))
    .bind(proposal_count_opt)
    .bind(last_proposer_opt)
    .bind(accepted_round)
    .bind(set_paid_at)
    .bind(set_connected_at)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    for effect in effects {
        if let Effect::RecordEvent(ev) = effect {
            sqlx::query(
                "INSERT INTO room_events (room_id, event, from_status, to_status, created_at)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(room_id.0)
            .bind(ev.event.as_str())
            .bind(ev.from.as_str())
            .bind(ev.to.as_str())
            .bind(now)
            .execute(&mut **tx)
            .await?;
        }
    }

    Ok(TransitionOutcome {
        from,
        to,
        round: outcome_round,
    })
}

async fn verify_party(
    tx: &mut Transaction<'_, Postgres>,
    room_id: RoomId,
    side: Side,
    token: &ParticipantToken,
) -> Result<(), RoomError> {
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM room_parties
             WHERE room_id = $1 AND side = $2 AND token_hash = $3
         )",
    )
    .bind(room_id.0)
    .bind(side.as_str())
    .bind(token.hash().as_bytes())
    .fetch_one(&mut **tx)
    .await?;
    if found {
        Ok(())
    } else {
        Err(RoomError::UnknownToken)
    }
}

async fn lock_room(
    tx: &mut Transaction<'_, Postgres>,
    room_id: RoomId,
) -> Result<(Room, OffsetDateTime, Vec<u8>), RoomError> {
    let row: Option<LockedRoomRow> = sqlx::query_as(
        "SELECT status, base_level, checks, hold_state, key_check,
                proposal_count, last_proposer, created_at, paid_at
         FROM match_rooms
         WHERE id = $1
         FOR UPDATE",
    )
    .bind(room_id.0)
    .fetch_optional(&mut **tx)
    .await?;

    let Some(row) = row else {
        return Err(RoomError::UnknownToken);
    };

    let sealed_sides: Vec<String> =
        sqlx::query_scalar("SELECT side FROM sealed_inputs WHERE room_id = $1")
            .bind(room_id.0)
            .fetch_all(&mut **tx)
            .await?;
    let consented_sides: Vec<String> = sqlx::query_scalar(
        "SELECT side FROM room_parties WHERE room_id = $1 AND consented_at IS NOT NULL",
    )
    .bind(room_id.0)
    .fetch_all(&mut **tx)
    .await?;

    let level = VerificationLevel::from_parts(&row.base_level, &row.checks)
        .map_err(RoomError::Unreadable)?;
    let status: RoomStatus = decode(&row.status)?;
    let hold_state: Option<HoldState> = row.hold_state.as_deref().map(decode).transpose()?;
    let sealed_by: BTreeSet<Side> = sealed_sides
        .iter()
        .map(|s| decode(s))
        .collect::<Result<_, _>>()?;
    let consented_by: BTreeSet<Side> = consented_sides
        .iter()
        .map(|s| decode(s))
        .collect::<Result<_, _>>()?;
    let proposal_count = u8::try_from(row.proposal_count)
        .map_err(|_| RoomError::Unreadable("proposal_count out of range".into()))?;
    let last_proposer: Option<Side> = row.last_proposer.as_deref().map(decode).transpose()?;

    let phase = RoomPhase::from_db(
        &level,
        status,
        sealed_by,
        hold_state,
        proposal_count,
        last_proposer,
        consented_by,
    )
    .map_err(RoomError::Unreadable)?;

    let ttl_anchor = row.paid_at.unwrap_or(row.created_at);
    Ok((Room { level, phase }, ttl_anchor, row.key_check))
}

async fn store_sealed(
    tx: &mut Transaction<'_, Postgres>,
    room_id: RoomId,
    side: Side,
    sealed: &Sealed,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO sealed_inputs (room_id, side, nonce, ciphertext)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (room_id, side)
         DO UPDATE SET nonce = EXCLUDED.nonce,
                       ciphertext = EXCLUDED.ciphertext,
                       created_at = now()",
    )
    .bind(room_id.0)
    .bind(side.as_str())
    .bind(&sealed.nonce[..])
    .bind(&sealed.ciphertext)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn load_sealed(
    tx: &mut Transaction<'_, Postgres>,
    room_id: RoomId,
    side: Side,
) -> Result<Sealed, RoomError> {
    let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT nonce, ciphertext FROM sealed_inputs WHERE room_id = $1 AND side = $2",
    )
    .bind(room_id.0)
    .bind(side.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    let Some((nonce, ciphertext)) = row else {
        return Err(RoomError::Unreadable(format!(
            "missing sealed input for {side}"
        )));
    };
    let nonce: [u8; NONCE_BYTES] = nonce
        .try_into()
        .map_err(|_| RoomError::Unreadable("stored nonce has wrong length".into()))?;
    Ok(Sealed { nonce, ciphertext })
}

async fn store_private_advice(
    tx: &mut Transaction<'_, Postgres>,
    room_id: RoomId,
    seeker: &PrivateAdvice,
    tutor: &PrivateAdvice,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE room_parties
         SET private_advice = CASE side
             WHEN 'seeker' THEN $2
             WHEN 'tutor' THEN $3
         END
         WHERE room_id = $1",
    )
    .bind(room_id.0)
    .bind(sqlx::types::Json(seeker))
    .bind(sqlx::types::Json(tutor))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn key_check_aad(room_id: RoomId) -> Vec<u8> {
    let mut aad = Vec::with_capacity(27 + 16);
    aad.extend_from_slice(b"agent-openedu:v1:key-check:");
    aad.extend_from_slice(room_id.0.as_bytes());
    aad
}

fn sealed_input_aad(room_id: RoomId, side: Side, level: &VerificationLevel) -> Vec<u8> {
    let level_tag = level.to_string();
    let mut aad = Vec::with_capacity(32 + 16 + side.as_str().len() + level_tag.len());
    aad.extend_from_slice(b"agent-openedu:v1:sealed-input:");
    aad.extend_from_slice(room_id.0.as_bytes());
    aad.push(b':');
    aad.extend_from_slice(side.as_str().as_bytes());
    aad.push(b':');
    aad.extend_from_slice(level_tag.as_bytes());
    aad
}

fn decode<T: std::str::FromStr<Err = String>>(raw: &str) -> Result<T, RoomError> {
    raw.parse().map_err(RoomError::Unreadable)
}

fn decode_modality(raw: &str) -> Result<Modality, RoomError> {
    match raw {
        "online" => Ok(Modality::Online),
        "in_person" => Ok(Modality::InPerson),
        "hybrid" => Ok(Modality::Hybrid),
        other => Err(RoomError::Unreadable(format!("unknown modality {other:?}"))),
    }
}

fn decode_proposal(row: ProposalDbRow) -> Result<ProposalRecord, RoomError> {
    let round = u8::try_from(row.round)
        .map_err(|_| RoomError::Unreadable("proposal round out of range".into()))?;
    let slot_index = u8::try_from(row.slot_index)
        .map_err(|_| RoomError::Unreadable("slot_index out of range".into()))?;
    let duration_minutes = u16::try_from(row.duration_minutes)
        .map_err(|_| RoomError::Unreadable("duration_minutes out of range".into()))?;
    let min_won = Won::new(row.fee_band_min_won)
        .map_err(|_| RoomError::Unreadable("fee_band_min_won out of range".into()))?;
    let max_won = Won::new(row.fee_band_max_won)
        .map_err(|_| RoomError::Unreadable("fee_band_max_won out of range".into()))?;
    Ok(ProposalRecord {
        round,
        proposed_by: row.proposed_by,
        terms: ProposalTerms {
            slot_index,
            duration_minutes,
            modality: decode_modality(&row.modality)?,
            fee_band: FeeBand { min_won, max_won },
        },
        accepted_by: row.accepted_by,
        accepted_at: row.accepted_at,
        created_at: row.created_at,
    })
}

#[derive(sqlx::FromRow)]
struct LockedRoomRow {
    status: String,
    base_level: String,
    checks: Vec<String>,
    hold_state: Option<String>,
    key_check: Vec<u8>,
    proposal_count: i16,
    last_proposer: Option<String>,
    created_at: OffsetDateTime,
    paid_at: Option<OffsetDateTime>,
}

#[derive(sqlx::FromRow)]
struct InspectRow {
    tutor_id: Option<Uuid>,
    status: String,
    base_level: String,
    checks: Vec<String>,
    hold_state: Option<String>,
    match_report: Option<sqlx::types::Json<MatchReport>>,
    proposal_count: i16,
    last_proposer: Option<String>,
    accepted_round: Option<i16>,
    created_at: OffsetDateTime,
    paid_at: Option<OffsetDateTime>,
    connected_at: Option<OffsetDateTime>,
    sealed_sides: Vec<String>,
    consented_sides: Vec<String>,
}

#[derive(sqlx::FromRow)]
struct ProposalDbRow {
    round: i16,
    proposed_by: String,
    slot_index: i16,
    duration_minutes: i16,
    modality: String,
    fee_band_min_won: i64,
    fee_band_max_won: i64,
    accepted_by: Option<String>,
    accepted_at: Option<OffsetDateTime>,
    created_at: OffsetDateTime,
}

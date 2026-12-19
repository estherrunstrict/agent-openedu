use serde::Deserialize;
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use super::gateway::{
    ConfirmRequest, GatewayError, GatewayPaymentStatus, PaymentGateway, PaymentId, PaymentStatus,
    WebhookAuthError,
};
use super::refund::try_cancel_immediately;
use crate::rooms::repo::{
    expire_active_locked_room_in, record_refund_event_once_in, transition_pending_payment_in,
};
use crate::rooms::state::{RoomEvent, RoomStatus, VerificationLevel, is_overdue};
use crate::rooms::{RoomError, RoomId};

const MAX_PAYMENT_KEY_LEN: usize = 200;
const MAX_EVENT_ID_LEN: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmInput {
    pub room_id: RoomId,
    pub payment_key: String,
    pub amount_won: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirmed {
    Paid { payment_id: PaymentId },
    AlreadyPaid { payment_id: PaymentId },
}

#[derive(Debug, thiserror::Error)]
pub enum ConfirmError {
    #[error("room not found")]
    RoomNotFound,
    #[error("payment key is invalid")]
    InvalidPaymentKey,
    #[error("amount {requested} does not match the trial deposit {expected}")]
    AmountMismatch { expected: i64, requested: i64 },
    #[error("room cannot be paid")]
    NotPayable,
    #[error("payment key belongs to another room")]
    PaymentKeyMismatch,
    #[error("room was already paid; duplicate payment {payment_id:?} set to {status}")]
    DuplicateRefunded {
        payment_id: PaymentId,
        status: PaymentStatus,
    },
    #[error("room already expired; late payment {payment_id:?} set to {status}")]
    ExpiredRefunded {
        payment_id: PaymentId,
        status: PaymentStatus,
    },
    #[error(transparent)]
    Gateway(#[from] GatewayError),
    #[error(transparent)]
    Room(#[from] RoomError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

pub fn check_amount(expected: i64, requested: i64) -> Result<(), ConfirmError> {
    if expected <= 0 {
        return Err(ConfirmError::NotPayable);
    }
    if expected == requested {
        Ok(())
    } else {
        Err(ConfirmError::AmountMismatch {
            expected,
            requested,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RejectReason {
    Duplicate,
    Expired,
}

enum PreCheck {
    Proceed,
    AlreadyPaid(PaymentId),
    AlreadyRejected {
        payment_id: PaymentId,
        status: PaymentStatus,
        reason: RejectReason,
    },
}

pub async fn confirm_payment(
    pool: &PgPool,
    gateway: &dyn PaymentGateway,
    expected_deposit_won: i64,
    input: ConfirmInput,
) -> Result<Confirmed, ConfirmError> {
    let payment_key = input.payment_key.trim().to_owned();
    if payment_key.is_empty() || payment_key.len() > MAX_PAYMENT_KEY_LEN {
        return Err(ConfirmError::InvalidPaymentKey);
    }
    check_amount(expected_deposit_won, input.amount_won)?;

    match pre_check_confirm(pool, &input, &payment_key).await? {
        PreCheck::AlreadyPaid(payment_id) => return Ok(Confirmed::AlreadyPaid { payment_id }),
        PreCheck::AlreadyRejected {
            payment_id,
            status,
            reason,
        } => {
            return Err(match reason {
                RejectReason::Duplicate => ConfirmError::DuplicateRefunded { payment_id, status },
                RejectReason::Expired => ConfirmError::ExpiredRefunded { payment_id, status },
            });
        }
        PreCheck::Proceed => {}
    }

    let confirmation = gateway
        .confirm(ConfirmRequest {
            room_id: input.room_id,
            payment_key: payment_key.clone(),
            amount_won: expected_deposit_won,
        })
        .await?;
    check_amount(expected_deposit_won, confirmation.amount_won)?;

    let commit_now = OffsetDateTime::now_utc();
    let mut tx = pool.begin().await?;
    let Some(mut room_row) = lock_room_payment_state(&mut tx, input.room_id).await? else {
        return Err(ConfirmError::RoomNotFound);
    };
    if let Some((existing_id, existing_room, existing_status)) =
        find_payment_by_key(&mut tx, &confirmation.payment_key).await?
    {
        return resolve_existing_payment(
            tx,
            input.room_id,
            room_row.status,
            existing_id,
            existing_room,
            &existing_status,
        )
        .await;
    }
    if !room_row.payable {
        return Err(ConfirmError::NotPayable);
    }
    if room_row.status == RoomStatus::PendingPayment && is_overdue(room_row.ttl_anchor, commit_now)
    {
        transition_pending_payment_in(
            &mut tx,
            input.room_id,
            &room_row.level,
            &RoomEvent::TtlExpired,
            commit_now,
        )
        .await?;
        room_row.status = RoomStatus::Expired;
    }

    let has_confirmed = room_has_confirmed_payment(&mut tx, input.room_id).await?;
    if room_row.status == RoomStatus::PendingPayment && !has_confirmed {
        let payment_id = PaymentId(Uuid::new_v4());
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO payments
                (id, room_id, provider, payment_key, amount_won, status, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, 'CONFIRMED', $6, $6)
             ON CONFLICT (payment_key) DO NOTHING
             RETURNING id",
        )
        .bind(payment_id.0)
        .bind(input.room_id.0)
        .bind(gateway.provider_name())
        .bind(&confirmation.payment_key)
        .bind(confirmation.amount_won)
        .bind(commit_now)
        .fetch_optional(&mut *tx)
        .await?;
        if inserted.is_none() {
            return handle_payment_key_conflict(
                tx,
                input.room_id,
                room_row.status,
                &confirmation.payment_key,
            )
            .await;
        }
        transition_pending_payment_in(
            &mut tx,
            input.room_id,
            &room_row.level,
            &RoomEvent::PaymentConfirmed,
            commit_now,
        )
        .await?;
        tx.commit().await?;
        return Ok(Confirmed::Paid { payment_id });
    }

    let reason = if room_row.status == RoomStatus::Expired {
        RejectReason::Expired
    } else {
        RejectReason::Duplicate
    };
    let payment_id = PaymentId(Uuid::new_v4());
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO payments
            (id, room_id, provider, payment_key, amount_won, status, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, 'REFUND_DUE', $6, $6)
         ON CONFLICT (payment_key) DO NOTHING
         RETURNING id",
    )
    .bind(payment_id.0)
    .bind(input.room_id.0)
    .bind(gateway.provider_name())
    .bind(&confirmation.payment_key)
    .bind(confirmation.amount_won)
    .bind(commit_now)
    .fetch_optional(&mut *tx)
    .await?;
    if inserted.is_none() {
        return handle_payment_key_conflict(
            tx,
            input.room_id,
            room_row.status,
            &confirmation.payment_key,
        )
        .await;
    }
    tx.commit().await?;

    let status = try_cancel_immediately(pool, gateway, payment_id, commit_now).await?;
    Err(match reason {
        RejectReason::Duplicate => ConfirmError::DuplicateRefunded { payment_id, status },
        RejectReason::Expired => ConfirmError::ExpiredRefunded { payment_id, status },
    })
}

#[derive(sqlx::FromRow)]
struct PreCheckRow {
    room_status: Option<String>,
    created_to_status: Option<String>,
    pay_id: Option<Uuid>,
    pay_room_id: Option<Uuid>,
    pay_status: Option<String>,
}

async fn pre_check_confirm(
    pool: &PgPool,
    input: &ConfirmInput,
    payment_key: &str,
) -> Result<PreCheck, ConfirmError> {
    let row: Option<PreCheckRow> = sqlx::query_as(
        "SELECT r.status AS room_status,
                r.created_to_status AS created_to_status,
                p.id AS pay_id,
                p.room_id AS pay_room_id,
                p.status AS pay_status
         FROM (
             SELECT m.status,
                    (SELECT e.to_status
                     FROM room_events e
                     WHERE e.room_id = m.id AND e.event = 'ROOM_CREATED'
                     LIMIT 1) AS created_to_status
             FROM match_rooms m
             WHERE m.id = $1
         ) r
         FULL OUTER JOIN (SELECT id, room_id, status FROM payments WHERE payment_key = $2) p
             ON true",
    )
    .bind(input.room_id.0)
    .bind(payment_key)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Err(ConfirmError::RoomNotFound);
    };
    if let (Some(existing_id), Some(existing_room), Some(existing_status)) =
        (row.pay_id, row.pay_room_id, row.pay_status)
    {
        if existing_room != input.room_id.0 {
            return Err(ConfirmError::PaymentKeyMismatch);
        }
        let status = parse_status(&existing_status)?;
        if status == PaymentStatus::Confirmed {
            return Ok(PreCheck::AlreadyPaid(PaymentId(existing_id)));
        }
        let reason = if row.room_status.as_deref() == Some(RoomStatus::Expired.as_str()) {
            RejectReason::Expired
        } else {
            RejectReason::Duplicate
        };
        return Ok(PreCheck::AlreadyRejected {
            payment_id: PaymentId(existing_id),
            status,
            reason,
        });
    }
    let Some(status) = row.room_status.as_deref() else {
        return Err(ConfirmError::RoomNotFound);
    };
    let payable = status == RoomStatus::PendingPayment.as_str()
        || row.created_to_status.as_deref() == Some(RoomStatus::PendingPayment.as_str());
    if !payable {
        return Err(ConfirmError::NotPayable);
    }
    Ok(PreCheck::Proceed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookOutcome {
    Confirmed { room_id: RoomId },
    Processed,
    Duplicate,
    Ignored,
}

#[derive(Debug, thiserror::Error)]
pub enum WebhookError {
    #[error(transparent)]
    Unauthorized(#[from] WebhookAuthError),
    #[error("invalid webhook payload")]
    InvalidPayload,
    #[error(transparent)]
    Gateway(#[from] GatewayError),
    #[error(transparent)]
    Room(#[from] RoomError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

#[derive(Deserialize)]
struct WebhookPayload {
    #[serde(alias = "eventId")]
    event_id: Option<String>,
    #[serde(alias = "eventType")]
    event_type: Option<String>,
    #[serde(alias = "createdAt")]
    created_at: Option<String>,
    #[serde(alias = "paymentKey")]
    payment_key: Option<String>,
    data: Option<WebhookData>,
}

#[derive(Deserialize)]
struct WebhookData {
    #[serde(alias = "paymentKey")]
    payment_key: Option<String>,
}

pub async fn process_webhook(
    pool: &PgPool,
    gateway: &dyn PaymentGateway,
    expected_deposit_won: i64,
    signature: Option<&str>,
    raw_body: &[u8],
) -> Result<WebhookOutcome, WebhookError> {
    gateway.verify_webhook(signature, raw_body)?;

    let parsed: WebhookPayload =
        serde_json::from_slice(raw_body).map_err(|_| WebhookError::InvalidPayload)?;
    let payment_key = parsed
        .payment_key
        .or_else(|| parsed.data.and_then(|d| d.payment_key))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let event_id = parsed
        .event_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let et = parsed.event_type.as_deref()?.trim();
            let ca = parsed.created_at.as_deref()?.trim();
            if et.is_empty() || ca.is_empty() || payment_key.is_empty() {
                None
            } else {
                Some(format!("{et}:{ca}:{payment_key}"))
            }
        })
        .unwrap_or_default();
    if event_id.is_empty()
        || event_id.len() > MAX_EVENT_ID_LEN
        || payment_key.is_empty()
        || payment_key.len() > MAX_PAYMENT_KEY_LEN
    {
        return Err(WebhookError::InvalidPayload);
    }

    let already: Option<bool> = sqlx::query_scalar(
        "SELECT processed_at IS NOT NULL FROM payment_webhooks WHERE event_id = $1",
    )
    .bind(&event_id)
    .fetch_optional(pool)
    .await?;
    if already == Some(true) {
        return Ok(WebhookOutcome::Duplicate);
    }

    let remote = match gateway.fetch(&payment_key).await {
        Ok(payment) => Some(payment),
        Err(GatewayError::NotFound) => None,
        Err(err) => return Err(WebhookError::Gateway(err)),
    };

    let now = OffsetDateTime::now_utc();
    let mut tx = pool.begin().await?;
    let inserted: Option<String> = sqlx::query_scalar(
        "INSERT INTO payment_webhooks (event_id, received_at, processed_at)
         VALUES ($1, $2, $2)
         ON CONFLICT (event_id) DO NOTHING
         RETURNING event_id",
    )
    .bind(&event_id)
    .bind(now)
    .fetch_optional(&mut *tx)
    .await?;
    if inserted.is_none() {
        tx.commit().await?;
        return Ok(WebhookOutcome::Duplicate);
    }
    let Some(remote) = remote else {
        tx.commit().await?;
        return Ok(WebhookOutcome::Ignored);
    };

    let mut refund_after_commit: Option<PaymentId> = None;
    let mut confirmed_room_id: Option<RoomId> = None;
    match remote.status {
        GatewayPaymentStatus::Done => {
            if expected_deposit_won <= 0 || remote.amount_won != expected_deposit_won {
                tracing::warn!(
                    room = %remote.room_id.0,
                    expected = expected_deposit_won,
                    actual = remote.amount_won,
                    "webhook payment amount mismatch"
                );
            } else if let Some(mut room_row) =
                lock_room_payment_state(&mut tx, remote.room_id).await?
                && room_row.payable
                && find_payment_by_key(&mut tx, &remote.payment_key)
                    .await?
                    .is_none()
            {
                if room_row.status == RoomStatus::PendingPayment
                    && is_overdue(room_row.ttl_anchor, now)
                {
                    transition_pending_payment_in(
                        &mut tx,
                        remote.room_id,
                        &room_row.level,
                        &RoomEvent::TtlExpired,
                        now,
                    )
                    .await?;
                    room_row.status = RoomStatus::Expired;
                }
                let has_confirmed = room_has_confirmed_payment(&mut tx, remote.room_id).await?;
                let payment_id = PaymentId(Uuid::new_v4());
                if room_row.status == RoomStatus::PendingPayment && !has_confirmed {
                    let inserted: Option<Uuid> = sqlx::query_scalar(
                        "INSERT INTO payments
                            (id, room_id, provider, payment_key, amount_won, status, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, $5, 'CONFIRMED', $6, $6)
                         ON CONFLICT (payment_key) DO NOTHING
                         RETURNING id",
                    )
                    .bind(payment_id.0)
                    .bind(remote.room_id.0)
                    .bind(gateway.provider_name())
                    .bind(&remote.payment_key)
                    .bind(remote.amount_won)
                    .bind(now)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if inserted.is_some() {
                        transition_pending_payment_in(
                            &mut tx,
                            remote.room_id,
                            &room_row.level,
                            &RoomEvent::PaymentConfirmed,
                            now,
                        )
                        .await?;
                        confirmed_room_id = Some(remote.room_id);
                    }
                } else {
                    let inserted: Option<Uuid> = sqlx::query_scalar(
                        "INSERT INTO payments
                            (id, room_id, provider, payment_key, amount_won, status, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, $5, 'REFUND_DUE', $6, $6)
                         ON CONFLICT (payment_key) DO NOTHING
                         RETURNING id",
                    )
                    .bind(payment_id.0)
                    .bind(remote.room_id.0)
                    .bind(gateway.provider_name())
                    .bind(&remote.payment_key)
                    .bind(remote.amount_won)
                    .bind(now)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if inserted.is_some() {
                        refund_after_commit = Some(payment_id);
                    }
                }
            }
        }
        GatewayPaymentStatus::Canceled => {
            // Lock match_rooms before payments to match confirm_payment and expire_due lock order.
            let room_row = lock_room_payment_state(&mut tx, remote.room_id).await?;
            let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(
                "SELECT id, room_id, status FROM payments WHERE payment_key = $1 FOR UPDATE",
            )
            .bind(&remote.payment_key)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((id, room_id, status)) = row
                && status != PaymentStatus::Refunded.as_str()
            {
                if room_id != remote.room_id.0 {
                    tracing::error!(
                        gateway_room = %remote.room_id.0,
                        payment_room = %room_id,
                        payment = %id,
                        "canceled webhook room mismatch"
                    );
                } else {
                    sqlx::query(
                        "UPDATE payments
                         SET status = 'REFUNDED',
                             last_error_code = NULL,
                             refunded_at = coalesce(refunded_at, $2),
                             updated_at = $2
                         WHERE id = $1",
                    )
                    .bind(id)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
                    if let Some(room_row) = room_row {
                        match room_row.status {
                            RoomStatus::Created
                            | RoomStatus::WaitingForCounterparty
                            | RoomStatus::Held
                            | RoomStatus::Negotiating
                            | RoomStatus::AwaitingHumanConsent => {
                                if status == PaymentStatus::Confirmed.as_str() {
                                    expire_active_locked_room_in(
                                        &mut tx,
                                        RoomId(room_id),
                                        room_row.status,
                                        now,
                                    )
                                    .await?;
                                    record_refund_event_once_in(&mut tx, RoomId(room_id), now)
                                        .await?;
                                }
                            }
                            RoomStatus::Expired | RoomStatus::Declined => {
                                record_refund_event_once_in(&mut tx, RoomId(room_id), now).await?;
                            }
                            RoomStatus::Connected => {
                                if status == PaymentStatus::Confirmed.as_str() {
                                    tracing::error!(
                                        room = %room_id,
                                        payment = %id,
                                        "canceled webhook received for already connected room"
                                    );
                                }
                            }
                            RoomStatus::PendingPayment => {}
                        }
                    }
                }
            }
        }
        GatewayPaymentStatus::Aborted => {}
    }

    tx.commit().await?;

    if let Some(payment_id) = refund_after_commit {
        let _ = try_cancel_immediately(pool, gateway, payment_id, now).await;
    }
    if let Some(room_id) = confirmed_room_id {
        return Ok(WebhookOutcome::Confirmed { room_id });
    }
    Ok(WebhookOutcome::Processed)
}

struct RoomPaymentRow {
    status: RoomStatus,
    payable: bool,
    level: VerificationLevel,
    ttl_anchor: OffsetDateTime,
}

#[derive(sqlx::FromRow)]
struct LockedRoomPaymentRow {
    status: String,
    base_level: String,
    checks: Vec<String>,
    created_at: OffsetDateTime,
    paid_at: Option<OffsetDateTime>,
    created_to_status: Option<String>,
}

async fn lock_room_payment_state(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    room_id: RoomId,
) -> Result<Option<RoomPaymentRow>, sqlx::Error> {
    let row: Option<LockedRoomPaymentRow> = sqlx::query_as(
        "SELECT m.status, m.base_level, m.checks, m.created_at, m.paid_at,
                (SELECT e.to_status
                 FROM room_events e
                 WHERE e.room_id = m.id AND e.event = 'ROOM_CREATED'
                 LIMIT 1) AS created_to_status
         FROM match_rooms m
         WHERE m.id = $1
         FOR UPDATE",
    )
    .bind(room_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let status: RoomStatus = row
        .status
        .parse()
        .map_err(|e: String| sqlx::Error::Decode(e.into()))?;
    let level = VerificationLevel::from_parts(&row.base_level, &row.checks)
        .map_err(|e| sqlx::Error::Decode(e.into()))?;
    let payable = status == RoomStatus::PendingPayment
        || row.created_to_status.as_deref() == Some(RoomStatus::PendingPayment.as_str());
    Ok(Some(RoomPaymentRow {
        status,
        payable,
        level,
        ttl_anchor: row.paid_at.unwrap_or(row.created_at),
    }))
}

async fn resolve_existing_payment(
    tx: sqlx::Transaction<'_, sqlx::Postgres>,
    room_id: RoomId,
    room_status: RoomStatus,
    existing_id: Uuid,
    existing_room: Uuid,
    existing_status: &str,
) -> Result<Confirmed, ConfirmError> {
    if existing_room != room_id.0 {
        return Err(ConfirmError::PaymentKeyMismatch);
    }
    let status = parse_status(existing_status)?;
    tx.commit().await?;
    match status {
        PaymentStatus::Confirmed => Ok(Confirmed::AlreadyPaid {
            payment_id: PaymentId(existing_id),
        }),
        other if room_status == RoomStatus::Expired => Err(ConfirmError::ExpiredRefunded {
            payment_id: PaymentId(existing_id),
            status: other,
        }),
        other => Err(ConfirmError::DuplicateRefunded {
            payment_id: PaymentId(existing_id),
            status: other,
        }),
    }
}

async fn handle_payment_key_conflict(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    room_id: RoomId,
    room_status: RoomStatus,
    payment_key: &str,
) -> Result<Confirmed, ConfirmError> {
    let Some((existing_id, existing_room, existing_status)) =
        find_payment_by_key(&mut tx, payment_key).await?
    else {
        return Err(ConfirmError::PaymentKeyMismatch);
    };
    resolve_existing_payment(
        tx,
        room_id,
        room_status,
        existing_id,
        existing_room,
        &existing_status,
    )
    .await
}

async fn find_payment_by_key(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    payment_key: &str,
) -> Result<Option<(Uuid, Uuid, String)>, sqlx::Error> {
    sqlx::query_as("SELECT id, room_id, status FROM payments WHERE payment_key = $1")
        .bind(payment_key)
        .fetch_optional(&mut **tx)
        .await
}

async fn room_has_confirmed_payment(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    room_id: RoomId,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM payments WHERE room_id = $1 AND status = 'CONFIRMED')",
    )
    .bind(room_id.0)
    .fetch_one(&mut **tx)
    .await
}

fn parse_status(raw: &str) -> Result<PaymentStatus, sqlx::Error> {
    raw.parse()
        .map_err(|e: String| sqlx::Error::Decode(e.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_configured_deposit_passes() {
        assert!(check_amount(20_000, 20_000).is_ok());
        assert!(matches!(
            check_amount(20_000, 1_000),
            Err(ConfirmError::AmountMismatch {
                expected: 20_000,
                requested: 1_000,
            })
        ));
        assert!(matches!(check_amount(0, 0), Err(ConfirmError::NotPayable)));
    }
}

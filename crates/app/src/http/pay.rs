use std::sync::Arc;

use askama::Template;
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::agent::a2a_schema::TaskState;
use crate::agent::a2a_tasks::A2aTaskStore;
use crate::payments::confirm::{
    ConfirmError, ConfirmInput, Confirmed, WebhookError, WebhookOutcome, confirm_payment,
    process_webhook,
};
use crate::payments::fake::{LEGACY_WEBHOOK_SIGNATURE_HEADER, WEBHOOK_SIGNATURE_HEADER};
use crate::payments::gateway::PaymentGateway;
use crate::rooms::repo::expire_room_in;
use crate::rooms::state::{RoomStatus, Side, is_expirable, is_overdue};
use crate::rooms::{ParticipantToken, RoomId};

const CONFIRM_BODY_LIMIT: usize = 4 * 1024;
const WEBHOOK_BODY_LIMIT: usize = 64 * 1024;
const TOSS_CHECKOUT_CSP: &str = "default-src 'self'; \
    script-src 'self' https://js.tosspayments.com https://*.tosspayments.com; \
    style-src 'self' 'unsafe-inline' https://*.tosspayments.com https://*.toss.im; \
    font-src 'self' https://*.toss.im https://*.tosspayments.com; \
    img-src 'self' data: https://*.tosspayments.com https://*.toss.im; \
    connect-src 'self' https://*.tosspayments.com https://*.toss.im; \
    frame-src https://*.tosspayments.com https://toss.im https://*.toss.im; \
    base-uri 'none'; form-action 'self' https://*.tosspayments.com https://toss.im https://*.toss.im; frame-ancestors 'none'";

#[derive(Clone)]
pub struct PayState {
    pub pool: PgPool,
    pub gateway: Arc<dyn PaymentGateway>,
    pub trial_deposit_won: i64,
}

#[derive(Clone)]
struct PayRouterState {
    pay: PayState,
    tasks: Option<A2aTaskStore>,
}

impl PayRouterState {
    async fn notify_payment_confirmed(&self, room_id: Uuid) {
        if let Some(ref tasks) = self.tasks {
            let _ = tasks
                .sync_room_tasks_and_notify(room_id, TaskState::Submitted, Vec::new(), |_| None)
                .await;
        }
    }
}

pub fn routes(state: PayState) -> Router {
    build_routes(PayRouterState {
        pay: state,
        tasks: None,
    })
}

pub fn routes_with_tasks(state: PayState, tasks: A2aTaskStore) -> Router {
    build_routes(PayRouterState {
        pay: state,
        tasks: Some(tasks),
    })
}

fn build_routes(state: PayRouterState) -> Router {
    Router::new()
        .route("/r/{token}/checkout", get(checkout_page))
        .route("/r/{token}/checkout/success", get(checkout_success))
        .route("/r/{token}/checkout/fail", get(checkout_fail))
        .route(
            "/api/pay/confirm",
            post(confirm).layer(DefaultBodyLimit::max(CONFIRM_BODY_LIMIT)),
        )
        .route(
            "/api/pay/webhook",
            post(webhook).layer(DefaultBodyLimit::max(WEBHOOK_BODY_LIMIT)),
        )
        .with_state(state)
}

#[derive(Template)]
#[template(path = "checkout.html")]
struct CheckoutPage {
    token: String,
    room_id: String,
    room_status: String,
    payment_key: String,
    amount_won: i64,
    amount_display: String,
    confirmed: bool,
    is_fake: bool,
    is_test_key: bool,
    widget_client_key: Option<String>,
    error_message: Option<String>,
}

fn render_template(page: impl Template, status: StatusCode) -> Response {
    match page.render() {
        Ok(html) => html_response(status, html),
        Err(err) => {
            tracing::error!(error = %err, "payment template failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn html_response(status: StatusCode, html: String) -> Response {
    let mut response = (status, Html(html)).into_response();
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

fn render_status_page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        "<!DOCTYPE html><html lang=\"ko\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"referrer\" content=\"no-referrer\">\
         <title>{title} · agent.openedu4u.com</title>\
         <style>body{{margin:0;background:#F8FAFC;color:#0F172A;font-family:-apple-system,BlinkMacSystemFont,sans-serif;}}\
         main{{max-width:440px;margin:0 auto;padding:32px 16px;}}\
         .card{{background:#fff;border:1px solid #E2E8F0;border-radius:14px;padding:20px;}}\
         h1{{margin:0 0 8px;font-size:20px;}}p{{margin:0;color:#475569;font-size:14px;line-height:1.5;}}</style>\
         </head><body><main><div class=\"card\"><h1>{title}</h1><p>{body}</p></div></main></body></html>"
    );
    html_response(status, html)
}

fn missing_page() -> Response {
    render_status_page(
        StatusCode::NOT_FOUND,
        "링크를 찾을 수 없어요",
        "유효한 결제 링크가 아니거나 접근 권한이 없어요.",
    )
}

fn expired_page(status: StatusCode) -> Response {
    render_status_page(
        status,
        "방이 만료되었어요",
        "7일이 지나 방이 만료되었어요. 결제된 예치금이 있다면 자동으로 전액 환불돼요.",
    )
}

fn declined_page() -> Response {
    render_status_page(
        StatusCode::OK,
        "매칭이 종료되었어요",
        "매칭이 거절되어 종료되었어요. 결제된 예치금이 있다면 자동으로 전액 환불돼요.",
    )
}

fn api_error(status: StatusCode, code: &'static str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

pub fn format_won(amount_won: i64) -> String {
    let digits = amount_won.unsigned_abs().to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    let sign = if amount_won < 0 { "-" } else { "" };
    format!("{sign}{grouped}원")
}

#[derive(sqlx::FromRow)]
struct CheckoutSeatRow {
    room_id: Uuid,
    side: String,
    status: String,
    created_at: OffsetDateTime,
    paid_at: Option<OffsetDateTime>,
    confirmed_amount_won: Option<i64>,
}

async fn load_checkout_seat(
    pool: &PgPool,
    raw_token: &str,
) -> Result<Option<(ParticipantToken, CheckoutSeatRow)>, sqlx::Error> {
    let Some(token) = ParticipantToken::parse(raw_token) else {
        return Ok(None);
    };
    let row: Option<CheckoutSeatRow> = sqlx::query_as(
        "SELECT rp.room_id, rp.side, r.status, r.created_at, r.paid_at,
                (SELECT p.amount_won
                 FROM payments p
                 WHERE p.room_id = r.id AND p.status = 'CONFIRMED'
                 LIMIT 1) AS confirmed_amount_won
         FROM room_parties rp
         JOIN match_rooms r ON r.id = rp.room_id
         WHERE rp.token_hash = $1",
    )
    .bind(token.hash().as_bytes())
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| (token, r)))
}

async fn checkout_page(
    State(state): State<PayRouterState>,
    Path(raw_token): Path<String>,
) -> Response {
    let pay = &state.pay;
    let found = match load_checkout_seat(&pay.pool, &raw_token).await {
        Ok(found) => found,
        Err(err) => {
            tracing::error!(error = %err, "checkout seat lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let Some((token, row)) = found else {
        return missing_page();
    };
    if row.side != Side::Seeker.as_str() {
        return missing_page();
    }
    let tok_hex = token.to_hex();
    let Ok(mut status) = row.status.parse::<RoomStatus>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut row = row;
    let now = OffsetDateTime::now_utc();
    for _ in 0..2 {
        let ttl_anchor = row.paid_at.unwrap_or(row.created_at);
        if status == RoomStatus::Expired {
            return expired_page(StatusCode::OK);
        }
        if is_expirable(status) && is_overdue(ttl_anchor, now) {
            if let Ok(mut tx) = pay.pool.begin().await
                && expire_room_in(&mut tx, RoomId(row.room_id), now)
                    .await
                    .unwrap_or(false)
            {
                let _ = tx.commit().await;
                return expired_page(StatusCode::OK);
            }
            if let Ok(Some((_, fresh))) = load_checkout_seat(&pay.pool, &raw_token).await
                && let Ok(fresh_status) = fresh.status.parse::<RoomStatus>()
            {
                row = fresh;
                status = fresh_status;
                continue;
            }
            return expired_page(StatusCode::OK);
        }
        break;
    }
    match status {
        RoomStatus::PendingPayment => {
            if pay.trial_deposit_won <= 0 {
                return render_checkout_form(
                    pay,
                    &tok_hex,
                    row.room_id,
                    status,
                    false,
                    pay.trial_deposit_won,
                    Some("현재 예치금 결제가 비활성화되어 있어요.".into()),
                );
            }
            render_checkout_form(
                pay,
                &tok_hex,
                row.room_id,
                status,
                false,
                pay.trial_deposit_won,
                None,
            )
        }
        RoomStatus::Expired => expired_page(StatusCode::OK),
        RoomStatus::Declined => declined_page(),
        RoomStatus::Created
        | RoomStatus::WaitingForCounterparty
        | RoomStatus::Held
        | RoomStatus::Negotiating
        | RoomStatus::AwaitingHumanConsent
        | RoomStatus::Connected => render_checkout_form(
            pay,
            &tok_hex,
            row.room_id,
            status,
            true,
            row.confirmed_amount_won.unwrap_or(pay.trial_deposit_won),
            None,
        ),
    }
}

fn render_checkout_form(
    pay: &PayState,
    token: &str,
    room_id: Uuid,
    room_status: RoomStatus,
    confirmed: bool,
    amount_won: i64,
    error_message: Option<String>,
) -> Response {
    let status = if error_message.is_some() {
        StatusCode::CONFLICT
    } else {
        StatusCode::OK
    };
    let widget_client_key = pay.gateway.widget().map(|w| w.client_key.clone());
    let is_fake = widget_client_key.is_none();
    let is_test_key = widget_client_key
        .as_deref()
        .is_some_and(|k| k.starts_with("test_"));
    let mut response = render_template(
        CheckoutPage {
            token: token.to_owned(),
            room_id: room_id.to_string(),
            room_status: room_status.as_str().to_owned(),
            payment_key: format!("fake-{}", Uuid::new_v4()),
            amount_won,
            amount_display: format_won(amount_won),
            confirmed,
            is_fake,
            is_test_key,
            widget_client_key,
            error_message,
        },
        status,
    );
    if !is_fake && !confirmed {
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(TOSS_CHECKOUT_CSP),
        );
    }
    response
}

#[derive(Deserialize)]
struct CheckoutSuccessQuery {
    #[serde(rename = "paymentKey")]
    payment_key: String,
    #[serde(rename = "orderId")]
    order_id: String,
    amount: i64,
}

async fn checkout_success(
    State(state): State<PayRouterState>,
    Path(raw_token): Path<String>,
    query: Result<Query<CheckoutSuccessQuery>, QueryRejection>,
) -> Response {
    let pay = &state.pay;
    let found = match load_checkout_seat(&pay.pool, &raw_token).await {
        Ok(found) => found,
        Err(err) => {
            tracing::error!(error = %err, "checkout success seat lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let Some((token, row)) = found else {
        return missing_page();
    };
    if row.side != Side::Seeker.as_str() {
        return missing_page();
    }
    let tok_hex = token.to_hex();
    let room_status = row
        .status
        .parse::<RoomStatus>()
        .unwrap_or(RoomStatus::PendingPayment);
    let Ok(Query(params)) = query else {
        return render_checkout_form(
            pay,
            &tok_hex,
            row.room_id,
            room_status,
            false,
            pay.trial_deposit_won,
            Some("결제 결과를 확인하지 못했어요. 다시 시도해 주세요.".into()),
        );
    };
    let Ok(order_uuid) = Uuid::parse_str(params.order_id.trim()) else {
        return render_checkout_form(
            pay,
            &tok_hex,
            row.room_id,
            room_status,
            false,
            pay.trial_deposit_won,
            Some("주문 정보가 맞지 않아요. 다시 시도해 주세요.".into()),
        );
    };
    if order_uuid != row.room_id {
        return render_checkout_form(
            pay,
            &tok_hex,
            row.room_id,
            room_status,
            false,
            pay.trial_deposit_won,
            Some("주문 정보가 맞지 않아요. 다시 시도해 주세요.".into()),
        );
    }
    let result = confirm_payment(
        &pay.pool,
        pay.gateway.as_ref(),
        pay.trial_deposit_won,
        ConfirmInput {
            room_id: RoomId(row.room_id),
            payment_key: params.payment_key,
            amount_won: params.amount,
        },
    )
    .await;
    if matches!(result, Ok(Confirmed::Paid { .. })) {
        state.notify_payment_confirmed(row.room_id).await;
    }
    confirm_form_response(pay, row.room_id, Some(&tok_hex), result).await
}

async fn checkout_fail(
    State(state): State<PayRouterState>,
    Path(raw_token): Path<String>,
) -> Response {
    let pay = &state.pay;
    let found = match load_checkout_seat(&pay.pool, &raw_token).await {
        Ok(found) => found,
        Err(err) => {
            tracing::error!(error = %err, "checkout fail seat lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let Some((token, row)) = found else {
        return missing_page();
    };
    if row.side != Side::Seeker.as_str() {
        return missing_page();
    }
    let tok_hex = token.to_hex();
    if row.status != RoomStatus::PendingPayment.as_str() {
        return Redirect::to(&format!("/r/{tok_hex}/checkout")).into_response();
    }
    render_checkout_form(
        pay,
        &tok_hex,
        row.room_id,
        RoomStatus::PendingPayment,
        false,
        pay.trial_deposit_won,
        Some("결제가 취소되었거나 완료되지 않았어요. 다시 시도해 주세요.".into()),
    )
}

#[derive(Deserialize)]
struct ConfirmJsonBody {
    #[serde(alias = "orderId")]
    room_id: String,
    #[serde(alias = "paymentKey")]
    payment_key: String,
    #[serde(alias = "amount")]
    amount_won: i64,
    token: Option<String>,
}

struct ConfirmBody {
    room_id: Uuid,
    payment_key: String,
    amount_won: i64,
    token: Option<String>,
}

fn parse_confirm_json(body: &[u8]) -> Result<ConfirmBody, ()> {
    let raw: ConfirmJsonBody = serde_json::from_slice(body).map_err(|_| ())?;
    let room_id = Uuid::parse_str(raw.room_id.trim()).map_err(|_| ())?;
    Ok(ConfirmBody {
        room_id,
        payment_key: raw.payment_key,
        amount_won: raw.amount_won,
        token: raw.token,
    })
}

fn is_form_request(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.split(';').next().is_some_and(|mime| {
                mime.trim()
                    .eq_ignore_ascii_case("application/x-www-form-urlencoded")
            })
        })
}

async fn confirm(State(state): State<PayRouterState>, headers: HeaderMap, body: Bytes) -> Response {
    let pay = &state.pay;
    let is_form = is_form_request(&headers);
    let parsed: Result<ConfirmBody, ()> = if is_form {
        parse_confirm_form(&body)
    } else {
        parse_confirm_json(&body)
    };
    let Ok(req) = parsed else {
        return api_error(StatusCode::BAD_REQUEST, "invalid_input");
    };

    let result = confirm_payment(
        &pay.pool,
        pay.gateway.as_ref(),
        pay.trial_deposit_won,
        ConfirmInput {
            room_id: RoomId(req.room_id),
            payment_key: req.payment_key,
            amount_won: req.amount_won,
        },
    )
    .await;
    if matches!(result, Ok(Confirmed::Paid { .. })) {
        state.notify_payment_confirmed(req.room_id).await;
    }

    if is_form {
        return confirm_form_response(pay, req.room_id, req.token.as_deref(), result).await;
    }

    match result {
        Ok(Confirmed::Paid { payment_id }) => Json(json!({
            "status": "CONFIRMED",
            "payment_id": payment_id.0.to_string(),
        }))
        .into_response(),
        Ok(Confirmed::AlreadyPaid { payment_id }) => Json(json!({
            "status": "CONFIRMED",
            "payment_id": payment_id.0.to_string(),
            "already_paid": true,
        }))
        .into_response(),
        Err(ConfirmError::DuplicateRefunded { payment_id, status }) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "already_paid_refunded",
                "payment_id": payment_id.0.to_string(),
                "status": status.as_str(),
            })),
        )
            .into_response(),
        Err(ConfirmError::ExpiredRefunded { payment_id, status }) => (
            StatusCode::GONE,
            Json(json!({
                "error": "expired_refunded",
                "payment_id": payment_id.0.to_string(),
                "status": status.as_str(),
            })),
        )
            .into_response(),
        Err(ConfirmError::AmountMismatch { .. }) => {
            api_error(StatusCode::BAD_REQUEST, "amount_mismatch")
        }
        Err(ConfirmError::InvalidPaymentKey) => {
            api_error(StatusCode::BAD_REQUEST, "invalid_payment_key")
        }
        Err(ConfirmError::PaymentKeyMismatch) => {
            api_error(StatusCode::CONFLICT, "payment_key_mismatch")
        }
        Err(ConfirmError::RoomNotFound) => api_error(StatusCode::NOT_FOUND, "not_found"),
        Err(ConfirmError::NotPayable) => api_error(StatusCode::CONFLICT, "not_payable"),
        Err(ConfirmError::Gateway(_)) => api_error(StatusCode::BAD_GATEWAY, "gateway_error"),
        Err(err) => {
            tracing::error!(error = %err, "payment confirm failed");
            api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

async fn confirm_form_response(
    pay: &PayState,
    room_id: Uuid,
    raw_token: Option<&str>,
    result: Result<Confirmed, ConfirmError>,
) -> Response {
    let valid_token = match raw_token {
        Some(raw) => match load_checkout_seat(&pay.pool, raw).await {
            Ok(Some((tok, row))) if row.room_id == room_id && row.side == Side::Seeker.as_str() => {
                Some(tok.to_hex())
            }
            _ => None,
        },
        None => None,
    };

    match result {
        Ok(Confirmed::Paid { .. } | Confirmed::AlreadyPaid { .. }) => match valid_token {
            Some(tok) => Redirect::to(&format!("/r/{tok}/checkout")).into_response(),
            None => Json(json!({ "status": "CONFIRMED" })).into_response(),
        },
        Err(ConfirmError::ExpiredRefunded { .. }) => expired_page(StatusCode::GONE),
        Err(ConfirmError::DuplicateRefunded { .. }) => match valid_token {
            Some(tok) => Redirect::to(&format!("/r/{tok}/checkout")).into_response(),
            None => api_error(StatusCode::CONFLICT, "already_paid_refunded"),
        },
        Err(ConfirmError::AmountMismatch { .. }) => match valid_token {
            Some(tok) => render_checkout_form(
                pay,
                &tok,
                room_id,
                RoomStatus::PendingPayment,
                false,
                pay.trial_deposit_won,
                Some("결제 금액이 맞지 않아 취소했어요. 다시 시도해 주세요.".into()),
            ),
            None => api_error(StatusCode::BAD_REQUEST, "amount_mismatch"),
        },
        Err(ConfirmError::Gateway(_)) => match valid_token {
            Some(tok) => render_checkout_form(
                pay,
                &tok,
                room_id,
                RoomStatus::PendingPayment,
                false,
                pay.trial_deposit_won,
                Some("결제 처리 중 문제가 생겼어요. 잠시 후 다시 시도해 주세요.".into()),
            ),
            None => api_error(StatusCode::BAD_GATEWAY, "gateway_error"),
        },
        Err(err) => {
            tracing::error!(error = %err, "checkout form confirm failed");
            match valid_token {
                Some(tok) => render_checkout_form(
                    pay,
                    &tok,
                    room_id,
                    RoomStatus::PendingPayment,
                    false,
                    pay.trial_deposit_won,
                    Some("결제를 확인하지 못했어요. 다시 시도해 주세요.".into()),
                ),
                None => api_error(StatusCode::BAD_REQUEST, "invalid_input"),
            }
        }
    }
}

async fn webhook(State(state): State<PayRouterState>, headers: HeaderMap, body: Bytes) -> Response {
    let pay = &state.pay;
    let signature = headers
        .get(WEBHOOK_SIGNATURE_HEADER)
        .or_else(|| headers.get(LEGACY_WEBHOOK_SIGNATURE_HEADER))
        .and_then(|v| v.to_str().ok());
    match process_webhook(
        &pay.pool,
        pay.gateway.as_ref(),
        pay.trial_deposit_won,
        signature,
        &body,
    )
    .await
    {
        Ok(WebhookOutcome::Confirmed { room_id }) => {
            state.notify_payment_confirmed(room_id.0).await;
            Json(json!({ "status": "ok" })).into_response()
        }
        Ok(WebhookOutcome::Processed) => Json(json!({ "status": "ok" })).into_response(),
        Ok(WebhookOutcome::Duplicate) => Json(json!({ "status": "duplicate" })).into_response(),
        Ok(WebhookOutcome::Ignored) => Json(json!({ "status": "ignored" })).into_response(),
        Err(WebhookError::Unauthorized(_)) => {
            api_error(StatusCode::UNAUTHORIZED, "invalid_signature")
        }
        Err(WebhookError::InvalidPayload) => api_error(StatusCode::BAD_REQUEST, "invalid_payload"),
        Err(WebhookError::Gateway(_)) => api_error(StatusCode::BAD_GATEWAY, "gateway_error"),
        Err(err) => {
            tracing::error!(error = %err, "payment webhook failed");
            api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

fn parse_confirm_form(body: &[u8]) -> Result<ConfirmBody, ()> {
    let text = std::str::from_utf8(body).map_err(|_| ())?;
    let mut room_id: Option<Uuid> = None;
    let mut payment_key: Option<String> = None;
    let mut amount_won: Option<i64> = None;
    let mut token: Option<String> = None;

    for pair in text.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(k)?;
        let val = percent_decode(v)?;
        match key.as_str() {
            "room_id" | "orderId" => room_id = Some(val.parse().map_err(|_| ())?),
            "payment_key" | "paymentKey" => payment_key = Some(val),
            "amount_won" | "amount" => amount_won = Some(val.parse().map_err(|_| ())?),
            "token" if !val.is_empty() => token = Some(val),
            _ => {}
        }
    }

    Ok(ConfirmBody {
        room_id: room_id.ok_or(())?,
        payment_key: payment_key.ok_or(())?,
        amount_won: amount_won.ok_or(())?,
        token,
    })
}

fn percent_decode(input: &str) -> Result<String, ()> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_val(bytes[i + 1])?;
                let lo = hex_val(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b'%' => return Err(()),
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

fn hex_val(b: u8) -> Result<u8, ()> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_won_with_thousands_separators() {
        assert_eq!(format_won(20_000), "20,000원");
        assert_eq!(format_won(9_900), "9,900원");
        assert_eq!(format_won(1_000_000), "1,000,000원");
        assert_eq!(format_won(500), "500원");
    }

    #[test]
    fn parses_form_confirm_payload() {
        let id = Uuid::new_v4();
        let body = format!("room_id={id}&payment_key=fake%2D123&amount_won=20000&token=abc");
        let parsed = parse_confirm_form(body.as_bytes()).unwrap();
        assert_eq!(parsed.room_id, id);
        assert_eq!(parsed.payment_key, "fake-123");
        assert_eq!(parsed.amount_won, 20_000);
        assert_eq!(parsed.token.as_deref(), Some("abc"));
    }
}

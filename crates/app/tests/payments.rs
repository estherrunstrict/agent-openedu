use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use app::http::pay::PayState;
use app::payments::confirm::{ConfirmError, ConfirmInput, Confirmed, confirm_payment};
use app::payments::fake::{
    DEFAULT_FAULT_CODE, FakeGateway, WEBHOOK_SIGNATURE_HEADER, sign_webhook,
};
use app::payments::gateway::{
    CancelRequest, ConfirmRequest, PaymentGateway, PaymentStatus, refund_idempotency_key,
};
use app::payments::refund::{RefundPolicy, RetryOutcome, list_payments, retry_refund, sweep_due};
use app::rooms::{
    EngineCompute, ProposalTerms, RoomStatus, RoomStore, SeekerInput, Side, Submission, TutorInput,
    VerificationLevel,
};
use engine::{FeeBand, Modality, Won};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const DEPOSIT_WON: i64 = 20_000;
const SECRET: &str = "test-webhook-secret";

static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());

struct LogWriter;

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        LOG.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_logs() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::ERROR)
            .with_writer(|| LogWriter)
            .with_ansi(false)
            .try_init();
    });
}

fn logs() -> String {
    String::from_utf8_lossy(&LOG.lock().unwrap()).into_owned()
}

fn make_store(pool: PgPool) -> RoomStore {
    RoomStore::new(pool, Arc::new(EngineCompute::new()))
}

struct TestServer {
    addr: std::net::SocketAddr,
}

struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| {
            panic!(
                "invalid json ({e}) status={} body={}",
                self.status, self.body
            )
        })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }
}

async fn spawn_http(pool: PgPool) -> TestServer {
    capture_logs();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let gateway: Arc<dyn PaymentGateway> = Arc::new(FakeGateway::new(pool.clone(), SECRET));
    let router = app::http::router_with_payments(
        pool.clone(),
        PayState {
            pool,
            gateway,
            trial_deposit_won: DEPOSIT_WON,
        },
    );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    TestServer { addr }
}

impl TestServer {
    async fn raw(
        &self,
        method: &str,
        path: &str,
        content_type: &str,
        extra_headers: &[(&str, &str)],
        body: &[u8],
    ) -> Reply {
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (k, v) in extra_headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let raw = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = if head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
        {
            dechunk(body)
        } else {
            body.to_owned()
        };
        Reply {
            status,
            head: head.to_owned(),
            body,
        }
    }

    async fn json_req(&self, method: &str, path: &str, body: &Value) -> Reply {
        let bytes = body.to_string().into_bytes();
        self.raw(method, path, "application/json", &[], &bytes)
            .await
    }
}

fn dechunk(mut body: &str) -> String {
    let mut out = String::new();
    loop {
        let (size, rest) = body.split_once("\r\n").unwrap();
        let size = usize::from_str_radix(size.trim(), 16).unwrap();
        if size == 0 {
            return out;
        }
        out.push_str(&rest[..size]);
        body = &rest[size + 2..];
    }
}

async fn ok_cancel_count(pool: &PgPool, payment_key: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM fake_gateway_calls
         WHERE operation = 'cancel' AND outcome = 'ok' AND payment_key = $1",
    )
    .bind(payment_key)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn repo_path(relative: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}

fn pair_fixture() -> Value {
    serde_json::from_slice(&std::fs::read(repo_path("fixtures/engine/pair-fit.json")).unwrap())
        .unwrap()
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn checkout_page_and_form_confirm_advance_room_and_reject_tutor_token(pool: PgPool) {
    let store = make_store(pool.clone());
    let server = spawn_http(pool.clone()).await;

    let invite = store
        .create_with_options(&VerificationLevel::self_declared(), None, true)
        .await
        .unwrap();
    let tok_seeker = invite.token_seeker.to_hex();
    let tok_tutor = invite.token_tutor.to_hex();

    let tutor_checkout = server
        .raw(
            "GET",
            &format!("/r/{tok_tutor}/checkout"),
            "text/plain",
            &[],
            b"",
        )
        .await;
    assert_eq!(tutor_checkout.status, 404);

    let page = server
        .raw(
            "GET",
            &format!("/r/{tok_seeker}/checkout"),
            "text/plain",
            &[],
            b"",
        )
        .await;
    assert_eq!(page.status, 200);
    assert_eq!(page.header("referrer-policy"), Some("no-referrer"));
    assert!(page.body.contains("20,000원"));
    assert!(page.body.contains("7일 자동 환불 보장"));
    assert!(page.body.contains("테스트 결제예요"));

    let fail_page = server
        .raw(
            "GET",
            &format!("/r/{tok_seeker}/checkout/fail"),
            "text/plain",
            &[],
            b"",
        )
        .await;
    assert_eq!(fail_page.status, 409);
    assert!(fail_page.body.contains("다시 시도해 주세요"));

    let form_body = format!(
        "room_id={}&payment_key=pk-checkout-1&amount_won={DEPOSIT_WON}&token={tok_seeker}",
        invite.room_id.0
    );
    let paid = server
        .raw(
            "POST",
            "/api/pay/confirm",
            "application/x-www-form-urlencoded",
            &[],
            form_body.as_bytes(),
        )
        .await;
    assert_eq!(paid.status, 303);
    assert_eq!(
        paid.header("location"),
        Some(format!("/r/{tok_seeker}/checkout").as_str())
    );

    let confirmed_page = server
        .raw(
            "GET",
            &format!("/r/{tok_seeker}/checkout"),
            "text/plain",
            &[],
            b"",
        )
        .await;
    assert_eq!(confirmed_page.status, 200);
    assert!(confirmed_page.body.contains("예치금 결제가 완료되었어요"));
    assert!(confirmed_page.body.contains("CREATED"));

    let (status, paid_at_set): (String, bool) =
        sqlx::query_as("SELECT status, paid_at IS NOT NULL FROM match_rooms WHERE id = $1")
            .bind(invite.room_id.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "CREATED");
    assert!(paid_at_set);

    let events: Vec<String> =
        sqlx::query_scalar("SELECT event FROM room_events WHERE room_id = $1 ORDER BY id")
            .bind(invite.room_id.0)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(events, ["ROOM_CREATED", "PAYMENT_CONFIRMED"]);

    let rows = list_payments(&pool, false).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, PaymentStatus::Confirmed);
    assert_eq!(rows[0].amount_won, DEPOSIT_WON);

    let invite2 = store
        .create_with_options(&VerificationLevel::self_declared(), None, true)
        .await
        .unwrap();
    let tok2 = invite2.token_seeker.to_hex();
    let success_cb = server
        .raw(
            "GET",
            &format!(
                "/r/{tok2}/checkout/success?paymentKey=pk-cb-2&orderId={}&amount={DEPOSIT_WON}",
                invite2.room_id.0
            ),
            "text/plain",
            &[],
            b"",
        )
        .await;
    assert_eq!(success_cb.status, 303);
    assert_eq!(
        store
            .inspect(invite2.room_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        RoomStatus::Created
    );
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn confirm_idempotency_altered_amount_400_duplicate_and_late(pool: PgPool) {
    let store = make_store(pool.clone());
    let server = spawn_http(pool.clone()).await;
    let gateway = FakeGateway::new(pool.clone(), SECRET);

    let free_room = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    let free_reply = server
        .json_req(
            "POST",
            "/api/pay/confirm",
            &json!({
                "room_id": free_room.room_id.0.to_string(),
                "payment_key": "pk-free",
                "amount_won": DEPOSIT_WON,
            }),
        )
        .await;
    assert_eq!(free_reply.status, 409);
    assert_eq!(free_reply.json()["error"], json!("not_payable"));

    let paid_room = store
        .create_with_options(&VerificationLevel::verified_all_checks(), None, true)
        .await
        .unwrap();

    let bad_amount = server
        .json_req(
            "POST",
            "/api/pay/confirm",
            &json!({
                "room_id": paid_room.room_id.0.to_string(),
                "payment_key": "pk-low",
                "amount_won": 1_000,
            }),
        )
        .await;
    assert_eq!(bad_amount.status, 400);
    assert_eq!(bad_amount.json()["error"], json!("amount_mismatch"));

    let first = server
        .json_req(
            "POST",
            "/api/pay/confirm",
            &json!({
                "room_id": paid_room.room_id.0.to_string(),
                "payment_key": "pk-idem-1",
                "amount_won": DEPOSIT_WON,
            }),
        )
        .await;
    assert_eq!(first.status, 200);
    let payment_id_1 = first.json()["payment_id"].as_str().unwrap().to_owned();

    let replay = server
        .json_req(
            "POST",
            "/api/pay/confirm",
            &json!({
                "room_id": paid_room.room_id.0.to_string(),
                "payment_key": "pk-idem-1",
                "amount_won": DEPOSIT_WON,
            }),
        )
        .await;
    assert_eq!(replay.status, 200);
    assert_eq!(replay.json()["payment_id"], json!(payment_id_1));
    assert_eq!(replay.json()["already_paid"], json!(true));

    let other_room = store
        .create_with_options(&VerificationLevel::self_declared(), None, true)
        .await
        .unwrap();
    let key_mismatch = confirm_payment(
        &pool,
        &gateway,
        DEPOSIT_WON,
        ConfirmInput {
            room_id: other_room.room_id,
            payment_key: "pk-idem-1".into(),
            amount_won: DEPOSIT_WON,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(key_mismatch, ConfirmError::PaymentKeyMismatch));

    let dup = confirm_payment(
        &pool,
        &gateway,
        DEPOSIT_WON,
        ConfirmInput {
            room_id: paid_room.room_id,
            payment_key: "pk-dup-2".into(),
            amount_won: DEPOSIT_WON,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(
        dup,
        ConfirmError::DuplicateRefunded {
            status: PaymentStatus::Refunded,
            ..
        }
    ));
    assert_eq!(ok_cancel_count(&pool, "pk-dup-2").await, 1);

    sqlx::query("UPDATE match_rooms SET created_at = created_at - interval '8 days' WHERE id = $1")
        .bind(other_room.room_id.0)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        store.expire_due(OffsetDateTime::now_utc()).await.unwrap(),
        1
    );

    let late = confirm_payment(
        &pool,
        &gateway,
        DEPOSIT_WON,
        ConfirmInput {
            room_id: other_room.room_id,
            payment_key: "pk-late-1".into(),
            amount_won: DEPOSIT_WON,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(
        late,
        ConfirmError::ExpiredRefunded {
            status: PaymentStatus::Refunded,
            ..
        }
    ));
    assert_eq!(ok_cancel_count(&pool, "pk-late-1").await, 1);
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn webhook_rejects_bad_sig_401_dedupes_concurrent_and_fetches_authoritatively(pool: PgPool) {
    let store = make_store(pool.clone());
    let server = Arc::new(spawn_http(pool.clone()).await);
    let gateway = FakeGateway::new(pool.clone(), SECRET);

    let room = store
        .create_with_options(&VerificationLevel::self_declared(), None, true)
        .await
        .unwrap();
    gateway
        .confirm(ConfirmRequest {
            room_id: room.room_id,
            payment_key: "pk-wh-1".into(),
            amount_won: DEPOSIT_WON,
        })
        .await
        .unwrap();

    let payload = serde_json::to_vec(&json!({
        "event_id": "evt-auth-1",
        "payment_key": "pk-wh-1",
        "status": "CANCELED"
    }))
    .unwrap();

    let bad_sig = server
        .raw(
            "POST",
            "/api/pay/webhook",
            "application/json",
            &[(WEBHOOK_SIGNATURE_HEADER, "deadbeef")],
            &payload,
        )
        .await;
    assert_eq!(bad_sig.status, 401);
    assert_eq!(bad_sig.json()["error"], json!("invalid_signature"));

    let missing_sig = server
        .raw(
            "POST",
            "/api/pay/webhook",
            "application/json",
            &[],
            &payload,
        )
        .await;
    assert_eq!(missing_sig.status, 401);

    let wh_count_before: i64 = sqlx::query_scalar("SELECT count(*) FROM payment_webhooks")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(wh_count_before, 0);
    assert_eq!(
        store.inspect(room.room_id).await.unwrap().unwrap().status,
        RoomStatus::PendingPayment
    );

    let sig = sign_webhook(SECRET, &payload);
    let mut handles = Vec::new();
    for _ in 0..4 {
        let srv = server.clone();
        let sig_clone = sig.clone();
        let body_clone = payload.clone();
        handles.push(tokio::spawn(async move {
            srv.raw(
                "POST",
                "/api/pay/webhook",
                "application/json",
                &[(WEBHOOK_SIGNATURE_HEADER, sig_clone.as_str())],
                &body_clone,
            )
            .await
        }));
    }
    let mut ok_count = 0usize;
    let mut dup_count = 0usize;
    for handle in handles {
        let reply = handle.await.unwrap();
        assert_eq!(reply.status, 200);
        match reply.json()["status"].as_str().unwrap() {
            "ok" => ok_count += 1,
            "duplicate" => dup_count += 1,
            other => panic!("unexpected status {other}"),
        }
    }
    assert_eq!(ok_count, 1);
    assert_eq!(dup_count, 3);

    let wh_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM payment_webhooks WHERE event_id = 'evt-auth-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(wh_rows, 1);

    let payment_status: String =
        sqlx::query_scalar("SELECT status FROM payments WHERE payment_key = 'pk-wh-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(payment_status, "CONFIRMED");
    assert_eq!(
        store.inspect(room.room_id).await.unwrap().unwrap().status,
        RoomStatus::Created
    );

    gateway
        .cancel(CancelRequest {
            room_id: room.room_id,
            payment_key: "pk-wh-1".into(),
            amount_won: DEPOSIT_WON,
            idempotency_key: "webhook-cancel-1".into(),
        })
        .await
        .unwrap();
    let cancel_payload = serde_json::to_vec(&json!({
        "event_id": "evt-cancel-1",
        "payment_key": "pk-wh-1"
    }))
    .unwrap();
    let cancel_sig = sign_webhook(SECRET, &cancel_payload);
    let cancel_reply = server
        .raw(
            "POST",
            "/api/pay/webhook",
            "application/json",
            &[(WEBHOOK_SIGNATURE_HEADER, cancel_sig.as_str())],
            &cancel_payload,
        )
        .await;
    assert_eq!(cancel_reply.status, 200);
    assert_eq!(cancel_reply.json()["status"], json!("ok"));

    let payment_status_after: String =
        sqlx::query_scalar("SELECT status FROM payments WHERE payment_key = 'pk-wh-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(payment_status_after, "REFUNDED");
    assert_eq!(
        store.inspect(room.room_id).await.unwrap().unwrap().status,
        RoomStatus::Expired
    );
    let refunded_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM room_events WHERE room_id = $1 AND event = 'REFUNDED'",
    )
    .bind(room.room_id.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(refunded_events, 1);
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn decline_and_expiry_mark_refund_due_atomically_and_sweep_refunds(pool: PgPool) {
    let store = make_store(pool.clone());
    let gateway = FakeGateway::new(pool.clone(), SECRET);
    let pair = pair_fixture();

    let declined_room = store
        .create_with_options(&VerificationLevel::self_declared(), None, true)
        .await
        .unwrap();
    let Confirmed::Paid {
        payment_id: declined_pid,
    } = confirm_payment(
        &pool,
        &gateway,
        DEPOSIT_WON,
        ConfirmInput {
            room_id: declined_room.room_id,
            payment_key: "pk-decline-1".into(),
            amount_won: DEPOSIT_WON,
        },
    )
    .await
    .unwrap()
    else {
        panic!("expected Paid");
    };

    let seeker = Submission::seeker(
        VerificationLevel::self_declared(),
        SeekerInput::from_json(pair["seeker"].clone()).unwrap(),
    );
    store
        .submit(
            declined_room.room_id,
            Side::Seeker,
            &declined_room.token_seeker,
            &declined_room.key,
            &seeker,
        )
        .await
        .unwrap();
    store
        .decline(
            declined_room.room_id,
            Side::Tutor,
            &declined_room.token_tutor,
        )
        .await
        .unwrap();

    let (r_status, p_status, sealed_left): (String, String, i64) = sqlx::query_as(
        "SELECT r.status, p.status,
                (SELECT count(*) FROM sealed_inputs WHERE room_id = r.id)
         FROM match_rooms r JOIN payments p ON p.room_id = r.id
         WHERE r.id = $1",
    )
    .bind(declined_room.room_id.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(r_status, "DECLINED");
    assert_eq!(p_status, "REFUND_DUE");
    assert_eq!(sealed_left, 0);

    let expired_room = store
        .create_with_options(&VerificationLevel::self_declared(), None, true)
        .await
        .unwrap();
    sqlx::query("UPDATE match_rooms SET created_at = created_at - interval '6 days' WHERE id = $1")
        .bind(expired_room.room_id.0)
        .execute(&pool)
        .await
        .unwrap();
    let Confirmed::Paid {
        payment_id: expired_pid,
    } = confirm_payment(
        &pool,
        &gateway,
        DEPOSIT_WON,
        ConfirmInput {
            room_id: expired_room.room_id,
            payment_key: "pk-expire-1".into(),
            amount_won: DEPOSIT_WON,
        },
    )
    .await
    .unwrap()
    else {
        panic!("expected Paid");
    };
    sqlx::query("UPDATE match_rooms SET created_at = created_at - interval '2 days' WHERE id = $1")
        .bind(expired_room.room_id.0)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        store.expire_due(OffsetDateTime::now_utc()).await.unwrap(),
        0
    );

    sqlx::query("UPDATE match_rooms SET paid_at = paid_at - interval '7 days' WHERE id = $1")
        .bind(expired_room.room_id.0)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        store.expire_due(OffsetDateTime::now_utc()).await.unwrap(),
        1
    );

    let expired_p_status: String = sqlx::query_scalar("SELECT status FROM payments WHERE id = $1")
        .bind(expired_pid.0)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(expired_p_status, "REFUND_DUE");

    let policy = RefundPolicy::with_backoff(Duration::ZERO);
    let report = sweep_due(&pool, &gateway, &policy, OffsetDateTime::now_utc())
        .await
        .unwrap();
    assert_eq!(report.refunded, 2);
    assert_eq!(report.failed, 0);

    for (room_id, pid, pk) in [
        (declined_room.room_id, declined_pid, "pk-decline-1"),
        (expired_room.room_id, expired_pid, "pk-expire-1"),
    ] {
        let (status, refunded_at_set): (String, bool) =
            sqlx::query_as("SELECT status, refunded_at IS NOT NULL FROM payments WHERE id = $1")
                .bind(pid.0)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "REFUNDED");
        assert!(refunded_at_set);
        assert_eq!(ok_cancel_count(&pool, pk).await, 1);

        let refunded_events: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM room_events WHERE room_id = $1 AND event = 'REFUNDED'",
        )
        .bind(room_id.0)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(refunded_events, 1);
    }
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn fault_injected_retry_backoff_and_five_attempt_failure_plus_manual_retry(pool: PgPool) {
    capture_logs();
    let store = make_store(pool.clone());
    let gateway = FakeGateway::new(pool.clone(), SECRET);

    let room1 = store
        .create_with_options(&VerificationLevel::self_declared(), None, true)
        .await
        .unwrap();
    let Confirmed::Paid { payment_id: pid1 } = confirm_payment(
        &pool,
        &gateway,
        DEPOSIT_WON,
        ConfirmInput {
            room_id: room1.room_id,
            payment_key: "pk-retry-3".into(),
            amount_won: DEPOSIT_WON,
        },
    )
    .await
    .unwrap() else {
        panic!("expected Paid");
    };
    store
        .decline(room1.room_id, Side::Seeker, &room1.token_seeker)
        .await
        .unwrap();

    FakeGateway::set_cancel_fault(&pool, true, Some(2), "TRANSIENT_503")
        .await
        .unwrap();
    let policy = RefundPolicy::with_backoff(Duration::from_millis(1));
    let report = sweep_due(&pool, &gateway, &policy, OffsetDateTime::now_utc())
        .await
        .unwrap();
    assert_eq!(report.refunded, 1);
    assert_eq!(report.failed, 0);

    let (status1, attempts1): (String, i32) =
        sqlx::query_as("SELECT status, attempts FROM payments WHERE id = $1")
            .bind(pid1.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status1, "REFUNDED");
    assert_eq!(attempts1, 3);

    let call_keys: Vec<(String, String)> = sqlx::query_as(
        "SELECT outcome, idempotency_key FROM fake_gateway_calls
         WHERE operation = 'cancel' AND payment_key = 'pk-retry-3'
         ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let expected_key = refund_idempotency_key(pid1);
    assert_eq!(
        call_keys,
        vec![
            ("failed".to_owned(), expected_key.clone()),
            ("failed".to_owned(), expected_key.clone()),
            ("ok".to_owned(), expected_key),
        ]
    );

    let room2 = store
        .create_with_options(&VerificationLevel::self_declared(), None, true)
        .await
        .unwrap();
    let Confirmed::Paid { payment_id: pid2 } = confirm_payment(
        &pool,
        &gateway,
        DEPOSIT_WON,
        ConfirmInput {
            room_id: room2.room_id,
            payment_key: "pk-fail-5".into(),
            amount_won: DEPOSIT_WON,
        },
    )
    .await
    .unwrap() else {
        panic!("expected Paid");
    };
    store
        .decline(room2.room_id, Side::Seeker, &room2.token_seeker)
        .await
        .unwrap();

    FakeGateway::set_cancel_fault(&pool, true, None, "PG_DOWN")
        .await
        .unwrap();
    let report2 = sweep_due(&pool, &gateway, &policy, OffsetDateTime::now_utc())
        .await
        .unwrap();
    assert_eq!(report2.refunded, 0);
    assert_eq!(report2.failed, 1);

    let failed_list = list_payments(&pool, true).await.unwrap();
    assert_eq!(failed_list.len(), 1);
    assert_eq!(failed_list[0].id, pid2);
    assert_eq!(failed_list[0].status, PaymentStatus::RefundFailed);
    assert_eq!(failed_list[0].attempts, 5);
    assert_eq!(failed_list[0].last_error_code.as_deref(), Some("PG_DOWN"));
    assert!(
        logs().contains(&format!("refund failed payment={} code=PG_DOWN", pid2.0)),
        "expected refund failed log line, got: {}",
        logs()
    );

    FakeGateway::set_cancel_fault(&pool, false, None, DEFAULT_FAULT_CODE)
        .await
        .unwrap();
    let retried = retry_refund(&pool, &gateway, pid2, OffsetDateTime::now_utc())
        .await
        .unwrap();
    assert_eq!(retried, RetryOutcome::Refunded { attempts: 6 });
    assert!(list_payments(&pool, true).await.unwrap().is_empty());

    let retried_again = retry_refund(&pool, &gateway, pid2, OffsetDateTime::now_utc())
        .await
        .unwrap();
    assert_eq!(retried_again, RetryOutcome::AlreadyRefunded);
    assert_eq!(ok_cancel_count(&pool, "pk-fail-5").await, 1);

    for _ in 0..3 {
        gateway
            .cancel(CancelRequest {
                room_id: room2.room_id,
                payment_key: "pk-fail-5".into(),
                amount_won: DEPOSIT_WON,
                idempotency_key: refund_idempotency_key(pid2),
            })
            .await
            .unwrap();
    }
    assert_eq!(ok_cancel_count(&pool, "pk-fail-5").await, 1);
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn payments_has_zero_pii_columns_and_retention_sweep_clears_connected_results(pool: PgPool) {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = 'payments'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for forbidden in [
        "name",
        "payer_name",
        "card",
        "card_number",
        "phone",
        "email",
        "account",
    ] {
        assert!(
            !columns.iter().any(|col| col.contains(forbidden)),
            "payments table must not hold PII column matching {forbidden}: {columns:?}"
        );
    }

    let store = make_store(pool.clone());
    let pair = pair_fixture();
    let invite = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    let seeker = Submission::seeker(
        VerificationLevel::self_declared(),
        SeekerInput::from_json(pair["seeker"].clone()).unwrap(),
    );
    let tutor = Submission::tutor(
        VerificationLevel::self_declared(),
        TutorInput::from_json(pair["tutor"].clone()).unwrap(),
    );
    store
        .submit(
            invite.room_id,
            Side::Seeker,
            &invite.token_seeker,
            &invite.key,
            &seeker,
        )
        .await
        .unwrap();
    store
        .submit(
            invite.room_id,
            Side::Tutor,
            &invite.token_tutor,
            &invite.key,
            &tutor,
        )
        .await
        .unwrap();
    store
        .propose(
            invite.room_id,
            Side::Seeker,
            &invite.token_seeker,
            ProposalTerms {
                slot_index: 18,
                duration_minutes: 60,
                modality: Modality::Online,
                fee_band: FeeBand {
                    min_won: Won::new(60_000).unwrap(),
                    max_won: Won::new(80_000).unwrap(),
                },
            },
        )
        .await
        .unwrap();
    store
        .accept(invite.room_id, Side::Tutor, &invite.token_tutor)
        .await
        .unwrap();
    store
        .consent(invite.room_id, Side::Seeker, &invite.token_seeker)
        .await
        .unwrap();
    store
        .consent(invite.room_id, Side::Tutor, &invite.token_tutor)
        .await
        .unwrap();

    sqlx::query(
        "UPDATE match_rooms SET connected_at = connected_at - interval '8 days' WHERE id = $1",
    )
    .bind(invite.room_id.0)
    .execute(&pool)
    .await
    .unwrap();

    let swept = store
        .sweep_retention(OffsetDateTime::now_utc(), time::Duration::days(7))
        .await
        .unwrap();
    assert_eq!(swept, 1);

    let (report_null, advice_count): (bool, i64) = sqlx::query_as(
        "SELECT match_report IS NULL,
                (SELECT count(*) FROM room_parties WHERE room_id = match_rooms.id AND private_advice IS NOT NULL)
         FROM match_rooms WHERE id = $1",
    )
    .bind(invite.room_id.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(report_null);
    assert_eq!(advice_count, 0);
}

use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use time::OffsetDateTime;
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::config::{Config, DEFAULT_TRIAL_DEPOSIT_WON, PaymentSetup};
use crate::http::pay::{self, PayState};
use crate::payments;
use crate::payments::confirm::{ConfirmInput, confirm_payment};
use crate::payments::fake::{
    DEFAULT_FAULT_CODE, FakeGateway, WEBHOOK_SIGNATURE_HEADER, sign_webhook,
};
use crate::payments::gateway::{PaymentGateway, PaymentId};
use crate::payments::refund::{RefundPolicy, RetryOutcome, list_payments, retry_refund, sweep_due};
use crate::rooms::{EngineCompute, RoomId, RoomStore, VerificationLevel};

const WEBHOOK_BENCH_P95_LIMIT: Duration = Duration::from_millis(20);

#[derive(Debug, Args)]
pub struct RefundsArgs {
    /// List only REFUND_FAILED payments when no subcommand is passed.
    #[arg(long)]
    failed: bool,
    #[command(subcommand)]
    command: Option<RefundsCommand>,
}

#[derive(Debug, Subcommand)]
enum RefundsCommand {
    /// List recorded payments, optionally filtered to REFUND_FAILED.
    List {
        /// List only REFUND_FAILED payments.
        #[arg(long)]
        failed: bool,
    },
    /// Retry one failed or due refund using its original idempotency key.
    Retry { payment_id: Uuid },
    /// Process all REFUND_DUE payments with configured retry backoff.
    Sweep,
    /// Toggle the fake payment gateway's cancel fault switch in the database.
    Fault {
        #[command(subcommand)]
        action: FaultAction,
    },
}

#[derive(Debug, Subcommand)]
enum FaultAction {
    /// Make fake cancel calls fail. Without --count, stays enabled until `fault off`.
    On {
        #[arg(long, default_value = DEFAULT_FAULT_CODE)]
        code: String,
        #[arg(long)]
        count: Option<i32>,
    },
    /// Disable the fake cancel fault switch.
    Off,
    /// Show the current fake cancel fault state.
    Status,
}

pub async fn run(config: &Config, args: RefundsArgs) -> Result<(), Box<dyn std::error::Error>> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .try_init();
    let pool = PgPoolOptions::new().connect(&config.database_url).await?;
    match args.command {
        None => print_payments(&pool, args.failed).await?,
        Some(RefundsCommand::List { failed }) => {
            print_payments(&pool, failed || args.failed).await?;
        }
        Some(RefundsCommand::Retry { payment_id }) => {
            let gateway = payments::build_gateway(&config.payment, &pool);
            let outcome = retry_refund(
                &pool,
                gateway.as_ref(),
                PaymentId(payment_id),
                OffsetDateTime::now_utc(),
            )
            .await?;
            match outcome {
                RetryOutcome::Refunded { attempts } => {
                    println!("refunded {payment_id} attempts={attempts}");
                }
                RetryOutcome::AlreadyRefunded => {
                    println!("already_refunded {payment_id}");
                }
                RetryOutcome::StillFailed { attempts, code } => {
                    return Err(format!(
                        "refund failed payment={payment_id} attempts={attempts} code={code}"
                    )
                    .into());
                }
            }
        }
        Some(RefundsCommand::Sweep) => {
            let gateway = payments::build_gateway(&config.payment, &pool);
            let policy = RefundPolicy::with_backoff(config.refund_backoff());
            let report =
                sweep_due(&pool, gateway.as_ref(), &policy, OffsetDateTime::now_utc()).await?;
            println!("refunded={} failed={}", report.refunded, report.failed);
        }
        Some(RefundsCommand::Fault { action }) => match action {
            FaultAction::On { code, count } => {
                if let Some(n) = count
                    && n <= 0
                {
                    return Err("--count must be positive".into());
                }
                FakeGateway::set_cancel_fault(&pool, true, count, &code).await?;
                match count {
                    Some(n) => println!("fake cancel fault on count={n} code={code}"),
                    None => println!("fake cancel fault on code={code}"),
                }
            }
            FaultAction::Off => {
                FakeGateway::set_cancel_fault(&pool, false, None, DEFAULT_FAULT_CODE).await?;
                println!("fake cancel fault off");
            }
            FaultAction::Status => match FakeGateway::cancel_fault_status(&pool).await? {
                Some(status) if status.enabled => {
                    let rem = status
                        .remaining
                        .map_or_else(|| "until-off".to_owned(), |n| n.to_string());
                    println!(
                        "fake cancel fault on remaining={rem} code={}",
                        status.error_code
                    );
                }
                _ => println!("fake cancel fault off"),
            },
        },
    }
    Ok(())
}

async fn print_payments(
    pool: &sqlx::PgPool,
    failed_only: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let rows = list_payments(pool, failed_only).await?;
    if rows.is_empty() {
        if failed_only {
            println!("no failed refunds");
        } else {
            println!("no payments");
        }
        return Ok(());
    }
    for row in rows {
        let code = row.last_error_code.as_deref().unwrap_or("-");
        println!(
            "{} room={} status={} attempts={} code={} amount={}",
            row.id.0, row.room_id.0, row.status, row.attempts, code, row.amount_won
        );
    }
    Ok(())
}

pub async fn bench_pay(config: &Config, webhooks: usize) -> Result<(), Box<dyn std::error::Error>> {
    let PaymentSetup::Fake { webhook_secret } = &config.payment;
    let deposit_won = if config.trial_deposit_won > 0 {
        config.trial_deposit_won
    } else {
        DEFAULT_TRIAL_DEPOSIT_WON
    };
    let webhooks = webhooks.max(1);
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&config.database_url)
        .await?;
    let gateway: Arc<dyn PaymentGateway> =
        Arc::new(FakeGateway::new(pool.clone(), webhook_secret.clone()));

    let store = RoomStore::new(pool.clone(), Arc::new(EngineCompute::new()));
    let invite = store
        .create_with_options(&VerificationLevel::self_declared(), None, true)
        .await?;
    let payment_key = format!("bench-pk-{}", Uuid::new_v4());
    confirm_payment(
        &pool,
        gateway.as_ref(),
        deposit_won,
        ConfirmInput {
            room_id: invite.room_id,
            payment_key: payment_key.clone(),
            amount_won: deposit_won,
        },
    )
    .await?;

    let app = pay::routes(PayState {
        pool: pool.clone(),
        gateway,
        trial_deposit_won: deposit_won,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
    let url = format!("http://{addr}/api/pay/webhook");
    let run_tag = Uuid::new_v4();
    let mut event_ids = Vec::with_capacity(webhooks);
    let mut timings = Vec::with_capacity(webhooks);

    let bench_result: Result<(), Box<dyn std::error::Error>> = async {
        for i in 0..webhooks {
            let event_id = format!("bench-{run_tag}-{i}");
            let body = serde_json::to_vec(&json!({
                "event_id": event_id,
                "payment_key": payment_key,
            }))?;
            let sig = sign_webhook(webhook_secret, &body);
            event_ids.push(event_id);

            let req = Request::builder()
                .method(Method::POST)
                .uri(&url)
                .header("content-type", "application/json")
                .header(WEBHOOK_SIGNATURE_HEADER, sig)
                .body(Full::new(Bytes::from(body)))?;
            let started = Instant::now();
            let resp = client.request(req).await?;
            let status = resp.status();
            let raw = resp.into_body().collect().await?.to_bytes();
            timings.push(started.elapsed());
            if status != StatusCode::OK {
                return Err(format!("webhook bench returned HTTP {status}").into());
            }
            let payload: Value = serde_json::from_slice(&raw)?;
            if payload.get("status").and_then(Value::as_str) != Some("ok") {
                return Err(format!("unexpected webhook response: {payload}").into());
            }
        }
        Ok(())
    }
    .await;

    server.abort();
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM payment_webhooks WHERE event_id = ANY($1)")
            .bind(&event_ids)
            .fetch_one(&pool)
            .await?;
    cleanup_bench(&pool, invite.room_id, &payment_key, &event_ids).await?;
    bench_result?;
    if recorded != webhooks as i64 {
        return Err(format!("expected {webhooks} recorded webhooks, found {recorded}").into());
    }

    timings.sort_unstable();
    let quantile = |q: usize| timings[(webhooks * q).div_ceil(100).saturating_sub(1)];
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let p50 = quantile(50);
    let p95 = quantile(95);
    let p99 = quantile(99);
    let max = timings[webhooks - 1];
    let pass = p95 <= WEBHOOK_BENCH_P95_LIMIT;
    let verdict = if pass { "pass" } else { "FAIL" };

    println!(
        "bench pay: webhooks={webhooks} p50={:.2}ms p95={:.2}ms p99={:.2}ms max={:.2}ms rule=p95<=20ms verdict={verdict}",
        ms(p50),
        ms(p95),
        ms(p99),
        ms(max),
    );
    if !pass {
        return Err(format!(
            "p95 {:.2}ms exceeds {}ms",
            ms(p95),
            WEBHOOK_BENCH_P95_LIMIT.as_millis()
        )
        .into());
    }
    Ok(())
}

async fn cleanup_bench(
    pool: &sqlx::PgPool,
    room_id: RoomId,
    payment_key: &str,
    event_ids: &[String],
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM payment_webhooks WHERE event_id = ANY($1)")
        .bind(event_ids)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM fake_gateway_calls WHERE payment_key = $1")
        .bind(payment_key)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM match_rooms WHERE id = $1")
        .bind(room_id.0)
        .execute(pool)
        .await?;
    Ok(())
}

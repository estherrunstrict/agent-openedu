#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use app::cli;
use app::config::Config;
use app::http::HttpHardening;
use app::http::limit::RateLimiter;
use app::http::pay::PayState;
use app::payments;
use app::payments::gateway::PaymentGateway;
use app::payments::refund::{RefundPolicy, sweep_due};
use app::rooms::{EngineCompute, RoomStore};
use clap::{Parser, Subcommand};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use time::OffsetDateTime;

#[derive(Parser)]
#[command(name = "tutor-agent", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start the web server.
    Serve {
        #[arg(long, env = "BIND_HOST", default_value_t = IpAddr::V4(Ipv4Addr::LOCALHOST))]
        host: IpAddr,
        #[arg(long, env = "PORT", default_value_t = 3000)]
        port: u16,
    },
    /// Apply pending database migrations.
    Migrate,
    /// Evaluate a seeker-tutor pair fixture or project a public tutor card.
    Engine(cli::engine::EngineArgs),
    /// Drive, benchmark, or generate dev keys for the verification enclave.
    Enclave(cli::enclave::EnclaveArgs),
    /// Manage and search the anonymous banded tutor directory.
    Directory {
        #[command(subcommand)]
        command: cli::directory::DirectoryCommand,
    },
    /// Manage blind match rooms in Postgres.
    Room(cli::room::RoomArgs),
    /// Inspect trial-deposit payments, run refund sweeps, and retry failed refunds.
    Refunds(cli::refunds::RefundsArgs),
    /// Print funnel conversion and refund completion stats from room_events and payments.
    Stats(cli::stats::StatsArgs),
    /// Bulk-seed synthetic rooms and funnel events for local testing and benchmarks.
    Seed(cli::seed::SeedArgs),
    /// Run performance benchmarks.
    Bench {
        #[command(subcommand)]
        target: cli::bench::BenchTarget,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Engine(args) => cli::engine::run(&args),
        Command::Enclave(args) => report_result(cli::enclave::run(args).await),
        Command::Bench {
            target: cli::bench::BenchTarget::Engine { .. },
        } => {
            if let Command::Bench { target } = cli.command {
                cli::bench::run(&target)
            } else {
                unreachable!()
            }
        }
        other => {
            let config = match Config::from_env() {
                Ok(config) => config,
                Err(err) => {
                    eprintln!("tutor-agent: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let result = match other {
                Command::Serve { host, port } => serve(&config, host, port).await,
                Command::Migrate => migrate(&config).await,
                Command::Directory { command } => run_directory(&config, command).await,
                Command::Room(args) => cli::room::run(&config, args).await,
                Command::Refunds(args) => cli::refunds::run(&config, args).await,
                Command::Stats(args) => cli::stats::run(&config, args).await,
                Command::Seed(args) => cli::seed::run(&config, args).await,
                Command::Bench {
                    target: cli::bench::BenchTarget::Room { rooms },
                } => cli::room::bench(&config, rooms).await,
                Command::Bench {
                    target: cli::bench::BenchTarget::Pay { webhooks },
                } => cli::refunds::bench_pay(&config, webhooks).await,
                Command::Engine(_)
                | Command::Enclave(_)
                | Command::Bench {
                    target: cli::bench::BenchTarget::Engine { .. },
                } => unreachable!(),
            };
            report_result(result)
        }
    }
}

fn report_result(result: Result<(), Box<dyn std::error::Error>>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("tutor-agent: {err}");
            ExitCode::FAILURE
        }
    }
}

fn pool(config: &Config) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .acquire_timeout(Duration::from_secs(2))
        .connect_lazy(&config.database_url)
}

async fn serve(config: &Config, host: IpAddr, port: u16) -> Result<(), Box<dyn std::error::Error>> {
    if config.toss.is_some() {
        return Err("PAYMENT_GATEWAY=toss requires live Toss gateway support (A10)".into());
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .try_init();
    let pool = pool(config)?;
    let gateway = payments::build_gateway(&config.payment, &pool);
    let store = RoomStore::new(pool.clone(), Arc::new(EngineCompute::new()));
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let sweep_handle = tokio::spawn(sweep(
        store,
        gateway.clone(),
        config.result_retention(),
        config.sweep_interval(),
        RefundPolicy::with_backoff(config.refund_backoff()),
        shutdown_rx,
    ));
    let pool_for_close = pool.clone();
    let public_origin = if config.public_origin_explicit {
        config.public_origin.clone()
    } else {
        format!("http://{host}:{port}")
    };
    let enclave: Option<Arc<dyn app::enclave::EnclaveClient>> = match config.enclave.as_ref() {
        Some(enclave_cfg) => {
            let client = app::enclave::HttpEnclave::connect(enclave_cfg, config.env).await?;
            Some(Arc::new(client))
        }
        None => None,
    };
    let agent_config = app::agent::AgentConfig {
        public_origin: public_origin.clone(),
        enclave_origin: config.enclave_origin.clone(),
        allow_loopback_push_for_tests: config.allow_loopback_push_for_tests,
    };
    let hardening = HttpHardening {
        trusted_proxies: config.trusted_proxies.clone(),
        rate_limiter: Arc::new(RateLimiter::new(config.enclave_daily_cap)),
        public_origin: Some(public_origin),
    };

    let app = app::http::router_with_hardening(
        pool.clone(),
        agent_config,
        enclave,
        Some(PayState {
            pool,
            gateway,
            trial_deposit_won: config.trial_deposit_won,
        }),
        hardening,
    );
    let addr = SocketAddr::from((host, port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "listening");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    })
    .await?;
    if let Err(err) = sweep_handle.await {
        tracing::error!(error = %err, "sweep task join failed");
    }
    pool_for_close.close().await;
    Ok(())
}

async fn sweep(
    store: RoomStore,
    gateway: Arc<dyn PaymentGateway>,
    retention: time::Duration,
    interval: Duration,
    refund_policy: RefundPolicy,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            res = shutdown.changed() => {
                if res.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            _ = tick.tick() => {}
        }
        let now = OffsetDateTime::now_utc();
        match store.expire_due(now).await {
            Ok(0) => {}
            Ok(expired) => tracing::info!(expired, "expired overdue rooms"),
            Err(err) => tracing::error!(error = %err, "expiring overdue rooms failed"),
        }
        match sweep_due(store.pool(), gateway.as_ref(), &refund_policy, now).await {
            Ok(report) if report.refunded == 0 && report.failed == 0 => {}
            Ok(report) => tracing::info!(
                refunded = report.refunded,
                failed = report.failed,
                "processed due refunds"
            ),
            Err(err) => tracing::error!(error = %err, "processing due refunds failed"),
        }
        match store.sweep_retention(now, retention).await {
            Ok(0) => {}
            Ok(swept) => tracing::info!(swept, "swept expired room results"),
            Err(err) => tracing::error!(error = %err, "sweeping room results failed"),
        }
        if *shutdown.borrow() {
            break;
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                let _ = sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

async fn migrate(config: &Config) -> Result<(), Box<dyn std::error::Error>> {
    let pool = PgPoolOptions::new().connect(&config.database_url).await?;
    let applied = app::migrate(&pool).await?;
    eprintln!("tutor-agent: {applied} migrations applied");
    Ok(())
}

async fn run_directory(
    config: &Config,
    command: cli::directory::DirectoryCommand,
) -> Result<(), Box<dyn std::error::Error>> {
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_secs(5))
        .connect(&config.database_url)
        .await?;
    let result = cli::directory::run(pool.clone(), command).await;
    pool.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_refunds_stats_seed_and_bench_pay_subcommands() {
        assert!(Cli::try_parse_from(["tutor-agent", "refunds", "list", "--failed"]).is_ok());
        assert!(Cli::try_parse_from(["tutor-agent", "refunds", "sweep"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "tutor-agent",
                "refunds",
                "retry",
                "00000000-0000-0000-0000-000000000001",
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["tutor-agent", "bench", "pay", "--webhooks", "500"]).is_ok());
        assert!(Cli::try_parse_from(["tutor-agent", "stats"]).is_ok());
        assert!(Cli::try_parse_from(["tutor-agent", "stats", "--since", "2026-12-18"]).is_ok());
        assert!(Cli::try_parse_from(["tutor-agent", "seed", "100"]).is_ok());
    }
}

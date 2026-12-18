#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use app::cli;
use app::config::Config;
use clap::{Parser, Subcommand};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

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
            target: cli::bench::BenchTarget::Room { rooms },
        } => {
            let config = match Config::from_env() {
                Ok(config) => config,
                Err(err) => {
                    eprintln!("tutor-agent: {err}");
                    return ExitCode::FAILURE;
                }
            };
            report_result(cli::room::bench(&config, rooms).await)
        }
        Command::Bench { target } => cli::bench::run(&target),
        Command::Directory { command } => {
            let config = match Config::from_env() {
                Ok(config) => config,
                Err(err) => {
                    eprintln!("tutor-agent: {err}");
                    return ExitCode::FAILURE;
                }
            };
            report_result(run_directory(&config, command).await)
        }
        Command::Room(args) => {
            let config = match Config::from_env() {
                Ok(config) => config,
                Err(err) => {
                    eprintln!("tutor-agent: {err}");
                    return ExitCode::FAILURE;
                }
            };
            report_result(cli::room::run(&config, args).await)
        }
        Command::Serve { host, port } => {
            let config = match Config::from_env() {
                Ok(config) => config,
                Err(err) => {
                    eprintln!("tutor-agent: {err}");
                    return ExitCode::FAILURE;
                }
            };
            report_result(serve(&config, host, port).await)
        }
        Command::Migrate => {
            let config = match Config::from_env() {
                Ok(config) => config,
                Err(err) => {
                    eprintln!("tutor-agent: {err}");
                    return ExitCode::FAILURE;
                }
            };
            report_result(migrate(&config).await)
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
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .try_init();
    let pool = pool(config)?;
    let pool_for_close = pool.clone();

    let public_origin = match std::env::var("PUBLIC_ORIGIN") {
        Ok(val) if !val.trim().is_empty() => config.public_origin.clone(),
        _ => format!("http://{host}:{port}"),
    };
    let enclave: Option<std::sync::Arc<dyn app::enclave::EnclaveClient>> =
        match config.enclave.as_ref() {
            Some(enclave_cfg) => {
                let client = app::enclave::HttpEnclave::connect(enclave_cfg, config.env).await?;
                Some(std::sync::Arc::new(client))
            }
            None => None,
        };
    let agent_config = app::agent::AgentConfig {
        public_origin,
        enclave_origin: config.enclave_origin.clone(),
        allow_loopback_push_for_tests: config.allow_loopback_push_for_tests,
    };

    let app = app::http::router_with_config(pool, agent_config, enclave);
    let addr = SocketAddr::from((host, port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    pool_for_close.close().await;
    Ok(())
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

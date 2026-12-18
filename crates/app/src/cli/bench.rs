use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::Subcommand;

use super::engine::{evaluate_pair, load_pair};

const DEFAULT_FIXTURE: &str = "fixtures/engine/pair-fit.json";
const ENGINE_P95_LIMIT: Duration = Duration::from_micros(500);

#[derive(Debug, Subcommand)]
pub enum BenchTarget {
    /// Measure `evaluate_match` latency across repeated iterations.
    Engine {
        /// Pair fixture path. Defaults to fixtures/engine/pair-fit.json.
        #[arg(conflicts_with = "fixture_flag")]
        fixture: Option<PathBuf>,
        /// Same as positional fixture path.
        #[arg(long = "fixture", id = "fixture_flag")]
        fixture_flag: Option<PathBuf>,
        /// Number of iterations to time.
        #[arg(long, default_value_t = 10_000)]
        iterations: usize,
    },
    /// Measure second-submit room latency on Postgres. Needs DATABASE_URL.
    Room {
        /// Number of rooms to evaluate.
        #[arg(long, default_value_t = 500)]
        rooms: usize,
    },
    /// Measure signed payment webhook latency on Postgres. Needs DATABASE_URL.
    Pay {
        /// Number of signed webhook deliveries to time.
        #[arg(long, default_value_t = 500)]
        webhooks: usize,
    },
}

pub fn run(target: &BenchTarget) -> ExitCode {
    match target {
        BenchTarget::Engine {
            fixture,
            fixture_flag,
            iterations,
        } => {
            let path = fixture
                .as_ref()
                .or(fixture_flag.as_ref())
                .map_or_else(|| PathBuf::from(DEFAULT_FIXTURE), PathBuf::clone);
            bench_engine(&path, *iterations)
        }
        BenchTarget::Room { .. } | BenchTarget::Pay { .. } => {
            eprintln!("tutor-agent bench: database benchmark runs asynchronously from main");
            ExitCode::FAILURE
        }
    }
}

fn bench_engine(fixture: &Path, iterations: usize) -> ExitCode {
    let pair = match load_pair(fixture) {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("tutor-agent bench engine: {err}");
            return ExitCode::FAILURE;
        }
    };
    let once = || black_box(evaluate_pair(black_box(&pair)));
    if let Err(err) = once() {
        eprintln!("tutor-agent bench engine: {err}");
        return ExitCode::FAILURE;
    }

    let iterations = iterations.max(1);
    let mut times: Vec<Duration> = (0..iterations)
        .map(|_| {
            let start = Instant::now();
            let _ = once();
            start.elapsed()
        })
        .collect();
    times.sort_unstable();

    let quantile = |q: usize| times[(iterations * q).div_ceil(100).saturating_sub(1)];
    let p50 = quantile(50);
    let p95 = quantile(95);
    let p99 = quantile(99);
    let max = times[iterations - 1];
    let pass = p95 <= ENGINE_P95_LIMIT;
    let verdict = if pass { "pass" } else { "FAIL" };

    println!(
        "bench engine: iterations={iterations} p50={p50:?} p95={p95:?} p99={p99:?} max={max:?} rule=p95<=500us verdict={verdict}"
    );
    if pass {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Instant;

use app::config::Config;
use app::directory::DirectoryStore;
use app::enclave::EnclaveClient;
use app::http::{AppState, build_router};
use app::rooms::RoomStore;
use clap::{Parser, Subcommand};
use engine::{
    AgeBand, AnxietyBand, DistrictBand, GoalTrack, LearnerArchetype, LearnerProfile, Modality,
    PublicTutorCard, SeekerConstraints, SlotMask, TutorArchetype, TutorCategory, TutorConstraints,
    VerificationLevel, Won, WtcBand, evaluate_match,
};
use serde::Deserialize;
use sqlx::postgres::PgPoolOptions;
use tokio::net::TcpListener;
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "tutor-agent", about = "agent.openedu4u.com server and CLI")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Serve {
        #[arg(long, env = "PORT", default_value_t = 3000)]
        port: u16,
    },
    Migrate,
    Seed {
        #[arg(long, default_value = "fixtures/directory/tutors-seed.json")]
        file: PathBuf,
    },
    Stats,
    ExpireRooms,
    BenchEngine {
        #[arg(long, default_value_t = 10_000)]
        iterations: usize,
    },
    EnclaveSmoke,
}

#[derive(Deserialize)]
struct SeedTutor {
    tutor_id: Uuid,
    display_label: String,
    api_key_seed: String,
    card: PublicTutorCard,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    if let Commands::BenchEngine { iterations } = cli.command {
        let seeker = SeekerConstraints {
            max_budget_won: Won(85_000),
            learner: LearnerProfile {
                anxiety_band: AnxietyBand::Moderate,
                wtc_band: WtcBand::Moderate,
                dimension_scores: [3, 3, 4, 2, 3],
                archetype: LearnerArchetype::SteadyBuilder,
            },
            age_band: AgeBand::AdultExec,
            goal_track: GoalTrack::BusinessConversation,
            slot_mask: SlotMask([0b1111, 0, 0]),
            modality: Modality::Online,
            district_band: DistrictBand::AnyOnline,
            checks: Default::default(),
        };
        let tutor = TutorConstraints {
            min_floor_won: Won(55_000),
            archetype: TutorArchetype::TypeCMentoring,
            supported_tracks: vec![GoalTrack::BusinessConversation],
            supported_ages: vec![AgeBand::AdultExec],
            slot_mask: SlotMask([0b1100, 0, 0]),
            modality: Modality::Online,
            district_band: DistrictBand::AnyOnline,
            open_edu_affiliated: false,
            verification_level: VerificationLevel::SelfDeclared,
            tutor_category: TutorCategory::OverseasForeign,
            checks: Default::default(),
        };
        let start = Instant::now();
        for _ in 0..iterations {
            let _ = evaluate_match(&seeker, &tutor).expect("bench eval");
        }
        let elapsed = start.elapsed();
        println!(
            "engine bench: {iterations} iterations in {:.2} ms ({:.4} ms/eval)",
            elapsed.as_secs_f64() * 1000.0,
            (elapsed.as_secs_f64() * 1000.0) / (iterations as f64)
        );
        return;
    }

    let cfg = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("configuration error: {e}");
            std::process::exit(1);
        }
    };

    if let Commands::EnclaveSmoke = cli.command {
        let client =
            EnclaveClient::new(cfg.enclave_url.clone(), cfg.enclave_attestation == "local");
        let ok = client.health().await.expect("enclave health");
        assert!(ok, "enclave unhealthy");
        let _doc = client.attest("smoke-nonce").await.expect("attestation");
        let s_tok = client
            .mint_fake_party_token(
                "smoke-room",
                "seeker",
                &VerificationLevel::SelfDeclared,
                "seeker-verified",
                enclave::AuthMethod::Kakao,
            )
            .await
            .expect("seeker token");
        let t_tok = client
            .mint_fake_party_token(
                "smoke-room",
                "tutor",
                &VerificationLevel::SelfDeclared,
                "overseas-native",
                enclave::AuthMethod::GlobalEkyc,
            )
            .await
            .expect("tutor token");
        let report = engine::MatchReport {
            fit_tier: engine::FitTier::StrongFit,
            fee_compatibility: engine::FeeCompatibility::StrongOverlap,
            suggested_fee_band: None,
            overlapping_slot_count: 2,
            curriculum_fit_band: engine::match_eval::CurriculumFitBand::High,
            open_edu_affiliated: false,
            verification_summary: engine::VerificationSummary::SelfDeclared,
        };
        let combined = client
            .combine("smoke-room", &s_tok, &t_tok, &report)
            .await
            .expect("combine");
        println!("enclave smoke ok: outcome={}", combined.outcome);
        return;
    }

    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(&cfg.database_url)
        .await
        .expect("connect postgres");

    match cli.command {
        Commands::Migrate => {
            sqlx::migrate!("../../migrations")
                .run(&pool)
                .await
                .expect("run migrations");
            println!("migrations complete");
        }
        Commands::Seed { file } => {
            let raw = std::fs::read_to_string(&file).expect("read seed json");
            let entries: Vec<SeedTutor> = serde_json::from_str(&raw).expect("parse seed json");
            let dir = DirectoryStore::new(pool);
            for item in &entries {
                dir.upsert_tutor_card(
                    item.tutor_id,
                    &item.display_label,
                    &item.api_key_seed,
                    &item.card,
                )
                .await
                .expect("upsert seed tutor");
            }
            println!("seeded {} tutors", entries.len());
        }
        Commands::Stats => {
            let tutors: i64 =
                sqlx::query_scalar("SELECT count(*) FROM tutor_cards WHERE active = true")
                    .fetch_one(&pool)
                    .await
                    .expect("count tutors");
            let rooms: i64 = sqlx::query_scalar("SELECT count(*) FROM match_rooms")
                .fetch_one(&pool)
                .await
                .expect("count rooms");
            let connected: i64 =
                sqlx::query_scalar("SELECT count(*) FROM match_rooms WHERE status = 'connected'")
                    .fetch_one(&pool)
                    .await
                    .expect("count connected");
            let sealed: i64 = sqlx::query_scalar("SELECT count(*) FROM sealed_inputs")
                .fetch_one(&pool)
                .await
                .expect("count sealed");
            println!(
                "active_tutors={tutors} total_rooms={rooms} connected_rooms={connected} active_sealed_inputs={sealed}"
            );
        }
        Commands::ExpireRooms => {
            let rooms = RoomStore::new(pool, cfg.trial_deposit_won > 0);
            let expired = rooms
                .expire_stale_rooms()
                .await
                .expect("expire stale rooms");
            println!("expired {expired} rooms");
        }
        Commands::Serve { port } => {
            let state = AppState {
                directory: DirectoryStore::new(pool.clone()),
                rooms: RoomStore::new(pool.clone(), cfg.trial_deposit_won > 0),
                pool,
                config: cfg,
            };
            let app = build_router(state);
            let addr = SocketAddr::from(([0, 0, 0, 0], port));
            let listener = TcpListener::bind(addr).await.expect("bind app listener");
            tracing::info!("tutor-agent listening on {addr}");
            axum::serve(listener, app).await.expect("serve app");
        }
        Commands::BenchEngine { .. } | Commands::EnclaveSmoke => unreachable!(),
    }
}

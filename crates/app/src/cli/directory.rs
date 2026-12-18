use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use std::time::Instant;

use clap::{Args, Subcommand};
use engine::{
    AgeBand, AvailabilityDensity, DiscoveryQuery, DistrictBand, GoalTrack, LearnerArchetype,
    Modality, VerificationBadge, Won,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::directory::{
    CardMode, DEFAULT_SEARCH_LIMIT, DirectoryError, DirectoryStore, PrincipalRole,
    generate_api_key, generate_synthetic_tutors, parse_seed_entries, scan_value_for_forbidden_pii,
    validate_agent_card_url, validate_raw_card_json,
};

const ALLOWED_ENVELOPE_KEYS: [&str; 5] = [
    "tutor_id",
    "card_mode",
    "agent_card_url",
    "verification_badge",
    "card",
];

#[derive(Debug, Subcommand)]
pub enum DirectoryCommand {
    /// Register or update a tutor principal and banded PublicTutorCard.
    Register(RegisterArgs),
    /// Pause an active tutor card so it no longer appears in search results.
    Pause(PauseArgs),
    /// Search active tutor cards with deterministic ranking.
    Search(SearchArgs),
    /// Seed tutor cards idempotently from a JSON file and/or synthetic generator.
    Seed(SeedArgs),
    /// Benchmark filtered search_tutors latency against the current database.
    Bench(BenchArgs),
}

#[derive(Debug, Args)]
pub struct RegisterArgs {
    /// Path to a JSON card file, or '-' to read from stdin.
    pub file: PathBuf,
    /// Optional tutor UUID (defaults to JSON tutor_id or a fresh UUIDv4).
    #[arg(long)]
    pub tutor_id: Option<Uuid>,
    /// Verification badge (self_declared or verified).
    #[arg(long, value_parser = parse_badge)]
    pub badge: Option<VerificationBadge>,
    /// Card hosting mode (hosted or federated_a2a).
    #[arg(long, value_parser = parse_card_mode)]
    pub card_mode: Option<CardMode>,
    /// Optional external A2A Agent Card URL.
    #[arg(long)]
    pub agent_card_url: Option<String>,
}

#[derive(Debug, Args)]
pub struct PauseArgs {
    /// UUID of the tutor card to pause.
    pub tutor_id: Uuid,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    #[arg(long, value_parser = parse_goal_track)]
    pub track: Option<GoalTrack>,
    #[arg(long, value_parser = parse_learner_archetype)]
    pub archetype: Option<LearnerArchetype>,
    #[arg(long, value_parser = parse_age_band)]
    pub age_band: Option<AgeBand>,
    #[arg(long, value_parser = parse_modality)]
    pub modality: Option<Modality>,
    #[arg(long, value_parser = parse_district)]
    pub district: Option<DistrictBand>,
    #[arg(long, value_parser = parse_won)]
    pub max_fee: Option<Won>,
    #[arg(long, value_parser = parse_density)]
    pub min_density: Option<AvailabilityDensity>,
    #[arg(long)]
    pub verified_only: bool,
    #[arg(long, default_value_t = DEFAULT_SEARCH_LIMIT)]
    pub limit: usize,
    #[arg(long)]
    pub cursor: Option<String>,
    /// Wrap results in `{candidates, next_cursor, total_matched}` instead of a bare JSON array.
    #[arg(long)]
    pub envelope: bool,
}

#[derive(Debug, Args)]
pub struct SeedArgs {
    /// Optional path to a JSON array of seed tutor entries.
    pub file: Option<PathBuf>,
    /// Optional total number of tutor cards to seed (synthesizes remaining cards deterministically).
    #[arg(long)]
    pub count: Option<usize>,
}

#[derive(Debug, Args)]
pub struct BenchArgs {
    #[arg(long, default_value_t = 200)]
    pub iterations: usize,
    #[arg(long, default_value_t = DEFAULT_SEARCH_LIMIT)]
    pub limit: usize,
}

pub async fn run(pool: PgPool, cmd: DirectoryCommand) -> Result<(), Box<dyn std::error::Error>> {
    let store = DirectoryStore::new(pool);
    match cmd {
        DirectoryCommand::Register(args) => run_register(&store, args).await,
        DirectoryCommand::Pause(args) => run_pause(&store, args).await,
        DirectoryCommand::Search(args) => run_search(&store, args).await,
        DirectoryCommand::Seed(args) => run_seed(&store, args).await,
        DirectoryCommand::Bench(args) => run_bench(&store, args).await,
    }
}

async fn run_register(
    store: &DirectoryStore,
    args: RegisterArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    let raw_text = read_input(&args.file)?;
    let raw_val: Value = serde_json::from_str(&raw_text)?;
    scan_value_for_forbidden_pii(&raw_val, "$")?;

    let Some(obj) = raw_val.as_object() else {
        return Err(DirectoryError::InvalidCard {
            reason: "register payload must be a JSON object".to_string(),
        }
        .into());
    };

    let (json_tutor_id, json_badge, json_mode, json_url, card_val) =
        if let Some(inner) = obj.get("card") {
            for key in obj.keys() {
                if !ALLOWED_ENVELOPE_KEYS.contains(&key.as_str()) {
                    return Err(DirectoryError::UnknownCardField { field: key.clone() }.into());
                }
            }
            let json_tutor_id = obj
                .get("tutor_id")
                .map(|v| serde_json::from_value::<Uuid>(v.clone()))
                .transpose()?;
            let json_badge = obj
                .get("verification_badge")
                .map(|v| serde_json::from_value::<VerificationBadge>(v.clone()))
                .transpose()?;
            let json_mode = obj
                .get("card_mode")
                .map(|v| serde_json::from_value::<CardMode>(v.clone()))
                .transpose()?;
            let json_url = obj
                .get("agent_card_url")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value::<String>(v.clone()))
                .transpose()?;
            (json_tutor_id, json_badge, json_mode, json_url, inner)
        } else {
            (None, None, None, None, &raw_val)
        };

    let card = validate_raw_card_json(card_val)?;
    let tutor_id = args.tutor_id.or(json_tutor_id).unwrap_or_else(Uuid::new_v4);
    let badge = args
        .badge
        .or(json_badge)
        .unwrap_or(VerificationBadge::SelfDeclared);
    let card_mode = args.card_mode.or(json_mode).unwrap_or_default();
    let agent_card_url = args.agent_card_url.or(json_url);
    validate_agent_card_url(agent_card_url.as_deref())?;

    let api_key = generate_api_key();
    store
        .register_principal(
            tutor_id,
            PrincipalRole::Tutor,
            &api_key,
            card_mode,
            agent_card_url.as_deref(),
        )
        .await?;
    store.upsert_tutor_card(tutor_id, &card, badge).await?;

    let output = json!({
        "tutor_id": tutor_id,
        "active": true,
        "card_mode": card_mode,
        "verification_badge": badge,
        "open_edu_affiliated": card.open_edu_affiliated,
    });
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

async fn run_pause(
    store: &DirectoryStore,
    args: PauseArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    let found = store.pause_tutor_card(args.tutor_id).await?;
    if !found {
        return Err(DirectoryError::NotFound {
            tutor_id: args.tutor_id,
        }
        .into());
    }
    let output = json!({
        "tutor_id": args.tutor_id,
        "active": false,
    });
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

async fn run_search(
    store: &DirectoryStore,
    args: SearchArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    let query = DiscoveryQuery {
        goal_track: args.track,
        learner_archetype: args.archetype,
        age_band: args.age_band,
        modality: args.modality,
        district_band: args.district,
        max_fee_band_won: args.max_fee,
        min_density: args.min_density,
        verified_only: args.verified_only,
    };
    let page = store
        .search_tutors(&query, args.limit, args.cursor.as_deref())
        .await?;
    if args.envelope {
        println!("{}", serde_json::to_string_pretty(&page)?);
    } else {
        println!("{}", serde_json::to_string_pretty(&page.candidates)?);
    }
    Ok(())
}

async fn run_seed(
    store: &DirectoryStore,
    args: SeedArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    if args.file.is_none() && args.count.is_none() {
        return Err("provide a seed file path, --count <N>, or both".into());
    }

    let mut entries = match args.file {
        Some(path) => {
            let text =
                fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            parse_seed_entries(&text)?
        }
        None => Vec::new(),
    };

    if let Some(target_count) = args.count {
        if target_count <= entries.len() {
            entries.truncate(target_count);
        } else {
            let needed = target_count - entries.len();
            entries.extend(generate_synthetic_tutors(needed, 0));
        }
    }

    let summary = store.seed_bulk(&entries).await?;
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}

async fn run_bench(
    store: &DirectoryStore,
    args: BenchArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    if args.iterations == 0 {
        return Err("iterations must be >= 1".into());
    }

    let active_cards: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tutor_cards WHERE active = true")
            .fetch_one(store.pool())
            .await?;

    let districts = [
        DistrictBand::GangnamSeocho,
        DistrictBand::SongpaGangdong,
        DistrictBand::YongsanMapo,
        DistrictBand::JongnoJung,
        DistrictBand::BundangPangyo,
    ];
    let queries: Vec<DiscoveryQuery> = (0..args.iterations)
        .map(|i| DiscoveryQuery {
            goal_track: Some(GoalTrack::ALL[i % GoalTrack::ALL.len()]),
            learner_archetype: Some(LearnerArchetype::ALL[i % LearnerArchetype::ALL.len()]),
            age_band: if i.is_multiple_of(2) {
                Some(AgeBand::ALL[i % AgeBand::ALL.len()])
            } else {
                None
            },
            modality: Some(Modality::ALL[i % Modality::ALL.len()]),
            district_band: if i.is_multiple_of(2) {
                Some(districts[i % districts.len()])
            } else {
                None
            },
            max_fee_band_won: Some(
                Won::new(80_000 + ((i % 4) as i64) * 20_000).expect("bench fee within range"),
            ),
            min_density: Some(AvailabilityDensity::Moderate),
            verified_only: i.is_multiple_of(3),
        })
        .collect();

    // Warmup outside timed loop so pool connections and planner caches mirror steady state.
    for q in queries.iter().take(5) {
        let _ = store.search_tutors(q, args.limit, None).await?;
    }

    let mut samples_us = Vec::with_capacity(args.iterations);
    let mut total_returned: usize = 0;
    let mut non_empty_queries: usize = 0;

    for q in &queries {
        let start = Instant::now();
        let page = store.search_tutors(q, args.limit, None).await?;
        let elapsed_us = start.elapsed().as_micros();
        samples_us.push(elapsed_us);
        total_returned += page.candidates.len();
        if !page.candidates.is_empty() {
            non_empty_queries += 1;
        }
    }

    samples_us.sort_unstable();
    let len = samples_us.len();
    let p50_us = samples_us[(len - 1) / 2];
    let p95_idx = ((len as f64) * 0.95).ceil() as usize;
    let p95_us = samples_us[p95_idx.saturating_sub(1).min(len - 1)];
    let min_us = samples_us[0];
    let max_us = samples_us[len - 1];

    let report = json!({
        "active_cards": active_cards,
        "iterations": len,
        "non_empty_queries": non_empty_queries,
        "total_candidates_returned": total_returned,
        "min_ms": (min_us as f64) / 1000.0,
        "p50_ms": (p50_us as f64) / 1000.0,
        "p95_ms": (p95_us as f64) / 1000.0,
        "max_ms": (max_us as f64) / 1000.0,
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn read_input(path: &PathBuf) -> Result<String, io::Error> {
    if path.as_os_str() == "-" {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        Ok(buf)
    } else {
        fs::read_to_string(path)
    }
}

fn parse_goal_track(raw: &str) -> Result<GoalTrack, String> {
    match raw {
        "fluency_first" => Ok(GoalTrack::FluencyFirst),
        "academic_learner" => Ok(GoalTrack::AcademicLearner),
        "balanced" => Ok(GoalTrack::Balanced),
        "daechi_level_test" => Ok(GoalTrack::DaechiLevelTest),
        "business_conversation" => Ok(GoalTrack::BusinessConversation),
        "presentation" => Ok(GoalTrack::Presentation),
        "toeic_speaking" => Ok(GoalTrack::ToeicSpeaking),
        "opic" => Ok(GoalTrack::Opic),
        _ => {
            let allowed: Vec<String> = GoalTrack::ALL.iter().map(ToString::to_string).collect();
            Err(format!(
                "invalid goal track '{raw}'; allowed tracks: {}",
                allowed.join(", ")
            ))
        }
    }
}

fn parse_learner_archetype(raw: &str) -> Result<LearnerArchetype, String> {
    match raw {
        "ideal_communicator" => Ok(LearnerArchetype::IdealCommunicator),
        "confident_learner" => Ok(LearnerArchetype::ConfidentLearner),
        "relaxed_observer" => Ok(LearnerArchetype::RelaxedObserver),
        "brave_challenger" => Ok(LearnerArchetype::BraveChallenger),
        "cautious_participant" => Ok(LearnerArchetype::CautiousParticipant),
        "hesitant_learner" => Ok(LearnerArchetype::HesitantLearner),
        "struggling_warrior" => Ok(LearnerArchetype::StrugglingWarrior),
        "support_needed_learner" => Ok(LearnerArchetype::SupportNeededLearner),
        _ => Err(format!(
            "invalid learner archetype '{raw}'; allowed: ideal_communicator, confident_learner, relaxed_observer, brave_challenger, cautious_participant, hesitant_learner, struggling_warrior, support_needed_learner"
        )),
    }
}

fn parse_age_band(raw: &str) -> Result<AgeBand, String> {
    match raw {
        "elem_lower" => Ok(AgeBand::ElemLower),
        "elem_upper" => Ok(AgeBand::ElemUpper),
        "middle" => Ok(AgeBand::Middle),
        "high" => Ok(AgeBand::High),
        "adult_exec" => Ok(AgeBand::AdultExec),
        _ => Err(format!(
            "invalid age band '{raw}'; allowed: elem_lower, elem_upper, middle, high, adult_exec"
        )),
    }
}

fn parse_modality(raw: &str) -> Result<Modality, String> {
    match raw {
        "online" => Ok(Modality::Online),
        "in_person" => Ok(Modality::InPerson),
        "hybrid" => Ok(Modality::Hybrid),
        _ => Err(format!(
            "invalid modality '{raw}'; allowed: online, in_person, hybrid"
        )),
    }
}

fn parse_district(raw: &str) -> Result<DistrictBand, String> {
    match raw {
        "gangnam_seocho" => Ok(DistrictBand::GangnamSeocho),
        "songpa_gangdong" => Ok(DistrictBand::SongpaGangdong),
        "yongsan_mapo" => Ok(DistrictBand::YongsanMapo),
        "jongno_jung" => Ok(DistrictBand::JongnoJung),
        "mokdong_yangcheon" => Ok(DistrictBand::MokdongYangcheon),
        "nowon_junggye" => Ok(DistrictBand::NowonJunggye),
        "seoul_other" => Ok(DistrictBand::SeoulOther),
        "bundang_pangyo" => Ok(DistrictBand::BundangPangyo),
        "gyeonggi_incheon" => Ok(DistrictBand::GyeonggiIncheon),
        "regional_other" => Ok(DistrictBand::RegionalOther),
        "online_only" => Ok(DistrictBand::OnlineOnly),
        _ => Err(format!(
            "invalid district '{raw}'; allowed: gangnam_seocho, songpa_gangdong, yongsan_mapo, jongno_jung, mokdong_yangcheon, nowon_junggye, seoul_other, bundang_pangyo, gyeonggi_incheon, regional_other, online_only"
        )),
    }
}

fn parse_density(raw: &str) -> Result<AvailabilityDensity, String> {
    match raw {
        "none" => Ok(AvailabilityDensity::None),
        "limited" => Ok(AvailabilityDensity::Limited),
        "moderate" => Ok(AvailabilityDensity::Moderate),
        "open" => Ok(AvailabilityDensity::Open),
        "wide" => Ok(AvailabilityDensity::Wide),
        _ => Err(format!(
            "invalid min_density '{raw}'; allowed: none, limited, moderate, open, wide"
        )),
    }
}

fn parse_badge(raw: &str) -> Result<VerificationBadge, String> {
    match raw {
        "self_declared" => Ok(VerificationBadge::SelfDeclared),
        "verified" => Ok(VerificationBadge::Verified),
        _ => Err(format!(
            "invalid verification badge '{raw}'; allowed: self_declared, verified"
        )),
    }
}

fn parse_card_mode(raw: &str) -> Result<CardMode, String> {
    match raw {
        "hosted" => Ok(CardMode::Hosted),
        "federated_a2a" => Ok(CardMode::FederatedA2a),
        _ => Err(format!(
            "invalid card mode '{raw}'; allowed: hosted, federated_a2a"
        )),
    }
}

fn parse_won(raw: &str) -> Result<Won, String> {
    let val: i64 = raw
        .parse()
        .map_err(|_| format!("invalid won amount '{raw}': expected integer"))?;
    Won::new(val).map_err(|err| err.to_string())
}

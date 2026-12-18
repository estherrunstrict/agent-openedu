use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use engine::{FeeBand, Modality, Won};
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::config::Config;
use crate::rooms::state::parse_check_kind;
use crate::rooms::{
    EngineCompute, ParticipantToken, ProposalTerms, RoomId, RoomKey, RoomStore, SeekerInput, Side,
    Submission, TutorInput, VerificationLevel,
};

const BENCH_ROOM_P95_LIMIT: Duration = Duration::from_millis(30);

#[derive(Debug, Args)]
pub struct RoomArgs {
    #[command(subcommand)]
    command: RoomCommand,
}

#[derive(Debug, Args)]
struct LevelArgs {
    /// Verification level (SELF_DECLARED, VERIFIED, or VERIFIED(check,...)).
    #[arg(long, default_value = "SELF_DECLARED")]
    level: VerificationLevel,
    /// Additional verification check kinds when --level is VERIFIED.
    #[arg(long = "check")]
    checks: Vec<String>,
}

impl LevelArgs {
    fn resolve(&self) -> Result<VerificationLevel, String> {
        if self.checks.is_empty() {
            return Ok(self.level.clone());
        }
        match &self.level {
            VerificationLevel::SelfDeclared => {
                Err("--check cannot be combined with SELF_DECLARED".into())
            }
            VerificationLevel::Verified(existing) => {
                let mut checks = existing.clone();
                for raw in &self.checks {
                    checks.insert(parse_check_kind(raw)?);
                }
                Ok(VerificationLevel::Verified(checks))
            }
        }
    }
}

#[derive(Debug, Subcommand)]
enum RoomCommand {
    /// Create a blind match room and print its id, room key, and side tokens.
    Create {
        #[command(flatten)]
        level: LevelArgs,
        #[arg(long)]
        tutor_id: Option<Uuid>,
        #[arg(long)]
        paid: bool,
    },
    /// Submit one side's sealed constraints. FILE is a single-side payload or a pair fixture.
    Submit {
        room_id: Uuid,
        #[arg(long)]
        side: Side,
        #[arg(long)]
        token: String,
        #[arg(long)]
        key: String,
        #[command(flatten)]
        level: LevelArgs,
        file: PathBuf,
    },
    /// Submit a structured trial proposal round in NEGOTIATING (max 5 rounds).
    Propose {
        room_id: Uuid,
        #[arg(long)]
        side: Side,
        #[arg(long)]
        token: String,
        #[arg(long, default_value_t = 18)]
        slot: u8,
        #[arg(long, default_value_t = 60)]
        duration: u16,
        #[arg(long, default_value = "online")]
        modality: String,
        #[arg(long, default_value_t = 60_000)]
        fee_min: i64,
        #[arg(long, default_value_t = 80_000)]
        fee_max: i64,
    },
    /// Accept the counterparty's active proposal round.
    Accept {
        room_id: Uuid,
        #[arg(long)]
        side: Side,
        #[arg(long)]
        token: String,
    },
    /// Record human consent in AWAITING_HUMAN_CONSENT.
    Consent {
        room_id: Uuid,
        #[arg(long)]
        side: Side,
        #[arg(long)]
        token: String,
    },
    /// Decline an active room and delete any sealed inputs atomically.
    Decline {
        room_id: Uuid,
        #[arg(long)]
        side: Side,
        #[arg(long)]
        token: String,
    },
    /// Record a flagged side's disclosure on a HELD room.
    Disclose {
        room_id: Uuid,
        #[arg(long)]
        side: Side,
        #[arg(long)]
        token: String,
        #[arg(long)]
        key: String,
    },
    /// Expire all overdue rooms past the 7-day TTL and delete their sealed inputs.
    Expire,
    /// Inspect room status, metadata, banded match report, proposals, and events.
    #[command(visible_alias = "show")]
    Inspect { room_id: Uuid },
}

async fn open_store(config: &Config) -> Result<RoomStore, Box<dyn std::error::Error>> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .try_init();
    let pool = PgPoolOptions::new().connect(&config.database_url).await?;
    Ok(RoomStore::new(pool, Arc::new(EngineCompute::new())))
}

pub async fn run(config: &Config, args: RoomArgs) -> Result<(), Box<dyn std::error::Error>> {
    let store = open_store(config).await?;
    match args.command {
        RoomCommand::Create {
            level,
            tutor_id,
            paid,
        } => {
            let level = level.resolve()?;
            let invite = store.create_with_options(&level, tutor_id, paid).await?;
            println!("room_id {}", invite.room_id.0);
            println!("key {}", invite.key.to_hex());
            println!("token_seeker {}", invite.token_seeker.to_hex());
            println!("token_tutor {}", invite.token_tutor.to_hex());
            println!("level {}", invite.level);
            println!("status {}", invite.status);
        }
        RoomCommand::Submit {
            room_id,
            side,
            token,
            key,
            level,
            file,
        } => {
            let token = parse_token(&token)?;
            let key = parse_key(&key)?;
            let level = level.resolve()?;
            let submission = read_submission(&file, side, level)?;
            let outcome = store
                .submit(RoomId(room_id), side, &token, &key, &submission)
                .await?;
            println!("{} -> {}", outcome.from, outcome.to);
        }
        RoomCommand::Propose {
            room_id,
            side,
            token,
            slot,
            duration,
            modality,
            fee_min,
            fee_max,
        } => {
            let token = parse_token(&token)?;
            let terms = ProposalTerms {
                slot_index: slot,
                duration_minutes: duration,
                modality: parse_modality(&modality)?,
                fee_band: FeeBand {
                    min_won: Won::new(fee_min)?,
                    max_won: Won::new(fee_max)?,
                },
            };
            let outcome = store.propose(RoomId(room_id), side, &token, terms).await?;
            println!(
                "round {}: {} -> {}",
                outcome.round.unwrap_or(0),
                outcome.from,
                outcome.to
            );
        }
        RoomCommand::Accept {
            room_id,
            side,
            token,
        } => {
            let token = parse_token(&token)?;
            let outcome = store.accept(RoomId(room_id), side, &token).await?;
            println!(
                "accepted round {}: {} -> {}",
                outcome.round.unwrap_or(0),
                outcome.from,
                outcome.to
            );
        }
        RoomCommand::Consent {
            room_id,
            side,
            token,
        } => {
            let token = parse_token(&token)?;
            let outcome = store.consent(RoomId(room_id), side, &token).await?;
            println!("{} -> {}", outcome.from, outcome.to);
        }
        RoomCommand::Decline {
            room_id,
            side,
            token,
        } => {
            let token = parse_token(&token)?;
            let outcome = store.decline(RoomId(room_id), side, &token).await?;
            println!("{} -> {}", outcome.from, outcome.to);
        }
        RoomCommand::Disclose {
            room_id,
            side,
            token,
            key,
        } => {
            let token = parse_token(&token)?;
            let key = parse_key(&key)?;
            let outcome = store.disclose(RoomId(room_id), side, &token, &key).await?;
            println!("{} -> {}", outcome.from, outcome.to);
        }
        RoomCommand::Expire => {
            let expired = store.expire_due(OffsetDateTime::now_utc()).await?;
            println!("expired {expired}");
        }
        RoomCommand::Inspect { room_id } => {
            let view = store
                .inspect(RoomId(room_id))
                .await?
                .ok_or_else(|| format!("no room {room_id}"))?;
            println!("room_id {}", view.id.0);
            println!("status {}", view.status);
            println!("level {}", view.level);
            if let Some(hold) = view.hold_state {
                println!("hold_state {hold}");
            }
            let sealed = format_sides(&view.sealed_by);
            let consented = format_sides(&view.consented_by);
            println!("sealed_inputs {sealed}");
            println!("proposal_count {}", view.proposal_count);
            if let Some(round) = view.accepted_round {
                println!("accepted_round {round}");
            }
            println!("consented_by {consented}");
            if let Some(report) = &view.match_report {
                println!("match_report {}", serde_json::to_string(report)?);
            }
            for proposal in &view.proposals {
                println!(
                    "proposal round={} by={} slot={} duration={} modality={} fee_band={}..{} accepted_by={}",
                    proposal.round,
                    proposal.proposed_by,
                    proposal.terms.slot_index,
                    proposal.terms.duration_minutes,
                    proposal.terms.modality,
                    proposal.terms.fee_band.min_won.get(),
                    proposal.terms.fee_band.max_won.get(),
                    proposal.accepted_by.as_deref().unwrap_or("-")
                );
            }
            for event in &view.events {
                println!(
                    "event {} {} -> {} at {}",
                    event.event,
                    event.from.map_or("-", |s| s.as_str()),
                    event.to,
                    event.at
                );
            }
        }
    }
    Ok(())
}

pub async fn bench(config: &Config, rooms: usize) -> Result<(), Box<dyn std::error::Error>> {
    let store = open_store(config).await?;
    let rooms = rooms.max(1);
    let level = VerificationLevel::self_declared();

    let mut ids = Vec::with_capacity(rooms);
    let mut timings = Vec::with_capacity(rooms);

    for i in 0..rooms {
        let invite = store.create(&level).await?;
        ids.push(invite.room_id.0);

        let seeker_budget = 80_000 + ((i % 15) as i64) * 1_000;
        let tutor_floor = 60_000 + ((i % 10) as i64) * 1_000;
        let seeker = Submission::seeker(
            level.clone(),
            SeekerInput::from_json(json!({
                "max_budget_won": seeker_budget,
                "learner_profile": {
                    "anxiety_band": "low",
                    "wtc_band": "moderate",
                    "dimensions": {
                        "logical": 4,
                        "creative": 3,
                        "inquiry": 4,
                        "resilience": 4,
                        "expression": 4
                    },
                    "archetype": "confident_learner"
                },
                "goal_track": "business_conversation",
                "slot_mask": [2031616, 0, 0],
                "modality": "online",
                "district_band": "gangnam_seocho",
                "age_band": "adult_exec",
                "credential_checks": {
                    "identity": "not_checked",
                    "business_registration": "not_checked",
                    "personal_tutor_registration": "not_checked"
                }
            }))?,
        );
        let tutor = Submission::tutor(
            level.clone(),
            TutorInput::from_json(json!({
                "min_floor_won": tutor_floor,
                "tutor_archetype": "type_b_academic",
                "supported_tracks": ["business_conversation", "presentation"],
                "supported_age_bands": ["adult_exec", "high"],
                "slot_mask": [4063232, 0, 0],
                "modality": "hybrid",
                "district_band": "gangnam_seocho",
                "open_edu_affiliated": true,
                "credential_checks": {
                    "identity": "not_checked",
                    "business_registration": "not_checked",
                    "personal_tutor_registration": "not_checked"
                }
            }))?,
        );

        store
            .submit(
                invite.room_id,
                Side::Seeker,
                &invite.token_seeker,
                &invite.key,
                &seeker,
            )
            .await?;

        let started = Instant::now();
        store
            .submit(
                invite.room_id,
                Side::Tutor,
                &invite.token_tutor,
                &invite.key,
                &tutor,
            )
            .await?;
        timings.push(started.elapsed());
    }

    sqlx::query("DELETE FROM match_rooms WHERE id = ANY($1)")
        .bind(&ids)
        .execute(store.pool())
        .await?;

    timings.sort_unstable();
    let quantile = |q: usize| timings[(rooms * q).div_ceil(100).saturating_sub(1)];
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let p50 = quantile(50);
    let p95 = quantile(95);
    let p99 = quantile(99);
    let max = timings[rooms - 1];
    let pass = p95 <= BENCH_ROOM_P95_LIMIT;
    let verdict = if pass { "pass" } else { "FAIL" };

    println!(
        "bench room: rooms={rooms} p50={:.2}ms p95={:.2}ms p99={:.2}ms max={:.2}ms rule=p95<=30ms verdict={verdict}",
        ms(p50),
        ms(p95),
        ms(p99),
        ms(max)
    );
    if !pass {
        return Err(format!(
            "p95 {:.2}ms exceeds {}ms",
            ms(p95),
            BENCH_ROOM_P95_LIMIT.as_millis()
        )
        .into());
    }
    Ok(())
}

fn parse_token(raw: &str) -> Result<ParticipantToken, String> {
    ParticipantToken::parse(raw).ok_or_else(|| "--token must be 64 lowercase hex characters".into())
}

fn parse_key(raw: &str) -> Result<RoomKey, String> {
    RoomKey::parse(raw).ok_or_else(|| "--key must be 64 lowercase hex characters".into())
}

fn parse_modality(raw: &str) -> Result<Modality, String> {
    match raw {
        "online" => Ok(Modality::Online),
        "in_person" => Ok(Modality::InPerson),
        "hybrid" => Ok(Modality::Hybrid),
        other => Err(format!(
            "{other:?} is not one of [online, in_person, hybrid]"
        )),
    }
}

fn read_submission(
    path: &Path,
    side: Side,
    level: VerificationLevel,
) -> Result<Submission, Box<dyn std::error::Error>> {
    let mut value: Value = serde_json::from_slice(&std::fs::read(path)?)
        .map_err(|_| format!("{} is not valid JSON", path.display()))?;
    if let Some(obj) = value.as_object_mut()
        && obj.contains_key("seeker")
        && obj.contains_key("tutor")
    {
        value = obj.remove(side.as_str()).unwrap_or(Value::Null);
    }
    match side {
        Side::Seeker => Ok(Submission::seeker(level, SeekerInput::from_json(value)?)),
        Side::Tutor => Ok(Submission::tutor(level, TutorInput::from_json(value)?)),
    }
}

fn format_sides(sides: &std::collections::BTreeSet<Side>) -> String {
    if sides.is_empty() {
        "none".to_owned()
    } else {
        sides
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }
}

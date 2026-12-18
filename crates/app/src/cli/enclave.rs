use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use enclave::{
    AttestationPolicy, CheckKind, DisclosureChoice, Disclosures, FinishPreview, PartyAnswers,
    PartyHeader, PartyToken, RoomId, SeekerSubmission, SessionSpec, Side, TutorSubmission,
    UnixSeconds, VerificationLevel,
};
use engine::{
    AgeBand, AnxietyBand, DimensionScore, DimensionScores, DistrictBand, GoalTrack,
    LearnerArchetype, LearnerProfile, Modality, SlotMask, TutorArchetype, Won, WtcBand,
};
use hyper::{Method, StatusCode};
use serde::Deserialize;
use serde_json::json;

use crate::config::{AppEnv, Config, EnclaveConfig};
use crate::enclave::{CombineInput, EnclaveClient, HttpEnclave, parse_rejection, send_request};

const COMBINE_P95_LIMIT: Duration = Duration::from_millis(15);
const ROOM_TTL_SECS: i64 = 7 * 86_400;

#[derive(Debug, Args)]
pub struct EnclaveArgs {
    #[command(subcommand)]
    pub command: EnclaveCommand,
}

#[derive(Debug, Subcommand)]
pub enum EnclaveCommand {
    /// Attest enclave, mint seeker and tutor PartyTokens, combine, and refresh MatchToken.
    Smoke {
        #[arg(long, default_value = "verified-native")]
        tutor: String,
        #[arg(long, default_value = "seeker-verified")]
        seeker: String,
        #[arg(long, env = "ENCLAVE_URL", default_value = "http://127.0.0.1:4000")]
        enclave_url: String,
        #[arg(long)]
        checks: Option<String>,
        #[arg(long)]
        disclose_seeker: bool,
        #[arg(long)]
        disclose_tutor: bool,
    },
    /// Measure end-to-end /v1/combine p95 latency against a running tutor-enclave.
    Bench {
        #[arg(long, default_value_t = 1000)]
        requests: usize,
        #[arg(long, env = "ENCLAVE_URL", default_value = "http://127.0.0.1:4000")]
        enclave_url: String,
        #[arg(long, default_value = "verified-native")]
        tutor: String,
        #[arg(long, default_value = "seeker-verified")]
        seeker: String,
    },
    /// Generate a dev key file for `tutor-enclave serve --keys file:<path>`.
    Keygen {
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Deserialize)]
struct AuthWire {
    handle: String,
}

#[derive(Deserialize)]
struct TokenWire {
    party_token: PartyToken,
    header: PartyHeader,
}

struct PartyRun {
    token: PartyToken,
    header: PartyHeader,
}

pub async fn run(args: EnclaveArgs) -> Result<(), Box<dyn std::error::Error>> {
    match args.command {
        EnclaveCommand::Smoke {
            tutor,
            seeker,
            enclave_url,
            checks,
            disclose_seeker,
            disclose_tutor,
        } => {
            run_smoke(
                &enclave_url,
                &seeker,
                &tutor,
                checks.as_deref(),
                disclose_seeker,
                disclose_tutor,
            )
            .await
        }
        EnclaveCommand::Bench {
            requests,
            enclave_url,
            tutor,
            seeker,
        } => run_bench(&enclave_url, requests, &seeker, &tutor).await,
        EnclaveCommand::Keygen { out } => run_keygen(out.as_deref()),
    }
}

async fn connect_local(enclave_url: &str) -> Result<HttpEnclave, Box<dyn std::error::Error>> {
    let (env, attestation) = Config::parse_env_and_attestation(|name| std::env::var(name).ok())?;
    let policy = match (env, attestation) {
        (AppEnv::Development, None) => AttestationPolicy::Local,
        (AppEnv::Production, None) => AttestationPolicy::Nitro(None),
        (_, Some(policy)) => policy,
    };
    let cfg = EnclaveConfig {
        url: enclave_url.to_owned(),
        attestation: policy,
    };
    Ok(HttpEnclave::connect(&cfg, env).await?)
}

fn parse_checks(raw: Option<&str>) -> Result<VerificationLevel, Box<dyn std::error::Error>> {
    let Some(raw) = raw else {
        return Ok(VerificationLevel::all_checks());
    };
    let mut checks = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let kind = match part {
            "identity" => CheckKind::Identity,
            "business_registration" => CheckKind::BusinessRegistration,
            "personal_tutor_registration" => CheckKind::PersonalTutorRegistration,
            other => return Err(format!("unknown check {other:?}").into()),
        };
        checks.push(kind);
    }
    Ok(VerificationLevel::with_checks(checks))
}

fn sample_seeker_answers() -> PartyAnswers {
    PartyAnswers::Seeker(SeekerSubmission {
        max_budget_won: Won::new(90_000).expect("valid won"),
        learner_profile: LearnerProfile {
            anxiety_band: AnxietyBand::Moderate,
            wtc_band: WtcBand::Moderate,
            dimensions: DimensionScores {
                logical: DimensionScore::new(4).expect("valid"),
                creative: DimensionScore::new(3).expect("valid"),
                inquiry: DimensionScore::new(4).expect("valid"),
                resilience: DimensionScore::new(4).expect("valid"),
                expression: DimensionScore::new(3).expect("valid"),
            },
            archetype: LearnerArchetype::CautiousParticipant,
        },
        goal_track: GoalTrack::BusinessConversation,
        slot_mask: SlotMask::from_slots(&[18, 19, 42, 43]).expect("valid slots"),
        modality: Modality::Online,
        district_band: DistrictBand::OnlineOnly,
        age_band: AgeBand::AdultExec,
        contact_channel: "kakao:seeker_smoke_test".into(),
    })
}

fn sample_tutor_answers(persona: &str) -> PartyAnswers {
    PartyAnswers::Tutor(TutorSubmission {
        min_floor_won: Won::new(65_000).expect("valid won"),
        tutor_archetype: TutorArchetype::TypeCMentoring,
        supported_tracks: vec![GoalTrack::BusinessConversation, GoalTrack::Presentation],
        supported_age_bands: vec![AgeBand::AdultExec],
        slot_mask: SlotMask::from_slots(&[18, 19, 42, 66]).expect("valid slots"),
        modality: Modality::Online,
        district_band: DistrictBand::OnlineOnly,
        open_edu_affiliated: persona == "openedu-staff",
        contact_channel: format!("kakao:tutor_{persona}"),
    })
}

async fn run_party_session(
    client: &HttpEnclave,
    room_id: RoomId,
    side: Side,
    level: VerificationLevel,
    persona: &str,
    answers: PartyAnswers,
    disclose: bool,
) -> Result<PartyRun, Box<dyn std::error::Error>> {
    let now = UnixSeconds::now();
    let opened = client
        .create_session(&SessionSpec {
            room_id,
            side,
            level,
            room_expires_at: UnixSeconds(now.0 + ROOM_TTL_SECS),
        })
        .await?;
    let sid = opened.session_id.to_hex();
    let http = client.http();
    let base = client.base_url();

    let auth_body = serde_json::to_vec(&json!({
        "identity": {
            "name": format!("테스트 {persona}"),
            "birth_date": { "year": 1991, "month": 4, "day": 17 },
            "phone": "01012345678",
            "carrier": "kt"
        },
        "method": "kakao"
    }))?;
    let (status, body) = send_request(
        http,
        base,
        Method::POST,
        &format!("/v1/sessions/{sid}/auth"),
        Some(auth_body),
    )
    .await?;
    if status != StatusCode::OK {
        return Err(parse_rejection(status, &body).into());
    }
    let auth: AuthWire = serde_json::from_slice(&body)?;

    let (status, body) = send_request(
        http,
        base,
        Method::POST,
        &format!("/dev/approve/{}", auth.handle),
        Some(b"decision=approve".to_vec()),
    )
    .await?;
    if status != StatusCode::OK {
        return Err(parse_rejection(status, &body).into());
    }

    let answers_body = serde_json::to_vec(&answers)?;
    let (status, body) = send_request(
        http,
        base,
        Method::POST,
        &format!("/v1/sessions/{sid}/answers"),
        Some(answers_body),
    )
    .await?;
    if status != StatusCode::OK {
        return Err(parse_rejection(status, &body).into());
    }

    let (status, body) = send_request(
        http,
        base,
        Method::POST,
        &format!("/v1/sessions/{sid}/finish"),
        Some(b"{}".to_vec()),
    )
    .await?;
    if status != StatusCode::OK {
        return Err(parse_rejection(status, &body).into());
    }
    let preview: FinishPreview = serde_json::from_slice(&body)?;

    if preview.requires_disclosure {
        let choice = if disclose {
            DisclosureChoice::Disclose
        } else {
            DisclosureChoice::Hold
        };
        let disc_body = serde_json::to_vec(&json!({ "choice": choice }))?;
        let (status, body) = send_request(
            http,
            base,
            Method::POST,
            &format!("/v1/sessions/{sid}/disclosure"),
            Some(disc_body),
        )
        .await?;
        if status != StatusCode::OK {
            return Err(parse_rejection(status, &body).into());
        }
    }

    let (status, body) = send_request(
        http,
        base,
        Method::POST,
        &format!("/v1/sessions/{sid}/token"),
        Some(b"{}".to_vec()),
    )
    .await?;
    if status != StatusCode::OK {
        return Err(parse_rejection(status, &body).into());
    }
    let minted: TokenWire = serde_json::from_slice(&body)?;
    Ok(PartyRun {
        token: minted.party_token,
        header: minted.header,
    })
}

async fn run_smoke(
    enclave_url: &str,
    seeker_persona: &str,
    tutor_persona: &str,
    checks: Option<&str>,
    disclose_seeker: bool,
    disclose_tutor: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let level = parse_checks(checks)?;
    let room_id = RoomId::generate();
    let client = connect_local(enclave_url).await?;

    let seeker_run = run_party_session(
        &client,
        room_id,
        Side::Seeker,
        level.clone(),
        seeker_persona,
        sample_seeker_answers(),
        disclose_seeker,
    )
    .await?;
    let tutor_run = run_party_session(
        &client,
        room_id,
        Side::Tutor,
        level,
        tutor_persona,
        sample_tutor_answers(tutor_persona),
        disclose_tutor,
    )
    .await?;

    let now = UnixSeconds::now();
    seeker_run
        .token
        .verify_header(client.verifying_key(), now)?;
    tutor_run.token.verify_header(client.verifying_key(), now)?;

    let (combined, match_payload) = client
        .combine_verified(&CombineInput {
            token_a: seeker_run.token,
            token_b: tutor_run.token,
            disclosures: Disclosures::NONE,
        })
        .await?;

    if combined.held {
        let summary = json!({
            "attested_key_id": client.verifying_key().key_id(),
            "room_id": room_id,
            "held": true,
            "flagged": combined.flagged,
            "seeker_private": combined.seeker_private,
            "tutor_private": combined.tutor_private,
            "match_token": combined.match_token,
            "hold_token": combined.hold_token,
            "outcome": match_payload.outcome,
        });
        println!("{}", serde_json::to_string_pretty(&summary)?);
        return Ok(());
    }

    let match_token = combined
        .match_token
        .as_ref()
        .ok_or("connected combine missing match_token")?;
    let (refreshed, refreshed_payload) = client
        .refresh_verified(match_token, UnixSeconds::now())
        .await?;

    let summary = json!({
        "attested_key_id": client.verifying_key().key_id(),
        "room_id": room_id,
        "header_seeker": seeker_run.header,
        "header_tutor": tutor_run.header,
        "held": false,
        "match_token": match_token.as_str(),
        "match_payload": match_payload,
        "refreshed_match_token": refreshed.as_str(),
        "refreshed_expires_at": refreshed_payload.expires_at,
    });
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}

async fn run_bench(
    enclave_url: &str,
    requests: usize,
    seeker_persona: &str,
    tutor_persona: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if requests == 0 {
        return Err("--requests must be at least 1".into());
    }
    let client = connect_local(enclave_url).await?;
    let level = VerificationLevel::all_checks();
    let room_id = RoomId::generate();

    let seeker_run = run_party_session(
        &client,
        room_id,
        Side::Seeker,
        level.clone(),
        seeker_persona,
        sample_seeker_answers(),
        false,
    )
    .await?;
    let tutor_run = run_party_session(
        &client,
        room_id,
        Side::Tutor,
        level,
        tutor_persona,
        sample_tutor_answers(tutor_persona),
        false,
    )
    .await?;

    let input = CombineInput {
        token_a: seeker_run.token,
        token_b: tutor_run.token,
        disclosures: Disclosures::NONE,
    };

    for _ in 0..10 {
        let _ = client.combine_verified(&input).await?;
    }

    let mut timings = Vec::with_capacity(requests);
    for _ in 0..requests {
        let start = Instant::now();
        let _ = client.combine_verified(&input).await?;
        timings.push(start.elapsed());
    }

    timings.sort_unstable();
    let p = |q: usize| timings[(timings.len() * q).div_ceil(100).saturating_sub(1)];
    let p50 = p(50);
    let p95 = p(95);
    let p99 = p(99);
    let max = timings[timings.len() - 1];
    let pass = p95 <= COMBINE_P95_LIMIT;
    let verdict = if pass { "pass" } else { "FAIL" };

    println!(
        "bench enclave combine: {requests} requests\n\
         p50: {:.3} ms\n\
         p95: {:.3} ms (limit <= 15.000 ms)\n\
         p99: {:.3} ms\n\
         max: {:.3} ms\n\
         verdict: {verdict}",
        p50.as_secs_f64() * 1_000.0,
        p95.as_secs_f64() * 1_000.0,
        p99.as_secs_f64() * 1_000.0,
        max.as_secs_f64() * 1_000.0,
    );

    if pass {
        Ok(())
    } else {
        Err("enclave combine p95 exceeded 15ms limit".into())
    }
}

fn run_keygen(out: Option<&std::path::Path>) -> Result<(), Box<dyn std::error::Error>> {
    let mut signing = [0u8; 32];
    let mut sealing = [0u8; 32];
    rand::fill(&mut signing);
    rand::fill(&mut sealing);
    let hex = |bytes: &[u8]| {
        bytes
            .iter()
            .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
                let _ = write!(s, "{b:02x}");
                s
            })
    };
    let text = serde_json::to_string_pretty(&json!({
        "signing_key": hex(&signing),
        "sealing_key": hex(&sealing),
    }))?;
    match out {
        Some(path) => {
            #[cfg(unix)]
            {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(path)?;
                f.write_all(text.as_bytes())?;
            }
            #[cfg(not(unix))]
            {
                std::fs::write(path, text.as_bytes())?;
            }
        }
        None => println!("{text}"),
    }
    Ok(())
}

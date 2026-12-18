use std::net::SocketAddr;
use std::process::Command;
use std::sync::Arc;

use app::config::{AppEnv, Config, ConfigError, EnclaveConfig};
use app::enclave::{CombineInput, EnclaveClient, EnclaveError, HttpEnclave};
use enclave::{
    AttestationError, AttestationNonce, AttestationPolicy, CheckStatus, CoarsePartyInput,
    CredentialChecks, DEFAULT_MATCH_TTL_SECS, DisclosureChoice, Disclosures, EnclaveKeys,
    FakeProvider, KeyRing, MatchToken, PartyConstraints, PartyHeader, PartyToken, RoomId, Secret,
    SeekerConstraints, SessionSpec, SessionStore, Side, TOKEN_VERSION, TutorConstraints,
    UnixSeconds, VerificationLevel, combine, refresh,
};
use engine::{
    AgeBand, AnxietyBand, DimensionScore, DimensionScores, DistrictBand, GoalTrack,
    LearnerArchetype, LearnerProfile, Modality, SlotMask, TutorArchetype, Won, WtcBand,
};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, header};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpListener;

struct MockEnclave {
    addr: SocketAddr,
    keys: Arc<KeyRing>,
    _task: tokio::task::JoinHandle<()>,
}

async fn start_mock_enclave(tamper_match_token: bool) -> MockEnclave {
    let keys = Arc::new(KeyRing::single(EnclaveKeys::ephemeral()));
    let sessions = Arc::new(SessionStore::new(
        Arc::new(FakeProvider::new()),
        SessionStore::DEFAULT_LIMITS,
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let keys_srv = keys.clone();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let _ = stream.set_nodelay(true);
            let keys = keys_srv.clone();
            let sessions = sessions.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let keys = keys.clone();
                    let sessions = sessions.clone();
                    async move {
                        let method = req.method().clone();
                        let path = req.uri().path().to_owned();
                        let query = req.uri().query().map(str::to_owned);
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        let now = UnixSeconds::now();

                        let resp = if method == Method::GET && path == "/v1/attestation" {
                            let nonce = query
                                .as_deref()
                                .and_then(|q| q.strip_prefix("nonce="))
                                .and_then(AttestationNonce::parse_hex)
                                .unwrap();
                            let doc = keys.active().attest_local(&nonce, now);
                            json_resp(StatusCode::OK, &doc)
                        } else if method == Method::POST && path == "/v1/sessions" {
                            let spec: SessionSpec = serde_json::from_slice(&body).unwrap();
                            let (sid, exp) = sessions.create(spec).unwrap();
                            json_resp(
                                StatusCode::CREATED,
                                &json!({ "session_id": sid, "expires_at": exp }),
                            )
                        } else if method == Method::POST && path == "/v1/combine" {
                            let v: Value = serde_json::from_slice(&body).unwrap();
                            let ta =
                                PartyToken::from_wire(v["token_a"].as_str().unwrap().to_owned());
                            let tb =
                                PartyToken::from_wire(v["token_b"].as_str().unwrap().to_owned());
                            let disclosures: Disclosures =
                                serde_json::from_value(v["disclosures"].clone()).unwrap();
                            let mut out =
                                combine(&keys, &ta, &tb, disclosures, DEFAULT_MATCH_TTL_SECS, now)
                                    .unwrap();
                            if tamper_match_token && let Some(ref tok) = out.match_token {
                                let mut raw = tok.as_str().to_owned();
                                raw.push('A');
                                out.match_token = Some(MatchToken::from_wire(raw));
                            }
                            json_resp(StatusCode::OK, &out)
                        } else if method == Method::POST && path == "/v1/refresh" {
                            let v: Value = serde_json::from_slice(&body).unwrap();
                            let tok = MatchToken::from_wire(
                                v["match_token"].as_str().unwrap().to_owned(),
                            );
                            let refreshed =
                                refresh(&keys, &tok, DEFAULT_MATCH_TTL_SECS, now).unwrap();
                            json_resp(StatusCode::OK, &json!({ "match_token": refreshed }))
                        } else {
                            json_resp(StatusCode::NOT_FOUND, &json!({ "error": "not_found" }))
                        };
                        Ok::<_, std::convert::Infallible>(resp)
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    MockEnclave {
        addr,
        keys,
        _task: task,
    }
}

fn json_resp<T: serde::Serialize>(status: StatusCode, val: &T) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(serde_json::to_vec(val).unwrap())))
        .unwrap()
}

fn sample_token(keys: &EnclaveKeys, room_id: RoomId, side: Side) -> PartyToken {
    let all_clear = CredentialChecks {
        identity: CheckStatus::Clear,
        business_registration: CheckStatus::Clear,
        personal_tutor_registration: CheckStatus::Clear,
    };
    let constraints = match side {
        Side::Seeker => PartyConstraints::Seeker(SeekerConstraints {
            max_budget_won: Won::new(90_000).unwrap(),
            learner_profile: LearnerProfile {
                anxiety_band: AnxietyBand::Moderate,
                wtc_band: WtcBand::Moderate,
                dimensions: DimensionScores {
                    logical: DimensionScore::new(4).unwrap(),
                    creative: DimensionScore::new(3).unwrap(),
                    inquiry: DimensionScore::new(4).unwrap(),
                    resilience: DimensionScore::new(4).unwrap(),
                    expression: DimensionScore::new(3).unwrap(),
                },
                archetype: LearnerArchetype::CautiousParticipant,
            },
            goal_track: GoalTrack::BusinessConversation,
            slot_mask: SlotMask::from_slots(&[18, 19, 42]).unwrap(),
            modality: Modality::Online,
            district_band: DistrictBand::OnlineOnly,
            age_band: AgeBand::AdultExec,
            credential_checks: all_clear,
        }),
        Side::Tutor => PartyConstraints::Tutor(TutorConstraints {
            min_floor_won: Won::new(65_000).unwrap(),
            tutor_archetype: TutorArchetype::TypeCMentoring,
            supported_tracks: vec![GoalTrack::BusinessConversation],
            supported_age_bands: vec![AgeBand::AdultExec],
            slot_mask: SlotMask::from_slots(&[18, 19, 42]).unwrap(),
            modality: Modality::Online,
            district_band: DistrictBand::OnlineOnly,
            open_edu_affiliated: false,
            credential_checks: all_clear,
        }),
    };
    let level = VerificationLevel::all_checks();
    let coarse = CoarsePartyInput::from_verified(constraints, &level.checks()).unwrap();
    let now = UnixSeconds::now();
    let header = PartyHeader {
        version: TOKEN_VERSION,
        room_id,
        side,
        level,
        issued_at: now,
        expires_at: UnixSeconds(now.0 + 7 * 86_400),
    };
    PartyToken::seal(
        keys,
        &header,
        &coarse,
        &Secret::new(format!("kakao:{side}_mock")),
        DisclosureChoice::Hold,
    )
    .unwrap()
}

#[test]
fn config_refuses_local_attestation_in_production() {
    let err = Config::from_lookup(|k| match k {
        "AGENT_ENV" => Some("production".into()),
        "ENCLAVE_ATTESTATION" => Some("local".into()),
        "DATABASE_URL" => Some("postgres://localhost/agent_openedu".into()),
        _ => None,
    })
    .unwrap_err();
    assert_eq!(
        err,
        ConfigError::ForbiddenInProduction {
            var: "ENCLAVE_ATTESTATION",
            value: "local",
        }
    );
}

#[test]
fn tutor_agent_serve_exits_nonzero_with_local_attestation_in_production() {
    let bin = env!("CARGO_BIN_EXE_tutor-agent");
    let output = Command::new(bin)
        .args(["serve", "--port", "0"])
        .env("AGENT_ENV", "production")
        .env("ENCLAVE_ATTESTATION", "local")
        .env("DATABASE_URL", "postgres://localhost/agent_openedu")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ENCLAVE_ATTESTATION"),
        "stderr must name ENCLAVE_ATTESTATION, got: {stderr}"
    );
}

#[test]
fn tutor_agent_enclave_smoke_refuses_local_attestation_in_production() {
    let bin = env!("CARGO_BIN_EXE_tutor-agent");
    let output = Command::new(bin)
        .args(["enclave", "smoke"])
        .env("AGENT_ENV", "production")
        .env("ENCLAVE_ATTESTATION", "local")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ENCLAVE_ATTESTATION"),
        "stderr must name ENCLAVE_ATTESTATION, got: {stderr}"
    );
}

#[tokio::test]
async fn http_enclave_refuses_local_policy_in_production_before_connecting() {
    let cfg = EnclaveConfig {
        url: "http://127.0.0.1:1".into(),
        attestation: AttestationPolicy::Local,
    };
    let err = HttpEnclave::connect(&cfg, AppEnv::Production)
        .await
        .err()
        .unwrap();
    assert!(matches!(err, EnclaveError::LocalRefusedInProduction));
}

#[tokio::test]
async fn http_enclave_pins_key_and_runs_session_combine_and_refresh() {
    let srv = start_mock_enclave(false).await;
    let cfg = EnclaveConfig {
        url: format!("http://{}", srv.addr),
        attestation: AttestationPolicy::Local,
    };

    let nitro_cfg = EnclaveConfig {
        url: cfg.url.clone(),
        attestation: AttestationPolicy::Nitro(None),
    };
    let err = HttpEnclave::connect(&nitro_cfg, AppEnv::Development)
        .await
        .err()
        .unwrap();
    assert!(matches!(
        err,
        EnclaveError::Attestation(AttestationError::PolicyMismatch)
    ));

    let client = HttpEnclave::connect(&cfg, AppEnv::Development)
        .await
        .unwrap();
    assert_eq!(client.verifying_key().key_id(), srv.keys.active().key_id());

    let room_id = RoomId::generate();
    let now = UnixSeconds::now();
    let opened = client
        .create_session(&SessionSpec {
            room_id,
            side: Side::Seeker,
            level: VerificationLevel::all_checks(),
            room_expires_at: UnixSeconds(now.0 + 7 * 86_400),
        })
        .await
        .unwrap();
    assert!(opened.expires_at > now);

    let tok_seeker = sample_token(srv.keys.active(), room_id, Side::Seeker);
    let tok_tutor = sample_token(srv.keys.active(), room_id, Side::Tutor);
    let (combined, payload) = client
        .combine_verified(&CombineInput {
            token_a: tok_seeker,
            token_b: tok_tutor,
            disclosures: Disclosures::NONE,
        })
        .await
        .unwrap();
    assert!(!combined.held);
    assert_eq!(payload.room_id, room_id);
    let match_token = combined.match_token.as_ref().unwrap();

    let (refreshed, refreshed_payload) = client
        .refresh_verified(match_token, UnixSeconds::now())
        .await
        .unwrap();
    assert_eq!(refreshed_payload.room_id, room_id);
    assert!(
        refreshed
            .verify(client.verifying_key(), UnixSeconds::now())
            .is_ok()
    );
}

#[tokio::test]
async fn http_enclave_rejects_tampered_match_token_from_server() {
    let srv = start_mock_enclave(true).await;
    let cfg = EnclaveConfig {
        url: format!("http://{}", srv.addr),
        attestation: AttestationPolicy::Local,
    };
    let client = HttpEnclave::connect(&cfg, AppEnv::Development)
        .await
        .unwrap();
    let room_id = RoomId::generate();
    let tok_seeker = sample_token(srv.keys.active(), room_id, Side::Seeker);
    let tok_tutor = sample_token(srv.keys.active(), room_id, Side::Tutor);
    let err = client
        .combine(&CombineInput {
            token_a: tok_seeker,
            token_b: tok_tutor,
            disclosures: Disclosures::NONE,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, EnclaveError::Token(_)));
}

use std::net::SocketAddr;
use std::sync::Arc;

use app::agent::AgentConfig;
use app::config::{AppEnv, EnclaveConfig};
use app::enclave::{EnclaveClient, HttpEnclave};
use app::rooms::{
    EngineCompute, ProposalTerms, RoomStore, SeekerInput, Side, Submission, TutorInput,
    VerificationLevel,
};
use enclave::{
    AttestationNonce, AttestationPolicy, CheckStatus, CoarsePartyInput, CredentialChecks,
    DEFAULT_MATCH_TTL_SECS, DisclosureChoice, Disclosures, EnclaveKeys, FakeProvider, KeyRing,
    MatchToken, PartyConstraints, PartyHeader, PartyToken, RoomId as EnclaveRoomId, Secret,
    SessionSpec, SessionStore, Side as EnclaveSide, TOKEN_VERSION, UnixSeconds,
    VerificationLevel as EnclaveLevel, combine, refresh,
};
use engine::{
    AgeBand, AnxietyBand, CheckKind, DimensionScore, DimensionScores, DistrictBand, FeeBand,
    GoalTrack, LearnerArchetype, LearnerProfile, Modality, PUBLISHED_WEIGHTS, SeekerConstraints,
    SlotMask, TutorArchetype, TutorConstraints, Won, WtcBand,
};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, header};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::net::TcpListener;

const SECRET_BUDGET_WON: i64 = 93_000;
const SECRET_FLOOR_WON: i64 = 67_000;

struct TestApp {
    base_url: String,
    _task: tokio::task::JoinHandle<()>,
}

async fn start_app(
    pool: PgPool,
    enclave: Option<Arc<dyn EnclaveClient>>,
    enclave_origin: String,
) -> TestApp {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let router = app::http::router_with_config(
        pool,
        AgentConfig {
            public_origin: base_url.clone(),
            enclave_origin,
            allow_loopback_push_for_tests: false,
        },
        enclave,
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    TestApp {
        base_url,
        _task: task,
    }
}

struct MockEnclave {
    addr: SocketAddr,
    keys: Arc<KeyRing>,
    _task: tokio::task::JoinHandle<()>,
}

async fn start_mock_enclave() -> MockEnclave {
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
                            let v: Value = serde_json::from_slice(&body).unwrap();
                            let spec = SessionSpec {
                                room_id: serde_json::from_value(v["room_id"].clone()).unwrap(),
                                side: serde_json::from_value(v["side"].clone()).unwrap(),
                                level: serde_json::from_value(v["level"].clone()).unwrap(),
                                room_expires_at: serde_json::from_value(
                                    v["room_expires_at"].clone(),
                                )
                                .unwrap(),
                            };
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
                            let out =
                                combine(&keys, &ta, &tb, disclosures, DEFAULT_MATCH_TTL_SECS, now)
                                    .unwrap();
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

struct HttpRes {
    status: StatusCode,
    headers: hyper::HeaderMap,
    body: String,
}

async fn http_req(base_url: &str, method: Method, path: &str, json_body: Option<Value>) -> HttpRes {
    let client: Client<HttpConnector, Full<Bytes>> =
        Client::builder(TokioExecutor::new()).build_http();
    let uri = format!("{base_url}{path}");
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match json_body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Full::new(Bytes::from(serde_json::to_vec(&v).unwrap()))
        }
        None => Full::new(Bytes::new()),
    };
    let resp = client.request(builder.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    HttpRes {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

fn assert_web_security_headers(res: &HttpRes) {
    assert_eq!(
        res.headers
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        res.headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        res.headers
            .get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    let csp = res
        .headers
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .expect("CSP header present");
    assert!(csp.contains("default-src 'self'"), "csp={csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "csp={csp}");
}

fn sample_seeker_constraints(checks: CredentialChecks) -> SeekerConstraints {
    SeekerConstraints {
        max_budget_won: Won::new(SECRET_BUDGET_WON).unwrap(),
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
        slot_mask: SlotMask::from_slots(&[18, 19, 20, 42]).unwrap(),
        modality: Modality::Online,
        district_band: DistrictBand::GangnamSeocho,
        age_band: AgeBand::AdultExec,
        credential_checks: checks,
    }
}

fn sample_tutor_constraints(
    checks: CredentialChecks,
    open_edu_affiliated: bool,
) -> TutorConstraints {
    TutorConstraints {
        min_floor_won: Won::new(SECRET_FLOOR_WON).unwrap(),
        tutor_archetype: TutorArchetype::TypeCMentoring,
        supported_tracks: vec![GoalTrack::BusinessConversation, GoalTrack::Presentation],
        supported_age_bands: vec![AgeBand::AdultExec],
        slot_mask: SlotMask::from_slots(&[18, 19, 20, 42]).unwrap(),
        modality: Modality::Online,
        district_band: DistrictBand::GangnamSeocho,
        open_edu_affiliated,
        credential_checks: checks,
    }
}

async fn setup_agreed_room(
    pool: &PgPool,
    level: VerificationLevel,
    open_edu_affiliated: bool,
) -> app::rooms::Invite {
    let store = RoomStore::new(pool.clone(), Arc::new(EngineCompute::new()));
    let invite = store.create(&level).await.unwrap();
    let checks = match &level {
        VerificationLevel::SelfDeclared => CredentialChecks::NONE,
        VerificationLevel::Verified(set) => CredentialChecks {
            identity: if set.contains(&CheckKind::Identity) {
                CheckStatus::Clear
            } else {
                CheckStatus::NotChecked
            },
            business_registration: if set.contains(&CheckKind::BusinessRegistration) {
                CheckStatus::Clear
            } else {
                CheckStatus::NotChecked
            },
            personal_tutor_registration: if set.contains(&CheckKind::PersonalTutorRegistration) {
                CheckStatus::Clear
            } else {
                CheckStatus::NotChecked
            },
        },
    };
    let seeker = Submission::seeker(
        level.clone(),
        SeekerInput::new(sample_seeker_constraints(checks)),
    );
    let tutor = Submission::tutor(
        level.clone(),
        TutorInput::new(sample_tutor_constraints(checks, open_edu_affiliated)),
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
                slot_index: 19,
                duration_minutes: 50,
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
    invite
}

fn mint_party_token(
    keys: &EnclaveKeys,
    room_id: app::rooms::RoomId,
    side: EnclaveSide,
    level: &EnclaveLevel,
    checks: CredentialChecks,
    contact: &str,
    disclosure: DisclosureChoice,
) -> PartyToken {
    let constraints = match side {
        EnclaveSide::Seeker => PartyConstraints::Seeker(sample_seeker_constraints(checks)),
        EnclaveSide::Tutor => PartyConstraints::Tutor(sample_tutor_constraints(checks, true)),
    };
    let coarse = CoarsePartyInput::from_verified(constraints, &level.checks()).unwrap();
    let now = UnixSeconds::now();
    let header = PartyHeader {
        version: TOKEN_VERSION,
        room_id: EnclaveRoomId::from_bytes(*room_id.0.as_bytes()),
        side,
        level: level.clone(),
        issued_at: now,
        expires_at: now.checked_add_secs(3600).unwrap(),
    };
    PartyToken::seal(
        keys,
        &header,
        &coarse,
        &Secret::new(contact.to_owned()),
        disclosure,
    )
    .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn public_pages_static_assets_and_method_weights_render_with_security_headers(pool: PgPool) {
    let app = start_app(pool, None, "http://127.0.0.1:4000".to_owned()).await;

    let home = http_req(&app.base_url, Method::GET, "/", None).await;
    assert_eq!(home.status, StatusCode::OK);
    assert_web_security_headers(&home);
    assert!(home.body.contains("Phase 0"));
    assert!(home.body.contains("/method"));
    assert!(home.body.contains("/connect"));

    let connect = http_req(&app.base_url, Method::GET, "/connect", None).await;
    assert_eq!(connect.status, StatusCode::OK);
    assert_web_security_headers(&connect);
    assert!(connect.body.contains("/.well-known/agent-card.json"));
    assert!(connect.body.contains("/mcp"));
    assert!(connect.body.contains("/a2a"));

    let method = http_req(&app.base_url, Method::GET, "/method", None).await;
    assert_eq!(method.status, StatusCode::OK);
    assert_web_security_headers(&method);
    assert!(method.body.contains("open_edu_affiliated"));
    assert!(method.body.contains("0점"));
    assert!(method.body.contains("20,000원"));
    assert!(
        method
            .body
            .contains(&format!("{}점", PUBLISHED_WEIGHTS.goal_track_supported))
    );
    assert!(method.body.contains(&format!(
        "{} / {}",
        PUBLISHED_WEIGHTS.fee_strong_overlap, PUBLISHED_WEIGHTS.fee_tight_overlap
    )));
    assert!(
        method
            .body
            .contains(&format!("{}점", PUBLISHED_WEIGHTS.verification_verified))
    );

    let css = http_req(&app.base_url, Method::GET, "/static/room.css", None).await;
    assert_eq!(css.status, StatusCode::OK);
    assert_web_security_headers(&css);

    let js = http_req(&app.base_url, Method::GET, "/static/room.js", None).await;
    assert_eq!(js.status, StatusCode::OK);
    assert_web_security_headers(&js);

    let missing = http_req(&app.base_url, Method::GET, "/r/not-a-valid-token", None).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_web_security_headers(&missing);
}

#[sqlx::test(migrations = "../../migrations")]
async fn self_declared_web_consent_waiting_report_and_zero_leakage(pool: PgPool) {
    let invite = setup_agreed_room(&pool, VerificationLevel::SelfDeclared, true).await;
    let app = start_app(pool, None, "http://127.0.0.1:4000".to_owned()).await;
    let tok_s = invite.token_seeker.to_hex();
    let tok_t = invite.token_tutor.to_hex();
    let room_key = invite.key.to_hex();

    let consent_s = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_s}/consent"),
        None,
    )
    .await;
    assert_eq!(consent_s.status, StatusCode::OK);
    assert_web_security_headers(&consent_s);
    assert!(consent_s.body.contains("SELF_DECLARED"));
    assert!(consent_s.body.contains("오픈에듀 소속 튜터"));
    assert!(consent_s.body.contains("60,000원 ~ 80,000원"));
    assert!(consent_s.body.contains("매주 월요일 19:00 · 50분 · 온라인"));
    assert!(consent_s.body.contains("data-missing-key"));
    assert!(consent_s.body.contains("data-needs-key"));
    assert!(consent_s.body.contains("동의하고 진행하기"));
    assert!(consent_s.body.contains("거절 및 파기"));
    for secret in ["93000", "93,000", "67000", "67,000", room_key.as_str()] {
        assert!(!consent_s.body.contains(secret), "leaked {secret}");
    }

    let bad_key = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{tok_s}/consent"),
        Some(json!({ "room_key": "0".repeat(64) })),
    )
    .await;
    assert_eq!(bad_key.status, StatusCode::BAD_REQUEST);
    assert!(bad_key.body.contains("invalid_room_key"));

    let ok_s = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{tok_s}/consent"),
        Some(json!({ "room_key": room_key, "contact_channel": "kakao:seeker_only" })),
    )
    .await;
    assert_eq!(ok_s.status, StatusCode::OK);
    assert!(ok_s.body.contains(&format!("/r/{tok_s}/waiting")));

    let early_report = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_s}/report"),
        None,
    )
    .await;
    assert_eq!(early_report.status, StatusCode::SEE_OTHER);
    assert_eq!(
        early_report
            .headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("/r/{tok_s}/waiting").as_str())
    );

    let waiting_s = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_s}/waiting"),
        None,
    )
    .await;
    assert_eq!(waiting_s.status, StatusCode::OK);
    assert_web_security_headers(&waiting_s);
    assert!(waiting_s.body.contains("7일"));
    assert!(!waiting_s.body.contains("kakao:tutor_only"));

    let ok_t = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{tok_t}/consent"),
        Some(json!({ "room_key": invite.key.to_hex(), "contact_channel": "kakao:tutor_only" })),
    )
    .await;
    assert_eq!(ok_t.status, StatusCode::OK);
    assert!(ok_t.body.contains(&format!("/r/{tok_t}/report")));

    let report_s = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_s}/report"),
        None,
    )
    .await;
    assert_eq!(report_s.status, StatusCode::OK);
    assert_web_security_headers(&report_s);
    assert!(report_s.body.contains("CONNECTED"));
    assert!(report_s.body.contains("kakao:seeker_only"));
    assert!(report_s.body.contains("kakao:tutor_only"));
    assert!(report_s.body.contains("매주 월요일 19:00 · 50분 · 온라인"));
    for secret in [
        "93000",
        "93,000",
        "67000",
        "67,000",
        invite.key.to_hex().as_str(),
    ] {
        assert!(!report_s.body.contains(secret), "report leaked {secret}");
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn verified_enclave_flow_private_hold_disclose_and_match_token_refresh(pool: PgPool) {
    let mock = start_mock_enclave().await;
    let enclave_origin = format!("http://{}", mock.addr);
    let client = HttpEnclave::connect(
        &EnclaveConfig {
            url: enclave_origin.clone(),
            attestation: AttestationPolicy::Local,
        },
        AppEnv::Development,
    )
    .await
    .unwrap();
    let app = start_app(pool.clone(), Some(Arc::new(client)), enclave_origin.clone()).await;

    let level = VerificationLevel::verified([CheckKind::Identity, CheckKind::BusinessRegistration]);
    let enclave_level =
        EnclaveLevel::with_checks([CheckKind::Identity, CheckKind::BusinessRegistration]);
    let invite = setup_agreed_room(&pool, level, true).await;
    let tok_s = invite.token_seeker.to_hex();
    let tok_t = invite.token_tutor.to_hex();
    let room_key = invite.key.to_hex();

    let start_s = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{tok_s}/consent"),
        Some(json!({ "room_key": room_key })),
    )
    .await;
    assert_eq!(start_s.status, StatusCode::OK);
    let start_json: Value = serde_json::from_str(&start_s.body).unwrap();
    assert_eq!(start_json["status"], "ENCLAVE_REDIRECT");
    assert!(
        start_json["redirect_url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{enclave_origin}/s/"))
    );

    let ret_page = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_s}/return"),
        None,
    )
    .await;
    assert_eq!(ret_page.status, StatusCode::OK);
    assert_web_security_headers(&ret_page);
    assert!(ret_page.body.contains("data-return-no-key"));

    let clear_checks = CredentialChecks {
        identity: CheckStatus::Clear,
        business_registration: CheckStatus::Clear,
        personal_tutor_registration: CheckStatus::NotChecked,
    };
    let flagged_tutor_checks = CredentialChecks {
        identity: CheckStatus::Clear,
        business_registration: CheckStatus::Found,
        personal_tutor_registration: CheckStatus::NotChecked,
    };

    let seeker_pt = mint_party_token(
        mock.keys.active(),
        invite.room_id,
        EnclaveSide::Seeker,
        &enclave_level,
        clear_checks,
        "kakao:verified_seeker",
        DisclosureChoice::Hold,
    );
    let tutor_pt = mint_party_token(
        mock.keys.active(),
        invite.room_id,
        EnclaveSide::Tutor,
        &enclave_level,
        flagged_tutor_checks,
        "kakao:verified_tutor",
        DisclosureChoice::Hold,
    );

    let sub_s = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{tok_s}/verified-submit"),
        Some(json!({ "room_key": room_key, "party_token": seeker_pt.as_str() })),
    )
    .await;
    assert_eq!(sub_s.status, StatusCode::OK);
    assert!(sub_s.body.contains("WAITING"));

    let sub_t = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{tok_t}/verified-submit"),
        Some(json!({ "room_key": invite.key.to_hex(), "party_token": tutor_pt.as_str() })),
    )
    .await;
    assert_eq!(sub_t.status, StatusCode::OK);
    assert!(sub_t.body.contains("HELD"));

    let hold_tutor = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_t}/hold"),
        None,
    )
    .await;
    assert_eq!(hold_tutor.status, StatusCode::OK);
    assert_web_security_headers(&hold_tutor);
    assert!(hold_tutor.body.contains(r#"data-flagged="true""#));
    assert!(hold_tutor.body.contains("사업자등록 확인 필요"));

    let hold_seeker = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_s}/hold"),
        None,
    )
    .await;
    assert_eq!(hold_seeker.status, StatusCode::OK);
    assert_web_security_headers(&hold_seeker);
    assert!(hold_seeker.body.contains(r#"data-flagged="false""#));
    assert!(!hold_seeker.body.contains("사업자등록"));
    assert!(!hold_seeker.body.contains("개인과외"));
    assert!(!hold_seeker.body.contains("본인 확인 필요"));
    assert!(!hold_seeker.body.contains("kakao:verified_tutor"));

    let held_report = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_s}/report"),
        None,
    )
    .await;
    assert_eq!(held_report.status, StatusCode::SEE_OTHER);
    assert_eq!(
        held_report
            .headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("/r/{tok_s}/hold").as_str())
    );

    let disclose = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{tok_t}/disclose"),
        Some(json!({ "room_key": invite.key.to_hex() })),
    )
    .await;
    assert_eq!(disclose.status, StatusCode::OK);
    assert!(disclose.body.contains("CONNECTED"));

    let report = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_s}/report"),
        None,
    )
    .await;
    assert_eq!(report.status, StatusCode::OK);
    assert!(report.body.contains("kakao:verified_seeker"));
    assert!(report.body.contains("kakao:verified_tutor"));
    assert!(report.body.contains("MatchToken"));
    assert!(report.body.contains("사업자등록 확인 필요"));

    let refreshed = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{tok_s}/report/refresh"),
        None,
    )
    .await;
    assert_eq!(refreshed.status, StatusCode::OK);
    assert!(refreshed.body.contains(r#""ok":true"#));

    let post_connected_submit = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{tok_s}/verified-submit"),
        Some(json!({ "room_key": room_key, "party_token": seeker_pt.as_str() })),
    )
    .await;
    assert_eq!(post_connected_submit.status, StatusCode::CONFLICT);
    assert!(post_connected_submit.body.contains("invalid_state"));

    let store = RoomStore::new(pool.clone(), Arc::new(EngineCompute::new()));
    let early_level =
        VerificationLevel::verified([CheckKind::Identity, CheckKind::BusinessRegistration]);
    let early_invite = store.create(&early_level).await.unwrap();
    let early_tok_s = early_invite.token_seeker.to_hex();
    let early_key = early_invite.key.to_hex();
    let early_pt = mint_party_token(
        mock.keys.active(),
        early_invite.room_id,
        EnclaveSide::Seeker,
        &enclave_level,
        clear_checks,
        "kakao:early_seeker",
        DisclosureChoice::Hold,
    );

    let created_res = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{early_tok_s}/verified-submit"),
        Some(json!({ "room_key": early_key, "party_token": early_pt.as_str() })),
    )
    .await;
    assert_eq!(created_res.status, StatusCode::CONFLICT);
    assert!(created_res.body.contains("invalid_state"));

    store
        .submit(
            early_invite.room_id,
            Side::Seeker,
            &early_invite.token_seeker,
            &early_invite.key,
            &Submission::seeker(
                early_level.clone(),
                SeekerInput::new(sample_seeker_constraints(clear_checks)),
            ),
        )
        .await
        .unwrap();
    let waiting_partner_res = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{early_tok_s}/verified-submit"),
        Some(json!({ "room_key": early_key, "party_token": early_pt.as_str() })),
    )
    .await;
    assert_eq!(waiting_partner_res.status, StatusCode::CONFLICT);
    assert!(waiting_partner_res.body.contains("invalid_state"));

    store
        .submit(
            early_invite.room_id,
            Side::Tutor,
            &early_invite.token_tutor,
            &early_invite.key,
            &Submission::tutor(
                early_level,
                TutorInput::new(sample_tutor_constraints(clear_checks, true)),
            ),
        )
        .await
        .unwrap();
    let negotiating_res = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{early_tok_s}/verified-submit"),
        Some(json!({ "room_key": early_key, "party_token": early_pt.as_str() })),
    )
    .await;
    assert_eq!(negotiating_res.status, StatusCode::CONFLICT);
    assert!(negotiating_res.body.contains("invalid_state"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_held_room_and_expired_room_pages_preserve_privacy(pool: PgPool) {
    let store = RoomStore::new(pool.clone(), Arc::new(EngineCompute::new()));
    let level = VerificationLevel::verified([CheckKind::Identity, CheckKind::BusinessRegistration]);
    let held_invite = store.create(&level).await.unwrap();
    let clear = CredentialChecks {
        identity: CheckStatus::Clear,
        business_registration: CheckStatus::Clear,
        personal_tutor_registration: CheckStatus::NotChecked,
    };
    let flagged = CredentialChecks {
        identity: CheckStatus::Clear,
        business_registration: CheckStatus::Found,
        personal_tutor_registration: CheckStatus::NotChecked,
    };
    store
        .submit(
            held_invite.room_id,
            Side::Seeker,
            &held_invite.token_seeker,
            &held_invite.key,
            &Submission::seeker(
                level.clone(),
                SeekerInput::new(sample_seeker_constraints(clear)),
            ),
        )
        .await
        .unwrap();
    store
        .submit(
            held_invite.room_id,
            Side::Tutor,
            &held_invite.token_tutor,
            &held_invite.key,
            &Submission::tutor(
                level.clone(),
                TutorInput::new(sample_tutor_constraints(flagged, false)),
            ),
        )
        .await
        .unwrap();

    let app = start_app(pool.clone(), None, "http://127.0.0.1:4000".to_owned()).await;
    let tok_t = held_invite.token_tutor.to_hex();
    let tok_s = held_invite.token_seeker.to_hex();

    let tutor_hold = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_t}/hold"),
        None,
    )
    .await;
    assert_eq!(tutor_hold.status, StatusCode::OK);
    assert!(tutor_hold.body.contains("사업자등록 확인 필요"));

    let seeker_hold = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{tok_s}/hold"),
        None,
    )
    .await;
    assert_eq!(seeker_hold.status, StatusCode::OK);
    assert!(!seeker_hold.body.contains("사업자등록"));
    assert!(!seeker_hold.body.contains("본인 확인 필요"));

    let exp_invite = setup_agreed_room(&pool, VerificationLevel::SelfDeclared, false).await;
    sqlx::query("UPDATE match_rooms SET created_at = now() - interval '8 days' WHERE id = $1")
        .bind(exp_invite.room_id.0)
        .execute(&pool)
        .await
        .unwrap();

    let exp_page = http_req(
        &app.base_url,
        Method::GET,
        &format!("/r/{}", exp_invite.token_seeker.to_hex()),
        None,
    )
    .await;
    assert_eq!(exp_page.status, StatusCode::OK);
    assert_web_security_headers(&exp_page);
    assert!(exp_page.body.contains("EXPIRED"));
    assert!(exp_page.body.contains("만료"));
    for secret in ["93000", "93,000", "67000", "67,000"] {
        assert!(!exp_page.body.contains(secret));
    }

    let dec_invite = setup_agreed_room(&pool, VerificationLevel::SelfDeclared, false).await;
    let dec_tok = dec_invite.token_seeker.to_hex();
    let dec_post = http_req(
        &app.base_url,
        Method::POST,
        &format!("/r/{dec_tok}/decline"),
        None,
    )
    .await;
    assert_eq!(dec_post.status, StatusCode::OK);
    assert!(dec_post.body.contains("DECLINED"));

    let dec_page = http_req(&app.base_url, Method::GET, &format!("/r/{dec_tok}"), None).await;
    assert_eq!(dec_page.status, StatusCode::OK);
    assert_web_security_headers(&dec_page);
    assert!(dec_page.body.contains("DECLINED"));
}

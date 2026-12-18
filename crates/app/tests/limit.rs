use std::io;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use app::agent::AgentConfig;
use app::agent::oauth::pkce_s256_challenge;
use app::config::{AppEnv, DEFAULT_ENCLAVE_DAILY_CAP, EnclaveConfig};
use app::enclave::{EnclaveClient, HttpEnclave};
use app::http::HttpHardening;
use app::http::funnel::{HSTS_VALUE, TrustedProxies};
use app::http::limit::{RateLimitConfig, RateLimiter};
use app::http::pay::PayState;
use app::payments::fake::FakeGateway;
use app::rooms::{
    EngineCompute, ProposalTerms, RoomStore, SeekerInput, Side, Submission, TutorInput,
    VerificationLevel,
};
use enclave::{
    AttestationNonce, AttestationPolicy, CheckStatus, CredentialChecks, EnclaveKeys, FakeProvider,
    KeyRing, SessionSpec, SessionStore, UnixSeconds,
};
use engine::{
    AgeBand, AnxietyBand, CheckKind, DimensionScore, DimensionScores, DistrictBand, FeeBand,
    GoalTrack, LearnerArchetype, LearnerProfile, Modality, SeekerConstraints, SlotMask,
    TutorArchetype, TutorConstraints, Won, WtcBand,
};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{HeaderMap, Method, Request, Response, StatusCode, Uri, header};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::net::TcpListener;
use tracing_subscriber::fmt::MakeWriter;
use uuid::Uuid;

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl LogBuf {
    fn contents(&self) -> String {
        let guard = self.0.lock().unwrap();
        String::from_utf8_lossy(&guard).into_owned()
    }

    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

fn global_log_buf() -> &'static LogBuf {
    static BUF: OnceLock<LogBuf> = OnceLock::new();
    BUF.get_or_init(|| {
        let buf = LogBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(buf.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buf
    })
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogBuf {
    type Writer = LogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogWriter(Arc::clone(&self.0))
    }
}

struct TestServer {
    origin: String,
    client: Client<HttpConnector, Full<Bytes>>,
    _task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start(
        pool: PgPool,
        trusted_proxies: TrustedProxies,
        rate_limiter: Arc<RateLimiter>,
        enclave: Option<Arc<dyn EnclaveClient>>,
        public_origin_override: Option<String>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");
        let effective_origin = public_origin_override.unwrap_or_else(|| origin.clone());
        let cfg = AgentConfig {
            public_origin: effective_origin.clone(),
            enclave_origin: "http://127.0.0.1:4000".to_owned(),
            allow_loopback_push_for_tests: false,
        };
        let pay_state = PayState {
            pool: pool.clone(),
            gateway: Arc::new(FakeGateway::new(pool.clone(), "test-webhook-secret")),
            trial_deposit_won: 20_000,
        };
        let hardening = HttpHardening {
            trusted_proxies,
            rate_limiter,
            public_origin: Some(effective_origin),
        };
        let router =
            app::http::router_with_hardening(pool, cfg, enclave, Some(pay_state), hardening);
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        Self {
            origin,
            client,
            _task: task,
        }
    }

    async fn get(&self, path: &str, extra_headers: &[(&str, &str)]) -> (u16, HeaderMap, String) {
        let uri: Uri = format!("{}{path}", self.origin).parse().unwrap();
        let mut builder = Request::builder().method(Method::GET).uri(uri);
        for (k, v) in extra_headers {
            builder = builder.header(*k, *v);
        }
        let resp = self
            .client
            .request(builder.body(Full::new(Bytes::new())).unwrap())
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn post_json(
        &self,
        path: &str,
        bearer: Option<&str>,
        extra_headers: &[(&str, &str)],
        body: &Value,
    ) -> (u16, HeaderMap, Value) {
        let uri: Uri = format!("{}{path}", self.origin).parse().unwrap();
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(tok) = bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
        }
        for (k, v) in extra_headers {
            builder = builder.header(*k, *v);
        }
        let resp = self
            .client
            .request(
                builder
                    .body(Full::new(Bytes::from(serde_json::to_vec(body).unwrap())))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, parsed)
    }

    async fn register_and_mint_token(&self, role: &str) -> (Uuid, String, String) {
        let redirect_uri = "https://client.example.com/callback";
        let (status, _, reg) = self
            .post_json(
                "/oauth/register",
                None,
                &[],
                &json!({ "redirect_uris": [redirect_uri], "role": role }),
            )
            .await;
        assert_eq!(status, 201, "register failed: {reg}");
        let client_id = reg["client_id"].as_str().unwrap().to_owned();
        let client_secret = reg["client_secret"].as_str().unwrap().to_owned();
        let principal_id = Uuid::parse_str(reg["principal_id"].as_str().unwrap()).unwrap();

        let verifier = format!(
            "verifier_{}_0123456789abcdef0123456789",
            principal_id.simple()
        );
        let challenge = pkce_s256_challenge(&verifier);

        let (status, _, auth) = self
            .post_json(
                "/oauth/authorize",
                None,
                &[],
                &json!({
                    "response_type": "code",
                    "client_id": client_id,
                    "client_secret": client_secret,
                    "redirect_uri": redirect_uri,
                    "code_challenge": challenge,
                    "code_challenge_method": "S256"
                }),
            )
            .await;
        assert_eq!(status, 200, "authorize failed: {auth}");
        let code = auth["code"].as_str().unwrap().to_owned();

        let (status, _, tok) = self
            .post_json(
                "/oauth/token",
                None,
                &[],
                &json!({
                    "grant_type": "authorization_code",
                    "code": code,
                    "client_id": client_id,
                    "client_secret": client_secret,
                    "redirect_uri": redirect_uri,
                    "code_verifier": verifier
                }),
            )
            .await;
        assert_eq!(status, 200, "token failed: {tok}");
        let access_token = tok["access_token"].as_str().unwrap().to_owned();
        (principal_id, client_id, access_token)
    }
}

fn open_room_a2a(tutor_id: Uuid, id: usize) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id.to_string(),
        "method": "message/send",
        "params": {
            "skill": "open_match_room",
            "arguments": {
                "tutor_id": tutor_id,
                "verification_level": "SELF_DECLARED"
            }
        }
    })
}

fn open_room_mcp(tutor_id: Uuid, id: usize) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": "open_match_room",
            "arguments": {
                "tutor_id": tutor_id,
                "verification_level": "SELF_DECLARED"
            }
        }
    })
}

async fn start_mock_enclave() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let (addr, task, _) = start_mock_enclave_with_toggle().await;
    (addr, task)
}

async fn start_mock_enclave_with_toggle()
-> (SocketAddr, tokio::task::JoinHandle<()>, Arc<AtomicBool>) {
    let fail_sessions = Arc::new(AtomicBool::new(false));
    let keys = Arc::new(KeyRing::single(EnclaveKeys::ephemeral()));
    let sessions = Arc::new(SessionStore::new(
        Arc::new(FakeProvider::new()),
        SessionStore::DEFAULT_LIMITS,
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fail_flag = Arc::clone(&fail_sessions);
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let keys = Arc::clone(&keys);
            let sessions = Arc::clone(&sessions);
            let fail_flag = Arc::clone(&fail_flag);
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let keys = Arc::clone(&keys);
                    let sessions = Arc::clone(&sessions);
                    let fail_flag = Arc::clone(&fail_flag);
                    async move {
                        let method = req.method().clone();
                        let path = req.uri().path().to_owned();
                        let query = req.uri().query().map(str::to_owned);
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        let now = UnixSeconds::now();
                        let (status, payload) = if method == Method::GET
                            && path == "/v1/attestation"
                        {
                            let nonce = query
                                .as_deref()
                                .and_then(|q| q.strip_prefix("nonce="))
                                .and_then(AttestationNonce::parse_hex)
                                .unwrap();
                            let doc = keys.active().attest_local(&nonce, now);
                            (StatusCode::OK, serde_json::to_vec(&doc).unwrap())
                        } else if method == Method::POST && path == "/v1/sessions" {
                            if fail_flag.load(Ordering::Relaxed) {
                                (
                                    StatusCode::SERVICE_UNAVAILABLE,
                                    serde_json::to_vec(&json!({ "error": "unavailable" })).unwrap(),
                                )
                            } else {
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
                                (
                                    StatusCode::CREATED,
                                    serde_json::to_vec(
                                        &json!({ "session_id": sid, "expires_at": exp }),
                                    )
                                    .unwrap(),
                                )
                            }
                        } else {
                            (
                                StatusCode::NOT_FOUND,
                                serde_json::to_vec(&json!({ "error": "not_found" })).unwrap(),
                            )
                        };
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(status)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Full::new(Bytes::from(payload)))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (addr, task, fail_sessions)
}

async fn setup_agreed_room(pool: &PgPool, level: VerificationLevel) -> app::rooms::Invite {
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
            business_registration: CheckStatus::NotChecked,
            personal_tutor_registration: CheckStatus::NotChecked,
        },
    };
    let seeker = Submission::seeker(
        level.clone(),
        SeekerInput::new(SeekerConstraints {
            max_budget_won: Won::new(80_000).unwrap(),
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
            slot_mask: SlotMask::from_slots(&[18, 19, 20]).unwrap(),
            modality: Modality::Online,
            district_band: DistrictBand::GangnamSeocho,
            age_band: AgeBand::AdultExec,
            credential_checks: checks,
        }),
    );
    let tutor = Submission::tutor(
        level,
        TutorInput::new(TutorConstraints {
            min_floor_won: Won::new(60_000).unwrap(),
            tutor_archetype: TutorArchetype::TypeCMentoring,
            supported_tracks: vec![GoalTrack::BusinessConversation],
            supported_age_bands: vec![AgeBand::AdultExec],
            slot_mask: SlotMask::from_slots(&[18, 19, 20]).unwrap(),
            modality: Modality::Online,
            district_band: DistrictBand::GangnamSeocho,
            open_edu_affiliated: true,
            credential_checks: checks,
        }),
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

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn room_creation_burst_returns_429_on_request_11_with_zero_ip_or_token_in_logs(pool: PgPool) {
    let logs = global_log_buf();
    logs.clear();

    let srv = TestServer::start(
        pool,
        TrustedProxies::empty(),
        Arc::new(RateLimiter::new(DEFAULT_ENCLAVE_DAILY_CAP)),
        None,
        None,
    )
    .await;
    let (tutor_id, _, _) = srv.register_and_mint_token("tutor").await;
    let (_, _, seeker_tok) = srv.register_and_mint_token("seeker").await;

    for i in 1..=10 {
        let (status, _, body) = srv
            .post_json("/a2a", Some(&seeker_tok), &[], &open_room_a2a(tutor_id, i))
            .await;
        assert_eq!(status, 200, "request {i} failed: {body}");
    }

    let (status, headers, body) = srv
        .post_json("/a2a", Some(&seeker_tok), &[], &open_room_a2a(tutor_id, 11))
        .await;
    assert_eq!(status, 429);
    assert_eq!(body["error"], "rate_limited");
    assert_eq!(body["limit_url"], "/limited?kind=room");
    assert!(headers.contains_key(header::RETRY_AFTER));

    let (mcp_status, _, mcp_body) = srv
        .post_json("/mcp", Some(&seeker_tok), &[], &open_room_mcp(tutor_id, 12))
        .await;
    assert_eq!(mcp_status, 429);
    assert_eq!(mcp_body["error"], "rate_limited");

    let captured = logs.contents();
    assert!(
        captured.contains("rate limited route=/a2a"),
        "expected route log, got: {captured}"
    );
    assert!(
        captured.contains("rate limited route=/mcp"),
        "expected mcp route log, got: {captured}"
    );
    assert!(
        !captured.contains("127.0.0.1"),
        "IP leaked in log: {captured}"
    );
    assert!(
        !captured.contains(&seeker_tok),
        "token leaked in log: {captured}"
    );
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn spoofed_xff_ignored_from_untrusted_ip_and_trusted_proxy_cidr_honored(pool: PgPool) {
    let untrusted_srv = TestServer::start(
        pool.clone(),
        TrustedProxies::empty(),
        Arc::new(RateLimiter::new(DEFAULT_ENCLAVE_DAILY_CAP)),
        None,
        None,
    )
    .await;
    let (tutor_id, _, _) = untrusted_srv.register_and_mint_token("tutor").await;
    let (_, _, seeker_a) = untrusted_srv.register_and_mint_token("seeker").await;
    let (_, _, seeker_b) = untrusted_srv.register_and_mint_token("seeker").await;

    for i in 1..=10 {
        let spoofed = format!("198.51.100.{i}");
        let tok = if i <= 5 { &seeker_a } else { &seeker_b };
        let (status, _, _) = untrusted_srv
            .post_json(
                "/a2a",
                Some(tok),
                &[("x-forwarded-for", &spoofed)],
                &open_room_a2a(tutor_id, i),
            )
            .await;
        assert_eq!(status, 200);
    }
    let (status, _, _) = untrusted_srv
        .post_json(
            "/a2a",
            Some(&seeker_b),
            &[("x-forwarded-for", "198.51.100.99")],
            &open_room_a2a(tutor_id, 11),
        )
        .await;
    assert_eq!(
        status, 429,
        "spoofed X-Forwarded-For must be ignored from untrusted peer IP"
    );

    let trusted_srv = TestServer::start(
        pool,
        TrustedProxies::parse("127.0.0.1/32").unwrap(),
        Arc::new(RateLimiter::new(DEFAULT_ENCLAVE_DAILY_CAP)),
        None,
        None,
    )
    .await;
    let (_, _, seeker_c) = trusted_srv.register_and_mint_token("seeker").await;
    let (_, _, seeker_d) = trusted_srv.register_and_mint_token("seeker").await;

    for i in 1..=10 {
        let (status, _, _) = trusted_srv
            .post_json(
                "/a2a",
                Some(&seeker_c),
                &[("x-forwarded-for", "203.0.113.10")],
                &open_room_a2a(tutor_id, i),
            )
            .await;
        assert_eq!(status, 200);
    }
    let (status_same_ip, _, _) = trusted_srv
        .post_json(
            "/a2a",
            Some(&seeker_d),
            &[("x-forwarded-for", "203.0.113.10")],
            &open_room_a2a(tutor_id, 11),
        )
        .await;
    assert_eq!(status_same_ip, 429);

    let (status_same_client_new_ip, _, _) = trusted_srv
        .post_json(
            "/a2a",
            Some(&seeker_c),
            &[("x-forwarded-for", "203.0.113.11")],
            &open_room_a2a(tutor_id, 12),
        )
        .await;
    assert_eq!(
        status_same_client_new_ip, 429,
        "per-OAuth-client cap must hold across different forwarded IPs"
    );

    let (status_new_client_and_ip, _, _) = trusted_srv
        .post_json(
            "/a2a",
            Some(&seeker_d),
            &[("x-forwarded-for", "203.0.113.11")],
            &open_room_a2a(tutor_id, 13),
        )
        .await;
    assert_eq!(status_new_client_and_ip, 200);
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn burst_cap_and_enclave_daily_cap_enforce_limits_and_redirect_browser(pool: PgPool) {
    let (enclave_addr, _enclave_task) = start_mock_enclave().await;
    let enclave_url = format!("http://{enclave_addr}");
    let enclave_client = HttpEnclave::connect(
        &EnclaveConfig {
            url: enclave_url,
            attestation: AttestationPolicy::Local,
        },
        AppEnv::Development,
    )
    .await
    .unwrap();

    let mut cfg = RateLimitConfig::with_daily_cap(1);
    cfg.agent_burst_per_ip = 2;
    cfg.agent_burst_per_client = 2;
    let limiter = Arc::new(RateLimiter::with_config(cfg, Arc::new(Instant::now)));

    let srv = TestServer::start(
        pool.clone(),
        TrustedProxies::empty(),
        limiter,
        Some(Arc::new(enclave_client)),
        None,
    )
    .await;

    let (_, _, seeker_tok) = srv.register_and_mint_token("seeker").await;
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });
    assert_eq!(
        srv.post_json("/mcp", Some(&seeker_tok), &[], &ping).await.0,
        200
    );
    assert_eq!(
        srv.post_json("/mcp", Some(&seeker_tok), &[], &ping).await.0,
        200
    );
    let (burst_status, _, burst_body) = srv.post_json("/mcp", Some(&seeker_tok), &[], &ping).await;
    assert_eq!(burst_status, 429);
    assert_eq!(burst_body["error"], "rate_limited");

    let invite = setup_agreed_room(&pool, VerificationLevel::verified([CheckKind::Identity])).await;
    let tok_s = invite.token_seeker.to_hex();
    let tok_t = invite.token_tutor.to_hex();
    let key = invite.key.to_hex();

    let (first_status, _, first_body) = srv
        .post_json(
            &format!("/r/{tok_s}/consent"),
            None,
            &[("origin", &srv.origin)],
            &json!({ "room_key": key }),
        )
        .await;
    assert_eq!(
        first_status, 200,
        "first enclave session failed: {first_body}"
    );
    assert_eq!(first_body["status"], "ENCLAVE_REDIRECT");

    let (second_status, _, second_body) = srv
        .post_json(
            &format!("/r/{tok_t}/consent"),
            None,
            &[("origin", &srv.origin)],
            &json!({ "room_key": invite.key.to_hex() }),
        )
        .await;
    assert_eq!(second_status, 429);
    assert_eq!(second_body["error"], "daily_cap_reached");
    assert_eq!(second_body["limit_url"], "/limited?kind=cap");

    let (page_status, page_headers, _) = srv.get(&format!("/r/{tok_t}/consent"), &[]).await;
    assert_eq!(page_status, 303);
    assert_eq!(
        page_headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/limited?kind=cap")
    );
}

async fn open_and_agree_agent_room(
    srv: &TestServer,
    pool: &PgPool,
    seeker_tok: &str,
    tutor_id: Uuid,
    level: VerificationLevel,
) -> (Uuid, Uuid, String, String) {
    let level_str = level.to_string();
    let (status, _, body) = srv
        .post_json(
            "/a2a",
            Some(seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "open",
                "method": "message/send",
                "params": {
                    "skill": "open_match_room",
                    "arguments": {
                        "tutor_id": tutor_id,
                        "verification_level": level_str
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "open_match_room failed: {body}");
    let invite_data = &body["result"]["artifacts"][0]["parts"][0]["data"];
    let room_id = Uuid::parse_str(invite_data["room_id"].as_str().unwrap()).unwrap();
    let task_id = Uuid::parse_str(invite_data["task_id"].as_str().unwrap()).unwrap();
    let room_key_hex = invite_data["room_key"].as_str().unwrap().to_owned();
    let seeker_part_hex = invite_data["participant_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let tutor_part_hex = invite_data["tutor_token"].as_str().unwrap().to_owned();

    let key = app::rooms::RoomKey::parse(&room_key_hex).unwrap();
    let seeker_part = app::rooms::ParticipantToken::parse(&seeker_part_hex).unwrap();
    let tutor_part = app::rooms::ParticipantToken::parse(&tutor_part_hex).unwrap();

    let store = RoomStore::new(pool.clone(), Arc::new(EngineCompute::new()));
    let checks = match &level {
        VerificationLevel::SelfDeclared => CredentialChecks::NONE,
        VerificationLevel::Verified(set) => CredentialChecks {
            identity: if set.contains(&CheckKind::Identity) {
                CheckStatus::Clear
            } else {
                CheckStatus::NotChecked
            },
            business_registration: CheckStatus::NotChecked,
            personal_tutor_registration: CheckStatus::NotChecked,
        },
    };
    let seeker = Submission::seeker(
        level.clone(),
        SeekerInput::new(SeekerConstraints {
            max_budget_won: Won::new(80_000).unwrap(),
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
            slot_mask: SlotMask::from_slots(&[18, 19, 20]).unwrap(),
            modality: Modality::Online,
            district_band: DistrictBand::GangnamSeocho,
            age_band: AgeBand::AdultExec,
            credential_checks: checks,
        }),
    );
    let tutor = Submission::tutor(
        level,
        TutorInput::new(TutorConstraints {
            min_floor_won: Won::new(60_000).unwrap(),
            tutor_archetype: TutorArchetype::TypeCMentoring,
            supported_tracks: vec![GoalTrack::BusinessConversation],
            supported_age_bands: vec![AgeBand::AdultExec],
            slot_mask: SlotMask::from_slots(&[18, 19, 20]).unwrap(),
            modality: Modality::Online,
            district_band: DistrictBand::GangnamSeocho,
            open_edu_affiliated: true,
            credential_checks: checks,
        }),
    );
    store
        .submit(
            app::rooms::RoomId(room_id),
            Side::Seeker,
            &seeker_part,
            &key,
            &seeker,
        )
        .await
        .unwrap();
    store
        .submit(
            app::rooms::RoomId(room_id),
            Side::Tutor,
            &tutor_part,
            &key,
            &tutor,
        )
        .await
        .unwrap();
    store
        .propose(
            app::rooms::RoomId(room_id),
            Side::Seeker,
            &seeker_part,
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
        .accept(app::rooms::RoomId(room_id), Side::Tutor, &tutor_part)
        .await
        .unwrap();

    (room_id, task_id, seeker_part_hex, room_key_hex)
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn agent_consent_enforces_enclave_daily_and_per_ip_caps_and_spares_self_declared(
    pool: PgPool,
) {
    let logs = global_log_buf();
    logs.clear();

    let (enclave_addr, _enclave_task, fail_sessions) = start_mock_enclave_with_toggle().await;
    let enclave_client = Arc::new(
        HttpEnclave::connect(
            &EnclaveConfig {
                url: format!("http://{enclave_addr}"),
                attestation: AttestationPolicy::Local,
            },
            AppEnv::Development,
        )
        .await
        .unwrap(),
    );

    let daily_limiter = Arc::new(RateLimiter::new(2));
    let srv = TestServer::start(
        pool.clone(),
        TrustedProxies::empty(),
        daily_limiter,
        Some(enclave_client.clone()),
        None,
    )
    .await;

    let (tutor_id, _, _) = srv.register_and_mint_token("tutor").await;
    let (_, _, seeker_tok) = srv.register_and_mint_token("seeker").await;

    let (verified_room, verified_task, verified_part, verified_key) = open_and_agree_agent_room(
        &srv,
        &pool,
        &seeker_tok,
        tutor_id,
        VerificationLevel::verified([CheckKind::Identity]),
    )
    .await;
    let (self_room, self_task, self_part, self_key) = open_and_agree_agent_room(
        &srv,
        &pool,
        &seeker_tok,
        tutor_id,
        VerificationLevel::SelfDeclared,
    )
    .await;

    let (bad_status, _, _) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "bad-tok",
                "method": "message/send",
                "params": {
                    "skill": "request_human_consent",
                    "arguments": {
                        "task_id": verified_task,
                        "participant_token": "00".repeat(32)
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        bad_status, 403,
        "invalid participant_token must fail without burning enclave cap"
    );

    let (a2a_ok_status, _, a2a_ok_body) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "c1",
                "method": "message/send",
                "params": {
                    "skill": "request_human_consent",
                    "arguments": {
                        "task_id": verified_task,
                        "participant_token": verified_part,
                        "room_key": verified_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        a2a_ok_status, 200,
        "first /a2a consent failed: {a2a_ok_body}"
    );
    assert!(
        a2a_ok_body["result"]["status"]["handoffUrl"]
            .as_str()
            .is_some_and(|u| u.starts_with("http://127.0.0.1:4000/s/")),
        "expected enclave URL, got: {a2a_ok_body}"
    );

    let (mcp_ok_status, _, mcp_ok_body) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "request_human_consent",
                    "arguments": {
                        "room_id": verified_room,
                        "participant_token": verified_part,
                        "room_key": verified_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        mcp_ok_status, 200,
        "second /mcp consent failed: {mcp_ok_body}"
    );
    assert!(
        mcp_ok_body["result"]["structuredContent"]["enclave_handoff_url"]
            .as_str()
            .is_some_and(|u| u.starts_with("http://127.0.0.1:4000/s/")),
        "expected enclave URL on /mcp, got: {mcp_ok_body}"
    );

    let (a2a_cap_status, a2a_cap_headers, a2a_cap_body) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "c3",
                "method": "message/send",
                "params": {
                    "skill": "verify_and_handoff",
                    "arguments": {
                        "task_id": verified_task,
                        "participant_token": verified_part
                    }
                }
            }),
        )
        .await;
    assert_eq!(a2a_cap_status, 429);
    assert_eq!(a2a_cap_body["error"], "daily_cap_reached");
    assert_eq!(a2a_cap_body["limit_url"], "/limited?kind=cap");
    assert!(a2a_cap_headers.contains_key(header::RETRY_AFTER));

    let (a2a_stream_status, _, a2a_stream_body) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "c3-stream",
                "method": "message/stream",
                "params": {
                    "skill": "request_human_consent",
                    "arguments": {
                        "room_id": verified_room,
                        "participant_token": verified_part
                    }
                }
            }),
        )
        .await;
    assert_eq!(a2a_stream_status, 429);
    assert_eq!(a2a_stream_body["error"], "daily_cap_reached");

    let (mcp_cap_status, mcp_cap_headers, mcp_cap_body) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "request_human_consent",
                    "arguments": {
                        "room_id": verified_room,
                        "participant_token": verified_part
                    }
                }
            }),
        )
        .await;
    assert_eq!(mcp_cap_status, 429);
    assert_eq!(mcp_cap_body["error"], "daily_cap_reached");
    assert_eq!(mcp_cap_body["limit_url"], "/limited?kind=cap");
    assert!(mcp_cap_headers.contains_key(header::RETRY_AFTER));

    let (self_a2a_status, _, self_a2a_body) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "self-a2a",
                "method": "message/send",
                "params": {
                    "skill": "request_human_consent",
                    "arguments": {
                        "task_id": self_task,
                        "participant_token": self_part,
                        "room_key": self_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        self_a2a_status, 200,
        "SELF_DECLARED room over /a2a must stay unaffected by daily_cap_reached: {self_a2a_body}"
    );

    let (self_mcp_status, _, self_mcp_body) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "request_human_consent",
                    "arguments": {
                        "room_id": self_room,
                        "participant_token": self_part,
                        "room_key": self_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        self_mcp_status, 200,
        "SELF_DECLARED room over /mcp must stay unaffected by daily_cap_reached: {self_mcp_body}"
    );

    let mut per_ip_cfg = RateLimitConfig::with_daily_cap(100);
    per_ip_cfg.enclave_sessions_per_ip = 1;
    let per_ip_srv = TestServer::start(
        pool.clone(),
        TrustedProxies::empty(),
        Arc::new(RateLimiter::with_config(per_ip_cfg, Arc::new(Instant::now))),
        Some(enclave_client.clone()),
        None,
    )
    .await;

    let (ip_ok_status, _, ip_ok_body) = per_ip_srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "ip-1",
                "method": "message/send",
                "params": {
                    "skill": "request_human_consent",
                    "arguments": {
                        "task_id": verified_task,
                        "participant_token": verified_part
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        ip_ok_status, 200,
        "first per-IP enclave session failed: {ip_ok_body}"
    );

    let (ip_cap_status, _, ip_cap_body) = per_ip_srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "ip-2",
                "method": "message/send",
                "params": {
                    "skill": "request_human_consent",
                    "arguments": {
                        "task_id": verified_task,
                        "participant_token": verified_part
                    }
                }
            }),
        )
        .await;
    assert_eq!(ip_cap_status, 429);
    assert_eq!(ip_cap_body["error"], "rate_limited");
    assert_eq!(ip_cap_body["limit_url"], "/limited?kind=session");

    fail_sessions.store(true, Ordering::Relaxed);
    let fallback_limiter = Arc::new(RateLimiter::new(1));
    let fallback_srv = TestServer::start(
        pool,
        TrustedProxies::empty(),
        Arc::clone(&fallback_limiter),
        Some(enclave_client),
        None,
    )
    .await;
    let (fb_status, _, fb_body) = fallback_srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "fallback-1",
                "method": "message/send",
                "params": {
                    "skill": "request_human_consent",
                    "arguments": {
                        "task_id": verified_task,
                        "participant_token": verified_part
                    }
                }
            }),
        )
        .await;
    assert_eq!(fb_status, 200, "enclave fallback consent failed: {fb_body}");
    assert!(
        fb_body["result"]["status"]["handoffUrl"]
            .as_str()
            .is_some_and(|u| u.contains("/r/")),
        "expected fallback /r/ URL when enclave is down, got: {fb_body}"
    );
    assert_eq!(
        fallback_limiter.daily_cap_status().remaining,
        1,
        "enclave permit must be released when downstream falls back without an enclave URL"
    );

    let captured = logs.contents();
    assert!(
        captured.contains("rate limited route=/a2a"),
        "expected /a2a rate-limit log, got: {captured}"
    );
    assert!(
        captured.contains("rate limited route=/mcp"),
        "expected /mcp rate-limit log, got: {captured}"
    );
    assert!(
        !captured.contains("127.0.0.1"),
        "IP leaked in log: {captured}"
    );
    assert!(
        !captured.contains(&seeker_tok),
        "token leaked in log: {captured}"
    );
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn csrf_origin_guard_hsts_and_limited_page_work_end_to_end(pool: PgPool) {
    let invite = setup_agreed_room(&pool, VerificationLevel::SelfDeclared).await;
    let tok_s = invite.token_seeker.to_hex();
    let key = invite.key.to_hex();

    let https_srv = TestServer::start(
        pool,
        TrustedProxies::empty(),
        Arc::new(RateLimiter::new(DEFAULT_ENCLAVE_DAILY_CAP)),
        None,
        Some("https://agent.openedu4u.com".to_owned()),
    )
    .await;

    for path in [
        format!("/r/{tok_s}/consent"),
        format!("/r/{tok_s}/decline"),
        format!("/r/{tok_s}/verified-submit"),
        "/api/pay/confirm".to_owned(),
    ] {
        let (status, headers, body) = https_srv
            .post_json(
                &path,
                None,
                &[("origin", "https://evil.example")],
                &json!({ "room_key": key }),
            )
            .await;
        assert_eq!(status, 403, "cross-origin POST to {path} must return 403");
        assert_eq!(body["error"], "forbidden_origin");
        assert_eq!(
            headers
                .get("strict-transport-security")
                .and_then(|v| v.to_str().ok()),
            Some(HSTS_VALUE)
        );
    }

    let (sfs_status, _, _) = https_srv
        .post_json(
            &format!("/r/{tok_s}/consent"),
            None,
            &[("sec-fetch-site", "cross-site")],
            &json!({ "room_key": key }),
        )
        .await;
    assert_eq!(sfs_status, 403);

    let (ok_origin_status, _, _) = https_srv
        .post_json(
            &format!("/r/{tok_s}/consent"),
            None,
            &[("origin", "https://agent.openedu4u.com")],
            &json!({ "room_key": key }),
        )
        .await;
    assert_eq!(ok_origin_status, 200);

    let (webhook_status, _, _) = https_srv
        .post_json(
            "/api/pay/webhook",
            None,
            &[("origin", "https://api.tosspayments.com")],
            &json!({}),
        )
        .await;
    assert_ne!(webhook_status, 403, "webhook must be CSRF-exempt");

    let (a2a_status, _, _) = https_srv
        .post_json(
            "/a2a",
            None,
            &[("origin", "https://external.agent")],
            &json!({}),
        )
        .await;
    assert_ne!(a2a_status, 403, "/a2a must be CSRF-exempt");

    let (mcp_status, _, _) = https_srv
        .post_json(
            "/mcp",
            None,
            &[("origin", "https://external.agent")],
            &json!({}),
        )
        .await;
    assert_ne!(mcp_status, 403, "/mcp must be CSRF-exempt");

    for kind in [
        "",
        "?kind=room",
        "?kind=session",
        "?kind=cap",
        "?kind=burst",
    ] {
        let (status, headers, html) = https_srv.get(&format!("/limited{kind}"), &[]).await;
        assert_eq!(status, 200, "/limited{kind} must return 200");
        assert!(html.contains(r#"data-page="limited""#));
        assert!(html.contains("width=device-width, initial-scale=1"));
        assert!(html.contains("홈으로 돌아가기"));
        assert_eq!(
            headers
                .get(header::REFERRER_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("no-referrer")
        );
        assert_eq!(
            headers
                .get("strict-transport-security")
                .and_then(|v| v.to_str().ok()),
            Some(HSTS_VALUE)
        );
    }
}

#[test]
fn production_fail_closed_cli_exits_nonzero_and_names_offending_env_var() {
    let bin = env!("CARGO_BIN_EXE_tutor-agent");
    let valid_prod: &[(&str, &str)] = &[
        ("AGENT_ENV", "production"),
        ("DATABASE_URL", "postgres://localhost/agent_openedu"),
        ("PUBLIC_ORIGIN", "https://agent.openedu4u.com"),
        ("ENCLAVE_ORIGIN", "https://auth.agent.openedu4u.com"),
        ("TRUSTED_PROXIES", "172.30.0.0/24"),
        ("ENCLAVE_ATTESTATION", "nitro"),
        ("PAYMENT_GATEWAY", "toss"),
        ("TOSS_SECRET_KEY", "live_sk_prod_only"),
        ("TOSS_CLIENT_KEY", "live_ck_prod_only"),
    ];

    let guards: &[(&str, Option<&str>)] = &[
        ("PAYMENT_GATEWAY", Some("fake")),
        ("TOSS_SECRET_KEY", Some("test_sk_123")),
        ("TOSS_SECRET_KEY", Some("TEST_sk_123")),
        ("TOSS_CLIENT_KEY", Some("Test_ck_123")),
        ("ENCLAVE_ATTESTATION", Some("local")),
        ("PUBLIC_ORIGIN", None),
        ("PUBLIC_ORIGIN", Some("http://agent.openedu4u.com")),
        ("ENCLAVE_ORIGIN", None),
        ("ENCLAVE_ORIGIN", Some("")),
        ("ENCLAVE_ORIGIN", Some("http://auth.agent.openedu4u.com")),
        ("TRUSTED_PROXIES", None),
        ("TRUSTED_PROXIES", Some("")),
        ("ALLOW_LOOPBACK_PUSH_FOR_TESTS", Some("true")),
    ];

    for (var, override_val) in guards {
        let mut cmd = Command::new(bin);
        cmd.env_clear().args(["serve", "--port", "0"]);
        for (k, v) in valid_prod {
            if k == var {
                continue;
            }
            cmd.env(k, v);
        }
        if let Some(val) = override_val {
            cmd.env(var, val);
        }
        let output = cmd.output().unwrap();
        assert!(
            !output.status.success(),
            "production startup must abort for {var}={override_val:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(var),
            "stderr must name {var}, got: {stderr}"
        );
    }
}

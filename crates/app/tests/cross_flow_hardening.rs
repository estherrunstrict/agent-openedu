#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use app::agent::AgentConfig;
use app::agent::a2a_push::verify_webhook_signature;
use app::agent::a2a_schema::BLIND_MATCH_EXTENSION_URI;
use app::agent::oauth::pkce_s256_challenge;
use app::config::{AppEnv, DEFAULT_ENCLAVE_DAILY_CAP, EnclaveConfig};
use app::enclave::{EnclaveClient, HttpEnclave};
use app::http::HttpHardening;
use app::http::funnel::TrustedProxies;
use app::http::limit::RateLimiter;
use app::http::pay::PayState;
use app::payments::fake::{FakeGateway, WEBHOOK_SIGNATURE_HEADER, sign_webhook};
use app::payments::gateway::{ConfirmRequest, PaymentGateway};
use app::rooms::{
    EngineCompute, ParticipantToken, ProposalTerms, ROOM_TTL, RoomId, RoomKey, RoomStore,
    SeekerInput, Side, Submission, TutorInput, VerificationLevel,
};
use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use enclave::{
    AttestationNonce, AttestationPolicy, CheckStatus, CoarsePartyInput, CredentialChecks,
    DEFAULT_MATCH_TTL_SECS, DisclosureChoice, Disclosures, EnclaveKeys, FakeProvider, KeyRing,
    MatchToken, PartyConstraints, PartyHeader, PartyToken, RoomId as EnclaveRoomId, Secret,
    SessionSpec, SessionStore, Side as EnclaveSide, TOKEN_VERSION, UnixSeconds,
    VerificationLevel as EnclaveLevel, combine, refresh,
};
use engine::{
    AgeBand, AnxietyBand, CheckKind, DimensionScore, DimensionScores, DistrictBand, FeeBand,
    GoalTrack, LearnerArchetype, LearnerProfile, Modality, SeekerConstraints, SlotMask,
    TutorArchetype, TutorConstraints, Won, WtcBand,
};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, Uri, header};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use uuid::Uuid;

const DEPOSIT_WON: i64 = 20_000;
const WEBHOOK_SECRET: &str = "a8-1-cross-flow-webhook-secret";
const SECRET_BUDGET_WON: i64 = 93_000;
const SECRET_FLOOR_WON: i64 = 67_000;

struct MockEnclave {
    addr: SocketAddr,
    keys: Arc<KeyRing>,
    session_calls: Arc<AtomicUsize>,
    recorded_specs: Arc<Mutex<Vec<SessionSpec>>>,
    _task: tokio::task::JoinHandle<()>,
}

impl MockEnclave {
    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    async fn connect_client(&self) -> Arc<dyn EnclaveClient> {
        let client = HttpEnclave::connect(
            &EnclaveConfig {
                url: self.origin(),
                attestation: AttestationPolicy::Local,
            },
            AppEnv::Development,
        )
        .await
        .unwrap();
        Arc::new(client)
    }
}

async fn start_mock_enclave() -> MockEnclave {
    let keys = Arc::new(KeyRing::single(EnclaveKeys::ephemeral()));
    let sessions = Arc::new(SessionStore::new(
        Arc::new(FakeProvider::new()),
        SessionStore::DEFAULT_LIMITS,
    ));
    let session_calls = Arc::new(AtomicUsize::new(0));
    let recorded_specs = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let keys_srv = keys.clone();
    let calls_srv = session_calls.clone();
    let specs_srv = recorded_specs.clone();

    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let _ = stream.set_nodelay(true);
            let keys = keys_srv.clone();
            let sessions = sessions.clone();
            let calls = calls_srv.clone();
            let specs = specs_srv.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let keys = keys.clone();
                    let sessions = sessions.clone();
                    let calls = calls.clone();
                    let specs = specs.clone();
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
                            calls.fetch_add(1, Ordering::SeqCst);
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
                            specs.lock().await.push(spec.clone());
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
        session_calls,
        recorded_specs,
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

struct TestServer {
    addr: SocketAddr,
    origin: String,
    client: Client<HttpConnector, Full<Bytes>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TestServer {
    async fn start(
        pool: PgPool,
        enclave: Option<Arc<dyn EnclaveClient>>,
        enclave_origin: String,
        daily_cap: u64,
        with_payments: bool,
        allow_loopback_push: bool,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");
        let config = AgentConfig {
            public_origin: origin.clone(),
            enclave_origin,
            allow_loopback_push_for_tests: allow_loopback_push,
        };
        let hardening = HttpHardening {
            trusted_proxies: TrustedProxies::empty(),
            rate_limiter: Arc::new(RateLimiter::new(daily_cap)),
            public_origin: Some(origin.clone()),
        };
        let pay_state = with_payments.then(|| {
            let gateway: Arc<dyn PaymentGateway> =
                Arc::new(FakeGateway::new(pool.clone(), WEBHOOK_SECRET));
            PayState {
                pool: pool.clone(),
                gateway,
                trial_deposit_won: DEPOSIT_WON,
            }
        });
        let router = app::http::router_with_hardening(pool, config, enclave, pay_state, hardening);
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let client = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        Self {
            addr,
            origin,
            client,
            task,
        }
    }

    async fn get(&self, path: &str) -> (u16, HeaderMap, String) {
        let uri: Uri = format!("{}{path}", self.origin).parse().unwrap();
        let req = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = self.client.request(req).await.unwrap();
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn post_raw(
        &self,
        path: &str,
        bearer: Option<&str>,
        extra_headers: &[(&str, &str)],
        body: Vec<u8>,
    ) -> (u16, HeaderMap, Vec<u8>) {
        let uri: Uri = format!("{}{path}", self.origin).parse().unwrap();
        let mut builder = Request::builder().method(Method::POST).uri(uri);
        if let Some(tok) = bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
        }
        for (k, v) in extra_headers {
            builder = builder.header(*k, *v);
        }
        let req = builder.body(Full::new(Bytes::from(body))).unwrap();
        let resp = self.client.request(req).await.unwrap();
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, headers, bytes.to_vec())
    }

    async fn post_json(
        &self,
        path: &str,
        bearer: Option<&str>,
        extra_headers: &[(&str, &str)],
        body: &Value,
    ) -> (u16, HeaderMap, Value) {
        let mut hdrs = Vec::with_capacity(extra_headers.len() + 1);
        hdrs.push(("content-type", "application/json"));
        hdrs.extend_from_slice(extra_headers);
        let (status, headers, bytes) = self
            .post_raw(path, bearer, &hdrs, serde_json::to_vec(body).unwrap())
            .await;
        let parsed: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, parsed)
    }

    async fn register_and_mint_token(&self, role: &str) -> (Uuid, String) {
        let redirect_uri = "https://client.example.com/callback";
        let (status, _, reg) = self
            .post_json(
                "/oauth/register",
                None,
                &[],
                &json!({
                    "redirect_uris": [redirect_uri],
                    "role": role
                }),
            )
            .await;
        assert_eq!(status, 201, "register failed: {reg}");
        let client_id = reg["client_id"].as_str().unwrap().to_owned();
        let client_secret = reg["client_secret"].as_str().unwrap().to_owned();
        let principal_id = Uuid::parse_str(reg["principal_id"].as_str().unwrap()).unwrap();

        let verifier = format!(
            "verifier_{}_{}",
            principal_id.simple(),
            "0123456789abcdef0123456789abcdef"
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
                    "code_challenge_method": "S256",
                    "scope": "a2a mcp",
                    "state": "xyz"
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
        assert_eq!(status, 200, "token exchange failed: {tok}");
        let access_token = tok["access_token"].as_str().unwrap().to_owned();
        (principal_id, access_token)
    }
}

#[derive(Debug, Clone)]
struct CapturedWebhook {
    timestamp: String,
    signature: String,
    extension: String,
    raw_body: Vec<u8>,
    json_body: Value,
}

async fn start_webhook_receiver() -> (String, Arc<Mutex<Vec<CapturedWebhook>>>) {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let state = captured.clone();
    let app = Router::new().route(
        "/hook",
        post(move |headers: HeaderMap, body: Bytes| {
            let state = state.clone();
            async move {
                let timestamp = headers
                    .get("x-a2a-timestamp")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let signature = headers
                    .get("x-a2a-signature")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let extension = headers
                    .get("x-a2a-extension")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let raw_body = body.to_vec();
                let json_body: Value = serde_json::from_slice(&raw_body).unwrap_or(Value::Null);
                state.lock().await.push(CapturedWebhook {
                    timestamp,
                    signature,
                    extension,
                    raw_body,
                    json_body,
                });
                StatusCode::OK
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/hook"), captured)
}

fn decode_hex_32(hex: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
    }
    out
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

async fn setup_agreed_room_with_options(
    pool: &PgPool,
    level: VerificationLevel,
    open_edu_affiliated: bool,
    requires_payment: bool,
) -> app::rooms::Invite {
    let store = RoomStore::new(pool.clone(), Arc::new(EngineCompute::new()));
    let invite = store
        .create_with_options(&level, None, requires_payment)
        .await
        .unwrap();
    if requires_payment {
        store.confirm_payment(invite.room_id).await.unwrap();
    }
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

struct MintSpec<'a> {
    room_id: RoomId,
    side: EnclaveSide,
    level: &'a EnclaveLevel,
    checks: CredentialChecks,
    open_edu_affiliated: bool,
    contact: &'a str,
    disclosure: DisclosureChoice,
}

fn mint_party_token_with_affiliation(keys: &EnclaveKeys, spec: MintSpec<'_>) -> PartyToken {
    let constraints = match spec.side {
        EnclaveSide::Seeker => PartyConstraints::Seeker(sample_seeker_constraints(spec.checks)),
        EnclaveSide::Tutor => PartyConstraints::Tutor(sample_tutor_constraints(
            spec.checks,
            spec.open_edu_affiliated,
        )),
    };
    let coarse = CoarsePartyInput::from_verified(constraints, &spec.level.checks()).unwrap();
    let now = UnixSeconds::now();
    let header = PartyHeader {
        version: TOKEN_VERSION,
        room_id: EnclaveRoomId::from_bytes(*spec.room_id.0.as_bytes()),
        side: spec.side,
        level: spec.level.clone(),
        issued_at: now,
        expires_at: now.checked_add_secs(3600).unwrap(),
    };
    PartyToken::seal(
        keys,
        &header,
        &coarse,
        &Secret::new(spec.contact.to_owned()),
        spec.disclosure,
    )
    .unwrap()
}

async fn assert_zero_pii_in_postgres(pool: &PgPool, forbidden: &[&str]) {
    let mut blobs: Vec<Vec<u8>> = Vec::new();
    for query in [
        "SELECT nonce FROM room_sealed_party_handoffs",
        "SELECT ciphertext FROM room_sealed_party_handoffs",
        "SELECT nonce FROM room_sealed_match_handoffs",
        "SELECT ciphertext FROM room_sealed_match_handoffs",
        "SELECT key_check FROM match_rooms",
        "SELECT convert_to(coalesce(match_report::text, ''), 'UTF8') FROM match_rooms",
        "SELECT convert_to(coalesce(private_advice::text, ''), 'UTF8') FROM room_parties",
        "SELECT token_hash FROM room_parties",
    ] {
        let rows: Vec<(Vec<u8>,)> = sqlx::query_as(query).fetch_all(pool).await.unwrap();
        for (b,) in rows {
            blobs.push(b);
        }
    }
    for secret in forbidden {
        assert!(!secret.is_empty());
        let needle = secret.as_bytes();
        for blob in &blobs {
            assert!(
                !blob.windows(needle.len()).any(|w| w == needle),
                "secret substring {secret:?} appeared in Postgres dump bytes!"
            );
        }
    }
}

/// Seam 1 + Seam 2:
/// - Paid VERIFIED room anchors enclave session `room_expires_at` on `paid_at` (not `created_at`)
///   and returns `{enclave_origin}/s/{id}#k={room_key}` plus `consent_url`.
/// - VERIFIED room in `PENDING_PAYMENT` skips enclave session creation, returns the checkout/room
///   URL (`consent_url`), and succeeds `200` even when `ENCLAVE_DAILY_CAP = 0`.
#[sqlx::test(migrator = "app::MIGRATOR")]
async fn seam_1_and_2_paid_ttl_anchor_fragment_key_and_pending_payment_bypass_cap(pool: PgPool) {
    let mock = start_mock_enclave().await;
    let enclave_origin = mock.origin();
    let enclave_client = mock.connect_client().await;

    // Start server with ENCLAVE_DAILY_CAP = 0 to prove PENDING_PAYMENT VERIFIED rooms bypass enclave caps.
    let zero_cap_srv = TestServer::start(
        pool.clone(),
        Some(enclave_client.clone()),
        enclave_origin.clone(),
        0,
        true,
        false,
    )
    .await;

    let (tutor_id, _tutor_tok) = zero_cap_srv.register_and_mint_token("tutor").await;
    let (_seeker_id, seeker_tok) = zero_cap_srv.register_and_mint_token("seeker").await;

    let (open_status, _, open_body) = zero_cap_srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "open-pending-verified",
                "method": "message/send",
                "params": {
                    "skill": "open_match_room",
                    "arguments": {
                        "tutor_id": tutor_id,
                        "verification_level": "VERIFIED(identity,business_registration)",
                        "requires_payment": true
                    }
                }
            }),
        )
        .await;
    assert_eq!(open_status, 200, "open_match_room failed: {open_body}");
    let invite_data = &open_body["result"]["artifacts"][0]["parts"][0]["data"];
    let pending_room_id = Uuid::parse_str(invite_data["room_id"].as_str().unwrap()).unwrap();
    let pending_task_id = invite_data["task_id"].as_str().unwrap().to_owned();
    let pending_seeker_tok = invite_data["participant_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let pending_tutor_tok = invite_data["tutor_token"].as_str().unwrap().to_owned();
    let pending_room_key = invite_data["room_key"].as_str().unwrap().to_owned();

    // Seam 2: Call request_human_consent over /a2a AND /mcp while PENDING_PAYMENT and daily_cap == 0.
    let (a2a_pend_status, _, a2a_pend_body) = zero_cap_srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "pending-consent-a2a",
                "method": "message/send",
                "params": {
                    "skill": "request_human_consent",
                    "arguments": {
                        "task_id": pending_task_id,
                        "participant_token": pending_seeker_tok,
                        "room_key": pending_room_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        a2a_pend_status, 200,
        "PENDING_PAYMENT VERIFIED consent must succeed even at ENCLAVE_DAILY_CAP=0: {a2a_pend_body}"
    );
    let expected_pending_url = format!(
        "{}/r/{pending_seeker_tok}#{pending_room_key}",
        zero_cap_srv.origin
    );
    assert_eq!(
        a2a_pend_body["result"]["status"]["handoffUrl"].as_str(),
        Some(expected_pending_url.as_str())
    );
    assert_eq!(mock.session_calls.load(Ordering::SeqCst), 0);

    let (mcp_pend_status, _, mcp_pend_body) = zero_cap_srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "pending-consent-mcp",
                "method": "tools/call",
                "params": {
                    "name": "request_human_consent",
                    "arguments": {
                        "room_id": pending_room_id,
                        "participant_token": pending_seeker_tok,
                        "room_key": pending_room_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        mcp_pend_status, 200,
        "MCP PENDING_PAYMENT VERIFIED consent failed: {mcp_pend_body}"
    );
    assert!(
        mcp_pend_body["result"]["structuredContent"]["enclave_handoff_url"].is_null(),
        "PENDING_PAYMENT must not mint enclave_handoff_url: {mcp_pend_body}"
    );
    assert_eq!(
        mcp_pend_body["result"]["structuredContent"]["handoff_url"].as_str(),
        Some(expected_pending_url.as_str())
    );
    assert_eq!(
        mcp_pend_body["result"]["structuredContent"]["consent_url"].as_str(),
        Some(expected_pending_url.as_str())
    );
    assert_eq!(mock.session_calls.load(Ordering::SeqCst), 0);

    // Following /r/{seeker_tok} redirects to /r/{seeker_tok}/checkout, which loads /static/room.js.
    let (entry_status, entry_headers, _) =
        zero_cap_srv.get(&format!("/r/{pending_seeker_tok}")).await;
    assert_eq!(entry_status, 303);
    assert_eq!(
        entry_headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("/r/{pending_seeker_tok}/checkout").as_str())
    );
    let (checkout_status, _, checkout_html) = zero_cap_srv
        .get(&format!("/r/{pending_seeker_tok}/checkout"))
        .await;
    assert_eq!(checkout_status, 200);
    assert!(checkout_html.contains(r#"<script src="/static/room.js" defer></script>"#));

    let (js_status, _, room_js) = zero_cap_srv.get("/static/room.js").await;
    assert_eq!(js_status, 200);
    assert!(room_js.contains("oe:pt:"));
    assert!(room_js.contains("/report/unseal"));

    drop(zero_cap_srv);

    // Seam 1: Paid VERIFIED room in AWAITING_HUMAN_CONSENT where created_at was 5 days ago
    // and paid_at is now -> enclave session room_expires_at must anchor on paid_at (+ 7d),
    // and handoff_url must end with `#k={room_key}` while consent_url points to `/r/{tok}#{key}`.
    let srv = TestServer::start(
        pool.clone(),
        Some(enclave_client),
        enclave_origin.clone(),
        DEFAULT_ENCLAVE_DAILY_CAP,
        true,
        false,
    )
    .await;

    let level = VerificationLevel::verified([CheckKind::Identity, CheckKind::BusinessRegistration]);
    let (pay_status, _, pay_body) = srv
        .post_json(
            "/api/pay/confirm",
            None,
            &[],
            &json!({
                "room_id": pending_room_id,
                "payment_key": "pk-seam1-paid",
                "amount_won": DEPOSIT_WON
            }),
        )
        .await;
    assert_eq!(pay_status, 200, "pay confirm failed: {pay_body}");

    let clear_checks = CredentialChecks {
        identity: CheckStatus::Clear,
        business_registration: CheckStatus::Clear,
        personal_tutor_registration: CheckStatus::NotChecked,
    };
    let store = RoomStore::new(pool.clone(), Arc::new(EngineCompute::new()));
    let s_tok = ParticipantToken::parse(&pending_seeker_tok).unwrap();
    let t_tok = ParticipantToken::parse(&pending_tutor_tok).unwrap();
    let r_key = RoomKey::parse(&pending_room_key).unwrap();
    let rid = RoomId(pending_room_id);
    store
        .submit(
            rid,
            Side::Seeker,
            &s_tok,
            &r_key,
            &Submission::seeker(
                level.clone(),
                SeekerInput::new(sample_seeker_constraints(clear_checks)),
            ),
        )
        .await
        .unwrap();
    store
        .submit(
            rid,
            Side::Tutor,
            &t_tok,
            &r_key,
            &Submission::tutor(
                level,
                TutorInput::new(sample_tutor_constraints(clear_checks, true)),
            ),
        )
        .await
        .unwrap();
    store
        .propose(
            rid,
            Side::Seeker,
            &s_tok,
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
    store.accept(rid, Side::Tutor, &t_tok).await.unwrap();

    let now = OffsetDateTime::now_utc();
    let old_created = now - time::Duration::days(5);
    let paid_anchor = now;
    sqlx::query("UPDATE match_rooms SET created_at = $2, paid_at = $3 WHERE id = $1")
        .bind(pending_room_id)
        .bind(old_created)
        .bind(paid_anchor)
        .execute(&pool)
        .await
        .unwrap();

    let (consent_status, _, consent_body) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "paid-verified-consent",
                "method": "tools/call",
                "params": {
                    "name": "request_human_consent",
                    "arguments": {
                        "room_id": pending_room_id,
                        "participant_token": pending_seeker_tok,
                        "room_key": pending_room_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        consent_status, 200,
        "paid VERIFIED consent failed: {consent_body}"
    );

    let structured = &consent_body["result"]["structuredContent"];
    let handoff_url = structured["handoff_url"].as_str().unwrap();
    let enclave_url = structured["enclave_handoff_url"].as_str().unwrap();
    let consent_url = structured["consent_url"].as_str().unwrap();

    assert_eq!(handoff_url, enclave_url);
    assert!(
        handoff_url.starts_with(&format!("{enclave_origin}/s/")),
        "handoff_url must start with enclave_origin/s/: {handoff_url}"
    );
    assert!(
        handoff_url.ends_with(&format!("#k={pending_room_key}")),
        "handoff_url must carry #k={{room_key}} fragment: {handoff_url}"
    );
    assert_eq!(
        consent_url,
        format!("{}/r/{pending_seeker_tok}#{pending_room_key}", srv.origin)
    );

    let (a2a_consent_status, _, a2a_consent_body) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "paid-verified-consent-a2a",
                "method": "message/send",
                "params": {
                    "skill": "request_human_consent",
                    "arguments": {
                        "task_id": pending_task_id,
                        "participant_token": pending_seeker_tok,
                        "room_key": pending_room_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(a2a_consent_status, 200);
    let a2a_handoff = a2a_consent_body["result"]["status"]["handoffUrl"]
        .as_str()
        .unwrap();
    assert!(a2a_handoff.starts_with(&format!("{enclave_origin}/s/")));
    assert!(a2a_handoff.ends_with(&format!("#k={pending_room_key}")));
    let handoff_artifact = a2a_consent_body["result"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "human_handoff")
        .unwrap();
    assert_eq!(
        handoff_artifact["parts"][0]["data"]["consent_url"].as_str(),
        Some(consent_url)
    );

    let specs = mock.recorded_specs.lock().await;
    assert_eq!(specs.len(), 2);
    let expected_expires = (paid_anchor + ROOM_TTL).unix_timestamp();
    let wrong_created_expires = (old_created + ROOM_TTL).unix_timestamp();
    assert!(
        (specs[0].room_expires_at.0 - expected_expires).abs() <= 2,
        "room_expires_at ({}) must anchor on paid_at ({expected_expires}), not created_at ({wrong_created_expires})",
        specs[0].room_expires_at.0
    );
}

/// Seam 3:
/// Negotiated tutor constraints have `open_edu_affiliated = true`, while enclave PartyTokens /
/// MatchToken carry `open_edu_affiliated = false` (matching `auth.js` synthetic defaults) and
/// disclosed checks. Both `/r/{tutor_tok}/report` and `/r/{seeker_tok}/report` must preserve
/// `오픈에듀 소속 튜터 (가산점 0점)` while still rendering mutual contacts, MatchToken, and disclosed checks.
#[sqlx::test(migrator = "app::MIGRATOR")]
async fn seam_3_report_preserves_negotiated_open_edu_affiliation_with_enclave_contacts(
    pool: PgPool,
) {
    let mock = start_mock_enclave().await;
    let enclave_origin = mock.origin();
    let enclave_client = mock.connect_client().await;
    let app = TestServer::start(
        pool.clone(),
        Some(enclave_client),
        enclave_origin,
        DEFAULT_ENCLAVE_DAILY_CAP,
        false,
        false,
    )
    .await;

    let level = VerificationLevel::verified([CheckKind::Identity, CheckKind::BusinessRegistration]);
    let enclave_level =
        EnclaveLevel::with_checks([CheckKind::Identity, CheckKind::BusinessRegistration]);
    // Negotiated room has open_edu_affiliated = true!
    let invite = setup_agreed_room_with_options(&pool, level, true, false).await;
    let tok_s = invite.token_seeker.to_hex();
    let tok_t = invite.token_tutor.to_hex();
    let room_key = invite.key.to_hex();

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

    // Enclave tokens use open_edu_affiliated = false (just like enclave-server static/auth.js)!
    let seeker_pt = mint_party_token_with_affiliation(
        mock.keys.active(),
        MintSpec {
            room_id: invite.room_id,
            side: EnclaveSide::Seeker,
            level: &enclave_level,
            checks: clear_checks,
            open_edu_affiliated: false,
            contact: "kakao:seam3_seeker",
            disclosure: DisclosureChoice::Hold,
        },
    );
    let tutor_pt = mint_party_token_with_affiliation(
        mock.keys.active(),
        MintSpec {
            room_id: invite.room_id,
            side: EnclaveSide::Tutor,
            level: &enclave_level,
            checks: flagged_tutor_checks,
            open_edu_affiliated: false,
            contact: "kakao:seam3_tutor",
            disclosure: DisclosureChoice::Disclose,
        },
    );

    let (s_status, _, s_body) = app
        .post_json(
            &format!("/r/{tok_s}/verified-submit"),
            None,
            &[],
            &json!({ "room_key": room_key, "party_token": seeker_pt.as_str() }),
        )
        .await;
    assert_eq!(s_status, 200);
    assert_eq!(s_body["status"], "WAITING");

    let (t_status, _, t_body) = app
        .post_json(
            &format!("/r/{tok_t}/verified-submit"),
            None,
            &[],
            &json!({ "room_key": room_key, "party_token": tutor_pt.as_str() }),
        )
        .await;
    assert_eq!(t_status, 200);
    assert_eq!(t_body["status"], "CONNECTED");

    for tok in [&tok_t, &tok_s] {
        let (rep_status, _, html) = app.get(&format!("/r/{tok}/report")).await;
        assert_eq!(rep_status, 200);
        assert!(
            html.contains("오픈에듀 소속 튜터 (가산점 0점)"),
            "expected negotiated open_edu_affiliated=true on report page, got: {html}"
        );
        assert!(
            !html.contains("독립 튜터 (동일 공개 공식)"),
            "enclave synthetic open_edu_affiliated=false must not overwrite negotiated affiliation"
        );
        assert!(html.contains("kakao:seam3_seeker"));
        assert!(html.contains("kakao:seam3_tutor"));
        assert!(html.contains("사업자등록 확인 필요"));
        assert!(html.contains("MatchToken"));
    }
}

/// Seam 4:
/// Simulated server restarts (fresh `TestServer` instances with empty `VerifiedRoomCache` over the
/// same `PgPool`) preserve contacts and MatchTokens across both mid-consent and post-CONNECTED
/// restarts, keep 0% PII in Postgres raw bytes, and shred rows on decline, expire_due, and sweep_retention.
#[sqlx::test(migrator = "app::MIGRATOR")]
async fn seam_4_sealed_handoffs_survive_restarts_with_zero_pii_and_shred_on_terminal(pool: PgPool) {
    let mock = start_mock_enclave().await;
    let enclave_origin = mock.origin();
    let enclave_client = mock.connect_client().await;

    // --- Part A: SELF_DECLARED mid-consent restart + post-CONNECTED restart ---
    let sd_invite =
        setup_agreed_room_with_options(&pool, VerificationLevel::SelfDeclared, true, false).await;
    let sd_tok_s = sd_invite.token_seeker.to_hex();
    let sd_tok_t = sd_invite.token_tutor.to_hex();
    let sd_key = sd_invite.key.to_hex();

    let app1 = TestServer::start(
        pool.clone(),
        Some(enclave_client.clone()),
        enclave_origin.clone(),
        DEFAULT_ENCLAVE_DAILY_CAP,
        false,
        false,
    )
    .await;

    let (s1_status, _, s1_body) = app1
        .post_json(
            &format!("/r/{sd_tok_s}/consent"),
            None,
            &[],
            &json!({ "room_key": sd_key, "contact_channel": "kakao:sd_restart_seeker" }),
        )
        .await;
    assert_eq!(s1_status, 200);
    assert_eq!(s1_body["status"], "WAITING");

    // Verify encrypted row exists in room_sealed_party_handoffs with zero plaintext PII!
    let sd_party_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM room_sealed_party_handoffs WHERE room_id = $1")
            .bind(sd_invite.room_id.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sd_party_rows, 1);
    assert_zero_pii_in_postgres(&pool, &["kakao:sd_restart_seeker", &sd_key]).await;

    // Restart server -> fresh VerifiedRoomCache!
    drop(app1);
    let app2 = TestServer::start(
        pool.clone(),
        Some(enclave_client.clone()),
        enclave_origin.clone(),
        DEFAULT_ENCLAVE_DAILY_CAP,
        false,
        false,
    )
    .await;

    let (t1_status, _, t1_body) = app2
        .post_json(
            &format!("/r/{sd_tok_t}/consent"),
            None,
            &[],
            &json!({ "room_key": sd_key, "contact_channel": "kakao:sd_restart_tutor" }),
        )
        .await;
    assert_eq!(t1_status, 200);
    assert_eq!(t1_body["status"], "CONNECTED");

    // Party handoffs deleted on CONNECTED; match handoff sealed!
    let sd_party_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM room_sealed_party_handoffs WHERE room_id = $1")
            .bind(sd_invite.room_id.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    let sd_match_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM room_sealed_match_handoffs WHERE room_id = $1")
            .bind(sd_invite.room_id.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sd_party_after, 0);
    assert_eq!(sd_match_after, 1);
    assert_zero_pii_in_postgres(
        &pool,
        &["kakao:sd_restart_seeker", "kakao:sd_restart_tutor", &sd_key],
    )
    .await;

    // Warm cache on App 2 immediately renders both contacts!
    let (warm_status, _, warm_html) = app2.get(&format!("/r/{sd_tok_s}/report")).await;
    assert_eq!(warm_status, 200);
    assert!(warm_html.contains("kakao:sd_restart_seeker"));
    assert!(warm_html.contains("kakao:sd_restart_tutor"));
    assert!(warm_html.contains(r#"data-sealed-handoff="false""#));

    // Restart server AGAIN post-CONNECTED -> cold cache recovery via POST /r/{tok}/report/unseal!
    drop(app2);
    let app3 = TestServer::start(
        pool.clone(),
        Some(enclave_client.clone()),
        enclave_origin.clone(),
        DEFAULT_ENCLAVE_DAILY_CAP,
        false,
        false,
    )
    .await;

    let (cold_status, _, cold_html) = app3.get(&format!("/r/{sd_tok_s}/report")).await;
    assert_eq!(cold_status, 200);
    assert!(cold_html.contains(r#"data-sealed-handoff="true""#));
    assert!(!cold_html.contains("kakao:sd_restart_seeker"));

    // Wrong key fails 400
    let (bad_unseal, _, bad_body) = app3
        .post_json(
            &format!("/r/{sd_tok_s}/report/unseal"),
            None,
            &[],
            &json!({ "room_key": "0".repeat(64) }),
        )
        .await;
    assert_eq!(bad_unseal, 400);
    assert_eq!(bad_body["error"], "invalid_room_key");

    // Correct key restores mutual contacts into VerifiedRoomCache!
    let (ok_unseal, _, ok_body) = app3
        .post_json(
            &format!("/r/{sd_tok_s}/report/unseal"),
            None,
            &[],
            &json!({ "room_key": sd_key }),
        )
        .await;
    assert_eq!(ok_unseal, 200);
    assert_eq!(ok_body["ok"], true);

    let (restored_status, _, restored_html) = app3.get(&format!("/r/{sd_tok_s}/report")).await;
    assert_eq!(restored_status, 200);
    assert!(restored_html.contains(r#"data-sealed-handoff="false""#));
    assert!(restored_html.contains("kakao:sd_restart_seeker"));
    assert!(restored_html.contains("kakao:sd_restart_tutor"));

    // --- Part B: VERIFIED mid-consent restart + post-CONNECTED restart ---
    let v_level =
        VerificationLevel::verified([CheckKind::Identity, CheckKind::BusinessRegistration]);
    let enclave_level =
        EnclaveLevel::with_checks([CheckKind::Identity, CheckKind::BusinessRegistration]);
    let v_invite = setup_agreed_room_with_options(&pool, v_level, true, false).await;
    let v_tok_s = v_invite.token_seeker.to_hex();
    let v_tok_t = v_invite.token_tutor.to_hex();
    let v_key = v_invite.key.to_hex();

    let clear_checks = CredentialChecks {
        identity: CheckStatus::Clear,
        business_registration: CheckStatus::Clear,
        personal_tutor_registration: CheckStatus::NotChecked,
    };
    let v_seeker_pt = mint_party_token_with_affiliation(
        mock.keys.active(),
        MintSpec {
            room_id: v_invite.room_id,
            side: EnclaveSide::Seeker,
            level: &enclave_level,
            checks: clear_checks,
            open_edu_affiliated: false,
            contact: "kakao:verified_restart_seeker",
            disclosure: DisclosureChoice::Hold,
        },
    );
    let v_tutor_pt = mint_party_token_with_affiliation(
        mock.keys.active(),
        MintSpec {
            room_id: v_invite.room_id,
            side: EnclaveSide::Tutor,
            level: &enclave_level,
            checks: clear_checks,
            open_edu_affiliated: false,
            contact: "kakao:verified_restart_tutor",
            disclosure: DisclosureChoice::Hold,
        },
    );

    let (vs_status, _, vs_body) = app3
        .post_json(
            &format!("/r/{v_tok_s}/verified-submit"),
            None,
            &[],
            &json!({ "room_key": v_key, "party_token": v_seeker_pt.as_str() }),
        )
        .await;
    assert_eq!(vs_status, 200);
    assert_eq!(vs_body["status"], "WAITING");

    assert_zero_pii_in_postgres(
        &pool,
        &[
            "kakao:verified_restart_seeker",
            v_seeker_pt.as_str(),
            &v_key,
        ],
    )
    .await;

    // Restart server mid-VERIFIED-consent!
    drop(app3);
    let app4 = TestServer::start(
        pool.clone(),
        Some(enclave_client.clone()),
        enclave_origin.clone(),
        DEFAULT_ENCLAVE_DAILY_CAP,
        false,
        false,
    )
    .await;

    // Seeker who already submitted is still routed to /waiting even on cold cache!
    let (s_consent_status, s_consent_hdrs, _) = app4.get(&format!("/r/{v_tok_s}/consent")).await;
    assert_eq!(s_consent_status, 303);
    assert_eq!(
        s_consent_hdrs
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("/r/{v_tok_s}/waiting").as_str())
    );

    // Tutor submits on App 4 -> combines with unsealed seeker party_token -> CONNECTED!
    let (vt_status, _, vt_body) = app4
        .post_json(
            &format!("/r/{v_tok_t}/verified-submit"),
            None,
            &[],
            &json!({ "room_key": v_key, "party_token": v_tutor_pt.as_str() }),
        )
        .await;
    assert_eq!(vt_status, 200);
    assert_eq!(vt_body["status"], "CONNECTED");

    assert_zero_pii_in_postgres(
        &pool,
        &[
            "kakao:verified_restart_seeker",
            "kakao:verified_restart_tutor",
            v_seeker_pt.as_str(),
            v_tutor_pt.as_str(),
            &v_key,
        ],
    )
    .await;

    // Restart server post-VERIFIED-CONNECTED -> unseal restores MatchToken & contacts!
    drop(app4);
    let app5 = TestServer::start(
        pool.clone(),
        Some(enclave_client),
        enclave_origin,
        DEFAULT_ENCLAVE_DAILY_CAP,
        false,
        false,
    )
    .await;

    let (v_cold_status, _, v_cold_html) = app5.get(&format!("/r/{v_tok_t}/report")).await;
    assert_eq!(v_cold_status, 200);
    assert!(v_cold_html.contains(r#"data-sealed-handoff="true""#));
    assert!(!v_cold_html.contains("kakao:verified_restart_seeker"));

    let (v_unseal_status, _, _) = app5
        .post_json(
            &format!("/r/{v_tok_t}/report/unseal"),
            None,
            &[],
            &json!({ "room_key": v_key }),
        )
        .await;
    assert_eq!(v_unseal_status, 200);

    let (v_warm_status, _, v_warm_html) = app5.get(&format!("/r/{v_tok_t}/report")).await;
    assert_eq!(v_warm_status, 200);
    assert!(v_warm_html.contains("kakao:verified_restart_seeker"));
    assert!(v_warm_html.contains("kakao:verified_restart_tutor"));
    assert!(v_warm_html.contains("MatchToken"));

    let (ref_status, _, ref_body) = app5
        .post_json(
            &format!("/r/{v_tok_t}/report/refresh"),
            None,
            &[],
            &json!({ "room_key": v_key }),
        )
        .await;
    assert_eq!(ref_status, 200);
    assert_eq!(ref_body["ok"], true);

    // --- Part C: Shredding on decline, expire_due, and sweep_retention ---
    let dec_invite =
        setup_agreed_room_with_options(&pool, VerificationLevel::SelfDeclared, false, false).await;
    let dec_tok_s = dec_invite.token_seeker.to_hex();
    let dec_tok_t = dec_invite.token_tutor.to_hex();
    let dec_key = dec_invite.key.to_hex();
    app5.post_json(
        &format!("/r/{dec_tok_s}/consent"),
        None,
        &[],
        &json!({ "room_key": dec_key, "contact_channel": "kakao:decline_shred" }),
    )
    .await;
    let (dec_status, _, _) = app5
        .post_json(&format!("/r/{dec_tok_t}/decline"), None, &[], &json!({}))
        .await;
    assert_eq!(dec_status, 200);
    let dec_left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM room_sealed_party_handoffs WHERE room_id = $1")
            .bind(dec_invite.room_id.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(dec_left, 0, "decline must shred room_sealed_party_handoffs");

    let exp_invite =
        setup_agreed_room_with_options(&pool, VerificationLevel::SelfDeclared, false, false).await;
    let exp_tok_s = exp_invite.token_seeker.to_hex();
    let exp_key = exp_invite.key.to_hex();
    app5.post_json(
        &format!("/r/{exp_tok_s}/consent"),
        None,
        &[],
        &json!({ "room_key": exp_key, "contact_channel": "kakao:expire_shred" }),
    )
    .await;
    let store = RoomStore::new(pool.clone(), Arc::new(EngineCompute::new()));
    store
        .expire_due(OffsetDateTime::now_utc() + ROOM_TTL + time::Duration::minutes(5))
        .await
        .unwrap();
    let exp_left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM room_sealed_party_handoffs WHERE room_id = $1")
            .bind(exp_invite.room_id.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        exp_left, 0,
        "expire_due must shred room_sealed_party_handoffs"
    );

    store
        .sweep_retention(
            OffsetDateTime::now_utc() + time::Duration::days(30),
            time::Duration::days(7),
        )
        .await
        .unwrap();
    let retained_match_left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM room_sealed_match_handoffs")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        retained_match_left, 0,
        "sweep_retention must shred room_sealed_match_handoffs past retention cutoff"
    );
}

/// Seam 5:
/// Payment confirmation (`POST /api/pay/confirm` and `POST /api/pay/webhook`) immediately wakes
/// live `tasks/resubscribe` SSE streams AND dispatches HMAC-signed A2A Push Notification webhooks
/// with `state = "SUBMITTED"`.
#[sqlx::test(migrator = "app::MIGRATOR")]
async fn seam_5_payment_confirm_and_webhook_wake_live_sse_and_hmac_push_webhooks(pool: PgPool) {
    let srv = TestServer::start(
        pool.clone(),
        None,
        "http://127.0.0.1:4000".to_owned(),
        DEFAULT_ENCLAVE_DAILY_CAP,
        true,
        true,
    )
    .await;

    let (tutor_id, _tutor_tok) = srv.register_and_mint_token("tutor").await;
    let (_seeker_id, seeker_tok) = srv.register_and_mint_token("seeker").await;

    // --- Room 1: Confirmed via POST /api/pay/confirm ---
    let (s1, _, open1) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "open-pay-1",
                "method": "message/send",
                "params": {
                    "skill": "open_match_room",
                    "arguments": { "tutor_id": tutor_id, "requires_payment": true }
                }
            }),
        )
        .await;
    assert_eq!(s1, 200, "open room 1 failed: {open1}");
    assert_eq!(open1["result"]["status"]["state"], "AUTH_REQUIRED");
    let inv1 = &open1["result"]["artifacts"][0]["parts"][0]["data"];
    let room1_id = inv1["room_id"].as_str().unwrap().to_owned();
    let task1_id = inv1["task_id"].as_str().unwrap().to_owned();

    let (hook_url_1, captured_1) = start_webhook_receiver().await;
    let (ps1, _, push_cfg_1) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "push-set-1",
                "method": "tasks/pushNotificationConfig/set",
                "params": {
                    "taskId": task1_id,
                    "pushNotificationConfig": { "url": hook_url_1 }
                }
            }),
        )
        .await;
    assert_eq!(ps1, 200, "set push config 1 failed: {push_cfg_1}");
    let signing_key_1 = decode_hex_32(push_cfg_1["result"]["signingKeyHex"].as_str().unwrap());

    let mut sse1_reader = connect_resubscribe(&srv, &seeker_tok, &task1_id).await;
    assert_sse_contains(&mut sse1_reader, "\"state\":\"AUTH_REQUIRED\"").await;

    let (pay1_status, _, pay1_body) = srv
        .post_json(
            "/api/pay/confirm",
            None,
            &[],
            &json!({
                "room_id": room1_id,
                "payment_key": "pk-seam5-confirm-1",
                "amount_won": DEPOSIT_WON
            }),
        )
        .await;
    assert_eq!(pay1_status, 200, "pay confirm failed: {pay1_body}");

    // Live SSE reader immediately receives SUBMITTED!
    assert_sse_contains(&mut sse1_reader, "\"state\":\"SUBMITTED\"").await;

    // Push webhook receiver immediately receives HMAC-signed SUBMITTED event!
    let hook1 = wait_for_push_state(&captured_1, "SUBMITTED").await;
    assert_eq!(hook1.extension, BLIND_MATCH_EXTENSION_URI);
    assert!(verify_webhook_signature(
        &signing_key_1,
        &hook1.timestamp,
        &hook1.raw_body,
        &hook1.signature
    ));

    // --- Room 2: Confirmed via POST /api/pay/webhook ---
    let (s2, _, open2) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "open-pay-2",
                "method": "message/send",
                "params": {
                    "skill": "open_match_room",
                    "arguments": { "tutor_id": tutor_id, "requires_payment": true }
                }
            }),
        )
        .await;
    assert_eq!(s2, 200, "open room 2 failed: {open2}");
    let inv2 = &open2["result"]["artifacts"][0]["parts"][0]["data"];
    let room2_uuid = Uuid::parse_str(inv2["room_id"].as_str().unwrap()).unwrap();
    let task2_id = inv2["task_id"].as_str().unwrap().to_owned();

    let (hook_url_2, captured_2) = start_webhook_receiver().await;
    let (ps2, _, push_cfg_2) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "push-set-2",
                "method": "tasks/pushNotificationConfig/set",
                "params": {
                    "taskId": task2_id,
                    "pushNotificationConfig": { "url": hook_url_2 }
                }
            }),
        )
        .await;
    assert_eq!(ps2, 200);
    let signing_key_2 = decode_hex_32(push_cfg_2["result"]["signingKeyHex"].as_str().unwrap());

    let mut sse2_reader = connect_resubscribe(&srv, &seeker_tok, &task2_id).await;
    assert_sse_contains(&mut sse2_reader, "\"state\":\"AUTH_REQUIRED\"").await;

    // Prime DONE payment in FakeGateway without confirming on match_rooms yet.
    let gateway = FakeGateway::new(pool.clone(), WEBHOOK_SECRET);
    gateway
        .confirm(ConfirmRequest {
            room_id: RoomId(room2_uuid),
            payment_key: "pk-seam5-webhook-2".into(),
            amount_won: DEPOSIT_WON,
        })
        .await
        .unwrap();

    let wh_payload = serde_json::to_vec(&json!({
        "event_id": "evt-seam5-done-2",
        "payment_key": "pk-seam5-webhook-2",
        "status": "DONE"
    }))
    .unwrap();
    let wh_sig = sign_webhook(WEBHOOK_SECRET, &wh_payload);
    let (wh_status, _, wh_bytes) = srv
        .post_raw(
            "/api/pay/webhook",
            None,
            &[
                ("content-type", "application/json"),
                (WEBHOOK_SIGNATURE_HEADER, &wh_sig),
            ],
            wh_payload,
        )
        .await;
    assert_eq!(
        wh_status,
        200,
        "webhook failed: {}",
        String::from_utf8_lossy(&wh_bytes)
    );

    assert_sse_contains(&mut sse2_reader, "\"state\":\"SUBMITTED\"").await;

    let hook2 = wait_for_push_state(&captured_2, "SUBMITTED").await;
    assert_eq!(hook2.extension, BLIND_MATCH_EXTENSION_URI);
    assert!(verify_webhook_signature(
        &signing_key_2,
        &hook2.timestamp,
        &hook2.raw_body,
        &hook2.signature
    ));
}

async fn connect_resubscribe(
    srv: &TestServer,
    bearer: &str,
    task_id: &str,
) -> BufReader<TcpStream> {
    let resub_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": "resub",
        "method": "tasks/resubscribe",
        "params": { "id": task_id }
    }))
    .unwrap();
    let mut conn = TcpStream::connect(srv.addr).await.unwrap();
    let req = format!(
        "POST /a2a HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {bearer}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resub_body}",
        srv.addr,
        resub_body.len()
    );
    conn.write_all(req.as_bytes()).await.unwrap();
    BufReader::new(conn)
}

async fn assert_sse_contains(reader: &mut BufReader<TcpStream>, needle: &str) {
    let mut collected = String::new();
    for _ in 0..48 {
        let mut line = String::new();
        let read = tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line))
            .await
            .expect("SSE read timed out")
            .expect("SSE read error");
        if read == 0 {
            break;
        }
        collected.push_str(&line);
        if line.contains(needle) {
            return;
        }
    }
    panic!("did not receive SSE line containing {needle:?}; got: {collected}");
}

async fn wait_for_push_state(
    captured: &Arc<Mutex<Vec<CapturedWebhook>>>,
    expected_state: &str,
) -> CapturedWebhook {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(found) = captured
            .lock()
            .await
            .iter()
            .find(|h| h.json_body["state"].as_str() == Some(expected_state))
            .cloned()
        {
            return found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for push webhook state={expected_state}, got: {:?}",
            captured.lock().await
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use app::agent::AgentConfig;
use app::agent::a2a_push::{
    PushDispatcher, PushPayload, PushPayloadMeta, verify_webhook_signature,
};
use app::agent::a2a_schema::{A2A_EXTENSIONS_HEADER, BLIND_MATCH_EXTENSION_URI, TaskState};
use app::agent::oauth::pkce_s256_challenge;
use app::config::{Config, ConfigError};
use app::rooms::repo::{RoomId, RoomStore};
use app::rooms::seal::ParticipantToken;
use app::rooms::state::{RoomStatus, Side};
use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, Uri, header};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use uuid::Uuid;

struct TestServer {
    addr: SocketAddr,
    origin: String,
    client: Client<HttpConnector, Full<Bytes>>,
}

impl TestServer {
    async fn start(pool: PgPool, allow_loopback_push: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");
        let cfg = AgentConfig {
            public_origin: origin.clone(),
            enclave_origin: "http://127.0.0.1:4000".to_owned(),
            allow_loopback_push_for_tests: allow_loopback_push,
        };
        let router = app::http::router_with_config(pool, cfg, None);
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let client = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        Self {
            addr,
            origin,
            client,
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
        (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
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
        let req = builder
            .body(Full::new(Bytes::from(serde_json::to_vec(body).unwrap())))
            .unwrap();
        let resp = self.client.request(req).await.unwrap();
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let parsed: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, parsed)
    }

    async fn register_and_mint_token(&self, role: &str) -> (Uuid, String, String) {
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
        (principal_id, client_id, access_token)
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

fn sample_public_card(open_edu_affiliated: bool) -> Value {
    json!({
        "tutor_archetype": "type_b_academic",
        "supported_tracks": ["business_conversation", "presentation", "toeic_speaking"],
        "supported_age_bands": ["adult_exec", "high"],
        "modality": "hybrid",
        "district_band": "gangnam_seocho",
        "fee_band": { "min_won": 60000, "max_won": 80000 },
        "availability_density": "open",
        "open_edu_affiliated": open_edu_affiliated,
        "verification_checked": []
    })
}

fn sample_seeker_constraints() -> Value {
    json!({
        "max_budget_won": 95000,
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
    })
}

fn sample_tutor_constraints() -> Value {
    json!({
        "min_floor_won": 65000,
        "tutor_archetype": "type_b_academic",
        "supported_tracks": ["business_conversation", "presentation", "toeic_speaking"],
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
    })
}

fn assert_no_private_leak(text: &str, context: &str) {
    for secret in [
        "95000",
        "65000",
        "max_budget_won",
        "min_floor_won",
        "010-9876-5432",
    ] {
        assert!(
            !text.contains(secret),
            "private value '{secret}' leaked in {context}: {text}"
        );
    }
}

fn decode_hex_32(hex: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
    }
    out
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn discovery_agent_card_llms_txt_and_extension_negotiation(pool: PgPool) {
    let srv = TestServer::start(pool, false).await;

    let (status, _, card_body) = srv.get("/.well-known/agent-card.json").await;
    assert_eq!(status, 200);
    let card: Value = serde_json::from_str(&card_body).unwrap();
    assert_eq!(card["protocolVersion"], "1.0");
    assert_eq!(card["url"], format!("{}/a2a", srv.origin));
    assert_eq!(card["capabilities"]["streaming"], true);
    assert_eq!(card["capabilities"]["pushNotifications"], true);
    assert_eq!(card["capabilities"]["stateTransitionHistory"], true);
    assert_eq!(
        card["capabilities"]["extensions"][0]["uri"],
        BLIND_MATCH_EXTENSION_URI
    );
    assert_eq!(
        card["neutralityDisclosure"]["openEduAffiliatedDisclosed"],
        true
    );
    assert_eq!(card["neutralityDisclosure"]["openEduRankingBoost"], 0);

    let (status, _, llms) = srv.get("/llms.txt").await;
    assert_eq!(status, 200);
    assert!(llms.contains(BLIND_MATCH_EXTENSION_URI));
    assert!(llms.contains("open_edu_affiliated"));
    assert!(llms.contains("/.well-known/agent-card.json"));

    let (status, _, as_meta_raw) = srv.get("/.well-known/oauth-authorization-server").await;
    assert_eq!(status, 200);
    let as_meta: Value = serde_json::from_str(&as_meta_raw).unwrap();
    assert_eq!(as_meta["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(
        as_meta["token_endpoint_auth_methods_supported"],
        json!(["client_secret_basic", "client_secret_post"])
    );

    let (status, _, pr_meta_raw) = srv.get("/.well-known/oauth-protected-resource").await;
    assert_eq!(status, 200);
    let pr_meta: Value = serde_json::from_str(&pr_meta_raw).unwrap();
    assert_eq!(pr_meta["resource"], srv.origin);

    let (_, _, token) = srv.register_and_mint_token("seeker").await;
    let (status, headers, resp) = srv
        .post_json(
            "/a2a",
            Some(&token),
            &[(A2A_EXTENSIONS_HEADER, BLIND_MATCH_EXTENSION_URI)],
            &json!({
                "jsonrpc": "2.0",
                "id": "ext-1",
                "method": "message/send",
                "params": {
                    "message": {
                        "role": "user",
                        "parts": [{ "kind": "data", "data": { "skill": "discover_tutors" } }]
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "unexpected resp: {resp}");
    assert_eq!(
        headers.get("a2a-extensions").and_then(|v| v.to_str().ok()),
        Some(BLIND_MATCH_EXTENSION_URI)
    );
    assert_eq!(
        resp["result"]["metadata"]["extensionSpec"],
        BLIND_MATCH_EXTENSION_URI
    );
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn oauth_pkce_single_use_replay_and_expired_token_rejected(pool: PgPool) {
    let srv = TestServer::start(pool.clone(), false).await;

    let (status, headers, _) = srv
        .post_json(
            "/a2a",
            None,
            &[],
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tasks/get", "params": {} }),
        )
        .await;
    assert_eq!(status, 401);
    let www = headers
        .get(header::WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok())
        .unwrap();
    assert!(www.contains("Bearer resource_metadata="));
    assert!(www.contains("/.well-known/oauth-protected-resource"));

    let (status, _, _) = srv
        .post_json(
            "/mcp",
            None,
            &[],
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
        )
        .await;
    assert_eq!(status, 401);

    let redirect_uri = "https://client.example.com/cb";
    let (status, _, reg) = srv
        .post_json(
            "/oauth/register",
            None,
            &[],
            &json!({ "redirect_uris": [redirect_uri], "role": "seeker" }),
        )
        .await;
    assert_eq!(status, 201);
    let client_id = reg["client_id"].as_str().unwrap();
    let client_secret = reg["client_secret"].as_str().unwrap();
    assert!(
        client_id.starts_with("cli_") && client_id.len() >= 47,
        "client_id must be server-generated 256-bit token: {client_id}"
    );
    assert!(
        client_secret.len() >= 43,
        "client_secret must be 256-bit random token: {client_secret}"
    );

    let secret_plaintext_hits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM oauth_clients WHERE client_secret_hash IS NULL OR encode(client_secret_hash, 'hex') = $1",
    )
    .bind(client_secret)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        secret_plaintext_hits, 0,
        "oauth_clients must store only SHA-256 hash of client_secret"
    );

    let (status, _, chosen_id_resp) = srv
        .post_json(
            "/oauth/register",
            None,
            &[],
            &json!({
                "client_id": "attacker_chosen_id",
                "redirect_uris": [redirect_uri],
                "role": "seeker"
            }),
        )
        .await;
    assert_eq!(
        status, 400,
        "caller-chosen client_id must be rejected: {chosen_id_resp}"
    );

    let (status, _, evil_redirect_resp) = srv
        .post_json(
            "/oauth/register",
            None,
            &[],
            &json!({
                "redirect_uris": ["http://localhost.evil.example/cb"],
                "role": "seeker"
            }),
        )
        .await;
    assert_eq!(
        status, 400,
        "http://localhost.evil.example/cb must be rejected: {evil_redirect_resp}"
    );

    let verifier = "pkce_verifier_0123456789_abcdefghijklmnopqrstuvwxyz";
    let challenge = pkce_s256_challenge(verifier);

    let (get_auth_status, _, _) = srv
        .get(&format!(
            "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri={redirect_uri}&code_challenge={challenge}&code_challenge_method=S256"
        ))
        .await;
    assert_eq!(
        get_auth_status, 405,
        "GET /oauth/authorize must be disabled"
    );

    let (status, _, no_secret_auth) = srv
        .post_json(
            "/oauth/authorize",
            None,
            &[],
            &json!({
                "response_type": "code",
                "client_id": client_id,
                "redirect_uri": redirect_uri,
                "code_challenge": challenge,
                "code_challenge_method": "S256"
            }),
        )
        .await;
    assert_eq!(
        status, 401,
        "/oauth/authorize without client_secret must return 401: {no_secret_auth}"
    );

    let (status, _, wrong_secret_auth) = srv
        .post_json(
            "/oauth/authorize",
            None,
            &[],
            &json!({
                "response_type": "code",
                "client_id": client_id,
                "client_secret": "wrong_secret_value",
                "redirect_uri": redirect_uri,
                "code_challenge": challenge,
                "code_challenge_method": "S256"
            }),
        )
        .await;
    assert_eq!(
        status, 401,
        "/oauth/authorize with wrong client_secret must return 401: {wrong_secret_auth}"
    );

    let (status, _, auth) = srv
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
    assert_eq!(status, 200);
    let code = auth["code"].as_str().unwrap();

    let (status, _, no_secret_tok) = srv
        .post_json(
            "/oauth/token",
            None,
            &[],
            &json!({
                "grant_type": "authorization_code",
                "code": code,
                "client_id": client_id,
                "redirect_uri": redirect_uri,
                "code_verifier": verifier
            }),
        )
        .await;
    assert_eq!(
        status, 401,
        "/oauth/token without client_secret must return 401: {no_secret_tok}"
    );

    let (status, _, wrong_secret_tok) = srv
        .post_json(
            "/oauth/token",
            None,
            &[],
            &json!({
                "grant_type": "authorization_code",
                "code": code,
                "client_id": client_id,
                "client_secret": "wrong_secret_value",
                "redirect_uri": redirect_uri,
                "code_verifier": verifier
            }),
        )
        .await;
    assert_eq!(
        status, 401,
        "/oauth/token with wrong client_secret must return 401: {wrong_secret_tok}"
    );

    let (status, _, tok) = srv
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
    assert_eq!(status, 200);
    let access_token = tok["access_token"].as_str().unwrap();

    let basic_header = format!(
        "Basic {}",
        BASE64_STANDARD.encode(format!("{client_id}:{client_secret}"))
    );
    let (status, _, basic_auth) = srv
        .post_json(
            "/oauth/authorize",
            None,
            &[("authorization", &basic_header)],
            &json!({
                "response_type": "code",
                "redirect_uri": redirect_uri,
                "code_challenge": challenge,
                "code_challenge_method": "S256"
            }),
        )
        .await;
    assert_eq!(
        status, 200,
        "Basic auth /oauth/authorize failed: {basic_auth}"
    );
    let basic_code = basic_auth["code"].as_str().unwrap();
    let (status, _, basic_tok) = srv
        .post_json(
            "/oauth/token",
            None,
            &[("authorization", &basic_header)],
            &json!({
                "grant_type": "authorization_code",
                "code": basic_code,
                "redirect_uri": redirect_uri,
                "code_verifier": verifier
            }),
        )
        .await;
    assert_eq!(status, 200, "Basic auth /oauth/token failed: {basic_tok}");

    let (status, _, hijack) = srv
        .post_json(
            "/oauth/register",
            None,
            &[],
            &json!({
                "redirect_uris": [redirect_uri],
                "role": "seeker",
                "principal_id": reg["principal_id"]
            }),
        )
        .await;
    assert_eq!(
        status, 400,
        "duplicate principal_id hijack must fail: {hijack}"
    );

    let (status, _, replay) = srv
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
    assert_eq!(status, 400);
    assert_eq!(replay["error"], "invalid_grant");

    let plaintext_hits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM oauth_tokens WHERE encode(token_hash, 'hex') = $1",
    )
    .bind(access_token)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(plaintext_hits, 0);

    sqlx::query("UPDATE oauth_tokens SET expires_at = now() - interval '1 minute'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, headers, _) = srv
        .post_json(
            "/a2a",
            Some(access_token),
            &[],
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "message/send", "params": { "skill": "discover_tutors" } }),
        )
        .await;
    assert_eq!(status, 401);
    assert!(headers.get(header::WWW_AUTHENTICATE).is_some());
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn full_seeker_a2a_to_tutor_a2a_flow_with_signed_webhooks_and_zero_leaks(pool: PgPool) {
    let srv = TestServer::start(pool.clone(), true).await;
    let (webhook_url, captured) = start_webhook_receiver().await;

    let (tutor_id, _, tutor_tok) = srv.register_and_mint_token("tutor").await;
    let (_, _, seeker_tok) = srv.register_and_mint_token("seeker").await;

    let (status, _, pub_resp) = srv
        .post_json(
            "/a2a",
            Some(&tutor_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "1",
                "method": "message/send",
                "params": {
                    "message": {
                        "role": "user",
                        "parts": [{
                            "kind": "data",
                            "data": {
                                "skill": "register_tutor_agent",
                                "card": sample_public_card(true)
                            }
                        }]
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "publish failed: {pub_resp}");
    assert_eq!(pub_resp["result"]["status"]["state"], "COMPLETED");

    let (status, _, search_resp) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "2",
                "method": "message/send",
                "params": {
                    "skill": "discover_tutors",
                    "arguments": { "goal_track": "business_conversation", "modality": "online" }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);
    let candidates = &search_resp["result"]["artifacts"][0]["parts"][0]["data"]["candidates"];
    assert_eq!(candidates.as_array().unwrap().len(), 1);
    assert_eq!(candidates[0]["card"]["open_edu_affiliated"], true);

    let (status, _, open_resp) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "3",
                "method": "message/send",
                "params": {
                    "skill": "open_match_room",
                    "arguments": { "tutor_id": tutor_id, "verification_level": "SELF_DECLARED" }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "open failed: {open_resp}");
    assert_eq!(open_resp["result"]["status"]["state"], "SUBMITTED");
    let invite = &open_resp["result"]["artifacts"][0]["parts"][0]["data"];
    let room_id = Uuid::parse_str(invite["room_id"].as_str().unwrap()).unwrap();
    let room_key = invite["room_key"].as_str().unwrap().to_owned();
    let seeker_party_tok = invite["participant_token"].as_str().unwrap().to_owned();
    let tutor_party_tok = invite["tutor_token"].as_str().unwrap().to_owned();
    let seeker_task_id = invite["task_id"].as_str().unwrap().to_owned();
    let tutor_task_id = invite["tutor_task_id"].as_str().unwrap().to_owned();

    let (status, _, push_set) = srv
        .post_json(
            "/a2a",
            Some(&tutor_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "4",
                "method": "tasks/pushNotificationConfig/set",
                "params": {
                    "taskId": tutor_task_id,
                    "pushNotificationConfig": {
                        "url": webhook_url,
                        "token": "tutor-webhook-secret"
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "push set failed: {push_set}");
    let signing_key = decode_hex_32(push_set["result"]["signingKeyHex"].as_str().unwrap());

    let (status, _, sub_seeker) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "5",
                "method": "message/send",
                "params": {
                    "skill": "submit_sealed_constraints",
                    "arguments": {
                        "task_id": seeker_task_id,
                        "room_id": room_id,
                        "participant_token": seeker_party_tok,
                        "room_key": room_key,
                        "constraints": sample_seeker_constraints()
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "seeker submit failed: {sub_seeker}");
    assert_eq!(sub_seeker["result"]["status"]["state"], "WORKING");
    assert_no_private_leak(&sub_seeker.to_string(), "seeker submit response");

    let (status, _, sub_tutor) = srv
        .post_json(
            "/a2a",
            Some(&tutor_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "6",
                "method": "message/send",
                "params": {
                    "skill": "submit_sealed_constraints",
                    "arguments": {
                        "task_id": tutor_task_id,
                        "room_id": room_id,
                        "participant_token": tutor_party_tok,
                        "room_key": room_key,
                        "constraints": sample_tutor_constraints()
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "tutor submit failed: {sub_tutor}");
    assert_eq!(sub_tutor["result"]["status"]["state"], "INPUT_REQUIRED");
    assert_no_private_leak(&sub_tutor.to_string(), "tutor submit response");

    let (status, _, prop_resp) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "7",
                "method": "message/send",
                "params": {
                    "skill": "propose_trial_slot",
                    "arguments": {
                        "task_id": seeker_task_id,
                        "participant_token": seeker_party_tok,
                        "slot_index": 18,
                        "duration_minutes": 60,
                        "modality": "online",
                        "fee_band": { "min_won": 60000, "max_won": 80000 }
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "propose failed: {prop_resp}");
    assert_eq!(prop_resp["result"]["status"]["state"], "INPUT_REQUIRED");

    let (status, _, accept_resp) = srv
        .post_json(
            "/a2a",
            Some(&tutor_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "8",
                "method": "message/send",
                "params": {
                    "skill": "respond_proposal",
                    "arguments": {
                        "task_id": tutor_task_id,
                        "participant_token": tutor_party_tok,
                        "action": "accept",
                        "room_key": room_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "accept failed: {accept_resp}");
    assert_eq!(accept_resp["result"]["status"]["state"], "AUTH_REQUIRED");

    for (label, bearer, tid, ptok) in [
        ("seeker", &seeker_tok, &seeker_task_id, &seeker_party_tok),
        ("tutor", &tutor_tok, &tutor_task_id, &tutor_party_tok),
    ] {
        let (status, _, consent_resp) = srv
            .post_json(
                "/a2a",
                Some(bearer),
                &[],
                &json!({
                    "jsonrpc": "2.0",
                    "id": format!("consent-{label}"),
                    "method": "message/send",
                    "params": {
                        "skill": "request_human_consent",
                        "arguments": {
                            "task_id": tid,
                            "participant_token": ptok,
                            "room_key": room_key
                        }
                    }
                }),
            )
            .await;
        assert_eq!(status, 200, "consent handoff failed: {consent_resp}");
        assert_eq!(consent_resp["result"]["status"]["state"], "AUTH_REQUIRED");
        let handoff_url = consent_resp["result"]["status"]["handoffUrl"]
            .as_str()
            .unwrap();
        assert!(handoff_url.starts_with(&format!("{}/r/{ptok}#{room_key}", srv.origin)));
        assert_no_private_leak(&consent_resp.to_string(), "consent handoff");
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if captured.lock().await.len() >= 4 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for push webhooks (got {})",
            captured.lock().await.len()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let hooks = captured.lock().await.clone();
    let states: Vec<&str> = hooks
        .iter()
        .map(|h| h.json_body["state"].as_str().unwrap())
        .collect();
    assert!(
        states.contains(&"WORKING"),
        "missing WORKING webhook: {states:?}"
    );
    assert!(
        states.contains(&"INPUT_REQUIRED"),
        "missing INPUT_REQUIRED webhook: {states:?}"
    );
    assert!(
        states.contains(&"AUTH_REQUIRED"),
        "missing AUTH_REQUIRED webhook: {states:?}"
    );
    for hook in &hooks {
        assert_eq!(hook.extension, BLIND_MATCH_EXTENSION_URI);
        assert!(verify_webhook_signature(
            &signing_key,
            &hook.timestamp,
            &hook.raw_body,
            &hook.signature
        ));
        let body_str = String::from_utf8_lossy(&hook.raw_body);
        assert_no_private_leak(&body_str, "push webhook");
        assert!(
            !body_str.contains(&room_key),
            "room_key leaked in push webhook"
        );
        assert!(
            !body_str.contains(&seeker_party_tok) && !body_str.contains(&tutor_party_tok),
            "participant_token leaked in push webhook"
        );
    }

    let room_store = RoomStore::new(
        pool.clone(),
        Arc::new(app::rooms::compute::EngineCompute::new()),
    );
    let seeker_pt = ParticipantToken::parse(&seeker_party_tok).unwrap();
    let tutor_pt = ParticipantToken::parse(&tutor_party_tok).unwrap();
    room_store
        .consent(RoomId(room_id), Side::Seeker, &seeker_pt)
        .await
        .unwrap();
    let final_outcome = room_store
        .consent(RoomId(room_id), Side::Tutor, &tutor_pt)
        .await
        .unwrap();
    assert_eq!(final_outcome.to, RoomStatus::Connected);

    let (status, _, task_get) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "get-final",
                "method": "tasks/get",
                "params": { "id": seeker_task_id }
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(task_get["result"]["status"]["state"], "COMPLETED");
    assert_no_private_leak(&task_get.to_string(), "tasks/get final");
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn sse_message_stream_and_tasks_resubscribe_emit_live_events(pool: PgPool) {
    let srv = TestServer::start(pool, false).await;
    let (tutor_id, _, tutor_tok) = srv.register_and_mint_token("tutor").await;
    let (_, _, seeker_tok) = srv.register_and_mint_token("seeker").await;

    let (status, _, open_resp) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "1",
                "method": "message/send",
                "params": { "skill": "open_match_room", "arguments": { "tutor_id": tutor_id } }
            }),
        )
        .await;
    assert_eq!(status, 200);
    let invite = &open_resp["result"]["artifacts"][0]["parts"][0]["data"];
    let room_id = invite["room_id"].as_str().unwrap().to_owned();
    let room_key = invite["room_key"].as_str().unwrap().to_owned();
    let seeker_party_tok = invite["participant_token"].as_str().unwrap().to_owned();
    let tutor_party_tok = invite["tutor_token"].as_str().unwrap().to_owned();
    let seeker_task_id = invite["task_id"].as_str().unwrap().to_owned();
    let tutor_task_id = invite["tutor_task_id"].as_str().unwrap().to_owned();

    let stream_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": "stream-1",
        "method": "message/stream",
        "params": {
            "skill": "submit_sealed_constraints",
            "arguments": {
                "task_id": seeker_task_id,
                "participant_token": seeker_party_tok,
                "room_key": room_key,
                "constraints": sample_seeker_constraints()
            }
        }
    }))
    .unwrap();
    let mut stream_conn = TcpStream::connect(srv.addr).await.unwrap();
    let req_bytes = format!(
        "POST /a2a HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {seeker_tok}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{stream_body}",
        srv.addr,
        stream_body.len()
    );
    stream_conn.write_all(req_bytes.as_bytes()).await.unwrap();
    let mut reader = BufReader::new(stream_conn);
    let mut sse_output = String::new();
    let mut line = String::new();
    while reader.read_line(&mut line).await.unwrap() > 0 {
        sse_output.push_str(&line);
        line.clear();
    }
    assert!(sse_output.contains("text/event-stream"));
    assert!(sse_output.contains("\"state\":\"WORKING\""));

    let resub_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": "resub-1",
        "method": "tasks/resubscribe",
        "params": { "id": seeker_task_id }
    }))
    .unwrap();
    let mut sse_conn = TcpStream::connect(srv.addr).await.unwrap();
    let resub_req = format!(
        "POST /a2a HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {seeker_tok}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resub_body}",
        srv.addr,
        resub_body.len()
    );
    sse_conn.write_all(resub_req.as_bytes()).await.unwrap();
    let mut sse_reader = BufReader::new(sse_conn);

    let mut initial_seen = false;
    for _ in 0..32 {
        let mut l = String::new();
        tokio::time::timeout(Duration::from_secs(2), sse_reader.read_line(&mut l))
            .await
            .unwrap()
            .unwrap();
        if l.contains("\"state\":\"WORKING\"") {
            initial_seen = true;
            break;
        }
    }
    assert!(initial_seen, "did not receive initial WORKING SSE event");

    let (status, _, tutor_sub) = srv
        .post_json(
            "/a2a",
            Some(&tutor_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "tutor-sub",
                "method": "message/send",
                "params": {
                    "skill": "submit_sealed_constraints",
                    "arguments": {
                        "task_id": tutor_task_id,
                        "room_id": room_id,
                        "participant_token": tutor_party_tok,
                        "room_key": room_key,
                        "constraints": sample_tutor_constraints()
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "tutor submit failed: {tutor_sub}");

    let mut live_input_required = String::new();
    for _ in 0..32 {
        let mut l = String::new();
        tokio::time::timeout(Duration::from_secs(2), sse_reader.read_line(&mut l))
            .await
            .unwrap()
            .unwrap();
        live_input_required.push_str(&l);
        if l.contains("\"state\":\"INPUT_REQUIRED\"") {
            break;
        }
    }
    assert!(
        live_input_required.contains("\"state\":\"INPUT_REQUIRED\""),
        "missing live INPUT_REQUIRED event: {live_input_required}"
    );
    assert!(
        live_input_required.contains("\"name\":\"match_report\""),
        "missing banded MatchReport artifact in SSE event: {live_input_required}"
    );
    assert_no_private_leak(&live_input_required, "SSE live event");
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn ssrf_idor_round_cap_and_pii_blocks_are_enforced(pool: PgPool) {
    let srv = TestServer::start(pool.clone(), false).await;
    let (tutor_id, _, tutor_tok) = srv.register_and_mint_token("tutor").await;
    let (_, _, seeker_tok) = srv.register_and_mint_token("seeker").await;
    let (_, _, attacker_tok) = srv.register_and_mint_token("seeker").await;

    let (status, _, open_resp) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "open",
                "method": "message/send",
                "params": { "skill": "open_match_room", "arguments": { "tutor_id": tutor_id } }
            }),
        )
        .await;
    assert_eq!(status, 200);
    let invite = &open_resp["result"]["artifacts"][0]["parts"][0]["data"];
    let room_id = invite["room_id"].as_str().unwrap();
    let room_key = invite["room_key"].as_str().unwrap();
    let seeker_party_tok = invite["participant_token"].as_str().unwrap();
    let tutor_party_tok = invite["tutor_token"].as_str().unwrap();
    let seeker_task_id = invite["task_id"].as_str().unwrap();
    let tutor_task_id = invite["tutor_task_id"].as_str().unwrap();

    for blocked_url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://127.0.0.1:5432/",
        "http://10.0.0.5/internal",
        "http://[64:ff9b::169.254.169.254]/",
        "http://[::127.0.0.1]/",
        "http://0.0.0.1/",
        "http://localhost.:5432/",
        "http://127.1:5432/",
        "http://2130706433:5432/",
        "http://0x7f000001:5432/",
    ] {
        let (status, _, resp) = srv
            .post_json(
                "/a2a",
                Some(&seeker_tok),
                &[],
                &json!({
                    "jsonrpc": "2.0",
                    "id": "ssrf",
                    "method": "tasks/pushNotificationConfig/set",
                    "params": {
                        "taskId": seeker_task_id,
                        "pushNotificationConfig": { "url": blocked_url }
                    }
                }),
            )
            .await;
        assert_eq!(
            status, 400,
            "SSRF URL should return 400: {blocked_url} -> {resp}"
        );
    }

    let (status, _, set_ok) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "push-ok",
                "method": "tasks/pushNotificationConfig/set",
                "params": {
                    "taskId": seeker_task_id,
                    "pushNotificationConfig": { "url": "https://agent.example.com/a2a/hook" }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);
    let config_id = set_ok["result"]["id"].as_str().unwrap();

    let (status, _, get_ok) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "push-get",
                "method": "tasks/pushNotificationConfig/get",
                "params": { "taskId": seeker_task_id, "configId": config_id }
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert!(get_ok["result"]["configs"][0]["signingKeyHex"].is_null());

    let (status, _, del_ok) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "push-del",
                "method": "tasks/pushNotificationConfig/delete",
                "params": { "taskId": seeker_task_id, "configId": config_id }
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(del_ok["result"]["deleted"], 1);

    let (status, _, idor_get) = srv
        .post_json(
            "/a2a",
            Some(&attacker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "idor-get",
                "method": "tasks/get",
                "params": { "id": seeker_task_id }
            }),
        )
        .await;
    assert_eq!(
        status, 403,
        "expected 403 on cross-principal tasks/get: {idor_get}"
    );

    let (status, _, idor_prop) = srv
        .post_json(
            "/a2a",
            Some(&attacker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "idor-prop",
                "method": "message/send",
                "params": {
                    "skill": "propose_trial_slot",
                    "arguments": {
                        "room_id": room_id,
                        "participant_token": seeker_party_tok,
                        "slot_index": 18,
                        "duration_minutes": 60,
                        "modality": "online",
                        "fee_band": { "min_won": 60000, "max_won": 80000 }
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        status, 403,
        "expected 403 on cross-principal propose: {idor_prop}"
    );

    for (tok, tid, pt, constraints) in [
        (
            &seeker_tok,
            seeker_task_id,
            seeker_party_tok,
            sample_seeker_constraints(),
        ),
        (
            &tutor_tok,
            tutor_task_id,
            tutor_party_tok,
            sample_tutor_constraints(),
        ),
    ] {
        let (status, _, resp) = srv
            .post_json(
                "/a2a",
                Some(tok),
                &[],
                &json!({
                    "jsonrpc": "2.0",
                    "id": "sub",
                    "method": "message/send",
                    "params": {
                        "skill": "submit_sealed_constraints",
                        "arguments": {
                            "task_id": tid,
                            "participant_token": pt,
                            "room_key": room_key,
                            "constraints": constraints
                        }
                    }
                }),
            )
            .await;
        assert_eq!(status, 200, "submit failed: {resp}");
    }

    for round in 1..=6u8 {
        let (tok, tid, pt) = if round % 2 == 1 {
            (&seeker_tok, seeker_task_id, seeker_party_tok)
        } else {
            (&tutor_tok, tutor_task_id, tutor_party_tok)
        };
        let (status, _, resp) = srv
            .post_json(
                "/a2a",
                Some(tok),
                &[],
                &json!({
                    "jsonrpc": "2.0",
                    "id": format!("round-{round}"),
                    "method": "message/send",
                    "params": {
                        "skill": "propose_trial_slot",
                        "arguments": {
                            "task_id": tid,
                            "participant_token": pt,
                            "slot_index": 17 + round,
                            "duration_minutes": 60,
                            "modality": "online",
                            "fee_band": { "min_won": 60000, "max_won": 80000 }
                        }
                    }
                }),
            )
            .await;
        if round <= 5 {
            assert_eq!(status, 200, "round {round} should succeed: {resp}");
        } else {
            assert_eq!(status, 400, "round 6 must be rejected with 400: {resp}");
            assert!(
                resp["error"]["message"].as_str().unwrap().contains('5'),
                "round 6 error must name 5-round limit: {resp}"
            );
            assert_eq!(resp["error"]["data"]["max_rounds"], 5);
        }
    }

    let bad_payloads = [
        json!({
            "bio": "Reach me on 010-9876-5432 anytime",
            "card": sample_public_card(false)
        }),
        json!({
            "bio": "Email me at tutor@example.com for private lessons",
            "card": sample_public_card(false)
        }),
        json!({
            "verification_badge": "verified",
            "card": sample_public_card(false)
        }),
        json!({
            "card": {
                "min_floor_won": 65000,
                "tutor_archetype": "type_b_academic",
                "supported_tracks": ["business_conversation"],
                "supported_age_bands": ["adult_exec"],
                "modality": "online",
                "district_band": "online_only",
                "fee_band": { "min_won": 60000, "max_won": 80000 },
                "availability_density": "open",
                "open_edu_affiliated": false,
                "verification_checked": []
            }
        }),
    ];

    for bad in &bad_payloads {
        let (a2a_status, _, a2a_resp) = srv
            .post_json(
                "/a2a",
                Some(&tutor_tok),
                &[],
                &json!({
                    "jsonrpc": "2.0",
                    "id": "pii-a2a",
                    "method": "message/send",
                    "params": { "skill": "publish_tutor_card", "arguments": bad }
                }),
            )
            .await;
        assert_eq!(a2a_status, 400, "A2A must reject PII/floor: {a2a_resp}");

        let (mcp_status, _, mcp_resp) = srv
            .post_json(
                "/mcp",
                Some(&tutor_tok),
                &[],
                &json!({
                    "jsonrpc": "2.0",
                    "id": "pii-mcp",
                    "method": "tools/call",
                    "params": { "name": "publish_tutor_card", "arguments": bad }
                }),
            )
            .await;
        assert_eq!(mcp_status, 400, "MCP must reject PII/floor: {mcp_resp}");
    }

    let card_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM tutor_cards")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        card_rows, 0,
        "rejected publish_tutor_card must write zero rows"
    );

    let (status, _, resp) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "no-human-consent",
                "method": "message/send",
                "params": {
                    "skill": "request_human_consent",
                    "arguments": {
                        "task_id": seeker_task_id,
                        "participant_token": seeker_party_tok,
                        "human_consent": true
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 400, "agent must not accept human_consent: {resp}");

    for camel_key in ["cardNumber", "humanConsent", "residentRegistrationNumber"] {
        let (status, _, camel_resp) = srv
            .post_json(
                "/a2a",
                Some(&seeker_tok),
                &[],
                &json!({
                    "jsonrpc": "2.0",
                    "id": format!("no-{camel_key}"),
                    "method": "message/send",
                    "params": {
                        "skill": "request_human_consent",
                        "arguments": {
                            "task_id": seeker_task_id,
                            "participant_token": seeker_party_tok,
                            camel_key: "forbidden"
                        }
                    }
                }),
            )
            .await;
        assert_eq!(
            status, 400,
            "agent must reject camelCase human-only key {camel_key}: {camel_resp}"
        );
    }

    let (status, _, tutor_open_resp) = srv
        .post_json(
            "/a2a",
            Some(&tutor_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "tutor-cannot-open",
                "method": "message/send",
                "params": {
                    "skill": "open_match_room",
                    "arguments": { "tutor_id": tutor_id }
                }
            }),
        )
        .await;
    assert_eq!(
        status, 403,
        "tutor principal must not open a match room: {tutor_open_resp}"
    );

    let (status, _, bad_cancel_resp) = srv
        .post_json(
            "/a2a",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "bad-cancel-token",
                "method": "tasks/cancel",
                "params": {
                    "id": seeker_task_id,
                    "participant_token": tutor_party_tok
                }
            }),
        )
        .await;
    assert_eq!(
        status, 403,
        "tasks/cancel with wrong participant_token must return 403: {bad_cancel_resp}"
    );
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn cross_protocol_seeker_mcp_to_tutor_a2a_with_url_elicitation(pool: PgPool) {
    let srv = TestServer::start(pool, true).await;
    let (webhook_url, captured) = start_webhook_receiver().await;

    let (tutor_id, _, tutor_tok) = srv.register_and_mint_token("tutor").await;
    let (_, _, seeker_tok) = srv.register_and_mint_token("seeker").await;

    let (status, headers, init_resp) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({ "jsonrpc": "2.0", "id": "init", "method": "initialize", "params": {} }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(init_resp["result"]["protocolVersion"], "2026-07-28");
    assert_eq!(
        headers
            .get("mcp-protocol-version")
            .and_then(|v| v.to_str().ok()),
        Some("2026-07-28")
    );

    let (status, _, list_resp) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({ "jsonrpc": "2.0", "id": "list", "method": "tools/list", "params": {} }),
        )
        .await;
    assert_eq!(status, 200);
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 8);
    for read_only in ["search_tutors", "get_match_report"] {
        let tool = tools
            .iter()
            .find(|t| t["name"] == read_only)
            .expect("missing tool");
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }
    let publish_tool = tools
        .iter()
        .find(|t| t["name"] == "publish_tutor_card")
        .expect("missing publish_tutor_card tool");
    assert_eq!(
        publish_tool["inputSchema"]["properties"]["verification_badge"]["enum"],
        json!(["self_declared"]),
        "MCP publish_tutor_card schema must not advertise verified self-attestation"
    );

    let (status, _, _) = srv
        .post_json(
            "/a2a",
            Some(&tutor_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "pub",
                "method": "message/send",
                "params": {
                    "skill": "publish_tutor_card",
                    "arguments": { "card": sample_public_card(false) }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);

    let (status, _, mcp_search) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "s1",
                "method": "tools/call",
                "params": {
                    "name": "search_tutors",
                    "arguments": { "goal_track": "business_conversation" }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        mcp_search["result"]["structuredContent"]["candidates"][0]["card"]["open_edu_affiliated"],
        false
    );

    let (status, _, mcp_open) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "s2",
                "method": "tools/call",
                "params": {
                    "name": "open_match_room",
                    "arguments": { "tutor_id": tutor_id }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);
    let invite = &mcp_open["result"]["structuredContent"];
    let room_id = invite["room_id"].as_str().unwrap();
    let room_key = invite["room_key"].as_str().unwrap();
    let seeker_party_tok = invite["participant_token"].as_str().unwrap();
    let tutor_party_tok = invite["tutor_token"].as_str().unwrap();
    let seeker_task_id = invite["task_id"].as_str().unwrap();
    let tutor_task_id = invite["tutor_task_id"].as_str().unwrap();

    let (status, _, _) = srv
        .post_json(
            "/a2a",
            Some(&tutor_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "t-push",
                "method": "tasks/pushNotificationConfig/set",
                "params": {
                    "taskId": tutor_task_id,
                    "pushNotificationConfig": { "url": webhook_url }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);

    let (status, _, mcp_sub) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "s3",
                "method": "tools/call",
                "params": {
                    "name": "submit_sealed_constraints",
                    "arguments": {
                        "task_id": seeker_task_id,
                        "participant_token": seeker_party_tok,
                        "room_key": room_key,
                        "constraints": sample_seeker_constraints()
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        mcp_sub["result"]["structuredContent"]["task_state"],
        "WORKING"
    );

    let (status, _, a2a_sub) = srv
        .post_json(
            "/a2a",
            Some(&tutor_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "t-sub",
                "method": "message/send",
                "params": {
                    "skill": "submit_sealed_constraints",
                    "arguments": {
                        "task_id": tutor_task_id,
                        "participant_token": tutor_party_tok,
                        "room_key": room_key,
                        "constraints": sample_tutor_constraints()
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(a2a_sub["result"]["status"]["state"], "INPUT_REQUIRED");

    let (status, _, mcp_report) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "s4",
                "method": "tools/call",
                "params": {
                    "name": "get_match_report",
                    "arguments": {
                        "room_id": room_id,
                        "participant_token": seeker_party_tok
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        mcp_report["result"]["structuredContent"]["match_report"]["fit_tier"],
        "strong_fit"
    );
    assert_no_private_leak(&mcp_report.to_string(), "MCP get_match_report");

    let (status, _, _) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "s5",
                "method": "tools/call",
                "params": {
                    "name": "propose_trial_slot",
                    "arguments": {
                        "room_id": room_id,
                        "participant_token": seeker_party_tok,
                        "slot_index": 18,
                        "duration_minutes": 60,
                        "modality": "online",
                        "fee_band": { "min_won": 60000, "max_won": 80000 }
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);

    let (status, _, tutor_accept) = srv
        .post_json(
            "/a2a",
            Some(&tutor_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "t-acc",
                "method": "message/send",
                "params": {
                    "skill": "respond_proposal",
                    "arguments": {
                        "task_id": tutor_task_id,
                        "participant_token": tutor_party_tok,
                        "action": "accept",
                        "room_key": room_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(tutor_accept["result"]["status"]["state"], "AUTH_REQUIRED");

    let (status, _, mcp_elicit) = srv
        .post_json(
            "/mcp",
            Some(&seeker_tok),
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": "s6",
                "method": "tools/call",
                "params": {
                    "name": "request_human_consent",
                    "arguments": {
                        "room_id": room_id,
                        "participant_token": seeker_party_tok,
                        "room_key": room_key
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "MCP consent elicitation failed: {mcp_elicit}");
    assert_eq!(mcp_elicit["result"]["elicitation"]["mode"], "url");
    let elicit_url = mcp_elicit["result"]["elicitation"]["url"].as_str().unwrap();
    assert!(elicit_url.starts_with(&format!("{}/r/{seeker_party_tok}#{room_key}", srv.origin)));
    assert_eq!(
        mcp_elicit["result"]["_meta"]["a2aTaskState"],
        "AUTH_REQUIRED"
    );
    assert_no_private_leak(&mcp_elicit.to_string(), "MCP URL elicitation");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if captured
            .lock()
            .await
            .iter()
            .any(|h| h.json_body["state"] == "AUTH_REQUIRED")
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[test]
fn config_refuses_loopback_push_flag_in_production() {
    let err = Config::from_lookup(|name| match name {
        "AGENT_ENV" => Some("production".to_owned()),
        "DATABASE_URL" => Some("postgres://localhost/postgres".to_owned()),
        "ALLOW_LOOPBACK_PUSH_FOR_TESTS" => Some("true".to_owned()),
        _ => None,
    })
    .unwrap_err();
    assert_eq!(
        err,
        ConfigError::ForbiddenInProduction {
            var: "ALLOW_LOOPBACK_PUSH_FOR_TESTS",
            value: "true",
        }
    );
}

#[tokio::test]
async fn push_delivery_ignores_stalled_unbounded_response_body() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000000\r\n\r\npartial")
                .await;
            // Hold the connection open indefinitely to prove the client does not hang or OOM.
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });

    let dispatcher = PushDispatcher::new(true);
    let payload = PushPayload::new(
        PushPayloadMeta {
            task_id: Uuid::new_v4(),
            room_id: None,
            context_id: Uuid::new_v4(),
            side: "tutor",
            state: TaskState::Working,
        },
        Vec::new(),
        None,
        time::OffsetDateTime::now_utc(),
    );

    let url = format!("http://{addr}/hook");
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        dispatcher.deliver(&url, &[7u8; 32], &payload),
    )
    .await
    .expect("push delivery hung reading unbounded response body");
    assert!(res.is_ok(), "expected 200 OK delivery to succeed: {res:?}");
}

#[test]
fn transcript_fixture_is_valid_json_and_matches_task_states() {
    let raw = include_str!("../../../fixtures/agent/seeker-tutor-a2a-transcript.json");
    let parsed: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(parsed["extension"], BLIND_MATCH_EXTENSION_URI);
    assert_no_private_leak(raw, "transcript fixture");
    for step in parsed["state_progression"].as_array().unwrap() {
        if let Some(st) = step.get("task_state").and_then(Value::as_str) {
            assert!(
                TaskState::parse(st).is_some(),
                "invalid task_state in fixture: {st}"
            );
        }
    }
}

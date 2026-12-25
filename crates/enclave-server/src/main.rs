#![forbid(unsafe_code)]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use enclave::{
    CredentialProvider, DEFAULT_MAX_SESSIONS, EnclaveKeys, FakeProvider, PartyToken, Secret,
    SessionStore, verify_party_token,
};
use engine::{MatchReport, VerificationLevel};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;

struct AppState {
    keys: EnclaveKeys,
    sessions: SessionStore,
    provider_fake: bool,
    provider: FakeProvider,
}

#[derive(Deserialize)]
struct AttestReq {
    nonce: String,
}

#[derive(Deserialize)]
struct MintPartyReq {
    room_id: String,
    side: String,
    level: VerificationLevel,
    persona: String,
    method: enclave::AuthMethod,
}

#[derive(Deserialize)]
struct CombineReq {
    room_id: String,
    seeker_token: PartyToken,
    tutor_token: PartyToken,
    report: MatchReport,
}

#[derive(Serialize)]
struct CombineResp {
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    match_token: Option<enclave::MatchToken>,
    flagged_sides: Vec<&'static str>,
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn json_resp(status: StatusCode, body: &[u8]) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("cache-control", "no-store")
        .body(Full::new(Bytes::copy_from_slice(body)))
        .expect("static response builder")
}

fn err_resp(status: StatusCode, msg: &str) -> Response<Full<Bytes>> {
    let body = serde_json::json!({ "error": msg });
    json_resp(status, body.to_string().as_bytes())
}

async fn handle(
    req: Request<Incoming>,
    state: Arc<AppState>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();

    let resp = match (method, path.as_str()) {
        (Method::GET, "/v1/health") => {
            let body =
                serde_json::json!({ "status": "ok", "key_id": state.keys.key_id().to_hex() });
            json_resp(StatusCode::OK, body.to_string().as_bytes())
        }
        (Method::POST, "/v1/attestation") => {
            let Ok(collected) = req.into_body().collect().await else {
                return Ok(err_resp(StatusCode::BAD_REQUEST, "bad body"));
            };
            let Ok(parsed) = serde_json::from_slice::<AttestReq>(&collected.to_bytes()) else {
                return Ok(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid attestation request",
                ));
            };
            let doc = state.keys.attest_local(&parsed.nonce);
            let body = serde_json::to_vec(&doc).unwrap_or_default();
            json_resp(StatusCode::OK, &body)
        }
        (Method::POST, "/v1/sessions") => match state.sessions.create().await {
            Ok(id) => {
                let body = serde_json::json!({ "session_id": id.as_str() });
                json_resp(StatusCode::CREATED, body.to_string().as_bytes())
            }
            Err(_) => err_resp(StatusCode::SERVICE_UNAVAILABLE, "session store full"),
        },
        (Method::POST, "/v1/party-token") => {
            if !state.provider_fake {
                return Ok(err_resp(StatusCode::FORBIDDEN, "dev mint disabled"));
            }
            let Ok(collected) = req.into_body().collect().await else {
                return Ok(err_resp(StatusCode::BAD_REQUEST, "bad body"));
            };
            let Ok(parsed) = serde_json::from_slice::<MintPartyReq>(&collected.to_bytes()) else {
                return Ok(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid party token request",
                ));
            };
            let secret_persona = Secret::new(parsed.persona);
            match state
                .provider
                .verify_persona(&secret_persona, parsed.method)
                .await
            {
                Ok(res) => match PartyToken::mint(
                    &state.keys,
                    parsed.room_id,
                    parsed.side,
                    parsed.level,
                    res.passed,
                    res.flagged,
                    now_unix() + 600,
                ) {
                    Ok(tok) => {
                        let body = serde_json::to_vec(&tok).unwrap_or_default();
                        json_resp(StatusCode::OK, &body)
                    }
                    Err(_) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "mint failed"),
                },
                Err(enclave::ProviderError::Cancelled) => {
                    err_resp(StatusCode::CONFLICT, "cancelled")
                }
                Err(enclave::ProviderError::UnknownPersona) => {
                    err_resp(StatusCode::BAD_REQUEST, "unknown persona")
                }
            }
        }
        (Method::POST, "/v1/combine") => {
            let Ok(collected) = req.into_body().collect().await else {
                return Ok(err_resp(StatusCode::BAD_REQUEST, "bad body"));
            };
            let Ok(parsed) = serde_json::from_slice::<CombineReq>(&collected.to_bytes()) else {
                return Ok(err_resp(StatusCode::BAD_REQUEST, "invalid combine request"));
            };
            let vk = state.keys.verifying_key();
            let now = now_unix();
            let Ok(seeker) = verify_party_token(&vk, &parsed.seeker_token, now) else {
                return Ok(err_resp(StatusCode::BAD_REQUEST, "invalid seeker token"));
            };
            let Ok(tutor) = verify_party_token(&vk, &parsed.tutor_token, now) else {
                return Ok(err_resp(StatusCode::BAD_REQUEST, "invalid tutor token"));
            };
            if seeker.room_id != parsed.room_id
                || tutor.room_id != parsed.room_id
                || seeker.side != "seeker"
                || tutor.side != "tutor"
                || seeker.level != tutor.level
            {
                return Ok(err_resp(StatusCode::BAD_REQUEST, "token mismatch"));
            }

            let mut flagged_sides = Vec::new();
            if !seeker.flagged_checks.is_empty() {
                flagged_sides.push("seeker");
            }
            if !tutor.flagged_checks.is_empty() {
                flagged_sides.push("tutor");
            }

            let resp_body = if !flagged_sides.is_empty() {
                CombineResp {
                    outcome: "held",
                    match_token: None,
                    flagged_sides,
                }
            } else {
                match enclave::MatchToken::mint(
                    &state.keys,
                    parsed.room_id,
                    parsed.report,
                    now + 86_400,
                ) {
                    Ok(tok) => CombineResp {
                        outcome: "connected",
                        match_token: Some(tok),
                        flagged_sides,
                    },
                    Err(_) => {
                        return Ok(err_resp(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "match mint failed",
                        ));
                    }
                }
            };
            let body = serde_json::to_vec(&resp_body).unwrap_or_default();
            json_resp(StatusCode::OK, &body)
        }
        (Method::POST, "/v1/credential-pdf/check") => {
            let Ok(collected) = req.into_body().collect().await else {
                return Ok(err_resp(StatusCode::BAD_REQUEST, "bad body"));
            };
            match enclave::inspect_credential_pdf_bytes(&collected.to_bytes()) {
                Ok(check) => {
                    let body = serde_json::to_vec(&check).unwrap_or_default();
                    json_resp(StatusCode::OK, &body)
                }
                Err(msg) => err_resp(StatusCode::BAD_REQUEST, msg),
            }
        }
        _ => err_resp(StatusCode::NOT_FOUND, "not found"),
    };

    Ok(resp)
}

#[tokio::main]
async fn main() {
    std::panic::set_hook(Box::new(|_| {
        use std::io::Write;
        let _ = std::io::stderr().write_all(b"enclave panic\n");
    }));

    let args: Vec<String> = std::env::args().collect();
    let mut listen: SocketAddr = "127.0.0.1:4000".parse().expect("default addr");
    let mut provider = String::from("fake");

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" if i + 1 < args.len() => {
                listen = args[i + 1].parse().expect("valid --listen addr");
                i += 2;
            }
            "--provider" if i + 1 < args.len() => {
                provider = args[i + 1].clone();
                i += 2;
            }
            _ => i += 1,
        }
    }

    if std::env::var("AGENT_ENV").as_deref() == Ok("production") && provider == "fake" {
        use std::io::Write;
        let _ = std::io::stderr().write_all(b"refusing fake provider in production\n");
        std::process::exit(1);
    }

    let state = Arc::new(AppState {
        keys: EnclaveKeys::generate_ephemeral(),
        sessions: SessionStore::new(DEFAULT_MAX_SESSIONS, Duration::from_secs(600)),
        provider_fake: provider == "fake",
        provider: FakeProvider,
    });

    let listener = TcpListener::bind(listen)
        .await
        .expect("bind enclave listener");
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "tutor-enclave listening on {listen}");

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let io = TokioIo::new(stream);
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let _ = http1::Builder::new()
                .serve_connection(io, service_fn(move |req| handle(req, Arc::clone(&st))))
                .await;
        });
    }
}

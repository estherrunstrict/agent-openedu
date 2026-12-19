use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use askama::Template;
use enclave::{
    AttestationNonce, AuthMethod, AuthPoll, CheckKind, CombineError, DisclosureChoice, Disclosures,
    FakeProvider, Identity, KeyRing, MatchToken, PartyAnswers, PartyHeader, PartyToken,
    ProviderError, RoomId, Secret, SessionError, SessionId, SessionPhase, SessionSpec,
    SessionStore, Side, TokenError, UnixSeconds, VerificationLevel, combine, refresh,
};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::{Method, Request, Response, StatusCode, header};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::dev;

const MAX_BODY_BYTES: usize = 64 * 1024;
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_WEB_SESSIONS: usize = 4_096;
const WEB_META_GRACE_SECS: i64 = 3_600;

const HTML_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; \
    img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'self'; \
    frame-ancestors 'none'";

const HSTS: &str = "max-age=31536000; includeSubDomains";

fn encode_check(kind: CheckKind) -> u8 {
    match kind {
        CheckKind::Identity => 1,
        CheckKind::BusinessRegistration => 2,
        CheckKind::PersonalTutorRegistration => 3,
    }
}

fn decode_check(code: u8) -> Option<CheckKind> {
    match code {
        1 => Some(CheckKind::Identity),
        2 => Some(CheckKind::BusinessRegistration),
        3 => Some(CheckKind::PersonalTutorRegistration),
        _ => None,
    }
}

fn check_label(kind: CheckKind) -> &'static str {
    match kind {
        CheckKind::Identity => "간편인증 본인 확인",
        CheckKind::BusinessRegistration => "국세청 사업자등록 상태 확인",
        CheckKind::PersonalTutorRegistration => "교육청 개인과외교습자 등록 확인",
    }
}

fn failed_check_label(kind: CheckKind) -> &'static str {
    match kind {
        CheckKind::Identity => "본인 확인 필요",
        CheckKind::BusinessRegistration => "사업자등록 확인 필요",
        CheckKind::PersonalTutorRegistration => "개인과외교습자 등록 확인 필요",
    }
}

#[derive(Zeroize, ZeroizeOnDrop)]
struct WebMeta {
    return_url: Option<String>,
    handle: Option<String>,
    failed_checks: Vec<u8>,
    #[zeroize(skip)]
    expires_at: UnixSeconds,
}

struct WebPageMeta {
    handle: Option<String>,
    failed_checks: Vec<CheckKind>,
}

#[derive(Default)]
pub struct WebSessions {
    entries: Mutex<HashMap<SessionId, WebMeta>>,
}

impl WebSessions {
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&self, id: SessionId, meta: WebMeta, now: UnixSeconds) {
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.len() >= MAX_WEB_SESSIONS {
            guard.retain(|_, existing| now < existing.expires_at);
            if guard.len() >= MAX_WEB_SESSIONS
                && let Some(oldest) = guard
                    .iter()
                    .min_by_key(|(_, existing)| existing.expires_at)
                    .map(|(key, _)| key.clone())
            {
                guard.remove(&oldest);
            }
        }
        guard.insert(id, meta);
    }

    fn set_handle(&self, id: &SessionId, handle: String) {
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(meta) = guard.get_mut(id) {
            meta.handle = Some(handle);
        }
    }

    fn set_failed_checks(&self, id: &SessionId, failed_checks: &[CheckKind]) {
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(meta) = guard.get_mut(id) {
            meta.failed_checks = failed_checks.iter().copied().map(encode_check).collect();
        }
    }

    fn page_meta(&self, id: &SessionId) -> Option<WebPageMeta> {
        let guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        guard.get(id).map(|meta| WebPageMeta {
            handle: meta.handle.clone(),
            failed_checks: meta
                .failed_checks
                .iter()
                .filter_map(|&code| decode_check(code))
                .collect(),
        })
    }

    fn get_return_url(&self, id: &SessionId) -> Option<String> {
        let guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        guard.get(id).and_then(|m| m.return_url.clone())
    }

    fn take_return_url(&self, id: &SessionId) -> Option<String> {
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        guard.remove(id).and_then(|m| m.return_url.clone())
    }

    pub fn evict_expired(&self, now: UnixSeconds) {
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        guard.retain(|_, meta| now < meta.expires_at);
    }
}

pub struct EnclaveState {
    pub keys: Arc<KeyRing>,
    pub sessions: Arc<SessionStore>,
    pub web_sessions: Arc<WebSessions>,
    pub match_ttl_secs: i64,
    pub dev_fake: Option<Arc<FakeProvider>>,
    pub app_origin: Option<String>,
}

#[derive(Template)]
#[template(path = "identity.html")]
struct IdentityPage {
    session_id: String,
    side: &'static str,
    side_label: &'static str,
    fee_label: &'static str,
    default_fee_man: u16,
    check_labels: Vec<&'static str>,
    is_dev_fake: bool,
}

#[derive(Template)]
#[template(path = "approve.html")]
struct ApprovePage {
    session_id: String,
    side: &'static str,
    ready: bool,
    fake_approve_path: Option<String>,
}

#[derive(Template)]
#[template(path = "notice.html")]
struct NoticePage {
    session_id: String,
    side: &'static str,
    failed_checks: Vec<&'static str>,
}

#[derive(Serialize)]
struct ErrorBody {
    error: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    return_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSessionRequest {
    room_id: RoomId,
    side: Side,
    level: VerificationLevel,
    room_expires_at: UnixSeconds,
    #[serde(default)]
    return_url: Option<String>,
}

#[derive(Serialize)]
struct SessionCreatedBody {
    session_id: SessionId,
    expires_at: UnixSeconds,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthRequest {
    identity: Identity,
    method: AuthMethod,
}

#[derive(Serialize)]
struct AuthResponse {
    handle: String,
}

#[derive(Serialize)]
struct StatusResponse {
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    return_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DisclosureRequest {
    choice: DisclosureChoice,
}

#[derive(Serialize)]
struct TokenResponse {
    party_token: PartyToken,
    header: PartyHeader,
    #[serde(skip_serializing_if = "Option::is_none")]
    return_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CombineRequest {
    token_a: PartyToken,
    token_b: PartyToken,
    #[serde(default)]
    disclosures: Disclosures,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshRequest {
    match_token: MatchToken,
}

#[derive(Serialize)]
struct RefreshResponse {
    match_token: MatchToken,
}

pub async fn route(
    state: Arc<EnclaveState>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    let hsts = state
        .app_origin
        .as_deref()
        .is_some_and(|origin| origin.starts_with("https://"));
    let response = dispatch(state, req).await;
    Ok(with_security_headers(response, hsts))
}

async fn dispatch(state: Arc<EnclaveState>, req: Request<Incoming>) -> Response<Full<Bytes>> {
    let (parts, body) = req.into_parts();
    let method = &parts.method;
    let path = parts.uri.path();
    let query = parts.uri.query();
    let headers = &parts.headers;

    if *method == Method::GET && path == "/v1/health" {
        return json_static(StatusCode::OK, r#"{"status":"ok"}"#);
    }

    if *method == Method::GET && path == "/static/auth.js" {
        return static_asset(
            include_bytes!("../static/auth.js"),
            "text/javascript; charset=utf-8",
        );
    }

    if *method == Method::GET && path == "/static/auth.css" {
        return static_asset(
            include_bytes!("../static/auth.css"),
            "text/css; charset=utf-8",
        );
    }

    if *method == Method::GET
        && let Some(rest) = path.strip_prefix("/s/")
    {
        return handle_page(&state, rest);
    }

    if *method == Method::GET && path == "/v1/attestation" {
        let Some(nonce_hex) = query.and_then(|q| query_param(q, "nonce")) else {
            return error_reply(StatusCode::BAD_REQUEST, "invalid_nonce");
        };
        let Some(nonce) = AttestationNonce::parse_hex(nonce_hex) else {
            return error_reply(StatusCode::BAD_REQUEST, "invalid_nonce");
        };
        let doc = state.keys.active().attest_local(&nonce, UnixSeconds::now());
        return json_reply(StatusCode::OK, &doc);
    }

    if *method == Method::GET
        && let Some(rest) = path.strip_prefix("/v1/sessions/")
    {
        if let Some(id_hex) = rest.strip_suffix("/status") {
            let Some(sid) = SessionId::parse_hex(id_hex) else {
                return error_reply(StatusCode::NOT_FOUND, "session_not_found");
            };
            return match state.sessions.poll_auth(&sid) {
                Ok(AuthPoll::Pending) => json_reply(
                    StatusCode::OK,
                    &StatusResponse {
                        state: "pending",
                        reason: None,
                        return_url: None,
                    },
                ),
                Ok(AuthPoll::Approved) => json_reply(
                    StatusCode::OK,
                    &StatusResponse {
                        state: "approved",
                        reason: None,
                        return_url: None,
                    },
                ),
                Err(err) => {
                    let return_url = is_terminal_error(err)
                        .then(|| state.web_sessions.get_return_url(&sid))
                        .flatten();
                    json_reply(
                        StatusCode::OK,
                        &StatusResponse {
                            state: "failed",
                            reason: Some(session_error_reason(err)),
                            return_url,
                        },
                    )
                }
            };
        }

        if let Some(id_hex) = rest.strip_suffix("/preview") {
            let Some(sid) = SessionId::parse_hex(id_hex) else {
                return error_reply(StatusCode::NOT_FOUND, "session_not_found");
            };
            return match state.sessions.preview(&sid) {
                Ok(preview) => json_reply(StatusCode::OK, &preview),
                Err(err) => {
                    let return_url = is_terminal_error(err)
                        .then(|| state.web_sessions.get_return_url(&sid))
                        .flatten();
                    session_error_reply(err, return_url)
                }
            };
        }
    }

    if let Some(rest) = path.strip_prefix("/dev/") {
        let Some(fake) = state.dev_fake.as_deref() else {
            return error_reply(StatusCode::NOT_FOUND, "not_found");
        };
        let Some((action, handle)) = rest.split_once('/') else {
            return error_reply(StatusCode::NOT_FOUND, "not_found");
        };
        if handle.contains('/') {
            return error_reply(StatusCode::NOT_FOUND, "not_found");
        }
        let body = match read_body(body).await {
            Ok(b) => b,
            Err(resp) => return resp,
        };
        return dev::handle(fake, method, action, handle, query, headers, &body);
    }

    if *method != Method::POST {
        return error_reply(StatusCode::NOT_FOUND, "not_found");
    }

    let body = match read_body(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let now = UnixSeconds::now();

    if path == "/v1/sessions" {
        let Ok(req) = serde_json::from_slice::<CreateSessionRequest>(&body) else {
            return error_reply(StatusCode::BAD_REQUEST, "invalid_request");
        };
        if let Some(ref url) = req.return_url
            && !validate_return_url(url, state.app_origin.as_deref(), state.dev_fake.is_some())
        {
            return error_reply(StatusCode::BAD_REQUEST, "invalid_request");
        }
        let spec = SessionSpec {
            room_id: req.room_id,
            side: req.side,
            level: req.level,
            room_expires_at: req.room_expires_at,
        };
        return match state.sessions.create(spec) {
            Ok((session_id, expires_at)) => {
                let retain_until = expires_at
                    .checked_add_secs(WEB_META_GRACE_SECS)
                    .unwrap_or(expires_at);
                state.web_sessions.insert(
                    session_id.clone(),
                    WebMeta {
                        return_url: req.return_url,
                        handle: None,
                        failed_checks: Vec::new(),
                        expires_at: retain_until,
                    },
                    now,
                );
                json_reply(
                    StatusCode::CREATED,
                    &SessionCreatedBody {
                        session_id,
                        expires_at,
                    },
                )
            }
            Err(err) => session_error_reply(err, None),
        };
    }

    if path == "/v1/combine" {
        let Ok(req) = serde_json::from_slice::<CombineRequest>(&body) else {
            return error_reply(StatusCode::BAD_REQUEST, "invalid_request");
        };
        return match combine(
            &state.keys,
            &req.token_a,
            &req.token_b,
            req.disclosures,
            state.match_ttl_secs,
            now,
        ) {
            Ok(out) => json_reply(StatusCode::OK, &out),
            Err(err) => combine_error_reply(err),
        };
    }

    if path == "/v1/refresh" {
        let Ok(req) = serde_json::from_slice::<RefreshRequest>(&body) else {
            return error_reply(StatusCode::BAD_REQUEST, "invalid_request");
        };
        return match refresh(&state.keys, &req.match_token, state.match_ttl_secs, now) {
            Ok(match_token) => json_reply(StatusCode::OK, &RefreshResponse { match_token }),
            Err(err) => combine_error_reply(err),
        };
    }

    if let Some(rest) = path.strip_prefix("/v1/sessions/") {
        let Some((id_hex, action)) = rest.split_once('/') else {
            return error_reply(StatusCode::NOT_FOUND, "not_found");
        };
        if action.contains('/') {
            return error_reply(StatusCode::NOT_FOUND, "not_found");
        }
        let Some(sid) = SessionId::parse_hex(id_hex) else {
            return error_reply(StatusCode::NOT_FOUND, "session_not_found");
        };
        return match action {
            "auth" => {
                let Ok(req) = serde_json::from_slice::<AuthRequest>(&body) else {
                    return error_reply(StatusCode::BAD_REQUEST, "invalid_request");
                };
                drop(body);
                match state
                    .sessions
                    .start_auth(&sid, Secret::new(req.identity), req.method)
                    .await
                {
                    Ok(handle) => {
                        let handle_str = handle.to_string();
                        state.web_sessions.set_handle(&sid, handle_str.clone());
                        json_reply(StatusCode::OK, &AuthResponse { handle: handle_str })
                    }
                    Err(err) => {
                        let return_url = (!matches!(err, SessionError::Provider(_))
                            && is_terminal_error(err))
                        .then(|| state.web_sessions.get_return_url(&sid))
                        .flatten();
                        session_error_reply(err, return_url)
                    }
                }
            }
            "answers" => {
                let Ok(answers) = serde_json::from_slice::<PartyAnswers>(&body) else {
                    return error_reply(StatusCode::BAD_REQUEST, "invalid_request");
                };
                drop(body);
                match state.sessions.set_answers(&sid, answers) {
                    Ok(()) => json_static(StatusCode::OK, r#"{"ok":true}"#),
                    Err(err) => {
                        let return_url = is_terminal_error(err)
                            .then(|| state.web_sessions.get_return_url(&sid))
                            .flatten();
                        session_error_reply(err, return_url)
                    }
                }
            }
            "finish" => {
                drop(body);
                match state.sessions.finish(&sid).await {
                    Ok(preview) => {
                        if preview.requires_disclosure {
                            state
                                .web_sessions
                                .set_failed_checks(&sid, &preview.failed_checks);
                        }
                        json_reply(StatusCode::OK, &preview)
                    }
                    Err(err) => {
                        let return_url = is_terminal_error(err)
                            .then(|| state.web_sessions.get_return_url(&sid))
                            .flatten();
                        session_error_reply(err, return_url)
                    }
                }
            }
            "disclosure" => {
                let Ok(req) = serde_json::from_slice::<DisclosureRequest>(&body) else {
                    return error_reply(StatusCode::BAD_REQUEST, "invalid_request");
                };
                drop(body);
                match state.sessions.set_disclosure(&sid, req.choice) {
                    Ok(()) => json_static(StatusCode::OK, r#"{"ok":true}"#),
                    Err(err) => {
                        let return_url = is_terminal_error(err)
                            .then(|| state.web_sessions.get_return_url(&sid))
                            .flatten();
                        session_error_reply(err, return_url)
                    }
                }
            }
            "token" => match state.sessions.issue_token(&sid, state.keys.active()) {
                Ok((party_token, header)) => {
                    let return_url = state.web_sessions.take_return_url(&sid);
                    json_reply(
                        StatusCode::OK,
                        &TokenResponse {
                            party_token,
                            header,
                            return_url,
                        },
                    )
                }
                Err(err) => {
                    let return_url = is_terminal_error(err)
                        .then(|| state.web_sessions.get_return_url(&sid))
                        .flatten();
                    session_error_reply(err, return_url)
                }
            },
            _ => error_reply(StatusCode::NOT_FOUND, "not_found"),
        };
    }

    error_reply(StatusCode::NOT_FOUND, "not_found")
}

fn handle_page(state: &EnclaveState, rest: &str) -> Response<Full<Bytes>> {
    let (id_hex, sub) = match rest.split_once('/') {
        Some((id, sub)) if !sub.contains('/') => (id, Some(sub)),
        Some(_) => return session_ended_page(StatusCode::NOT_FOUND),
        None => (rest, None),
    };
    let Some(sid) = SessionId::parse_hex(id_hex) else {
        return session_ended_page(StatusCode::NOT_FOUND);
    };
    let snapshot = match state.sessions.inspect(&sid) {
        Ok(snap) => snap,
        Err(err @ (SessionError::Expired | SessionError::RoomExpired | SessionError::NotFound)) => {
            if let Some(url) = state.web_sessions.get_return_url(&sid) {
                let reason = if matches!(err, SessionError::NotFound) {
                    "session_expired"
                } else {
                    session_error_reason(err)
                };
                return redirect(&format!("{url}?e={reason}"));
            }
            let status = if matches!(err, SessionError::NotFound) {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::GONE
            };
            return session_ended_page(status);
        }
        Err(_) => return session_ended_page(StatusCode::NOT_FOUND),
    };
    let meta = state.web_sessions.page_meta(&sid);
    let sid_hex = sid.to_hex();
    let has_failed_checks = meta.as_ref().is_some_and(|m| !m.failed_checks.is_empty());
    let side = snapshot.side.as_str();
    let (side_label, fee_label, default_fee_man) = match snapshot.side {
        Side::Seeker => ("학습자·학부모", "희망 시간당 예산 상한", 8),
        Side::Tutor => ("튜터", "최소 시간당 수업료 하한", 6),
    };

    match sub {
        None => match snapshot.phase {
            SessionPhase::Open => {
                let check_labels = snapshot
                    .level
                    .canonical_checks()
                    .into_iter()
                    .map(check_label)
                    .collect();
                render_template(IdentityPage {
                    session_id: sid_hex,
                    side,
                    side_label,
                    fee_label,
                    default_fee_man,
                    check_labels,
                    is_dev_fake: state.dev_fake.is_some(),
                })
            }
            SessionPhase::Authing | SessionPhase::Collecting { .. } | SessionPhase::Finishing => {
                redirect(&format!("/s/{sid_hex}/approve"))
            }
            SessionPhase::AwaitingDisclosure => redirect(&format!("/s/{sid_hex}/notice")),
            SessionPhase::ReadyToMint if has_failed_checks => {
                redirect(&format!("/s/{sid_hex}/notice"))
            }
            SessionPhase::ReadyToMint => redirect(&format!("/s/{sid_hex}/approve")),
        },
        Some("approve") => match snapshot.phase {
            SessionPhase::Open => redirect(&format!("/s/{sid_hex}")),
            SessionPhase::AwaitingDisclosure => redirect(&format!("/s/{sid_hex}/notice")),
            SessionPhase::ReadyToMint if has_failed_checks => {
                redirect(&format!("/s/{sid_hex}/notice"))
            }
            SessionPhase::ReadyToMint => render_template(ApprovePage {
                session_id: sid_hex,
                side,
                ready: true,
                fake_approve_path: None,
            }),
            SessionPhase::Authing | SessionPhase::Collecting { .. } | SessionPhase::Finishing => {
                let fake_approve_path = state.dev_fake.as_ref().and_then(|_| {
                    meta.as_ref()
                        .and_then(|m| m.handle.as_deref())
                        .map(|h| format!("/dev/approve/{h}?s={sid_hex}"))
                });
                render_template(ApprovePage {
                    session_id: sid_hex,
                    side,
                    ready: false,
                    fake_approve_path,
                })
            }
        },
        Some("notice") => match snapshot.phase {
            SessionPhase::Open => redirect(&format!("/s/{sid_hex}")),
            SessionPhase::Authing | SessionPhase::Collecting { .. } | SessionPhase::Finishing => {
                redirect(&format!("/s/{sid_hex}/approve"))
            }
            SessionPhase::AwaitingDisclosure | SessionPhase::ReadyToMint => {
                let failed_checks: Vec<&'static str> = meta
                    .as_ref()
                    .map(|m| {
                        m.failed_checks
                            .iter()
                            .copied()
                            .map(failed_check_label)
                            .collect()
                    })
                    .unwrap_or_default();
                if failed_checks.is_empty() {
                    redirect(&format!("/s/{sid_hex}/approve"))
                } else {
                    render_template(NoticePage {
                        session_id: sid_hex,
                        side,
                        failed_checks,
                    })
                }
            }
        },
        Some(_) => session_ended_page(StatusCode::NOT_FOUND),
    }
}

fn render_template(page: impl Template) -> Response<Full<Bytes>> {
    match page.render() {
        Ok(html) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .body(Full::new(Bytes::from(html)))
            .expect("valid html response"),
        Err(_) => error_reply(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
    }
}

fn session_ended_page(status: StatusCode) -> Response<Full<Bytes>> {
    let html = r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta name="referrer" content="no-referrer"><title>인증 세션 종료 · auth.agent.openedu4u.com</title><link rel="stylesheet" href="/static/auth.css"></head><body><div class="app"><main><header class="top"><span class="brand">auth.agent.<span class="brand-accent">openedu4u.com</span></span><span class="top-title">세션 종료</span></header><div class="content"><div class="card"><h1 class="h1">인증 세션이 만료되었거나 찾을 수 없어요</h1><p class="sub">에이전트가 안내한 원래 매칭 방 링크에서 다시 시작해 주세요.</p></div></div></main></div></body></html>"#;
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .body(Full::new(Bytes::from_static(html.as_bytes())))
        .expect("valid html response")
}

fn redirect(location: &str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(header::LOCATION, location)
        .body(Full::new(Bytes::new()))
        .expect("valid redirect response")
}

fn static_asset(bytes: &'static [u8], content_type: &'static str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "public, max-age=300")
        .body(Full::new(Bytes::from_static(bytes)))
        .expect("valid static response")
}

pub(crate) fn normalize_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.bytes().any(|b| {
            b.is_ascii_control()
                || matches!(
                    b,
                    b' ' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>' | b'\\' | b'@'
                )
        })
    {
        return None;
    }
    let (scheme, authority) = if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        ("https", trimmed.strip_prefix("https://")?)
    };
    if authority.is_empty() || authority.contains('/') {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

fn is_loopback_authority(authority: &str) -> bool {
    let (host, port) = if let Some(rest) = authority.strip_prefix("[::1]") {
        match rest {
            "" => ("[::1]", None),
            r => match r.strip_prefix(':') {
                Some(p) => ("[::1]", Some(p)),
                None => return false,
            },
        }
    } else if let Some((h, p)) = authority.split_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    let loopback_host =
        host == "127.0.0.1" || host == "[::1]" || host.eq_ignore_ascii_case("localhost");
    let valid_port = match port {
        None => true,
        Some(p) => {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>().is_ok_and(|n| n > 0)
        }
    };
    loopback_host && valid_port
}

fn validate_return_url(raw: &str, allowed_origin: Option<&str>, dev_mode: bool) -> bool {
    if raw.bytes().any(|b| {
        b.is_ascii_control() || matches!(b, b' ' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>' | b'\\')
    }) {
        return false;
    }
    let (scheme, rest) = if let Some(r) = raw.strip_prefix("http://") {
        ("http", r)
    } else if let Some(r) = raw.strip_prefix("https://") {
        ("https", r)
    } else {
        return false;
    };
    let Some((authority, path)) = rest.split_once('/') else {
        return false;
    };
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let origin_ok = match allowed_origin {
        Some(expected) => format!("{scheme}://{authority}") == expected,
        None if dev_mode => scheme == "http" && is_loopback_authority(authority),
        None => false,
    };
    if !origin_ok {
        return false;
    }
    let Some(mid) = path
        .strip_prefix("r/")
        .and_then(|p| p.strip_suffix("/return"))
    else {
        return false;
    };
    mid.len() == 64 && mid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn session_error_reason(err: SessionError) -> &'static str {
    match err {
        SessionError::Provider(ProviderError::Cancelled) => "cancelled",
        SessionError::Provider(ProviderError::TimedOut) => "timeout",
        SessionError::Expired | SessionError::RoomExpired | SessionError::NotFound => {
            "session_expired"
        }
        _ => "provider_error",
    }
}

fn is_terminal_error(err: SessionError) -> bool {
    matches!(
        err,
        SessionError::NotFound
            | SessionError::Expired
            | SessionError::RoomExpired
            | SessionError::Provider(_)
            | SessionError::Convert(_)
            | SessionError::Coarse(_)
    )
}

async fn read_body(body: Incoming) -> Result<Zeroizing<Vec<u8>>, Response<Full<Bytes>>> {
    let mut limited = Limited::new(body, MAX_BODY_BYTES);
    let mut buf = Zeroizing::new(Vec::new());
    let fut = async {
        while let Some(frame_res) = limited.frame().await {
            let frame = match frame_res {
                Ok(frame) => frame,
                Err(err) if err.is::<LengthLimitError>() => {
                    return Err(error_reply(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "payload_too_large",
                    ));
                }
                Err(_) => return Err(error_reply(StatusCode::BAD_REQUEST, "invalid_request")),
            };
            if let Some(data) = frame.data_ref() {
                if buf.len() + data.len() > MAX_BODY_BYTES {
                    return Err(error_reply(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "payload_too_large",
                    ));
                }
                buf.extend_from_slice(data);
            }
        }
        Ok(())
    };
    match tokio::time::timeout(BODY_READ_TIMEOUT, fut).await {
        Ok(Ok(())) => Ok(buf),
        Ok(Err(resp)) => Err(resp),
        Err(_) => Err(error_reply(StatusCode::REQUEST_TIMEOUT, "request_timeout")),
    }
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then_some(v)
    })
}

fn session_error_reply(err: SessionError, return_url: Option<String>) -> Response<Full<Bytes>> {
    let status = match err {
        SessionError::NotFound => StatusCode::NOT_FOUND,
        SessionError::Expired | SessionError::RoomExpired => StatusCode::GONE,
        SessionError::CapacityReached => StatusCode::SERVICE_UNAVAILABLE,
        SessionError::InvalidSpec | SessionError::SideMismatch => StatusCode::BAD_REQUEST,
        SessionError::AlreadyStarted
        | SessionError::AuthNotStarted
        | SessionError::AnswersRequired
        | SessionError::AlreadyFinished
        | SessionError::DisclosureRequired
        | SessionError::NotFlagged
        | SessionError::InvalidState => StatusCode::CONFLICT,
        SessionError::Provider(ProviderError::Cancelled) => StatusCode::CONFLICT,
        SessionError::Provider(ProviderError::TimedOut) => StatusCode::REQUEST_TIMEOUT,
        SessionError::Provider(ProviderError::NotFound) => StatusCode::NOT_FOUND,
        SessionError::Provider(ProviderError::Unavailable) => StatusCode::SERVICE_UNAVAILABLE,
        SessionError::Provider(ProviderError::Malformed { .. }) => StatusCode::BAD_GATEWAY,
        SessionError::Convert(_) | SessionError::Coarse(_) => StatusCode::UNPROCESSABLE_ENTITY,
        SessionError::Token(tok) => token_status(tok),
    };
    let reason = return_url.is_some().then(|| session_error_reason(err));
    let bytes = serde_json::to_vec(&ErrorBody {
        error: err.code(),
        reason,
        return_url,
    })
    .expect("error serializes");
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(bytes)))
        .expect("valid response")
}

fn combine_error_reply(err: CombineError) -> Response<Full<Bytes>> {
    let status = match err {
        CombineError::Token(tok) => token_status(tok),
        CombineError::RoomMismatch
        | CombineError::SameSide
        | CombineError::LevelMismatch
        | CombineError::InvalidTtl => StatusCode::BAD_REQUEST,
        CombineError::NotFlagged | CombineError::HeldNotRefreshable => StatusCode::CONFLICT,
    };
    error_reply(status, err.code())
}

fn token_status(err: TokenError) -> StatusCode {
    match err {
        TokenError::Malformed
        | TokenError::WrongKind
        | TokenError::UnknownKey
        | TokenError::InvalidSignature
        | TokenError::DecryptFailed
        | TokenError::CheckMismatch => StatusCode::BAD_REQUEST,
        TokenError::Expired => StatusCode::GONE,
    }
}

fn json_static(status: StatusCode, body: &'static str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from_static(body.as_bytes())))
        .expect("valid response")
}

fn json_reply<T: Serialize>(status: StatusCode, value: &T) -> Response<Full<Bytes>> {
    match serde_json::to_vec(value) {
        Ok(bytes) => Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(bytes)))
            .expect("valid response"),
        Err(_) => error_reply(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
    }
}

fn error_reply(status: StatusCode, code: &'static str) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(&ErrorBody {
        error: code,
        reason: None,
        return_url: None,
    })
    .expect("fixed error serializes");
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(bytes)))
        .expect("valid response")
}

fn with_security_headers(mut response: Response<Full<Bytes>>, hsts: bool) -> Response<Full<Bytes>> {
    let headers = response.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(header::HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_FRAME_OPTIONS,
        header::HeaderValue::from_static("DENY"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static(HTML_CSP),
    );
    if hsts {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            header::HeaderValue::from_static(HSTS),
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_url_validation_checks_origin_and_hex_token() {
        let good_token = "a".repeat(64);
        let url = format!("http://127.0.0.1:3000/r/{good_token}/return");
        assert!(validate_return_url(&url, None, true));
        assert!(!validate_return_url(&url, None, false));
        assert!(validate_return_url(
            &url,
            Some("http://127.0.0.1:3000"),
            false
        ));
        assert!(!validate_return_url(
            &url,
            Some("https://agent.openedu4u.com"),
            true
        ));
        assert!(!validate_return_url(
            "http://127.0.0.1:3000/r/short/return",
            None,
            true
        ));
    }

    #[test]
    fn combine_and_token_error_status_codes_match_http_contract() {
        assert_eq!(
            combine_error_reply(CombineError::Token(TokenError::InvalidSignature)).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            combine_error_reply(CombineError::Token(TokenError::DecryptFailed)).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            combine_error_reply(CombineError::RoomMismatch).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            combine_error_reply(CombineError::LevelMismatch).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            combine_error_reply(CombineError::HeldNotRefreshable).status(),
            StatusCode::CONFLICT
        );
    }

    #[test]
    fn browser_pages_and_static_assets_render_with_strict_security_headers() {
        let fake = Arc::new(FakeProvider::new());
        let sessions = Arc::new(SessionStore::new(
            fake.clone(),
            SessionStore::DEFAULT_LIMITS,
        ));
        let keys = Arc::new(KeyRing::single(enclave::EnclaveKeys::ephemeral()));
        let web_sessions = Arc::new(WebSessions::new());
        let now = UnixSeconds::now();
        let spec = SessionSpec {
            room_id: RoomId::generate(),
            side: Side::Tutor,
            level: VerificationLevel::with_checks([
                CheckKind::Identity,
                CheckKind::BusinessRegistration,
            ]),
            room_expires_at: now.checked_add_secs(3600).unwrap(),
        };
        let (sid, exp) = sessions.create(spec).unwrap();
        web_sessions.insert(
            sid.clone(),
            WebMeta {
                return_url: Some(format!("http://127.0.0.1:3000/r/{}/return", "a".repeat(64))),
                handle: Some("fake-handle123".to_owned()),
                failed_checks: vec![encode_check(CheckKind::BusinessRegistration)],
                expires_at: exp.checked_add_secs(600).unwrap(),
            },
            now,
        );
        let state = EnclaveState {
            keys,
            sessions,
            web_sessions,
            match_ttl_secs: 3600,
            dev_fake: Some(fake),
            app_origin: Some("http://127.0.0.1:3000".to_owned()),
        };

        let id_resp = with_security_headers(handle_page(&state, &sid.to_hex()), false);
        assert_eq!(id_resp.status(), StatusCode::OK);
        assert_eq!(
            id_resp
                .headers()
                .get(header::REFERRER_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("no-referrer")
        );
        let csp = id_resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("frame-ancestors 'none'"));

        let missing = handle_page(&state, "not-valid-hex");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let css = with_security_headers(
            static_asset(
                include_bytes!("../static/auth.css"),
                "text/css; charset=utf-8",
            ),
            false,
        );
        assert_eq!(css.status(), StatusCode::OK);
        let js_bytes = include_bytes!("../static/auth.js");
        let js = with_security_headers(
            static_asset(js_bytes, "text/javascript; charset=utf-8"),
            false,
        );
        assert_eq!(js.status(), StatusCode::OK);
        let js_src = std::str::from_utf8(js_bytes).expect("utf-8 auth.js");
        assert!(js_src.contains("oe:ek:"));
        assert!(js_src.contains("\"#k=\" + savedKey + \"&pt=\""));
    }
}

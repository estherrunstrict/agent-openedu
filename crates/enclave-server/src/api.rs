use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use enclave::{
    AttestationNonce, AuthMethod, AuthPoll, CombineError, DisclosureChoice, Disclosures,
    FakeProvider, Identity, KeyRing, MatchToken, PartyAnswers, PartyHeader, PartyToken,
    ProviderError, RoomId, Secret, SessionError, SessionId, SessionSpec, SessionStore, Side,
    TokenError, UnixSeconds, VerificationLevel, combine, refresh,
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

#[derive(Zeroize, ZeroizeOnDrop)]
struct WebMeta {
    return_url: Option<String>,
    handle: Option<String>,
    #[zeroize(skip)]
    expires_at: UnixSeconds,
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
                    Ok(preview) => json_reply(StatusCode::OK, &preview),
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
}

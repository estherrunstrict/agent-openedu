use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde_json::{Value, json};

use crate::agent::AgentState;
use crate::agent::oauth::{
    AuthenticatedPrincipal, AuthorizeRequest, OAuthError, RegisterClientRequest, TokenRequest,
    authorization_server_metadata, protected_resource_metadata,
};

pub async fn oauth_authorization_server(State(state): State<AgentState>) -> Json<Value> {
    Json(authorization_server_metadata(&state.config.public_origin))
}

pub async fn oauth_protected_resource(State(state): State<AgentState>) -> Json<Value> {
    Json(protected_resource_metadata(&state.config.public_origin))
}

pub async fn register_client(
    State(state): State<AgentState>,
    Json(req): Json<RegisterClientRequest>,
) -> Response {
    match state.oauth.register_client(req).await {
        Ok(client) => (StatusCode::CREATED, Json(json!(client))).into_response(),
        Err(err) => oauth_error_response(err),
    }
}

pub async fn authorize_get() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "POST")],
        Json(json!({
            "error": "invalid_request",
            "error_description": "GET /oauth/authorize is disabled; use POST /oauth/authorize with client authentication"
        })),
    )
        .into_response()
}

pub async fn authorize_post(
    State(state): State<AgentState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut req: AuthorizeRequest = match parse_json_or_form(&headers, &body) {
        Ok(req) => req,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_request", "error_description": msg })),
            )
                .into_response();
        }
    };
    if let Err(err) = apply_basic_client_auth(&headers, &mut req.client_id, &mut req.client_secret)
    {
        return oauth_error_response(err);
    }
    match state.oauth.authorize(req).await {
        Ok(resp) => (
            StatusCode::OK,
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::PRAGMA, "no-cache"),
            ],
            Json(json!(resp)),
        )
            .into_response(),
        Err(err) => oauth_error_response(err),
    }
}

pub async fn token(State(state): State<AgentState>, headers: HeaderMap, body: Bytes) -> Response {
    let mut req: TokenRequest = match parse_json_or_form(&headers, &body) {
        Ok(req) => req,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_request", "error_description": msg })),
            )
                .into_response();
        }
    };
    if let Err(err) = apply_basic_client_auth(&headers, &mut req.client_id, &mut req.client_secret)
    {
        return oauth_error_response(err);
    }
    match state.oauth.exchange_code(req).await {
        Ok(resp) => (
            StatusCode::OK,
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::PRAGMA, "no-cache"),
            ],
            Json(json!(resp)),
        )
            .into_response(),
        Err(err) => oauth_error_response(err),
    }
}

fn apply_basic_client_auth(
    headers: &HeaderMap,
    client_id: &mut String,
    client_secret: &mut Option<String>,
) -> Result<(), OAuthError> {
    let Some(raw) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return Ok(());
    };
    let Some(encoded) = raw
        .strip_prefix("Basic ")
        .or_else(|| raw.strip_prefix("basic "))
    else {
        return Err(OAuthError::InvalidClient(
            "Authorization header on OAuth client endpoints must use Basic scheme",
        ));
    };
    let decoded = BASE64_STANDARD
        .decode(encoded.trim())
        .map_err(|_| OAuthError::InvalidClient("invalid Basic Authorization encoding"))?;
    let pair = String::from_utf8(decoded)
        .map_err(|_| OAuthError::InvalidClient("invalid UTF-8 in Basic Authorization"))?;
    let (basic_id, basic_secret) = pair
        .split_once(':')
        .ok_or(OAuthError::InvalidClient("malformed Basic credentials"))?;
    if basic_id.is_empty() || basic_secret.is_empty() {
        return Err(OAuthError::InvalidClient("empty Basic credentials"));
    }
    if !client_id.is_empty() && client_id != basic_id {
        return Err(OAuthError::InvalidClient(
            "client_id mismatch between Authorization header and request body",
        ));
    }
    if client_secret
        .as_deref()
        .is_some_and(|body_secret| body_secret != basic_secret)
    {
        return Err(OAuthError::InvalidClient(
            "client_secret mismatch between Authorization header and request body",
        ));
    }
    *client_id = basic_id.to_owned();
    *client_secret = Some(basic_secret.to_owned());
    Ok(())
}

pub async fn authenticate_bearer(
    state: &AgentState,
    headers: &HeaderMap,
) -> Result<AuthenticatedPrincipal, Response> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        });

    let Some(token) = raw else {
        return Err(unauthorized_response(
            &state.config.public_origin,
            "missing or malformed Authorization Bearer header",
        ));
    };

    state
        .oauth
        .authenticate_bearer(token)
        .await
        .map_err(|err| unauthorized_response(&state.config.public_origin, &err.to_string()))
}

pub fn unauthorized_response(public_origin: &str, detail: &str) -> Response {
    let origin = public_origin.trim_end_matches('/');
    let metadata_url = format!("{origin}/.well-known/oauth-protected-resource");
    let challenge = format!("Bearer resource_metadata=\"{metadata_url}\"");
    let mut resp = (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": "invalid_token",
            "error_description": detail
        })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&challenge) {
        resp.headers_mut().insert(header::WWW_AUTHENTICATE, val);
    }
    resp
}

fn oauth_error_response(err: OAuthError) -> Response {
    let status = match &err {
        OAuthError::InvalidRequest(_)
        | OAuthError::InvalidGrant(_)
        | OAuthError::UnsupportedGrantType => StatusCode::BAD_REQUEST,
        OAuthError::InvalidClient(_) | OAuthError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
        OAuthError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(json!({
            "error": err.oauth_code(),
            "error_description": err.to_string()
        })),
    )
        .into_response()
}

fn parse_json_or_form<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<T, String> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if content_type.contains("application/x-www-form-urlencoded") {
        let map = parse_urlencoded_map(body)?;
        serde_json::from_value(Value::Object(map)).map_err(|err| err.to_string())
    } else {
        serde_json::from_slice(body).map_err(|err| err.to_string())
    }
}

fn parse_urlencoded_map(body: &Bytes) -> Result<serde_json::Map<String, Value>, String> {
    let text = std::str::from_utf8(body).map_err(|_| "invalid UTF-8 form body".to_owned())?;
    let mut map = serde_json::Map::new();
    for pair in text.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(k)?;
        let val = percent_decode(v)?;
        map.insert(key, Value::String(val));
    }
    Ok(map)
}

fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err("truncated percent-encoding".to_owned());
                }
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .map_err(|_| "invalid percent-encoding".to_owned())?;
                let byte = u8::from_str_radix(hex, 16)
                    .map_err(|_| "invalid hex in percent-encoding".to_owned())?;
                out.push(byte);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "invalid UTF-8 after percent-decode".to_owned())
}

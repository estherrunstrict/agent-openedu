use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hyper::Uri;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use thiserror::Error;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::directory::PrincipalRole;

pub const AUTH_CODE_TTL_SECONDS: i64 = 300;
pub const ACCESS_TOKEN_TTL_SECONDS: i64 = 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedPrincipal {
    pub principal_id: Uuid,
    pub client_id: String,
    pub role: PrincipalRole,
    pub scope: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterClientRequest {
    #[serde(default)]
    pub client_id: Option<String>,
    pub redirect_uris: Vec<String>,
    pub role: PrincipalRole,
    #[serde(default)]
    pub principal_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisteredClient {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uris: Vec<String>,
    pub principal_id: Uuid,
    pub role: PrincipalRole,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthorizeRequest {
    pub response_type: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorizeResponse {
    pub code: String,
    pub redirect_uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub expires_in: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenRequest {
    pub grant_type: String,
    pub code: String,
    #[serde(default)]
    pub client_id: String,
    pub redirect_uri: String,
    pub code_verifier: String,
    #[serde(default)]
    pub client_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: i64,
    pub scope: String,
    pub principal_id: Uuid,
    pub role: PrincipalRole,
}

#[derive(Debug, Error)]
pub enum OAuthError {
    #[error("invalid_request: {0}")]
    InvalidRequest(&'static str),
    #[error("invalid_client: {0}")]
    InvalidClient(&'static str),
    #[error("invalid_grant: {0}")]
    InvalidGrant(&'static str),
    #[error("unsupported_grant_type")]
    UnsupportedGrantType,
    #[error("unauthorized: {0}")]
    Unauthorized(&'static str),
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

impl OAuthError {
    pub fn oauth_code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::InvalidClient(_) => "invalid_client",
            Self::InvalidGrant(_) => "invalid_grant",
            Self::UnsupportedGrantType => "unsupported_grant_type",
            Self::Unauthorized(_) => "invalid_token",
            Self::Db(_) => "server_error",
        }
    }
}

pub fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    Sha256::digest(input).into()
}

pub fn generate_opaque_token() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn pkce_s256_challenge(code_verifier: &str) -> String {
    let digest = Sha256::digest(code_verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn verify_pkce_s256(code_verifier: &str, expected_challenge: &str) -> bool {
    if !(43..=128).contains(&code_verifier.len()) {
        return false;
    }
    let valid_chars = code_verifier
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'));
    if !valid_chars {
        return false;
    }
    let computed = pkce_s256_challenge(code_verifier);
    constant_time_eq(computed.as_bytes(), expected_challenge.as_bytes())
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn validate_redirect_uri(raw_uri: &str) -> Result<(), OAuthError> {
    if raw_uri.is_empty() || raw_uri.len() > 2048 || raw_uri.chars().any(char::is_whitespace) {
        return Err(OAuthError::InvalidRequest("malformed redirect_uri"));
    }
    if raw_uri.contains('#') {
        return Err(OAuthError::InvalidRequest(
            "redirect_uri must not contain a fragment",
        ));
    }
    let uri: Uri = raw_uri
        .parse()
        .map_err(|_| OAuthError::InvalidRequest("malformed redirect_uri"))?;
    let scheme = uri
        .scheme_str()
        .ok_or(OAuthError::InvalidRequest("redirect_uri missing scheme"))?;
    let authority = uri
        .authority()
        .ok_or(OAuthError::InvalidRequest("redirect_uri missing host"))?;
    if authority.as_str().contains('@') {
        return Err(OAuthError::InvalidRequest(
            "redirect_uri must not contain userinfo",
        ));
    }
    let host = authority.host();
    if host.is_empty() {
        return Err(OAuthError::InvalidRequest("redirect_uri missing host"));
    }
    match scheme {
        "https" => Ok(()),
        "http"
            if host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]" =>
        {
            Ok(())
        }
        _ => Err(OAuthError::InvalidRequest(
            "redirect_uri must use https:// or loopback http:// (localhost, 127.0.0.1, [::1])",
        )),
    }
}

fn verify_client_secret(
    expected_secret_hash: Option<&[u8]>,
    provided_secret: Option<&str>,
) -> Result<(), OAuthError> {
    let expected_hash =
        expected_secret_hash.ok_or(OAuthError::InvalidClient("client has no configured secret"))?;
    if expected_hash.len() != 32 {
        return Err(OAuthError::InvalidClient("invalid client secret record"));
    }
    let provided = provided_secret
        .filter(|s| !s.is_empty())
        .ok_or(OAuthError::InvalidClient("client_secret required"))?;
    let provided_hash = sha256_bytes(provided.as_bytes());
    if !constant_time_eq(expected_hash, &provided_hash) {
        return Err(OAuthError::InvalidClient("invalid client_secret"));
    }
    Ok(())
}

pub fn authorization_server_metadata(public_origin: &str) -> Value {
    let origin = public_origin.trim_end_matches('/');
    json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "registration_endpoint": format!("{origin}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
        "scopes_supported": ["a2a", "mcp"]
    })
}

pub fn protected_resource_metadata(public_origin: &str) -> Value {
    let origin = public_origin.trim_end_matches('/');
    json!({
        "resource": origin,
        "authorization_servers": [origin],
        "bearer_methods_supported": ["header"],
        "scopes_supported": ["a2a", "mcp"],
        "resource_documentation": format!("{origin}/llms.txt")
    })
}

#[derive(Debug, Clone)]
pub struct OAuthStore {
    pool: PgPool,
}

impl OAuthStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn register_client(
        &self,
        req: RegisterClientRequest,
    ) -> Result<RegisteredClient, OAuthError> {
        if req.client_id.is_some() {
            return Err(OAuthError::InvalidRequest(
                "client_id is server-generated and cannot be caller-supplied",
            ));
        }
        if req.redirect_uris.is_empty() {
            return Err(OAuthError::InvalidRequest(
                "redirect_uris must include at least one URI",
            ));
        }
        for uri in &req.redirect_uris {
            validate_redirect_uri(uri)?;
        }

        let client_id = format!("cli_{}", generate_opaque_token());
        let client_secret = generate_opaque_token();
        let secret_hash = sha256_bytes(client_secret.as_bytes());

        let principal_id = req.principal_id.unwrap_or_else(Uuid::new_v4);
        let placeholder_api_key_hash = sha256_bytes(generate_opaque_token().as_bytes());

        let mut tx = self.pool.begin().await?;

        let inserted = sqlx::query(
            r#"
            INSERT INTO agent_principals (id, role, api_key_hash, card_mode, status)
            VALUES ($1, $2, $3, 'hosted', 'active')
            ON CONFLICT (id) DO NOTHING
            "#,
        )
        .bind(principal_id)
        .bind(req.role.as_str())
        .bind(placeholder_api_key_hash.as_slice())
        .execute(&mut *tx)
        .await?;

        if inserted.rows_affected() == 0 {
            return Err(OAuthError::InvalidRequest(
                "principal_id is already registered",
            ));
        }

        sqlx::query(
            r#"
            INSERT INTO oauth_clients (client_id, client_secret_hash, redirect_uris, principal_id, role)
            VALUES ($1, $2, $3, $4, $5)
            "#,
        )
        .bind(&client_id)
        .bind(secret_hash.as_slice())
        .bind(&req.redirect_uris)
        .bind(principal_id)
        .bind(req.role.as_str())
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(RegisteredClient {
            client_id,
            client_secret,
            redirect_uris: req.redirect_uris,
            principal_id,
            role: req.role,
        })
    }

    pub async fn authorize(&self, req: AuthorizeRequest) -> Result<AuthorizeResponse, OAuthError> {
        if req.client_id.trim().is_empty() {
            return Err(OAuthError::InvalidClient("client_id required"));
        }

        let row = sqlx::query(
            "SELECT client_secret_hash, redirect_uris, principal_id FROM oauth_clients WHERE client_id = $1",
        )
        .bind(&req.client_id)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Err(OAuthError::InvalidClient("unknown client_id"));
        };
        let expected_secret_hash: Option<Vec<u8>> = row.try_get("client_secret_hash")?;
        verify_client_secret(
            expected_secret_hash.as_deref(),
            req.client_secret.as_deref(),
        )?;

        if req.response_type != "code" {
            return Err(OAuthError::InvalidRequest("response_type must be 'code'"));
        }
        if req.code_challenge_method != "S256" {
            return Err(OAuthError::InvalidRequest(
                "code_challenge_method must be 'S256'",
            ));
        }
        if !(43..=128).contains(&req.code_challenge.len()) {
            return Err(OAuthError::InvalidRequest(
                "code_challenge must be a valid base64url S256 digest",
            ));
        }

        let redirect_uris: Vec<String> = row.try_get("redirect_uris")?;
        if !redirect_uris.iter().any(|u| u == &req.redirect_uri) {
            return Err(OAuthError::InvalidRequest("redirect_uri is not registered"));
        }
        let principal_id: Uuid = row.try_get("principal_id")?;

        let code = generate_opaque_token();
        let code_hash = sha256_bytes(code.as_bytes());
        let scope = req
            .scope
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "a2a mcp".to_owned());
        let expires_at = OffsetDateTime::now_utc() + Duration::seconds(AUTH_CODE_TTL_SECONDS);

        sqlx::query(
            r#"
            INSERT INTO oauth_auth_codes (
                code_hash, client_id, principal_id, code_challenge,
                code_challenge_method, redirect_uri, scope, expires_at
            )
            VALUES ($1, $2, $3, $4, 'S256', $5, $6, $7)
            "#,
        )
        .bind(code_hash.as_slice())
        .bind(&req.client_id)
        .bind(principal_id)
        .bind(&req.code_challenge)
        .bind(&req.redirect_uri)
        .bind(&scope)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;

        Ok(AuthorizeResponse {
            code,
            redirect_uri: req.redirect_uri,
            state: req.state,
            expires_in: AUTH_CODE_TTL_SECONDS,
        })
    }

    pub async fn exchange_code(&self, req: TokenRequest) -> Result<TokenResponse, OAuthError> {
        if req.grant_type != "authorization_code" {
            return Err(OAuthError::UnsupportedGrantType);
        }
        if req.client_id.trim().is_empty() {
            return Err(OAuthError::InvalidClient("client_id required"));
        }

        let code_hash = sha256_bytes(req.code.as_bytes());
        let now = OffsetDateTime::now_utc();
        let mut tx = self.pool.begin().await?;

        let client_row = sqlx::query(
            "SELECT client_secret_hash, principal_id, role FROM oauth_clients WHERE client_id = $1",
        )
        .bind(&req.client_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(client_row) = client_row else {
            return Err(OAuthError::InvalidClient("unknown client_id"));
        };
        let expected_secret_hash: Option<Vec<u8>> = client_row.try_get("client_secret_hash")?;
        verify_client_secret(
            expected_secret_hash.as_deref(),
            req.client_secret.as_deref(),
        )?;
        let client_role_str: String = client_row.try_get("role")?;
        let role = PrincipalRole::parse(&client_role_str)
            .map_err(|_| OAuthError::InvalidClient("invalid principal role"))?;

        // Atomically mark the code as consumed so concurrent or sequential replays always fail.
        let code_row = sqlx::query(
            r#"
            UPDATE oauth_auth_codes
            SET used_at = $3
            WHERE code_hash = $1
              AND client_id = $2
              AND used_at IS NULL
              AND expires_at > $3
            RETURNING principal_id, code_challenge, redirect_uri, scope
            "#,
        )
        .bind(code_hash.as_slice())
        .bind(&req.client_id)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(code_row) = code_row else {
            return Err(OAuthError::InvalidGrant(
                "authorization code is invalid, expired, or already used",
            ));
        };

        let principal_id: Uuid = code_row.try_get("principal_id")?;
        let code_challenge: String = code_row.try_get("code_challenge")?;
        let redirect_uri: String = code_row.try_get("redirect_uri")?;
        let scope: String = code_row.try_get("scope")?;

        if redirect_uri != req.redirect_uri {
            tx.commit().await?;
            return Err(OAuthError::InvalidGrant("redirect_uri mismatch"));
        }
        if !verify_pkce_s256(&req.code_verifier, &code_challenge) {
            tx.commit().await?;
            return Err(OAuthError::InvalidGrant("PKCE code_verifier mismatch"));
        }

        let access_token = generate_opaque_token();
        let token_hash = sha256_bytes(access_token.as_bytes());
        let expires_at = now + Duration::seconds(ACCESS_TOKEN_TTL_SECONDS);

        sqlx::query(
            r#"
            INSERT INTO oauth_tokens (token_hash, client_id, principal_id, role, scope, expires_at)
            VALUES ($1, $2, $3, $4, $5, $6)
            "#,
        )
        .bind(token_hash.as_slice())
        .bind(&req.client_id)
        .bind(principal_id)
        .bind(role.as_str())
        .bind(&scope)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(TokenResponse {
            access_token,
            token_type: "Bearer".to_owned(),
            expires_in: ACCESS_TOKEN_TTL_SECONDS,
            scope,
            principal_id,
            role,
        })
    }

    pub async fn authenticate_bearer(
        &self,
        bearer_token: &str,
    ) -> Result<AuthenticatedPrincipal, OAuthError> {
        let token = bearer_token.trim();
        if token.is_empty() {
            return Err(OAuthError::Unauthorized("missing bearer token"));
        }
        let token_hash = sha256_bytes(token.as_bytes());
        let now = OffsetDateTime::now_utc();

        let row = sqlx::query(
            r#"
            SELECT t.client_id, t.principal_id, t.role, t.scope, t.expires_at, t.revoked_at
            FROM oauth_tokens t
            JOIN agent_principals p ON p.id = t.principal_id
            WHERE t.token_hash = $1
              AND p.status = 'active'
            "#,
        )
        .bind(token_hash.as_slice())
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Err(OAuthError::Unauthorized("unknown bearer token"));
        };
        let revoked_at: Option<OffsetDateTime> = row.try_get("revoked_at")?;
        if revoked_at.is_some() {
            return Err(OAuthError::Unauthorized("token revoked"));
        }
        let expires_at: OffsetDateTime = row.try_get("expires_at")?;
        if expires_at <= now {
            return Err(OAuthError::Unauthorized("token expired"));
        }

        let role_str: String = row.try_get("role")?;
        let role = PrincipalRole::parse(&role_str)
            .map_err(|_| OAuthError::Unauthorized("invalid role"))?;

        Ok(AuthenticatedPrincipal {
            principal_id: row.try_get("principal_id")?,
            client_id: row.try_get("client_id")?,
            role,
            scope: row.try_get("scope")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_validates_rfc7636_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_s256_challenge(verifier), expected);
        assert!(verify_pkce_s256(verifier, expected));
        assert!(!verify_pkce_s256(
            "wrong_verifier_aaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            expected
        ));
        assert!(!verify_pkce_s256("too_short", expected));
    }

    #[test]
    fn redirect_uri_allows_https_and_exact_loopback_http_only() {
        for valid in [
            "https://client.example.com/cb",
            "http://localhost/cb",
            "http://localhost:8080/cb",
            "http://127.0.0.1:9000/cb",
            "http://[::1]:9000/cb",
        ] {
            assert!(
                validate_redirect_uri(valid).is_ok(),
                "expected valid redirect_uri: {valid}"
            );
        }
        for invalid in [
            "http://localhost.evil.example/cb",
            "http://127.0.0.1.evil.example/cb",
            "http://example.com/cb",
            "javascript:alert(1)",
            "https://user:pass@client.example.com/cb",
            "https://client.example.com/cb#fragment",
            "http://0.0.0.0/cb",
        ] {
            assert!(
                validate_redirect_uri(invalid).is_err(),
                "expected invalid redirect_uri to fail: {invalid}"
            );
        }
    }
}

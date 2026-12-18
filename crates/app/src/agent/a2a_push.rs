use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::{Method, Request, Uri, header};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use time::OffsetDateTime;
use tokio::net::{TcpStream, lookup_host};
use uuid::Uuid;

use super::a2a_schema::{Artifact, BLIND_MATCH_EXTENSION_URI, TaskState, format_timestamp};
use super::oauth::constant_time_eq;

const PUSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const PUSH_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RETRY_ATTEMPTS: usize = 3;
const RETRY_BACKOFF_MS: [u64; 3] = [0, 100, 300];

const FORBIDDEN_PUSH_KEYS: [&str; 8] = [
    "max_budget_won",
    "min_floor_won",
    "room_key",
    "participant_token",
    "tutor_token",
    "phone",
    "email",
    "kakao_id",
];

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PushError {
    #[error("invalid push webhook URL: {0}")]
    InvalidUrl(&'static str),
    #[error("push webhook target rejected by SSRF guard: {0}")]
    SsrfBlocked(&'static str),
    #[error("push webhook payload failed privacy check")]
    PrivacyViolation,
    #[error("push webhook delivery failed: {0}")]
    DeliveryFailed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPushTarget {
    pub url: String,
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
    pub authority: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushPayload {
    pub event: String,
    pub extension: String,
    pub task_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_id: Option<Uuid>,
    pub context_id: Uuid,
    pub side: String,
    pub state: TaskState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<Artifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_url: Option<String>,
    pub timestamp: String,
}

pub struct PushPayloadMeta<'a> {
    pub task_id: Uuid,
    pub room_id: Option<Uuid>,
    pub context_id: Uuid,
    pub side: &'a str,
    pub state: TaskState,
}

impl PushPayload {
    pub fn new(
        meta: PushPayloadMeta<'_>,
        artifacts: Vec<Artifact>,
        handoff_url: Option<String>,
        now: OffsetDateTime,
    ) -> Self {
        Self {
            event: "task.status".to_owned(),
            extension: BLIND_MATCH_EXTENSION_URI.to_owned(),
            task_id: meta.task_id,
            room_id: meta.room_id,
            context_id: meta.context_id,
            side: meta.side.to_owned(),
            state: meta.state,
            artifacts,
            handoff_url,
            timestamp: format_timestamp(now),
        }
    }

    pub fn to_checked_json_bytes(&self) -> Result<Vec<u8>, PushError> {
        let value = serde_json::to_value(self).map_err(|_| PushError::PrivacyViolation)?;
        if contains_forbidden_push_key(&value) {
            return Err(PushError::PrivacyViolation);
        }
        serde_json::to_vec(&value).map_err(|_| PushError::PrivacyViolation)
    }
}

fn contains_forbidden_push_key(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            FORBIDDEN_PUSH_KEYS.contains(&lower.as_str()) || contains_forbidden_push_key(v)
        }),
        serde_json::Value::Array(items) => items.iter().any(contains_forbidden_push_key),
        _ => false,
    }
}

pub fn validate_push_url(
    raw_url: &str,
    allow_loopback_for_tests: bool,
) -> Result<ValidatedPushTarget, PushError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err(PushError::InvalidUrl("URL must be 1..=2048 bytes"));
    }
    if trimmed.contains('#') {
        return Err(PushError::InvalidUrl(
            "fragments are not allowed in push URLs",
        ));
    }

    let uri: Uri = trimmed
        .parse()
        .map_err(|_| PushError::InvalidUrl("malformed URI"))?;
    let scheme = uri
        .scheme_str()
        .ok_or(PushError::InvalidUrl("missing scheme"))?;
    if scheme != "http" && scheme != "https" {
        return Err(PushError::SsrfBlocked(
            "only http and https schemes are allowed",
        ));
    }

    let authority = uri
        .authority()
        .ok_or(PushError::InvalidUrl("missing host authority"))?;
    if authority.as_str().contains('@') {
        return Err(PushError::InvalidUrl(
            "userinfo is not allowed in push URLs",
        ));
    }

    let raw_host = authority.host();
    if raw_host.is_empty() {
        return Err(PushError::InvalidUrl("empty host"));
    }
    let host_unbracketed = raw_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw_host);
    let port = authority
        .port_u16()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });

    if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        validate_ip(ip, allow_loopback_for_tests)?;
    } else {
        let lower = host_unbracketed.to_ascii_lowercase();
        let is_loopback_name = lower == "localhost" || lower.ends_with(".localhost");
        if is_loopback_name {
            if !allow_loopback_for_tests {
                return Err(PushError::SsrfBlocked("loopback host is forbidden"));
            }
        } else if lower.ends_with(".local")
            || lower.ends_with(".internal")
            || lower == "metadata.google.internal"
        {
            return Err(PushError::SsrfBlocked(
                "private internal hostname is forbidden",
            ));
        }
    }

    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str().to_owned())
        .unwrap_or_else(|| "/".to_owned());

    Ok(ValidatedPushTarget {
        url: trimmed.to_owned(),
        scheme: scheme.to_owned(),
        host: host_unbracketed.to_owned(),
        port,
        path_and_query,
        authority: authority.as_str().to_owned(),
    })
}

pub fn validate_ip(ip: IpAddr, allow_loopback_for_tests: bool) -> Result<(), PushError> {
    match ip {
        IpAddr::V4(v4) => validate_ipv4(v4, allow_loopback_for_tests),
        IpAddr::V6(v6) => validate_ipv6(v6, allow_loopback_for_tests),
    }
}

fn validate_ipv4(ip: Ipv4Addr, allow_loopback_for_tests: bool) -> Result<(), PushError> {
    if ip.is_loopback() {
        if allow_loopback_for_tests {
            return Ok(());
        }
        return Err(PushError::SsrfBlocked("loopback IPv4 is forbidden"));
    }
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (64..=127).contains(&octets[1]);
    let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
    let is_reserved = octets[0] >= 240;
    if ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || is_cgnat
        || is_benchmark
        || is_reserved
    {
        return Err(PushError::SsrfBlocked(
            "private, link-local, or reserved IPv4 is forbidden",
        ));
    }
    Ok(())
}

fn validate_ipv6(ip: Ipv6Addr, allow_loopback_for_tests: bool) -> Result<(), PushError> {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return validate_ipv4(mapped, allow_loopback_for_tests);
    }
    if ip.is_loopback() {
        if allow_loopback_for_tests {
            return Ok(());
        }
        return Err(PushError::SsrfBlocked("loopback IPv6 is forbidden"));
    }
    let segments = ip.segments();
    let is_unique_local = (segments[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segments[0] & 0xffc0) == 0xfe80;
    if ip.is_unspecified() || ip.is_multicast() || is_unique_local || is_link_local {
        return Err(PushError::SsrfBlocked(
            "private, link-local, or reserved IPv6 is forbidden",
        ));
    }
    Ok(())
}

/// RFC 2104 HMAC-SHA256 over `sha2::Sha256`.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn sign_webhook(secret_hmac: &[u8], timestamp: &str, body: &[u8]) -> String {
    let mut msg = Vec::with_capacity(timestamp.len() + 1 + body.len());
    msg.extend_from_slice(timestamp.as_bytes());
    msg.push(b'.');
    msg.extend_from_slice(body);
    let mac = hmac_sha256(secret_hmac, &msg);
    format!("sha256={}", hex_encode(&mac))
}

pub fn verify_webhook_signature(
    secret_hmac: &[u8],
    timestamp: &str,
    body: &[u8],
    signature_header: &str,
) -> bool {
    let expected = sign_webhook(secret_hmac, timestamp, body);
    constant_time_eq(expected.as_bytes(), signature_header.trim().as_bytes())
}

#[derive(Debug, Clone)]
pub struct PushDispatcher {
    allow_loopback_for_tests: bool,
}

impl PushDispatcher {
    pub const fn new(allow_loopback_for_tests: bool) -> Self {
        Self {
            allow_loopback_for_tests,
        }
    }

    pub const fn allow_loopback_for_tests(&self) -> bool {
        self.allow_loopback_for_tests
    }

    pub async fn deliver(
        &self,
        url: &str,
        secret_hmac: &[u8],
        payload: &PushPayload,
    ) -> Result<(), PushError> {
        let target = validate_push_url(url, self.allow_loopback_for_tests)?;
        let body = payload.to_checked_json_bytes()?;
        let timestamp = OffsetDateTime::now_utc().unix_timestamp().to_string();
        let signature = sign_webhook(secret_hmac, &timestamp, &body);

        if target.scheme != "http" {
            return Err(PushError::DeliveryFailed(
                "https push delivery requires TLS connector enabled in Phase 1".to_owned(),
            ));
        }

        let mut last_err = PushError::DeliveryFailed("no attempts executed".to_owned());
        for (attempt, delay_ms) in RETRY_BACKOFF_MS.iter().take(MAX_RETRY_ATTEMPTS).enumerate() {
            if *delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(*delay_ms)).await;
            }
            match self
                .deliver_once(&target, &timestamp, &signature, &body)
                .await
            {
                Ok(()) => return Ok(()),
                Err(err) => {
                    tracing::warn!(
                        attempt = attempt + 1,
                        task_id = %payload.task_id,
                        "push webhook attempt failed"
                    );
                    last_err = err;
                }
            }
        }
        Err(last_err)
    }

    async fn deliver_once(
        &self,
        target: &ValidatedPushTarget,
        timestamp: &str,
        signature: &str,
        body: &[u8],
    ) -> Result<(), PushError> {
        let resolved: Vec<SocketAddr> = lookup_host((target.host.as_str(), target.port))
            .await
            .map_err(|_| PushError::DeliveryFailed("DNS lookup failed".to_owned()))?
            .collect();
        if resolved.is_empty() {
            return Err(PushError::DeliveryFailed(
                "DNS returned no addresses".to_owned(),
            ));
        }

        // Validate every resolved address before connecting to prevent DNS rebinding SSRF.
        for addr in &resolved {
            validate_ip(addr.ip(), self.allow_loopback_for_tests)?;
        }
        let pinned_addr = resolved[0];

        let stream = tokio::time::timeout(PUSH_CONNECT_TIMEOUT, TcpStream::connect(pinned_addr))
            .await
            .map_err(|_| PushError::DeliveryFailed("connect timeout".to_owned()))?
            .map_err(|_| PushError::DeliveryFailed("connect failed".to_owned()))?;
        let _ = stream.set_nodelay(true);

        let io = TokioIo::new(stream);
        let (mut sender, conn) = http1::handshake(io)
            .await
            .map_err(|_| PushError::DeliveryFailed("HTTP handshake failed".to_owned()))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let req = Request::builder()
            .method(Method::POST)
            .uri(&target.path_and_query)
            .header(header::HOST, &target.authority)
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-A2A-Event", "task.status")
            .header("X-A2A-Timestamp", timestamp)
            .header("X-A2A-Signature", signature)
            .header("X-A2A-Extension", BLIND_MATCH_EXTENSION_URI)
            .body(Full::new(Bytes::copy_from_slice(body)))
            .map_err(|_| PushError::DeliveryFailed("failed to build HTTP request".to_owned()))?;

        let resp = tokio::time::timeout(PUSH_REQUEST_TIMEOUT, sender.send_request(req))
            .await
            .map_err(|_| PushError::DeliveryFailed("request timeout".to_owned()))?
            .map_err(|_| PushError::DeliveryFailed("request send failed".to_owned()))?;

        let status = resp.status();
        let _ = resp.into_body().collect().await;
        if status.is_success() {
            Ok(())
        } else {
            Err(PushError::DeliveryFailed(format!(
                "receiver returned HTTP {}",
                status.as_u16()
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_guard_blocks_metadata_private_and_loopback_by_default() {
        let blocked = [
            "http://169.254.169.254/latest/meta-data/",
            "http://127.0.0.1:5432/",
            "http://10.0.0.1/hook",
            "http://172.16.0.1/hook",
            "http://192.168.1.1/hook",
            "http://[::1]:8080/hook",
            "http://[::ffff:127.0.0.1]/hook",
            "http://[::ffff:169.254.169.254]/latest/meta-data/",
            "http://localhost:8080/hook",
            "http://0.0.0.0/hook",
            "file:///etc/passwd",
            "ftp://example.com/hook",
        ];
        for url in blocked {
            assert!(
                validate_push_url(url, false).is_err(),
                "expected SSRF guard to reject {url}"
            );
        }
        assert!(validate_push_url("https://tutor.example.com/a2a/webhook", false).is_ok());
    }

    #[test]
    fn test_flag_allows_only_loopback_while_still_blocking_metadata_and_rfc1918() {
        assert!(validate_push_url("http://127.0.0.1:9999/hook", true).is_ok());
        assert!(validate_push_url("http://[::1]:9999/hook", true).is_ok());
        assert!(validate_push_url("http://169.254.169.254/latest/meta-data/", true).is_err());
        assert!(validate_push_url("http://10.0.0.1/hook", true).is_err());
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_case_2() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex_encode(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let sig = sign_webhook(b"secret", "1700000000", br#"{"state":"WORKING"}"#);
        assert!(verify_webhook_signature(
            b"secret",
            "1700000000",
            br#"{"state":"WORKING"}"#,
            &sig
        ));
        assert!(!verify_webhook_signature(
            b"wrong",
            "1700000000",
            br#"{"state":"WORKING"}"#,
            &sig
        ));
    }

    #[test]
    fn push_payload_rejects_forbidden_keys() {
        let bad = PushPayload::new(
            PushPayloadMeta {
                task_id: Uuid::new_v4(),
                room_id: None,
                context_id: Uuid::new_v4(),
                side: "tutor",
                state: TaskState::Working,
            },
            vec![Artifact::json_data(
                "leak",
                serde_json::json!({ "min_floor_won": 65000 }),
                None,
            )],
            None,
            OffsetDateTime::now_utc(),
        );
        assert_eq!(
            bad.to_checked_json_bytes(),
            Err(PushError::PrivacyViolation)
        );
    }
}

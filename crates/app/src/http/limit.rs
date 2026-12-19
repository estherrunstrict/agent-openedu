use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use askama::Template;
use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::agent::a2a_handlers::extract_skill_from_message_params;
use crate::agent::oauth::OAuthStore;
use crate::http::funnel::ClientAddr;

pub const ROOM_CREATE_LIMIT: usize = 10;
pub const ROOM_CREATE_LIMIT_PER_CLIENT: usize = 10;
pub const ROOM_CREATE_WINDOW: Duration = Duration::from_secs(60 * 60);
pub const AGENT_BURST_LIMIT_PER_IP: usize = 120;
pub const AGENT_BURST_LIMIT_PER_CLIENT: usize = 120;
pub const AGENT_BURST_WINDOW: Duration = Duration::from_secs(60);
pub const ENCLAVE_SESSION_LIMIT_PER_IP: usize = 30;
pub const ENCLAVE_SESSION_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

const PRUNE_START: usize = 4_096;
const MAX_ENTRIES: usize = 65_536;
const AGENT_BODY_LIMIT: usize = 2 * 1024 * 1024;

pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitConfig {
    pub room_create_per_ip: usize,
    pub room_create_per_client: usize,
    pub room_create_window: Duration,
    pub agent_burst_per_ip: usize,
    pub agent_burst_per_client: usize,
    pub agent_burst_window: Duration,
    pub enclave_sessions_per_ip: usize,
    pub enclave_session_window: Duration,
    pub enclave_daily_cap: u64,
}

impl RateLimitConfig {
    pub fn with_daily_cap(enclave_daily_cap: u64) -> Self {
        Self {
            room_create_per_ip: ROOM_CREATE_LIMIT,
            room_create_per_client: ROOM_CREATE_LIMIT_PER_CLIENT,
            room_create_window: ROOM_CREATE_WINDOW,
            agent_burst_per_ip: AGENT_BURST_LIMIT_PER_IP,
            agent_burst_per_client: AGENT_BURST_LIMIT_PER_CLIENT,
            agent_burst_window: AGENT_BURST_WINDOW,
            enclave_sessions_per_ip: ENCLAVE_SESSION_LIMIT_PER_IP,
            enclave_session_window: ENCLAVE_SESSION_WINDOW,
            enclave_daily_cap,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    Room,
    Burst,
    Session,
    DailyCap,
}

impl LimitKind {
    pub fn from_query(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("cap") => Self::DailyCap,
            Some("session") => Self::Session,
            Some("burst") => Self::Burst,
            _ => Self::Room,
        }
    }

    pub fn query_param(self) -> &'static str {
        match self {
            Self::Room => "room",
            Self::Burst => "burst",
            Self::Session => "session",
            Self::DailyCap => "cap",
        }
    }

    pub fn error_code(self) -> &'static str {
        match self {
            Self::Room | Self::Burst | Self::Session => "rate_limited",
            Self::DailyCap => "daily_cap_reached",
        }
    }

    pub fn limit_url(self) -> &'static str {
        match self {
            Self::Room => "/limited?kind=room",
            Self::Burst => "/limited?kind=burst",
            Self::Session => "/limited?kind=session",
            Self::DailyCap => "/limited?kind=cap",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitHit {
    pub kind: LimitKind,
    pub retry_after_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DailyCapStatus {
    pub cap: u64,
    pub remaining: u64,
}

impl DailyCapStatus {
    pub fn is_reached(self) -> bool {
        self.remaining == 0
    }
}

struct WindowMap<K> {
    max: usize,
    window: Duration,
    max_entries: usize,
    entries: HashMap<K, VecDeque<Instant>>,
    next_prune_at: usize,
}

impl<K: Eq + Hash + Clone> WindowMap<K> {
    fn new(max: usize, window: Duration) -> Self {
        Self::with_max_entries(max, window, MAX_ENTRIES)
    }

    fn with_max_entries(max: usize, window: Duration, max_entries: usize) -> Self {
        Self {
            max,
            window,
            max_entries,
            entries: HashMap::new(),
            next_prune_at: PRUNE_START.min(max_entries),
        }
    }

    fn peek(&self, key: &K, now: Instant) -> Option<u64> {
        if self.max == 0 || self.max_entries == 0 {
            return Some(ceil_secs(self.window));
        }
        let queue = self.entries.get(key)?;
        let active = queue
            .iter()
            .filter(|ts| now.saturating_duration_since(**ts) < self.window);
        let mut count = 0usize;
        let mut oldest = None;
        for ts in active {
            if oldest.is_none() {
                oldest = Some(*ts);
            }
            count += 1;
        }
        if count >= self.max {
            let earliest = oldest.unwrap_or(now);
            let left = self
                .window
                .saturating_sub(now.saturating_duration_since(earliest));
            Some(ceil_secs(left))
        } else {
            None
        }
    }

    fn check(&mut self, key: K, now: Instant) -> Result<(), u64> {
        if let Some(queue) = self.entries.get_mut(&key) {
            return record_in_queue(queue, self.max, self.window, now);
        }
        if self.max == 0 || self.max_entries == 0 {
            return Err(ceil_secs(self.window));
        }
        if self.entries.len() >= self.max_entries {
            self.prune(now);
            if self.entries.len() >= self.max_entries {
                self.evict_one();
            }
        } else if self.entries.len() >= self.next_prune_at {
            self.prune(now);
        }
        let mut queue = VecDeque::with_capacity(1);
        queue.push_back(now);
        self.entries.insert(key, queue);
        Ok(())
    }

    fn evict_one(&mut self) {
        let mut victim_non_limited: Option<(K, Instant)> = None;
        let mut victim_any: Option<(K, Instant)> = None;
        let mut empty_key: Option<K> = None;
        for (key, queue) in &self.entries {
            let Some(&last) = queue.back() else {
                empty_key = Some(key.clone());
                break;
            };
            if queue.len() < self.max && victim_non_limited.as_ref().is_none_or(|(_, b)| last < *b)
            {
                victim_non_limited = Some((key.clone(), last));
            }
            if victim_any.as_ref().is_none_or(|(_, b)| last < *b) {
                victim_any = Some((key.clone(), last));
            }
        }
        if let Some(key) = empty_key
            .or_else(|| victim_non_limited.map(|(k, _)| k))
            .or_else(|| victim_any.map(|(k, _)| k))
        {
            self.entries.remove(&key);
        }
    }

    fn release(&mut self, key: &K, at: Instant) {
        let remove = if let Some(queue) = self.entries.get_mut(key) {
            if let Some(pos) = queue.iter().rposition(|&ts| ts == at) {
                queue.remove(pos);
            }
            queue.is_empty()
        } else {
            false
        };
        if remove {
            self.entries.remove(key);
        }
    }

    fn prune(&mut self, now: Instant) {
        let window = self.window;
        self.entries.retain(|_, queue| {
            while let Some(&front) = queue.front() {
                if now.saturating_duration_since(front) >= window {
                    queue.pop_front();
                } else {
                    break;
                }
            }
            !queue.is_empty()
        });
        if self.entries.len() < PRUNE_START && self.entries.capacity() > PRUNE_START * 4 {
            self.entries.shrink_to(PRUNE_START);
        }
        let prune_floor = PRUNE_START.min(self.max_entries);
        self.next_prune_at = self
            .entries
            .len()
            .saturating_mul(2)
            .clamp(prune_floor, self.max_entries);
    }
}

fn record_in_queue(
    queue: &mut VecDeque<Instant>,
    max: usize,
    window: Duration,
    now: Instant,
) -> Result<(), u64> {
    while let Some(&front) = queue.front() {
        if now.saturating_duration_since(front) >= window {
            queue.pop_front();
        } else {
            break;
        }
    }
    if queue.len() >= max {
        let oldest = queue.front().copied().unwrap_or(now);
        let left = window.saturating_sub(now.saturating_duration_since(oldest));
        return Err(ceil_secs(left));
    }
    queue.push_back(now);
    Ok(())
}

struct DualWindowMap {
    by_ip: WindowMap<IpAddr>,
    by_client: WindowMap<String>,
}

impl DualWindowMap {
    fn new(per_ip: usize, per_client: usize, window: Duration) -> Self {
        Self {
            by_ip: WindowMap::new(per_ip, window),
            by_client: WindowMap::new(per_client, window),
        }
    }

    fn check(&mut self, ip: IpAddr, client_id: Option<&str>, now: Instant) -> Result<(), u64> {
        if let Some(retry) = self.by_ip.peek(&ip, now) {
            return Err(retry);
        }
        if let Some(cid) = client_id {
            let cid_key = cid.to_owned();
            if let Some(retry) = self.by_client.peek(&cid_key, now) {
                return Err(retry);
            }
        }
        self.by_ip.check(ip, now)?;
        if let Some(cid) = client_id
            && let Err(retry) = self.by_client.check(cid.to_owned(), now)
        {
            self.by_ip.release(&ip, now);
            return Err(retry);
        }
        Ok(())
    }
}

struct DailyCounter {
    cap: u64,
    window: Duration,
    started_at: Option<Instant>,
    count: u64,
}

impl DailyCounter {
    fn new(cap: u64, window: Duration) -> Self {
        Self {
            cap,
            window,
            started_at: None,
            count: 0,
        }
    }

    fn reset_if_expired(&mut self, now: Instant) {
        if let Some(started) = self.started_at
            && now.saturating_duration_since(started) >= self.window
        {
            self.started_at = None;
            self.count = 0;
        }
    }

    fn status(&mut self, now: Instant) -> DailyCapStatus {
        self.reset_if_expired(now);
        DailyCapStatus {
            cap: self.cap,
            remaining: self.cap.saturating_sub(self.count),
        }
    }

    fn peek(&mut self, now: Instant) -> Option<u64> {
        self.reset_if_expired(now);
        if self.cap == 0 {
            return Some(ceil_secs(self.window));
        }
        if self.count >= self.cap {
            let started = self.started_at.unwrap_or(now);
            let left = self
                .window
                .saturating_sub(now.saturating_duration_since(started));
            return Some(ceil_secs(left));
        }
        None
    }

    fn record(&mut self, now: Instant) {
        self.reset_if_expired(now);
        if self.started_at.is_none() {
            self.started_at = Some(now);
        }
        self.count = self.count.saturating_add(1);
    }

    fn release(&mut self, permit_at: Instant, now: Instant) {
        self.reset_if_expired(now);
        if self.count > 0 && self.started_at.is_some_and(|started| permit_at >= started) {
            self.count -= 1;
            if self.count == 0 {
                self.started_at = None;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnclavePermit {
    ip: IpAddr,
    at: Instant,
}

struct EnclaveBuckets {
    sessions: WindowMap<IpAddr>,
    daily: DailyCounter,
}

pub struct RateLimiter {
    room_creates: Mutex<DualWindowMap>,
    agent_bursts: Mutex<DualWindowMap>,
    enclave: Mutex<EnclaveBuckets>,
    clock: Clock,
}

impl RateLimiter {
    pub fn new(daily_cap: u64) -> Self {
        Self::with_config(
            RateLimitConfig::with_daily_cap(daily_cap),
            Arc::new(Instant::now),
        )
    }

    pub fn with_clock(daily_cap: u64, clock: Clock) -> Self {
        Self::with_config(RateLimitConfig::with_daily_cap(daily_cap), clock)
    }

    pub fn with_config(cfg: RateLimitConfig, clock: Clock) -> Self {
        Self {
            room_creates: Mutex::new(DualWindowMap::new(
                cfg.room_create_per_ip,
                cfg.room_create_per_client,
                cfg.room_create_window,
            )),
            agent_bursts: Mutex::new(DualWindowMap::new(
                cfg.agent_burst_per_ip,
                cfg.agent_burst_per_client,
                cfg.agent_burst_window,
            )),
            enclave: Mutex::new(EnclaveBuckets {
                sessions: WindowMap::new(cfg.enclave_sessions_per_ip, cfg.enclave_session_window),
                daily: DailyCounter::new(cfg.enclave_daily_cap, cfg.enclave_session_window),
            }),
            clock,
        }
    }

    pub fn check_room_create(&self, ip: IpAddr, client_id: Option<&str>) -> Result<(), LimitHit> {
        self.check_room_create_at(ip, client_id, (self.clock)())
    }

    pub fn check_room_create_at(
        &self,
        ip: IpAddr,
        client_id: Option<&str>,
        now: Instant,
    ) -> Result<(), LimitHit> {
        let mut room_creates = self.room_creates.lock().unwrap_or_else(|e| e.into_inner());
        room_creates
            .check(ip, client_id, now)
            .map_err(|retry_after_secs| LimitHit {
                kind: LimitKind::Room,
                retry_after_secs,
            })
    }

    pub fn check_agent_request(&self, ip: IpAddr, client_id: Option<&str>) -> Result<(), LimitHit> {
        self.check_agent_request_at(ip, client_id, (self.clock)())
    }

    pub fn check_agent_request_at(
        &self,
        ip: IpAddr,
        client_id: Option<&str>,
        now: Instant,
    ) -> Result<(), LimitHit> {
        let mut bursts = self.agent_bursts.lock().unwrap_or_else(|e| e.into_inner());
        bursts
            .check(ip, client_id, now)
            .map_err(|retry_after_secs| LimitHit {
                kind: LimitKind::Burst,
                retry_after_secs,
            })
    }

    pub fn acquire_enclave_session(&self, ip: IpAddr) -> Result<EnclavePermit, LimitHit> {
        self.acquire_enclave_session_at(ip, (self.clock)())
    }

    pub fn acquire_enclave_session_at(
        &self,
        ip: IpAddr,
        now: Instant,
    ) -> Result<EnclavePermit, LimitHit> {
        let mut enclave = self.enclave.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(retry_after_secs) = enclave.daily.peek(now) {
            return Err(LimitHit {
                kind: LimitKind::DailyCap,
                retry_after_secs,
            });
        }
        enclave
            .sessions
            .check(ip, now)
            .map_err(|retry_after_secs| LimitHit {
                kind: LimitKind::Session,
                retry_after_secs,
            })?;
        enclave.daily.record(now);
        Ok(EnclavePermit { ip, at: now })
    }

    pub fn release_enclave_session(&self, permit: EnclavePermit) {
        let now = (self.clock)();
        let mut enclave = self.enclave.lock().unwrap_or_else(|e| e.into_inner());
        enclave.sessions.release(&permit.ip, permit.at);
        enclave.daily.release(permit.at, now);
    }

    pub fn peek_enclave_session(&self, ip: IpAddr) -> Option<LimitHit> {
        self.peek_enclave_session_at(ip, (self.clock)())
    }

    pub fn peek_enclave_session_at(&self, ip: IpAddr, now: Instant) -> Option<LimitHit> {
        let mut enclave = self.enclave.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(retry_after_secs) = enclave.daily.peek(now) {
            return Some(LimitHit {
                kind: LimitKind::DailyCap,
                retry_after_secs,
            });
        }
        enclave
            .sessions
            .peek(&ip, now)
            .map(|retry_after_secs| LimitHit {
                kind: LimitKind::Session,
                retry_after_secs,
            })
    }

    pub fn daily_cap_status(&self) -> DailyCapStatus {
        self.daily_cap_status_at((self.clock)())
    }

    pub fn daily_cap_status_at(&self, now: Instant) -> DailyCapStatus {
        let mut enclave = self.enclave.lock().unwrap_or_else(|e| e.into_inner());
        enclave.daily.status(now)
    }
}

#[derive(Clone)]
pub struct AgentLimitState {
    pub pool: PgPool,
    pub oauth: OAuthStore,
    pub limiter: Arc<RateLimiter>,
    pub enclave_configured: bool,
    pub enclave_origin: String,
}

#[derive(Debug, PartialEq, Eq)]
enum AgentAction {
    Other,
    OpenMatchRoom,
    RequestHumanConsent {
        room_id: Option<Uuid>,
        task_id: Option<Uuid>,
    },
}

struct EnclavePermitGuard {
    limiter: Arc<RateLimiter>,
    permit: Option<EnclavePermit>,
}

impl EnclavePermitGuard {
    fn new(limiter: Arc<RateLimiter>, permit: EnclavePermit) -> Self {
        Self {
            limiter,
            permit: Some(permit),
        }
    }

    fn commit(&mut self) {
        self.permit = None;
    }
}

impl Drop for EnclavePermitGuard {
    fn drop(&mut self) {
        if let Some(permit) = self.permit.take() {
            self.limiter.release_enclave_session(permit);
        }
    }
}

pub async fn agent_rate_limit_middleware(
    State(guard): State<AgentLimitState>,
    request: Request,
    next: Next,
) -> Response {
    let route = match request.uri().path() {
        "/a2a" => "/a2a",
        "/mcp" => "/mcp",
        _ => return next.run(request).await,
    };
    let ip = ClientAddr::from_request(&request).bucket_ip();
    let bearer = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        })
        .map(str::to_owned);

    let client_id = match bearer {
        Some(token) => guard
            .oauth
            .authenticate_bearer(&token)
            .await
            .ok()
            .map(|p| p.client_id),
        None => None,
    };

    if let Err(hit) = guard.limiter.check_agent_request(ip, client_id.as_deref()) {
        return api_limit_response(route, hit);
    }

    let (parts, body) = request.into_parts();
    let bytes: Bytes = match axum::body::to_bytes(body, AGENT_BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "payload_too_large" })),
            )
                .into_response();
        }
    };

    let mut enclave_permit = None;
    if client_id.is_some() {
        match classify_agent_request(route, &bytes) {
            AgentAction::OpenMatchRoom => {
                if let Err(hit) = guard.limiter.check_room_create(ip, client_id.as_deref()) {
                    return api_limit_response(route, hit);
                }
            }
            AgentAction::RequestHumanConsent { room_id, task_id }
                if guard.enclave_configured
                    && needs_enclave_consent_session(&guard.pool, room_id, task_id).await =>
            {
                match guard.limiter.acquire_enclave_session(ip) {
                    Ok(permit) => {
                        enclave_permit =
                            Some(EnclavePermitGuard::new(Arc::clone(&guard.limiter), permit));
                    }
                    Err(hit) => return api_limit_response(route, hit),
                }
            }
            AgentAction::RequestHumanConsent { .. } | AgentAction::Other => {}
        }
    }

    let rebuilt = Request::from_parts(parts, Body::from(bytes));
    let response = next.run(rebuilt).await;

    let Some(mut permit_guard) = enclave_permit else {
        return response;
    };

    if !response.status().is_success() {
        return response;
    }

    let (resp_parts, resp_body) = response.into_parts();
    let Ok(resp_bytes) = axum::body::to_bytes(resp_body, AGENT_BODY_LIMIT).await else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": "response_read_failed" })),
        )
            .into_response();
    };
    if response_contains_enclave_url(route, &resp_bytes, &guard.enclave_origin) {
        permit_guard.commit();
    }
    Response::from_parts(resp_parts, Body::from(resp_bytes))
}

fn parse_uuid_field(args: &Value, key: &str) -> Option<Uuid> {
    args.get(key)
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok())
}

fn classify_agent_request(route: &str, body: &[u8]) -> AgentAction {
    let Ok(val) = serde_json::from_slice::<Value>(body) else {
        return AgentAction::Other;
    };
    let Some(method) = val.get("method").and_then(Value::as_str) else {
        return AgentAction::Other;
    };
    let params = val.get("params").unwrap_or(&Value::Null);
    match route {
        "/mcp" => {
            if method != "tools/call" {
                return AgentAction::Other;
            }
            match params.get("name").and_then(Value::as_str) {
                Some("open_match_room") => AgentAction::OpenMatchRoom,
                Some("request_human_consent") => {
                    let args = params.get("arguments").unwrap_or(&Value::Null);
                    AgentAction::RequestHumanConsent {
                        room_id: parse_uuid_field(args, "room_id"),
                        task_id: parse_uuid_field(args, "task_id"),
                    }
                }
                _ => AgentAction::Other,
            }
        }
        "/a2a" => {
            if !matches!(method, "message/send" | "message/stream") {
                return AgentAction::Other;
            }
            match extract_skill_from_message_params(params) {
                Ok((skill, _)) if skill == "open_match_room" => AgentAction::OpenMatchRoom,
                Ok((skill, args))
                    if skill == "negotiate_match_room"
                        && args.get("action").and_then(Value::as_str) == Some("open") =>
                {
                    AgentAction::OpenMatchRoom
                }
                Ok((skill, args))
                    if matches!(
                        skill.as_str(),
                        "request_human_consent" | "verify_and_handoff"
                    ) =>
                {
                    AgentAction::RequestHumanConsent {
                        room_id: parse_uuid_field(&args, "room_id"),
                        task_id: parse_uuid_field(&args, "task_id"),
                    }
                }
                _ => AgentAction::Other,
            }
        }
        _ => AgentAction::Other,
    }
}

async fn needs_enclave_consent_session(
    pool: &PgPool,
    room_id: Option<Uuid>,
    task_id: Option<Uuid>,
) -> bool {
    if room_id.is_none() && task_id.is_none() {
        return false;
    }
    sqlx::query_scalar::<_, bool>(
        "SELECT base_level = 'VERIFIED' AND status <> 'PENDING_PAYMENT'
         FROM match_rooms
         WHERE id = CASE
             WHEN $2::uuid IS NOT NULL THEN (SELECT room_id FROM a2a_tasks WHERE id = $2)
             ELSE $1::uuid
         END",
    )
    .bind(room_id)
    .bind(task_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

fn response_contains_enclave_url(route: &str, body: &[u8], enclave_origin: &str) -> bool {
    let prefix = format!("{}/s/", enclave_origin.trim_end_matches('/'));
    match route {
        "/mcp" => serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|val| {
                val.pointer("/result/structuredContent/enclave_handoff_url")
                    .and_then(Value::as_str)
                    .map(|url| url.starts_with(&prefix))
            })
            .unwrap_or(false),
        "/a2a" => {
            if let Ok(val) = serde_json::from_slice::<Value>(body) {
                return val
                    .pointer("/result/status/handoffUrl")
                    .and_then(Value::as_str)
                    .is_some_and(|url| url.starts_with(&prefix));
            }
            let Ok(text) = std::str::from_utf8(body) else {
                return false;
            };
            text.lines().any(|line| {
                line.strip_prefix("data:")
                    .and_then(|raw| serde_json::from_str::<Value>(raw.trim()).ok())
                    .and_then(|val| {
                        val.pointer("/result/status/handoffUrl")
                            .and_then(Value::as_str)
                            .map(|url| url.starts_with(&prefix))
                    })
                    .unwrap_or(false)
            })
        }
        _ => false,
    }
}

fn ceil_secs(duration: Duration) -> u64 {
    let secs = duration.as_secs() + u64::from(duration.subsec_nanos() > 0);
    secs.max(1)
}

pub fn log_limit_hit(route: &str) {
    tracing::warn!("rate limited route={route}");
}

pub fn api_limit_response(route: &str, hit: LimitHit) -> Response {
    log_limit_hit(route);
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({
            "error": hit.kind.error_code(),
            "retry_after": hit.retry_after_secs,
            "limit_url": hit.kind.limit_url(),
        })),
    )
        .into_response();
    attach_retry_after(&mut response, hit.retry_after_secs);
    response
}

pub fn page_limit_redirect(route: &str, hit: LimitHit) -> Response {
    log_limit_hit(route);
    let mut response = Redirect::to(hit.kind.limit_url()).into_response();
    attach_retry_after(&mut response, hit.retry_after_secs);
    response
}

#[derive(Deserialize)]
pub struct LimitedQuery {
    #[serde(default)]
    pub kind: Option<String>,
}

pub async fn limited_page(Query(query): Query<LimitedQuery>) -> Response {
    render_limited_page(
        LimitKind::from_query(query.kind.as_deref()),
        StatusCode::OK,
        None,
    )
}

#[derive(Template)]
#[template(path = "limited.html")]
struct LimitedPage {
    title: &'static str,
    kind: &'static str,
    chip_class: &'static str,
    chip_label: &'static str,
    heading: &'static str,
    body: &'static str,
    note: Option<&'static str>,
    cta: &'static str,
}

pub fn render_limited_page(
    kind: LimitKind,
    status: StatusCode,
    retry_after_secs: Option<u64>,
) -> Response {
    let page = match kind {
        LimitKind::DailyCap => LimitedPage {
            title: "오늘 검증 접수 마감",
            kind: kind.query_param(),
            chip_class: "chip-amber",
            chip_label: "오늘 검증 접수 마감",
            heading: "오늘 간편인증 접수가 마감되었어요",
            body: "오늘 준비된 간편인증 검증 한도가 모두 소진되었어요. 내일 다시 이용할 수 있어요.",
            note: Some(
                "자가 입력(SELF_DECLARED) 매칭은 지금도 바로 이용할 수 있어요. 이미 열린 매칭 방은 7일 동안 유지돼요.",
            ),
            cta: "홈으로 돌아가기",
        },
        LimitKind::Session => LimitedPage {
            title: "잠시 후 다시 시도해 주세요",
            kind: kind.query_param(),
            chip_class: "chip-amber",
            chip_label: "일일 간편인증 한도",
            heading: "오늘 간편인증 요청 한도에 도달했어요",
            body: "같은 네트워크에서 하루에 시작할 수 있는 간편인증 횟수를 모두 사용했어요. 잠시 후 또는 내일 다시 시도해 주세요.",
            note: Some("진행 중인 매칭 방의 상태와 7일 유효기간은 그대로 유지돼요."),
            cta: "홈으로 돌아가기",
        },
        LimitKind::Burst => LimitedPage {
            title: "잠시 후 다시 시도해 주세요",
            kind: kind.query_param(),
            chip_class: "chip-gray",
            chip_label: "요청 속도 제한",
            heading: "요청이 잠시 몰려 대기 중이에요",
            body: "짧은 시간에 많은 요청이 들어와 잠시 속도를 조절하고 있어요. 잠시 후 다시 시도해 주세요.",
            note: Some("진행 중인 매칭 방과 에이전트 작업은 그대로 안전하게 유지돼요."),
            cta: "홈으로 돌아가기",
        },
        LimitKind::Room => LimitedPage {
            title: "잠시 후 다시 시도해 주세요",
            kind: kind.query_param(),
            chip_class: "chip-gray",
            chip_label: "요청 제한 · 잠시 대기",
            heading: "잠시 후 다시 시도해 주세요",
            body: "짧은 시간에 블라인드 매칭 방을 여러 번 생성해 잠시 쉬어가고 있어요. 잠시 후 다시 시도해 주세요.",
            note: Some("이미 생성된 매칭 방과 진행 중인 협의는 그대로 유지돼요."),
            cta: "홈으로 돌아가기",
        },
    };
    let mut response = match page.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(err) => {
            tracing::error!(error = %err, "limited template failed");
            status.into_response()
        }
    };
    if let Some(secs) = retry_after_secs {
        attach_retry_after(&mut response, secs);
    }
    response
}

fn attach_retry_after(response: &mut Response, secs: u64) {
    if let Ok(value) = HeaderValue::from_str(&secs.max(1).to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn ip(n: u32) -> IpAddr {
        IpAddr::V4(Ipv4Addr::from(0x0a00_0000 | n))
    }

    #[test]
    fn window_map_evicts_oldest_without_global_lockout() {
        let window = Duration::from_secs(60);
        let mut map = WindowMap::with_max_entries(2, window, 3);
        let start = Instant::now();

        assert_eq!(map.check(ip(1), start), Ok(()));
        assert_eq!(map.check(ip(2), start + Duration::from_secs(10)), Ok(()));
        assert_eq!(map.check(ip(2), start + Duration::from_secs(15)), Ok(()));
        assert_eq!(map.check(ip(2), start + Duration::from_secs(16)), Err(54));
        assert_eq!(map.check(ip(3), start + Duration::from_secs(20)), Ok(()));

        assert_eq!(map.check(ip(4), start + Duration::from_secs(25)), Ok(()));
        assert_eq!(map.entries.len(), 3);
        assert!(!map.entries.contains_key(&ip(1)));
        assert!(map.check(ip(2), start + Duration::from_secs(26)).is_err());
    }

    #[test]
    fn dual_window_enforces_both_ip_and_client_caps_atomically() {
        let mut dual = DualWindowMap::new(2, 2, Duration::from_secs(60));
        let now = Instant::now();

        assert_eq!(dual.check(ip(1), Some("client-a"), now), Ok(()));
        assert_eq!(dual.check(ip(2), Some("client-a"), now), Ok(()));
        assert!(dual.check(ip(3), Some("client-a"), now).is_err());
        assert_eq!(dual.check(ip(3), Some("client-b"), now), Ok(()));
    }

    #[test]
    fn classifies_room_create_and_human_consent_over_mcp_and_a2a() {
        let room_id = Uuid::new_v4();
        let task_id = Uuid::new_v4();

        let mcp = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"open_match_room","arguments":{}}}"#;
        let mcp_other = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_tutors","arguments":{}}}"#;
        let mcp_consent = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "request_human_consent",
                "arguments": { "room_id": room_id }
            }
        }))
        .unwrap();
        assert_eq!(
            classify_agent_request("/mcp", mcp),
            AgentAction::OpenMatchRoom
        );
        assert_eq!(
            classify_agent_request("/mcp", mcp_other),
            AgentAction::Other
        );
        assert_eq!(
            classify_agent_request("/mcp", &mcp_consent),
            AgentAction::RequestHumanConsent {
                room_id: Some(room_id),
                task_id: None,
            }
        );

        let a2a = br#"{"jsonrpc":"2.0","id":1,"method":"message/send","params":{"message":{"parts":[{"kind":"data","data":{"skill":"open_match_room","arguments":{}}}]}}}"#;
        let a2a_neg = br#"{"jsonrpc":"2.0","id":1,"method":"message/send","params":{"message":{"parts":[{"kind":"data","data":{"skill":"negotiate_match_room","arguments":{"action":"open"}}}]}}}"#;
        let a2a_other = br#"{"jsonrpc":"2.0","id":1,"method":"message/send","params":{"message":{"parts":[{"kind":"data","data":{"skill":"search_tutors","arguments":{}}}]}}}"#;
        let a2a_consent = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "message/send",
            "params": {
                "skill": "request_human_consent",
                "arguments": { "task_id": task_id }
            }
        }))
        .unwrap();
        let a2a_handoff_stream = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "message/stream",
            "params": {
                "message": {
                    "parts": [{
                        "kind": "data",
                        "data": {
                            "skill": "verify_and_handoff",
                            "arguments": { "room_id": room_id, "task_id": task_id }
                        }
                    }]
                }
            }
        }))
        .unwrap();

        assert_eq!(
            classify_agent_request("/a2a", a2a),
            AgentAction::OpenMatchRoom
        );
        assert_eq!(
            classify_agent_request("/a2a", a2a_neg),
            AgentAction::OpenMatchRoom
        );
        assert_eq!(
            classify_agent_request("/a2a", a2a_other),
            AgentAction::Other
        );
        assert_eq!(
            classify_agent_request("/a2a", &a2a_consent),
            AgentAction::RequestHumanConsent {
                room_id: None,
                task_id: Some(task_id),
            }
        );
        assert_eq!(
            classify_agent_request("/a2a", &a2a_handoff_stream),
            AgentAction::RequestHumanConsent {
                room_id: Some(room_id),
                task_id: Some(task_id),
            }
        );

        let mcp_enclave = br#"{"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"enclave_handoff_url":"https://auth.agent.openedu4u.com/s/abcd"}}}"#;
        let mcp_fallback = br#"{"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"enclave_handoff_url":null}}}"#;
        assert!(response_contains_enclave_url(
            "/mcp",
            mcp_enclave,
            "https://auth.agent.openedu4u.com"
        ));
        assert!(!response_contains_enclave_url(
            "/mcp",
            mcp_fallback,
            "https://auth.agent.openedu4u.com"
        ));

        let a2a_enclave = br#"{"jsonrpc":"2.0","id":1,"result":{"status":{"handoffUrl":"https://auth.agent.openedu4u.com/s/abcd"}}}"#;
        let a2a_sse_enclave = b"event: task.status\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"status\":{\"handoffUrl\":\"https://auth.agent.openedu4u.com/s/abcd\"}}}\n\n";
        let a2a_fallback = br#"{"jsonrpc":"2.0","id":1,"result":{"status":{"handoffUrl":"https://agent.openedu4u.com/r/tok"}}}"#;
        assert!(response_contains_enclave_url(
            "/a2a",
            a2a_enclave,
            "https://auth.agent.openedu4u.com"
        ));
        assert!(response_contains_enclave_url(
            "/a2a",
            a2a_sse_enclave,
            "https://auth.agent.openedu4u.com"
        ));
        assert!(!response_contains_enclave_url(
            "/a2a",
            a2a_fallback,
            "https://auth.agent.openedu4u.com"
        ));
    }
}

pub mod a2a;
pub mod directory;
pub mod funnel;
pub mod health;
pub mod limit;
pub mod mcp;
pub mod oauth;
pub mod pay;
pub mod room;

use std::sync::Arc;

use axum::extract::FromRef;
use axum::routing::{get, post};
use axum::{Extension, Router, middleware};
use sqlx::PgPool;

use crate::agent::{AgentConfig, AgentState};
use crate::config::DEFAULT_ENCLAVE_DAILY_CAP;
use crate::enclave::EnclaveClient;

use self::directory::DirectoryWebState;
use self::funnel::{TrustedProxies, apply_transport_security, origin_guard};
use self::limit::{AgentLimitState, RateLimiter, agent_rate_limit_middleware, limited_page};
use self::room::RoomWebState;

impl FromRef<AgentState> for PgPool {
    fn from_ref(state: &AgentState) -> PgPool {
        state.pool.clone()
    }
}

#[derive(Clone)]
pub struct HttpHardening {
    pub trusted_proxies: TrustedProxies,
    pub rate_limiter: Arc<RateLimiter>,
    pub public_origin: Option<String>,
}

impl HttpHardening {
    pub fn for_origin(public_origin: impl Into<String>, enclave_daily_cap: u64) -> Self {
        Self {
            trusted_proxies: TrustedProxies::empty(),
            rate_limiter: Arc::new(RateLimiter::new(enclave_daily_cap)),
            public_origin: Some(public_origin.into()),
        }
    }
}

pub fn router(pool: PgPool) -> Router {
    router_with_config(pool, AgentConfig::default(), None)
}

pub fn router_with_config(
    pool: PgPool,
    config: AgentConfig,
    enclave: Option<Arc<dyn EnclaveClient>>,
) -> Router {
    let hardening =
        HttpHardening::for_origin(config.public_origin.clone(), DEFAULT_ENCLAVE_DAILY_CAP);
    router_with_hardening(pool, config, enclave, None, hardening)
}

pub fn router_with_payments(pool: PgPool, pay_state: pay::PayState) -> Router {
    router_full(pool, AgentConfig::default(), None, pay_state)
}

pub fn router_full(
    pool: PgPool,
    config: AgentConfig,
    enclave: Option<Arc<dyn EnclaveClient>>,
    pay_state: pay::PayState,
) -> Router {
    let hardening =
        HttpHardening::for_origin(config.public_origin.clone(), DEFAULT_ENCLAVE_DAILY_CAP);
    router_with_hardening(pool, config, enclave, Some(pay_state), hardening)
}

pub fn router_with_hardening(
    pool: PgPool,
    config: AgentConfig,
    enclave: Option<Arc<dyn EnclaveClient>>,
    pay_state: Option<pay::PayState>,
    hardening: HttpHardening,
) -> Router {
    let origin = hardening
        .public_origin
        .clone()
        .unwrap_or_else(|| config.public_origin.clone());
    let hsts = origin.starts_with("https://");
    let state = AgentState::new(pool.clone(), config.clone(), enclave.clone());
    let web = web_router(
        pool,
        &config,
        &state,
        enclave,
        Arc::clone(&hardening.rate_limiter),
    );
    let tasks = state.a2a.tasks.clone();
    let mut app = api_router(state, Arc::clone(&hardening.rate_limiter)).merge(web);
    if let Some(pay) = pay_state {
        app = app.merge(pay::routes_with_tasks(pay, tasks));
    }
    app.fallback(|| async { room::security_headers(room::missing_response()).await })
        .layer(middleware::from_fn_with_state(Some(origin), origin_guard))
        .layer(middleware::map_response(move |response| {
            apply_transport_security(response, hsts)
        }))
        .layer(Extension(hardening.trusted_proxies))
}

fn api_router(state: AgentState, rate_limiter: Arc<RateLimiter>) -> Router {
    let limit_state = AgentLimitState {
        pool: state.pool.clone(),
        oauth: state.oauth.clone(),
        limiter: rate_limiter,
        enclave_configured: state.a2a.enclave.is_some(),
        enclave_origin: state.a2a.enclave_origin.clone(),
    };
    let agent_rpc = Router::new()
        .route("/a2a", post(a2a::rpc_handler))
        .route("/mcp", post(mcp::mcp_handler))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(
            limit_state,
            agent_rate_limit_middleware,
        ));

    Router::new()
        .route("/api/health", get(health::health))
        .route("/.well-known/agent-card.json", get(a2a::agent_card))
        .route("/llms.txt", get(a2a::llms_txt))
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth::oauth_authorization_server),
        )
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth::oauth_protected_resource),
        )
        .route("/oauth/register", post(oauth::register_client))
        .route(
            "/oauth/authorize",
            get(oauth::authorize_get).post(oauth::authorize_post),
        )
        .route("/oauth/token", post(oauth::token))
        .with_state(state)
        .merge(agent_rpc)
}

fn web_router(
    pool: PgPool,
    config: &AgentConfig,
    state: &AgentState,
    enclave: Option<Arc<dyn EnclaveClient>>,
    rate_limiter: Arc<RateLimiter>,
) -> Router {
    let dir_state = DirectoryWebState {
        pool: pool.clone(),
        public_origin: config.public_origin.clone(),
    };
    let room_state = RoomWebState::new(
        pool,
        state.a2a.tasks.clone(),
        enclave,
        config.public_origin.clone(),
        config.enclave_origin.clone(),
    )
    .with_rate_limiter(rate_limiter);
    directory::routes(dir_state)
        .merge(room::routes(room_state))
        .route("/limited", get(limited_page))
        .layer(middleware::map_response(room::security_headers))
}

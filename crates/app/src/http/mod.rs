pub mod a2a;
pub mod directory;
pub mod health;
pub mod mcp;
pub mod oauth;
pub mod pay;
pub mod room;

use std::sync::Arc;

use axum::Router;
use axum::extract::FromRef;
use axum::middleware;
use axum::routing::{get, post};
use sqlx::PgPool;

use crate::agent::{AgentConfig, AgentState};
use crate::enclave::EnclaveClient;

use self::directory::DirectoryWebState;
use self::room::RoomWebState;

impl FromRef<AgentState> for PgPool {
    fn from_ref(state: &AgentState) -> PgPool {
        state.pool.clone()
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
    let state = AgentState::new(pool.clone(), config.clone(), enclave.clone());
    let web = web_router(pool, &config, &state, enclave);
    api_router(state)
        .merge(web)
        .fallback(|| async { room::security_headers(room::missing_response()).await })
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
    let state = AgentState::new(pool.clone(), config.clone(), enclave.clone());
    let web = web_router(pool, &config, &state, enclave);
    api_router(state)
        .merge(web)
        .merge(pay::routes(pay_state))
        .fallback(|| async { room::security_headers(room::missing_response()).await })
}

fn api_router(state: AgentState) -> Router {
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
        .route("/a2a", post(a2a::rpc_handler))
        .route("/mcp", post(mcp::mcp_handler))
        .with_state(state)
}

fn web_router(
    pool: PgPool,
    config: &AgentConfig,
    state: &AgentState,
    enclave: Option<Arc<dyn EnclaveClient>>,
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
    );
    directory::routes(dir_state)
        .merge(room::routes(room_state))
        .layer(middleware::map_response(room::security_headers))
}

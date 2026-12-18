pub mod a2a;
pub mod health;
pub mod mcp;
pub mod oauth;
pub mod pay;

use std::sync::Arc;

use axum::Router;
use axum::extract::FromRef;
use axum::routing::{get, post};
use sqlx::PgPool;

use crate::agent::{AgentConfig, AgentState};
use crate::enclave::EnclaveClient;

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
    let state = AgentState::new(pool, config, enclave);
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

pub fn router_with_payments(pool: PgPool, pay_state: pay::PayState) -> Router {
    router(pool).merge(pay::routes(pay_state))
}

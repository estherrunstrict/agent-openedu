pub mod a2a_handlers;
pub mod a2a_push;
pub mod a2a_schema;
pub mod a2a_tasks;
pub mod mcp_adapter;
pub mod oauth;

use std::sync::Arc;

use sqlx::PgPool;

use crate::config::{DEFAULT_ENCLAVE_ORIGIN, DEFAULT_PUBLIC_ORIGIN};
use crate::enclave::EnclaveClient;

use self::a2a_handlers::A2aEngine;
use self::a2a_push::PushDispatcher;
use self::a2a_tasks::{A2aEventBus, A2aTaskStore};
use self::mcp_adapter::McpAdapter;
use self::oauth::OAuthStore;

#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub public_origin: String,
    pub enclave_origin: String,
    pub allow_loopback_push_for_tests: bool,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            public_origin: DEFAULT_PUBLIC_ORIGIN.to_owned(),
            enclave_origin: DEFAULT_ENCLAVE_ORIGIN.to_owned(),
            allow_loopback_push_for_tests: false,
        }
    }
}

#[derive(Clone)]
pub struct AgentState {
    pub pool: PgPool,
    pub config: AgentConfig,
    pub oauth: OAuthStore,
    pub a2a: A2aEngine,
    pub mcp: McpAdapter,
    pub events: A2aEventBus,
}

impl AgentState {
    pub fn new(pool: PgPool, config: AgentConfig, enclave: Option<Arc<dyn EnclaveClient>>) -> Self {
        let events = A2aEventBus::new();
        let push = PushDispatcher::new(config.allow_loopback_push_for_tests);
        let tasks = A2aTaskStore::new(pool.clone(), events.clone(), push);
        let oauth = OAuthStore::new(pool.clone());
        let a2a = A2aEngine::new(
            pool.clone(),
            tasks,
            config.public_origin.clone(),
            config.enclave_origin.clone(),
            enclave,
        );
        let mcp = McpAdapter::new(a2a.clone());
        Self {
            pool,
            config,
            oauth,
            a2a,
            mcp,
            events,
        }
    }
}

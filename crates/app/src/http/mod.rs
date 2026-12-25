pub mod a2a;
pub mod health;
pub mod limit;
pub mod mcp;
pub mod web;

use axum::Router;
use axum::routing::{get, post};
use sqlx::PgPool;

use crate::config::Config;
use crate::directory::DirectoryStore;
use crate::rooms::RoomStore;

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Config,
    pub directory: DirectoryStore,
    pub rooms: RoomStore,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(web::home))
        .route("/method", get(web::method))
        .route("/privacy", get(web::privacy))
        .route("/terms", get(web::terms))
        .route("/refund", get(web::refund))
        .route("/r/{room_id}", get(web::room_page))
        .route("/api/health", get(health::health))
        .route("/.well-known/agent-card.json", get(a2a::agent_card))
        .route("/a2a", post(a2a::a2a_rpc))
        .route("/mcp", post(mcp::mcp_handler))
        .with_state(state)
}

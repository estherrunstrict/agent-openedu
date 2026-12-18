pub mod health;
pub mod pay;

use axum::Router;
use axum::routing::get;
use sqlx::PgPool;

pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/api/health", get(health::health))
        .with_state(pool)
}

pub fn router_with_payments(pool: PgPool, pay_state: pay::PayState) -> Router {
    router(pool).merge(pay::routes(pay_state))
}

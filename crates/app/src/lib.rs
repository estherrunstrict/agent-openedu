#![forbid(unsafe_code)]

pub mod agent;
pub mod cli;
pub mod config;
pub mod directory;
pub mod enclave;
pub mod http;
pub mod payments;
pub mod rooms;

use sqlx::PgPool;
use sqlx::migrate::{MigrateError, Migrator};

pub static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

pub async fn migrate(pool: &PgPool) -> Result<i64, MigrateError> {
    let before = applied_migrations(pool).await?;
    MIGRATOR.run(pool).await?;
    Ok(applied_migrations(pool).await? - before)
}

async fn applied_migrations(pool: &PgPool) -> Result<i64, sqlx::Error> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(pool)
        .await?;
    if !exists {
        return Ok(0);
    }
    sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE success")
        .fetch_one(pool)
        .await
}

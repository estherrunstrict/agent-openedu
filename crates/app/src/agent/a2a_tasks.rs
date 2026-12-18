use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use thiserror::Error;
use time::OffsetDateTime;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::rooms::state::Side;

use super::a2a_push::{
    PushDispatcher, PushError, PushPayload, PushPayloadMeta, hex_encode, validate_push_url,
};
use super::a2a_schema::{Artifact, TaskState};
use super::oauth::sha256_bytes;

const EVENT_BUS_CAPACITY: usize = 1024;

#[derive(Debug, Clone)]
pub struct TaskRecord {
    pub id: Uuid,
    pub room_id: Option<Uuid>,
    pub principal_id: Uuid,
    pub side: Side,
    pub state: TaskState,
    pub context_id: Uuid,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone)]
pub struct PushConfigRow {
    pub task_id: Uuid,
    pub config_id: Uuid,
    pub url: String,
    pub has_token: bool,
    pub secret_hmac: [u8; 32],
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushConfigView {
    pub id: Uuid,
    pub task_id: Uuid,
    pub url: String,
    pub has_token: bool,
    pub hmac_algorithm: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signing_key_hex: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TaskEvent {
    pub task_id: Uuid,
    pub context_id: Uuid,
    pub room_id: Option<Uuid>,
    pub principal_id: Uuid,
    pub side: Side,
    pub state: TaskState,
    pub artifacts: Vec<Artifact>,
    pub handoff_url: Option<String>,
    pub timestamp: OffsetDateTime,
}

#[derive(Debug, Clone)]
pub struct A2aEventBus {
    tx: broadcast::Sender<TaskEvent>,
}

impl Default for A2aEventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl A2aEventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(EVENT_BUS_CAPACITY);
        Self { tx }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<TaskEvent> {
        self.tx.subscribe()
    }

    pub fn publish(&self, event: TaskEvent) {
        let _ = self.tx.send(event);
    }
}

#[derive(Debug, Error)]
pub enum TaskStoreError {
    #[error("task not found")]
    NotFound,
    #[error("forbidden: task belongs to another principal")]
    Forbidden,
    #[error(transparent)]
    Push(#[from] PushError),
    #[error("corrupt task row: {0}")]
    Corrupt(&'static str),
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

#[derive(Debug, Clone)]
pub struct A2aTaskStore {
    pool: PgPool,
    bus: A2aEventBus,
    push: PushDispatcher,
}

impl A2aTaskStore {
    pub fn new(pool: PgPool, bus: A2aEventBus, push: PushDispatcher) -> Self {
        Self { pool, bus, push }
    }

    pub fn bus(&self) -> &A2aEventBus {
        &self.bus
    }

    pub fn push(&self) -> &PushDispatcher {
        &self.push
    }

    pub async fn create_task(
        &self,
        room_id: Option<Uuid>,
        principal_id: Uuid,
        side: Side,
        state: TaskState,
        context_id: Uuid,
    ) -> Result<TaskRecord, TaskStoreError> {
        let id = Uuid::new_v4();
        let now = OffsetDateTime::now_utc();
        sqlx::query(
            r#"
            INSERT INTO a2a_tasks (id, room_id, principal_id, side, state, context_id, created_at, updated_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $7)
            "#,
        )
        .bind(id)
        .bind(room_id)
        .bind(principal_id)
        .bind(side.as_str())
        .bind(state.as_str())
        .bind(context_id)
        .bind(now)
        .execute(&self.pool)
        .await?;

        Ok(TaskRecord {
            id,
            room_id,
            principal_id,
            side,
            state,
            context_id,
            created_at: now,
            updated_at: now,
        })
    }

    pub async fn get_task_for_principal(
        &self,
        task_id: Uuid,
        principal_id: Uuid,
    ) -> Result<TaskRecord, TaskStoreError> {
        let row = sqlx::query(
            r#"
            SELECT id, room_id, principal_id, side, state, context_id, created_at, updated_at
            FROM a2a_tasks
            WHERE id = $1
            "#,
        )
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Err(TaskStoreError::NotFound);
        };
        let record = decode_task_row(row)?;
        if record.principal_id != principal_id {
            return Err(TaskStoreError::Forbidden);
        }
        Ok(record)
    }

    pub async fn find_room_task_for_principal(
        &self,
        room_id: Uuid,
        principal_id: Uuid,
    ) -> Result<Option<TaskRecord>, TaskStoreError> {
        let row = sqlx::query(
            r#"
            SELECT id, room_id, principal_id, side, state, context_id, created_at, updated_at
            FROM a2a_tasks
            WHERE room_id = $1 AND principal_id = $2
            "#,
        )
        .bind(room_id)
        .bind(principal_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(decode_task_row).transpose()
    }

    pub async fn find_room_task_by_side(
        &self,
        room_id: Uuid,
        side: Side,
    ) -> Result<Option<TaskRecord>, TaskStoreError> {
        let row = sqlx::query(
            r#"
            SELECT id, room_id, principal_id, side, state, context_id, created_at, updated_at
            FROM a2a_tasks
            WHERE room_id = $1 AND side = $2
            "#,
        )
        .bind(room_id)
        .bind(side.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(decode_task_row).transpose()
    }

    pub async fn list_room_tasks(&self, room_id: Uuid) -> Result<Vec<TaskRecord>, TaskStoreError> {
        let rows = sqlx::query(
            r#"
            SELECT id, room_id, principal_id, side, state, context_id, created_at, updated_at
            FROM a2a_tasks
            WHERE room_id = $1
            ORDER BY side
            "#,
        )
        .bind(room_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(decode_task_row).collect()
    }

    pub async fn update_task_state(
        &self,
        task_id: Uuid,
        state: TaskState,
    ) -> Result<OffsetDateTime, TaskStoreError> {
        let now = OffsetDateTime::now_utc();
        sqlx::query(
            r#"
            UPDATE a2a_tasks
            SET state = $2, updated_at = $3
            WHERE id = $1
            "#,
        )
        .bind(task_id)
        .bind(state.as_str())
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(now)
    }

    pub async fn sync_room_tasks_and_notify(
        &self,
        room_id: Uuid,
        state: TaskState,
        artifacts: Vec<Artifact>,
        handoff_url_for_side: impl Fn(Side) -> Option<String>,
    ) -> Result<Vec<TaskRecord>, TaskStoreError> {
        let now = OffsetDateTime::now_utc();
        let rows = sqlx::query(
            r#"
            UPDATE a2a_tasks
            SET state = $2, updated_at = $3
            WHERE room_id = $1
            RETURNING id, room_id, principal_id, side, state, context_id, created_at, updated_at
            "#,
        )
        .bind(room_id)
        .bind(state.as_str())
        .bind(now)
        .fetch_all(&self.pool)
        .await?;

        let tasks: Vec<TaskRecord> = rows
            .into_iter()
            .map(decode_task_row)
            .collect::<Result<_, _>>()?;

        for task in &tasks {
            let handoff_url = handoff_url_for_side(task.side);
            let event = TaskEvent {
                task_id: task.id,
                context_id: task.context_id,
                room_id: task.room_id,
                principal_id: task.principal_id,
                side: task.side,
                state: task.state,
                artifacts: artifacts.clone(),
                handoff_url: handoff_url.clone(),
                timestamp: now,
            };
            self.bus.publish(event);
            self.dispatch_push_for_task(task, artifacts.clone(), handoff_url, now)
                .await?;
        }

        Ok(tasks)
    }

    pub async fn set_push_config(
        &self,
        task_id: Uuid,
        principal_id: Uuid,
        config_id: Option<Uuid>,
        url: &str,
        token: Option<&str>,
    ) -> Result<PushConfigView, TaskStoreError> {
        let _task = self.get_task_for_principal(task_id, principal_id).await?;
        let validated = validate_push_url(url, self.push.allow_loopback_for_tests())?;

        let config_id = config_id.unwrap_or_else(Uuid::new_v4);
        let (token_hash, secret_hmac) = match token.map(str::trim).filter(|t| !t.is_empty()) {
            Some(tok) => {
                let digest = sha256_bytes(tok.as_bytes());
                (Some(digest.to_vec()), digest)
            }
            None => {
                let mut key = [0u8; 32];
                rand::fill(&mut key);
                (None, key)
            }
        };

        sqlx::query(
            r#"
            INSERT INTO a2a_push_configs (task_id, config_id, url, token_hash, secret_hmac)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (task_id, config_id) DO UPDATE
            SET url = EXCLUDED.url,
                token_hash = EXCLUDED.token_hash,
                secret_hmac = EXCLUDED.secret_hmac
            "#,
        )
        .bind(task_id)
        .bind(config_id)
        .bind(&validated.url)
        .bind(token_hash.as_deref())
        .bind(secret_hmac.as_slice())
        .execute(&self.pool)
        .await?;

        Ok(PushConfigView {
            id: config_id,
            task_id,
            url: validated.url,
            has_token: token_hash.is_some(),
            hmac_algorithm: "HMAC-SHA256",
            signing_key_hex: Some(hex_encode(&secret_hmac)),
        })
    }

    pub async fn get_push_config(
        &self,
        task_id: Uuid,
        principal_id: Uuid,
        config_id: Option<Uuid>,
    ) -> Result<Vec<PushConfigView>, TaskStoreError> {
        let _task = self.get_task_for_principal(task_id, principal_id).await?;
        let rows = match config_id {
            Some(cid) => {
                sqlx::query(
                    r#"
                    SELECT task_id, config_id, url, token_hash IS NOT NULL AS has_token, secret_hmac, created_at
                    FROM a2a_push_configs
                    WHERE task_id = $1 AND config_id = $2
                    "#,
                )
                .bind(task_id)
                .bind(cid)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT task_id, config_id, url, token_hash IS NOT NULL AS has_token, secret_hmac, created_at
                    FROM a2a_push_configs
                    WHERE task_id = $1
                    ORDER BY created_at
                    "#,
                )
                .bind(task_id)
                .fetch_all(&self.pool)
                .await?
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let parsed = decode_push_row(row)?;
            out.push(PushConfigView {
                id: parsed.config_id,
                task_id: parsed.task_id,
                url: parsed.url,
                has_token: parsed.has_token,
                hmac_algorithm: "HMAC-SHA256",
                signing_key_hex: None,
            });
        }
        Ok(out)
    }

    pub async fn delete_push_config(
        &self,
        task_id: Uuid,
        principal_id: Uuid,
        config_id: Option<Uuid>,
    ) -> Result<u64, TaskStoreError> {
        let _task = self.get_task_for_principal(task_id, principal_id).await?;
        let affected = match config_id {
            Some(cid) => {
                sqlx::query("DELETE FROM a2a_push_configs WHERE task_id = $1 AND config_id = $2")
                    .bind(task_id)
                    .bind(cid)
                    .execute(&self.pool)
                    .await?
                    .rows_affected()
            }
            None => sqlx::query("DELETE FROM a2a_push_configs WHERE task_id = $1")
                .bind(task_id)
                .execute(&self.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected)
    }

    async fn dispatch_push_for_task(
        &self,
        task: &TaskRecord,
        artifacts: Vec<Artifact>,
        handoff_url: Option<String>,
        now: OffsetDateTime,
    ) -> Result<(), TaskStoreError> {
        let rows = sqlx::query(
            r#"
            SELECT task_id, config_id, url, token_hash IS NOT NULL AS has_token, secret_hmac, created_at
            FROM a2a_push_configs
            WHERE task_id = $1
            "#,
        )
        .bind(task.id)
        .fetch_all(&self.pool)
        .await?;

        if rows.is_empty() {
            return Ok(());
        }

        let payload = PushPayload::new(
            PushPayloadMeta {
                task_id: task.id,
                room_id: task.room_id,
                context_id: task.context_id,
                side: task.side.as_str(),
                state: task.state,
            },
            artifacts,
            handoff_url,
            now,
        );

        for row in rows {
            let cfg = decode_push_row(row)?;
            let dispatcher = self.push.clone();
            let payload_clone = payload.clone();
            tokio::spawn(async move {
                if let Err(err) = dispatcher
                    .deliver(&cfg.url, &cfg.secret_hmac, &payload_clone)
                    .await
                {
                    tracing::warn!(
                        task_id = %cfg.task_id,
                        config_id = %cfg.config_id,
                        error = %err,
                        "async push notification delivery failed"
                    );
                }
            });
        }
        Ok(())
    }
}

fn decode_task_row(row: sqlx::postgres::PgRow) -> Result<TaskRecord, TaskStoreError> {
    let side_str: String = row.try_get("side")?;
    let side = match side_str.as_str() {
        "seeker" => Side::Seeker,
        "tutor" => Side::Tutor,
        _ => return Err(TaskStoreError::Corrupt("invalid side")),
    };
    let state_str: String = row.try_get("state")?;
    let state = TaskState::parse(&state_str).ok_or(TaskStoreError::Corrupt("invalid state"))?;
    Ok(TaskRecord {
        id: row.try_get("id")?,
        room_id: row.try_get("room_id")?,
        principal_id: row.try_get("principal_id")?,
        side,
        state,
        context_id: row.try_get("context_id")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn decode_push_row(row: sqlx::postgres::PgRow) -> Result<PushConfigRow, TaskStoreError> {
    let secret_vec: Vec<u8> = row.try_get("secret_hmac")?;
    let secret_hmac: [u8; 32] = secret_vec
        .try_into()
        .map_err(|_| TaskStoreError::Corrupt("secret_hmac length != 32"))?;
    Ok(PushConfigRow {
        task_id: row.try_get("task_id")?,
        config_id: row.try_get("config_id")?,
        url: row.try_get("url")?,
        has_token: row.try_get("has_token")?,
        secret_hmac,
        created_at: row.try_get("created_at")?,
    })
}

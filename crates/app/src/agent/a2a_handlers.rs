use std::str::FromStr;
use std::sync::Arc;

use axum::http::StatusCode;
use engine::{DiscoveryQuery, VerificationBadge};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::directory::{
    CardMode, DEFAULT_SEARCH_LIMIT, DirectoryError, DirectoryStore, PrincipalRole,
    validate_agent_card_url, validate_raw_card_json,
};
use crate::enclave::EnclaveClient;
use crate::rooms::compute::{EngineCompute, SeekerInput, Submission, TutorInput};
use crate::rooms::repo::{ProposalRecord, ProposalTerms, RoomError, RoomId, RoomStore, RoomView};
use crate::rooms::seal::{ParticipantToken, RoomKey};
use crate::rooms::state::{
    MAX_PROPOSAL_ROUNDS, RoomStatus, Side, TransitionError, VerificationLevel,
};

use super::a2a_push::PushError;
use super::a2a_schema::{
    Artifact, BLIND_MATCH_EXTENSION_URI, Message, Part, Task, TaskState, TaskStatus,
    format_timestamp,
};
use super::a2a_tasks::{A2aTaskStore, PushConfigView, TaskRecord, TaskStoreError};
use super::oauth::AuthenticatedPrincipal;

const EXTRA_FORBIDDEN_KEYS: [&str; 9] = [
    "minfloorwon",
    "maxbudgetwon",
    "phone",
    "phonenumber",
    "mobile",
    "email",
    "kakaoid",
    "kakao",
    "residentid",
];

const UUID_ENVELOPE_KEYS: [&str; 6] = [
    "tutor_id",
    "task_id",
    "room_id",
    "context_id",
    "principal_id",
    "config_id",
];

const HUMAN_ONLY_FORBIDDEN_KEYS: [&str; 8] = [
    "cardnumber",
    "cvv",
    "cvc",
    "residentregistrationnumber",
    "rrn",
    "humanconsent",
    "approveconsent",
    "identitydocument",
];

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("{0}")]
    BadRequest(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("round limit exceeded: maximum {max} proposal rounds allowed")]
    RoundLimitExceeded { max: u8 },
    #[error("method not found: {0}")]
    MethodNotFound(String),
    #[error("internal error: {0}")]
    Internal(String),
}

impl AgentError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) | Self::RoundLimitExceeded { .. } => StatusCode::BAD_REQUEST,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) | Self::MethodNotFound(_) => StatusCode::NOT_FOUND,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn rpc_code(&self) -> i32 {
        match self {
            Self::BadRequest(_) => -32602,
            Self::MethodNotFound(_) => -32601,
            Self::RoundLimitExceeded { .. } => -32002,
            Self::Forbidden(_) => -32003,
            Self::NotFound(_) => -32004,
            Self::Internal(_) => -32603,
        }
    }

    pub fn rpc_data(&self) -> Option<Value> {
        match self {
            Self::RoundLimitExceeded { max } => Some(json!({
                "reason": "round_limit_exceeded",
                "max_rounds": max
            })),
            _ => None,
        }
    }
}

impl From<TaskStoreError> for AgentError {
    fn from(err: TaskStoreError) -> Self {
        match err {
            TaskStoreError::NotFound => Self::NotFound("task not found".to_owned()),
            TaskStoreError::Forbidden => {
                Self::Forbidden("task belongs to another principal".to_owned())
            }
            TaskStoreError::Push(PushError::InvalidUrl(msg))
            | TaskStoreError::Push(PushError::SsrfBlocked(msg)) => {
                Self::BadRequest(format!("push notification URL rejected: {msg}"))
            }
            TaskStoreError::Push(other) => Self::BadRequest(other.to_string()),
            TaskStoreError::Corrupt(msg) => Self::Internal(msg.to_owned()),
            TaskStoreError::Db(err) => Self::Internal(err.to_string()),
        }
    }
}

impl From<DirectoryError> for AgentError {
    fn from(err: DirectoryError) -> Self {
        match err {
            DirectoryError::ForbiddenPii { .. }
            | DirectoryError::ForbiddenPattern { .. }
            | DirectoryError::UnknownCardField { .. }
            | DirectoryError::InvalidCard { .. }
            | DirectoryError::InvalidCursor(_)
            | DirectoryError::InvalidLimit { .. }
            | DirectoryError::InvalidAgentCardUrl(_) => Self::BadRequest(err.to_string()),
            DirectoryError::PrincipalNotTutor { .. } => Self::Forbidden(err.to_string()),
            DirectoryError::NotFound { .. } => Self::NotFound(err.to_string()),
            DirectoryError::Database(err) => Self::Internal(err.to_string()),
        }
    }
}

impl From<crate::rooms::compute::InputError> for AgentError {
    fn from(err: crate::rooms::compute::InputError) -> Self {
        Self::BadRequest(err.to_string())
    }
}

impl From<RoomError> for AgentError {
    fn from(err: RoomError) -> Self {
        match err {
            RoomError::UnknownToken => {
                Self::Forbidden("participant token is invalid for this room and side".to_owned())
            }
            RoomError::WrongKey => Self::BadRequest("invalid room_key for this room".to_owned()),
            RoomError::Expired => {
                Self::BadRequest("the room expired before this action".to_owned())
            }
            RoomError::Closed(status) => Self::BadRequest(format!("the room is already {status}")),
            RoomError::InvalidProposal(msg) => Self::BadRequest(format!("invalid proposal: {msg}")),
            RoomError::Rejected(TransitionError::RoundLimitExceeded { max }) => {
                Self::RoundLimitExceeded { max }
            }
            RoomError::Rejected(other) => Self::BadRequest(other.to_string()),
            RoomError::Compute(err) => Self::BadRequest(err.to_string()),
            RoomError::Input(err) => Self::BadRequest(err.to_string()),
            RoomError::Unreadable(msg) => Self::Internal(msg),
            RoomError::Db(err) => Self::Internal(err.to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SkillExecution {
    pub task: Task,
    pub structured_result: Value,
    pub handoff_url: Option<String>,
}

#[derive(Clone)]
pub struct A2aEngine {
    pub directory: DirectoryStore,
    pub rooms: RoomStore,
    pub tasks: A2aTaskStore,
    pub public_origin: String,
    pub enclave_origin: String,
    pub enclave: Option<Arc<dyn EnclaveClient>>,
}

impl A2aEngine {
    pub fn new(
        pool: sqlx::PgPool,
        tasks: A2aTaskStore,
        public_origin: String,
        enclave_origin: String,
        enclave: Option<Arc<dyn EnclaveClient>>,
    ) -> Self {
        let directory = DirectoryStore::new(pool.clone());
        let rooms = RoomStore::new(pool, Arc::new(EngineCompute::new()));
        Self {
            directory,
            rooms,
            tasks,
            public_origin: public_origin.trim_end_matches('/').to_owned(),
            enclave_origin: enclave_origin.trim_end_matches('/').to_owned(),
            enclave,
        }
    }

    pub async fn execute_skill(
        &self,
        principal: &AuthenticatedPrincipal,
        skill: &str,
        args: Value,
        negotiated_extensions: &[String],
    ) -> Result<SkillExecution, AgentError> {
        reject_human_only_fields(&args)?;

        let normalized = match skill {
            "discover_tutors" | "search_tutors" => "search_tutors",
            "register_tutor_agent" | "publish_tutor_card" => "publish_tutor_card",
            "open_match_room" => "open_match_room",
            "submit_sealed_constraints" => "submit_sealed_constraints",
            "get_match_report" => "get_match_report",
            "propose_trial_slot" => "propose_trial_slot",
            "respond_proposal" => "respond_proposal",
            "request_human_consent" | "verify_and_handoff" => "request_human_consent",
            "negotiate_match_room" => match args.get("action").and_then(Value::as_str) {
                Some("open") => "open_match_room",
                Some("submit") => "submit_sealed_constraints",
                Some("propose") => "propose_trial_slot",
                Some("respond") => "respond_proposal",
                Some("report") => "get_match_report",
                _ => {
                    return Err(AgentError::BadRequest(
                        "negotiate_match_room requires action in [open, submit, propose, respond, report]".to_owned(),
                    ));
                }
            },
            other => {
                return Err(AgentError::BadRequest(format!("unknown skill: {other}")));
            }
        };

        let mut exec = match normalized {
            "search_tutors" => self.skill_search_tutors(principal, args).await?,
            "publish_tutor_card" => self.skill_publish_tutor_card(principal, args).await?,
            "open_match_room" => self.skill_open_match_room(principal, args).await?,
            "submit_sealed_constraints" => {
                self.skill_submit_sealed_constraints(principal, args)
                    .await?
            }
            "get_match_report" => self.skill_get_match_report(principal, args).await?,
            "propose_trial_slot" => self.skill_propose_trial_slot(principal, args).await?,
            "respond_proposal" => self.skill_respond_proposal(principal, args).await?,
            "request_human_consent" => self.skill_request_human_consent(principal, args).await?,
            _ => unreachable!(),
        };

        if !negotiated_extensions.is_empty() {
            let meta = exec.task.metadata.get_or_insert_with(|| json!({}));
            if let Some(obj) = meta.as_object_mut() {
                obj.insert("activeExtensions".to_owned(), json!(negotiated_extensions));
                obj.insert("extensionSpec".to_owned(), json!(BLIND_MATCH_EXTENSION_URI));
            }
        }
        Ok(exec)
    }

    pub async fn get_task(
        &self,
        principal: &AuthenticatedPrincipal,
        task_id: Uuid,
    ) -> Result<Task, AgentError> {
        let mut record = self
            .tasks
            .get_task_for_principal(task_id, principal.principal_id)
            .await?;

        let mut artifacts = Vec::new();
        let mut history = None;
        let mut handoff_url = None;

        if let Some(room_id) = record.room_id
            && let Some(view) = self.rooms.inspect(RoomId(room_id)).await?
        {
            let authoritative_state = TaskState::from_room_status(view.status);
            if authoritative_state != record.state {
                record.updated_at = self
                    .tasks
                    .update_task_state(record.id, authoritative_state)
                    .await?;
                record.state = authoritative_state;
            }
            artifacts = room_view_artifacts(&view);
            history = Some(room_events_history(&view));
            if authoritative_state == TaskState::AuthRequired {
                handoff_url = Some(self.neutral_handoff_hint(room_id, &view.level));
            }
        }

        Ok(build_task_wire(
            &record,
            artifacts,
            history,
            handoff_url,
            None,
        ))
    }

    pub async fn cancel_task(
        &self,
        principal: &AuthenticatedPrincipal,
        task_id: Uuid,
        participant_token: Option<&str>,
    ) -> Result<Task, AgentError> {
        let mut record = self
            .tasks
            .get_task_for_principal(task_id, principal.principal_id)
            .await?;

        let mut declined_room = false;
        if let Some(room_id) = record.room_id
            && let Some(raw_token) = participant_token
        {
            let token = ParticipantToken::parse(raw_token)
                .ok_or_else(|| AgentError::BadRequest("invalid participant_token".to_owned()))?;
            match self
                .rooms
                .decline(RoomId(room_id), record.side, &token)
                .await
            {
                Ok(_) => {
                    declined_room = true;
                    let _ = self
                        .tasks
                        .sync_room_tasks_and_notify(
                            room_id,
                            TaskState::Rejected,
                            Vec::new(),
                            |_| None,
                        )
                        .await;
                }
                Err(RoomError::UnknownToken) => {
                    return Err(AgentError::from(RoomError::UnknownToken));
                }
                Err(RoomError::Closed(_) | RoomError::Expired) => {}
                Err(err) => return Err(AgentError::from(err)),
            }
        }

        let final_state = if declined_room {
            TaskState::Rejected
        } else {
            TaskState::Canceled
        };
        record.updated_at = self.tasks.update_task_state(record.id, final_state).await?;
        record.state = final_state;

        if !declined_room {
            self.tasks.bus().publish(super::a2a_tasks::TaskEvent {
                task_id: record.id,
                context_id: record.context_id,
                room_id: record.room_id,
                principal_id: record.principal_id,
                side: record.side,
                state: final_state,
                artifacts: Vec::new(),
                handoff_url: None,
                timestamp: record.updated_at,
            });
        }

        Ok(build_task_wire(&record, Vec::new(), None, None, None))
    }

    pub async fn set_push_config(
        &self,
        principal: &AuthenticatedPrincipal,
        task_id: Uuid,
        config_id: Option<Uuid>,
        url: &str,
        token: Option<&str>,
    ) -> Result<PushConfigView, AgentError> {
        Ok(self
            .tasks
            .set_push_config(task_id, principal.principal_id, config_id, url, token)
            .await?)
    }

    pub async fn get_push_config(
        &self,
        principal: &AuthenticatedPrincipal,
        task_id: Uuid,
        config_id: Option<Uuid>,
    ) -> Result<Vec<PushConfigView>, AgentError> {
        Ok(self
            .tasks
            .get_push_config(task_id, principal.principal_id, config_id)
            .await?)
    }

    pub async fn delete_push_config(
        &self,
        principal: &AuthenticatedPrincipal,
        task_id: Uuid,
        config_id: Option<Uuid>,
    ) -> Result<u64, AgentError> {
        Ok(self
            .tasks
            .delete_push_config(task_id, principal.principal_id, config_id)
            .await?)
    }

    async fn skill_search_tutors(
        &self,
        principal: &AuthenticatedPrincipal,
        args: Value,
    ) -> Result<SkillExecution, AgentError> {
        #[derive(Deserialize, Default)]
        struct SearchArgs {
            #[serde(default)]
            query: Option<DiscoveryQuery>,
            #[serde(default)]
            limit: Option<usize>,
            #[serde(default)]
            cursor: Option<String>,
            #[serde(flatten)]
            flat: Map<String, Value>,
        }

        let parsed: SearchArgs = serde_json::from_value(args)
            .map_err(|err| AgentError::BadRequest(format!("invalid search_tutors input: {err}")))?;

        let query = match parsed.query {
            Some(q) => q,
            None => {
                let mut filtered = parsed.flat;
                filtered.remove("skill");
                filtered.remove("action");
                serde_json::from_value(Value::Object(filtered)).map_err(|err| {
                    AgentError::BadRequest(format!("invalid discovery query: {err}"))
                })?
            }
        };

        let limit = parsed.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
        let page = self
            .directory
            .search_tutors(&query, limit, parsed.cursor.as_deref())
            .await?;

        let payload = json!({
            "candidates": page.candidates,
            "next_cursor": page.next_cursor,
            "total_matched": page.total_matched,
            "neutrality_disclosure": {
                "open_edu_affiliated_disclosed": true,
                "open_edu_ranking_boost": 0
            }
        });

        let side = role_to_side(principal.role);
        let record = self
            .tasks
            .create_task(
                None,
                principal.principal_id,
                side,
                TaskState::Completed,
                Uuid::new_v4(),
            )
            .await?;
        let artifact = Artifact::json_data(
            "public_tutor_cards",
            payload.clone(),
            Some(json!({ "type": "PublicTutorCardList" })),
        );
        let task = build_task_wire(&record, vec![artifact], None, None, None);

        Ok(SkillExecution {
            task,
            structured_result: payload,
            handoff_url: None,
        })
    }

    async fn skill_publish_tutor_card(
        &self,
        principal: &AuthenticatedPrincipal,
        args: Value,
    ) -> Result<SkillExecution, AgentError> {
        if principal.role != PrincipalRole::Tutor {
            return Err(AgentError::Forbidden(
                "only tutor principals can publish a tutor card".to_owned(),
            ));
        }

        scan_publish_tutor_args(&args)?;

        let Some(obj) = args.as_object() else {
            return Err(AgentError::BadRequest(
                "publish_tutor_card arguments must be a JSON object".to_owned(),
            ));
        };

        let raw_card = obj
            .get("card")
            .ok_or_else(|| AgentError::BadRequest("missing required 'card' object".to_owned()))?;

        let card_mode = match obj.get("card_mode").and_then(Value::as_str) {
            Some(raw) => CardMode::parse(raw)?,
            None => CardMode::Hosted,
        };
        let agent_card_url = obj.get("agent_card_url").and_then(Value::as_str);
        validate_agent_card_url(agent_card_url)?;

        let verification_badge = match obj.get("verification_badge") {
            None | Some(Value::Null) => VerificationBadge::SelfDeclared,
            Some(Value::String(s)) if s == "self_declared" => VerificationBadge::SelfDeclared,
            Some(Value::String(s)) if s == "verified" => {
                return Err(AgentError::BadRequest(
                    "verification_badge cannot be self-declared as verified; enclave verification is required"
                        .to_owned(),
                ));
            }
            Some(other) => {
                return Err(AgentError::BadRequest(format!(
                    "invalid verification_badge: {other}; only 'self_declared' is permitted on publish_tutor_card"
                )));
            }
        };

        // Validate card strictly before touching the database so invalid payloads perform zero writes.
        let validated_card = validate_raw_card_json(raw_card)?;

        if agent_card_url.is_some() || card_mode == CardMode::FederatedA2a {
            sqlx::query(
                r#"
                UPDATE agent_principals
                SET card_mode = $2, agent_card_url = $3
                WHERE id = $1
                "#,
            )
            .bind(principal.principal_id)
            .bind(card_mode.as_str())
            .bind(agent_card_url)
            .execute(self.directory.pool())
            .await
            .map_err(|err| AgentError::Internal(err.to_string()))?;
        }

        self.directory
            .upsert_tutor_card(principal.principal_id, &validated_card, verification_badge)
            .await?;

        let payload = json!({
            "tutor_id": principal.principal_id,
            "card_mode": card_mode,
            "agent_card_url": agent_card_url,
            "verification_badge": verification_badge,
            "card": validated_card
        });

        let record = self
            .tasks
            .create_task(
                None,
                principal.principal_id,
                Side::Tutor,
                TaskState::Completed,
                Uuid::new_v4(),
            )
            .await?;
        let artifact = Artifact::json_data(
            "public_tutor_card",
            payload.clone(),
            Some(json!({ "type": "PublicTutorCard" })),
        );
        let task = build_task_wire(&record, vec![artifact], None, None, None);

        Ok(SkillExecution {
            task,
            structured_result: payload,
            handoff_url: None,
        })
    }

    async fn skill_open_match_room(
        &self,
        principal: &AuthenticatedPrincipal,
        args: Value,
    ) -> Result<SkillExecution, AgentError> {
        if principal.role != PrincipalRole::Seeker {
            return Err(AgentError::Forbidden(
                "only seeker principals can open a match room".to_owned(),
            ));
        }

        #[derive(Deserialize)]
        struct OpenArgs {
            #[serde(default)]
            tutor_id: Option<Uuid>,
            #[serde(default)]
            verification_level: Option<String>,
            #[serde(default)]
            requires_payment: bool,
        }

        let parsed: OpenArgs = serde_json::from_value(args).map_err(|err| {
            AgentError::BadRequest(format!("invalid open_match_room input: {err}"))
        })?;

        let level = match parsed.verification_level.as_deref() {
            None | Some("SELF_DECLARED") => VerificationLevel::SelfDeclared,
            Some(raw) => VerificationLevel::from_str(raw).map_err(AgentError::BadRequest)?,
        };

        let invite = self
            .rooms
            .create_with_options(&level, parsed.tutor_id, parsed.requires_payment)
            .await?;

        let context_id = Uuid::new_v4();
        let initial_state = TaskState::from_room_status(invite.status);
        let seeker_task = self
            .tasks
            .create_task(
                Some(invite.room_id.0),
                principal.principal_id,
                Side::Seeker,
                initial_state,
                context_id,
            )
            .await?;

        let mut tutor_task_id = None;
        if let Some(tutor_id) = parsed.tutor_id {
            let exists: Option<String> =
                sqlx::query_scalar("SELECT role FROM agent_principals WHERE id = $1")
                    .bind(tutor_id)
                    .fetch_optional(self.directory.pool())
                    .await
                    .map_err(|err| AgentError::Internal(err.to_string()))?;
            if exists.as_deref() == Some("tutor") {
                let tutor_task = self
                    .tasks
                    .create_task(
                        Some(invite.room_id.0),
                        tutor_id,
                        Side::Tutor,
                        initial_state,
                        context_id,
                    )
                    .await?;
                tutor_task_id = Some(tutor_task.id);
            }
        }

        let handoff_url = if initial_state == TaskState::AuthRequired {
            Some(self.build_consent_url(&invite.token_seeker.to_hex(), Some(&invite.key.to_hex())))
        } else {
            None
        };

        let payload = json!({
            "room_id": invite.room_id.0,
            "task_id": seeker_task.id,
            "tutor_task_id": tutor_task_id,
            "context_id": context_id,
            "room_key": invite.key.to_hex(),
            "participant_token": invite.token_seeker.to_hex(),
            "tutor_token": invite.token_tutor.to_hex(),
            "verification_level": invite.level.to_string(),
            "status": invite.status.as_str(),
            "task_state": initial_state
        });

        let artifact = Artifact::json_data(
            "match_room_invite",
            payload.clone(),
            Some(json!({ "type": "MatchRoomInvite" })),
        );
        let task = build_task_wire(
            &seeker_task,
            vec![artifact],
            None,
            handoff_url.clone(),
            None,
        );

        Ok(SkillExecution {
            task,
            structured_result: payload,
            handoff_url,
        })
    }

    async fn skill_submit_sealed_constraints(
        &self,
        principal: &AuthenticatedPrincipal,
        args: Value,
    ) -> Result<SkillExecution, AgentError> {
        #[derive(Deserialize)]
        struct SubmitArgs {
            #[serde(default)]
            room_id: Option<Uuid>,
            #[serde(default)]
            task_id: Option<Uuid>,
            participant_token: String,
            room_key: String,
            #[serde(default)]
            verification_level: Option<String>,
            constraints: Value,
        }

        let parsed: SubmitArgs = serde_json::from_value(args).map_err(|err| {
            AgentError::BadRequest(format!("invalid submit_sealed_constraints input: {err}"))
        })?;

        let token = ParticipantToken::parse(&parsed.participant_token)
            .ok_or_else(|| AgentError::BadRequest("invalid participant_token".to_owned()))?;
        let key = RoomKey::parse(&parsed.room_key)
            .ok_or_else(|| AgentError::BadRequest("invalid room_key".to_owned()))?;

        let task_record = self
            .resolve_or_claim_room_task(principal, parsed.task_id, parsed.room_id, Some(&token))
            .await?;
        let room_id = task_record.room_id.ok_or_else(|| {
            AgentError::BadRequest("task is not bound to a match room".to_owned())
        })?;

        let view_before = self
            .rooms
            .inspect(RoomId(room_id))
            .await?
            .ok_or_else(|| AgentError::NotFound("match room not found".to_owned()))?;

        let level = match parsed.verification_level.as_deref() {
            Some(raw) => VerificationLevel::from_str(raw).map_err(AgentError::BadRequest)?,
            None => view_before.level.clone(),
        };

        let submission = match task_record.side {
            Side::Seeker => Submission::seeker(level, SeekerInput::from_json(parsed.constraints)?),
            Side::Tutor => Submission::tutor(level, TutorInput::from_json(parsed.constraints)?),
        };

        let outcome = self
            .rooms
            .submit(RoomId(room_id), task_record.side, &token, &key, &submission)
            .await?;

        let view_after = self
            .rooms
            .inspect(RoomId(room_id))
            .await?
            .ok_or_else(|| AgentError::NotFound("match room not found".to_owned()))?;
        let next_state = TaskState::from_room_status(outcome.to);
        let shared_artifacts = room_view_artifacts(&view_after);

        let public_origin = self.public_origin.clone();
        let enclave_origin = self.enclave_origin.clone();
        let level_after = view_after.level.clone();
        let updated_tasks = self
            .tasks
            .sync_room_tasks_and_notify(room_id, next_state, shared_artifacts.clone(), |_side| {
                if next_state == TaskState::AuthRequired {
                    Some(neutral_handoff_url(
                        &public_origin,
                        &enclave_origin,
                        room_id,
                        &level_after,
                    ))
                } else {
                    None
                }
            })
            .await?;

        let own_task = updated_tasks
            .into_iter()
            .find(|t| t.id == task_record.id)
            .unwrap_or(task_record);

        let own_advice = self
            .rooms
            .read_private_advice(RoomId(room_id), own_task.side, &token)
            .await?;

        let handoff_url = if next_state == TaskState::AuthRequired {
            Some(self.build_consent_url(&parsed.participant_token, Some(&parsed.room_key)))
        } else {
            None
        };

        let payload = json!({
            "room_id": room_id,
            "task_id": own_task.id,
            "from_status": outcome.from.as_str(),
            "status": outcome.to.as_str(),
            "task_state": next_state,
            "match_report": view_after.match_report,
            "own_private_advice": own_advice,
            "handoff_url": handoff_url
        });

        let task = build_task_wire(
            &own_task,
            shared_artifacts,
            Some(room_events_history(&view_after)),
            handoff_url.clone(),
            None,
        );

        Ok(SkillExecution {
            task,
            structured_result: payload,
            handoff_url,
        })
    }

    async fn skill_get_match_report(
        &self,
        principal: &AuthenticatedPrincipal,
        args: Value,
    ) -> Result<SkillExecution, AgentError> {
        #[derive(Deserialize)]
        struct ReportArgs {
            #[serde(default)]
            room_id: Option<Uuid>,
            #[serde(default)]
            task_id: Option<Uuid>,
            #[serde(default)]
            participant_token: Option<String>,
        }

        let parsed: ReportArgs = serde_json::from_value(args).map_err(|err| {
            AgentError::BadRequest(format!("invalid get_match_report input: {err}"))
        })?;

        let token = parsed
            .participant_token
            .as_deref()
            .map(|raw| {
                ParticipantToken::parse(raw)
                    .ok_or_else(|| AgentError::BadRequest("invalid participant_token".to_owned()))
            })
            .transpose()?;

        let mut task_record = self
            .resolve_or_claim_room_task(principal, parsed.task_id, parsed.room_id, token.as_ref())
            .await?;
        let room_id = task_record.room_id.ok_or_else(|| {
            AgentError::BadRequest("task is not bound to a match room".to_owned())
        })?;

        let view = self
            .rooms
            .inspect(RoomId(room_id))
            .await?
            .ok_or_else(|| AgentError::NotFound("match room not found".to_owned()))?;
        let state = TaskState::from_room_status(view.status);
        if state != task_record.state {
            task_record.updated_at = self.tasks.update_task_state(task_record.id, state).await?;
            task_record.state = state;
        }

        let own_advice = match token.as_ref() {
            Some(tok) => {
                self.rooms
                    .read_private_advice(RoomId(room_id), task_record.side, tok)
                    .await?
            }
            None => None,
        };

        let handoff_url = if state == TaskState::AuthRequired {
            match parsed.participant_token.as_deref() {
                Some(raw) => Some(self.build_consent_url(raw, None)),
                None => Some(self.neutral_handoff_hint(room_id, &view.level)),
            }
        } else {
            None
        };

        let artifacts = room_view_artifacts(&view);
        let payload = json!({
            "room_id": room_id,
            "task_id": task_record.id,
            "status": view.status.as_str(),
            "task_state": state,
            "verification_level": view.level.to_string(),
            "proposal_count": view.proposal_count,
            "max_proposal_rounds": MAX_PROPOSAL_ROUNDS,
            "accepted_round": view.accepted_round,
            "match_report": view.match_report,
            "proposals": proposals_json(&view.proposals),
            "own_private_advice": own_advice,
            "handoff_url": handoff_url
        });

        let task = build_task_wire(
            &task_record,
            artifacts,
            Some(room_events_history(&view)),
            handoff_url.clone(),
            None,
        );

        Ok(SkillExecution {
            task,
            structured_result: payload,
            handoff_url,
        })
    }

    async fn skill_propose_trial_slot(
        &self,
        principal: &AuthenticatedPrincipal,
        args: Value,
    ) -> Result<SkillExecution, AgentError> {
        #[derive(Deserialize)]
        struct ProposeArgs {
            #[serde(default)]
            room_id: Option<Uuid>,
            #[serde(default)]
            task_id: Option<Uuid>,
            participant_token: String,
            #[serde(flatten)]
            terms: ProposalTerms,
        }

        let parsed: ProposeArgs = serde_json::from_value(args).map_err(|err| {
            AgentError::BadRequest(format!("invalid propose_trial_slot input: {err}"))
        })?;

        let token = ParticipantToken::parse(&parsed.participant_token)
            .ok_or_else(|| AgentError::BadRequest("invalid participant_token".to_owned()))?;

        let task_record = self
            .resolve_or_claim_room_task(principal, parsed.task_id, parsed.room_id, Some(&token))
            .await?;
        let room_id = task_record.room_id.ok_or_else(|| {
            AgentError::BadRequest("task is not bound to a match room".to_owned())
        })?;

        let outcome = self
            .rooms
            .propose(RoomId(room_id), task_record.side, &token, parsed.terms)
            .await?;

        let view = self
            .rooms
            .inspect(RoomId(room_id))
            .await?
            .ok_or_else(|| AgentError::NotFound("match room not found".to_owned()))?;
        let next_state = TaskState::from_room_status(outcome.to);
        let artifacts = room_view_artifacts(&view);

        let updated_tasks = self
            .tasks
            .sync_room_tasks_and_notify(room_id, next_state, artifacts.clone(), |_| None)
            .await?;
        let own_task = updated_tasks
            .into_iter()
            .find(|t| t.id == task_record.id)
            .unwrap_or(task_record);

        let payload = json!({
            "room_id": room_id,
            "task_id": own_task.id,
            "status": outcome.to.as_str(),
            "task_state": next_state,
            "round": outcome.round,
            "max_proposal_rounds": MAX_PROPOSAL_ROUNDS,
            "proposals": proposals_json(&view.proposals)
        });

        let task = build_task_wire(
            &own_task,
            artifacts,
            Some(room_events_history(&view)),
            None,
            None,
        );

        Ok(SkillExecution {
            task,
            structured_result: payload,
            handoff_url: None,
        })
    }

    async fn skill_respond_proposal(
        &self,
        principal: &AuthenticatedPrincipal,
        args: Value,
    ) -> Result<SkillExecution, AgentError> {
        #[derive(Deserialize)]
        struct RespondArgs {
            #[serde(default)]
            room_id: Option<Uuid>,
            #[serde(default)]
            task_id: Option<Uuid>,
            participant_token: String,
            action: String,
            #[serde(default)]
            terms: Option<ProposalTerms>,
            #[serde(default)]
            room_key: Option<String>,
        }

        let parsed: RespondArgs = serde_json::from_value(args).map_err(|err| {
            AgentError::BadRequest(format!("invalid respond_proposal input: {err}"))
        })?;

        let token = ParticipantToken::parse(&parsed.participant_token)
            .ok_or_else(|| AgentError::BadRequest("invalid participant_token".to_owned()))?;

        let task_record = self
            .resolve_or_claim_room_task(principal, parsed.task_id, parsed.room_id, Some(&token))
            .await?;
        let room_id = task_record.room_id.ok_or_else(|| {
            AgentError::BadRequest("task is not bound to a match room".to_owned())
        })?;

        let outcome = match parsed.action.as_str() {
            "accept" => {
                self.rooms
                    .accept(RoomId(room_id), task_record.side, &token)
                    .await?
            }
            "decline" => {
                self.rooms
                    .decline(RoomId(room_id), task_record.side, &token)
                    .await?
            }
            "counter" => {
                let terms = parsed.terms.ok_or_else(|| {
                    AgentError::BadRequest("counter action requires 'terms'".to_owned())
                })?;
                self.rooms
                    .propose(RoomId(room_id), task_record.side, &token, terms)
                    .await?
            }
            other => {
                return Err(AgentError::BadRequest(format!(
                    "action must be one of [accept, counter, decline], got {other}"
                )));
            }
        };

        let view = self
            .rooms
            .inspect(RoomId(room_id))
            .await?
            .ok_or_else(|| AgentError::NotFound("match room not found".to_owned()))?;
        let next_state = TaskState::from_room_status(outcome.to);
        let artifacts = room_view_artifacts(&view);

        let public_origin = self.public_origin.clone();
        let enclave_origin = self.enclave_origin.clone();
        let level_after = view.level.clone();
        let updated_tasks = self
            .tasks
            .sync_room_tasks_and_notify(room_id, next_state, artifacts.clone(), |_| {
                if next_state == TaskState::AuthRequired {
                    Some(neutral_handoff_url(
                        &public_origin,
                        &enclave_origin,
                        room_id,
                        &level_after,
                    ))
                } else {
                    None
                }
            })
            .await?;
        let own_task = updated_tasks
            .into_iter()
            .find(|t| t.id == task_record.id)
            .unwrap_or(task_record);

        let handoff_url = if next_state == TaskState::AuthRequired {
            Some(self.build_consent_url(&parsed.participant_token, parsed.room_key.as_deref()))
        } else {
            None
        };

        let payload = json!({
            "room_id": room_id,
            "task_id": own_task.id,
            "action": parsed.action,
            "status": outcome.to.as_str(),
            "task_state": next_state,
            "accepted_round": view.accepted_round,
            "proposals": proposals_json(&view.proposals),
            "handoff_url": handoff_url
        });

        let task = build_task_wire(
            &own_task,
            artifacts,
            Some(room_events_history(&view)),
            handoff_url.clone(),
            None,
        );

        Ok(SkillExecution {
            task,
            structured_result: payload,
            handoff_url,
        })
    }

    async fn skill_request_human_consent(
        &self,
        principal: &AuthenticatedPrincipal,
        args: Value,
    ) -> Result<SkillExecution, AgentError> {
        #[derive(Deserialize)]
        struct ConsentArgs {
            #[serde(default)]
            room_id: Option<Uuid>,
            #[serde(default)]
            task_id: Option<Uuid>,
            participant_token: String,
            #[serde(default)]
            room_key: Option<String>,
        }

        let parsed: ConsentArgs = serde_json::from_value(args).map_err(|err| {
            AgentError::BadRequest(format!("invalid request_human_consent input: {err}"))
        })?;

        let token = ParticipantToken::parse(&parsed.participant_token)
            .ok_or_else(|| AgentError::BadRequest("invalid participant_token".to_owned()))?;
        if let Some(ref key_hex) = parsed.room_key
            && RoomKey::parse(key_hex).is_none()
        {
            return Err(AgentError::BadRequest("invalid room_key format".to_owned()));
        }

        let mut task_record = self
            .resolve_or_claim_room_task(principal, parsed.task_id, parsed.room_id, Some(&token))
            .await?;
        let room_id = task_record.room_id.ok_or_else(|| {
            AgentError::BadRequest("task is not bound to a match room".to_owned())
        })?;

        // Verify the participant token matches this room and side before issuing a handoff URL.
        let _ = self
            .rooms
            .read_private_advice(RoomId(room_id), task_record.side, &token)
            .await?;

        let view = self
            .rooms
            .inspect(RoomId(room_id))
            .await?
            .ok_or_else(|| AgentError::NotFound("match room not found".to_owned()))?;

        if !matches!(
            view.status,
            RoomStatus::AwaitingHumanConsent | RoomStatus::PendingPayment | RoomStatus::Held
        ) {
            return Err(AgentError::BadRequest(format!(
                "human consent handoff is only available in AWAITING_HUMAN_CONSENT, PENDING_PAYMENT, or HELD (room is {})",
                view.status
            )));
        }

        let state = TaskState::AuthRequired;
        if task_record.state != state {
            task_record.updated_at = self.tasks.update_task_state(task_record.id, state).await?;
            task_record.state = state;
        }

        let consent_url =
            self.build_consent_url(&parsed.participant_token, parsed.room_key.as_deref());

        let mut enclave_handoff_url = None;
        if view.level.is_verified()
            && view.status != RoomStatus::PendingPayment
            && let Some(ref enclave_client) = self.enclave
        {
            let enclave_side = match task_record.side {
                Side::Seeker => enclave::Side::Seeker,
                Side::Tutor => enclave::Side::Tutor,
            };
            let enclave_level = match &view.level {
                VerificationLevel::SelfDeclared => enclave::VerificationLevel::SelfDeclared,
                VerificationLevel::Verified(checks) => enclave::VerificationLevel::Verified {
                    checks: checks.clone(),
                },
            };
            let ttl_anchor = view.paid_at.unwrap_or(view.created_at);
            let expires_at = (ttl_anchor + crate::rooms::state::ROOM_TTL).unix_timestamp();
            let spec = enclave::SessionSpec {
                room_id: enclave::RoomId::from_bytes(*room_id.as_bytes()),
                side: enclave_side,
                level: enclave_level,
                room_expires_at: enclave::UnixSeconds(expires_at),
            };
            let return_url = format!(
                "{}/r/{}/return",
                self.public_origin, parsed.participant_token
            );
            if let Ok(opened) = enclave_client.create_web_session(&spec, &return_url).await {
                let session_hex = opened.session_id.to_hex();
                enclave_handoff_url = Some(match parsed.room_key.as_ref() {
                    Some(key_hex) => {
                        format!("{}/s/{session_hex}#k={key_hex}", self.enclave_origin)
                    }
                    None => format!("{}/s/{session_hex}", self.enclave_origin),
                });
            }
        }

        let handoff_url = enclave_handoff_url
            .clone()
            .unwrap_or_else(|| consent_url.clone());

        let open_edu_affiliated = view
            .match_report
            .as_ref()
            .map(|r| r.open_edu_affiliated)
            .unwrap_or(false);

        let mut artifacts = room_view_artifacts(&view);
        artifacts.push(Artifact::json_data(
            "human_handoff",
            json!({
                "room_id": room_id,
                "side": task_record.side.as_str(),
                "verification_level": view.level.to_string(),
                "handoff_url": handoff_url,
                "consent_url": consent_url,
                "open_edu_affiliated": open_edu_affiliated,
                "human_action_required": true,
                "hidden_from_counterparty": [
                    "exact_budget_ceiling_won",
                    "exact_tutor_floor_won",
                    "contact_details_until_mutual_consent"
                ]
            }),
            Some(json!({ "type": "HumanConsentHandoff" })),
        ));

        let payload = json!({
            "room_id": room_id,
            "task_id": task_record.id,
            "status": view.status.as_str(),
            "task_state": state,
            "handoff_url": handoff_url,
            "consent_url": consent_url,
            "enclave_handoff_url": enclave_handoff_url,
            "open_edu_affiliated": open_edu_affiliated,
            "verification_level": view.level.to_string(),
            "human_action_required": true,
            "match_report": view.match_report
        });

        let notice = Message {
            role: "agent".to_owned(),
            parts: vec![Part::Text {
                text: "Human approval is required out of band. Open handoffUrl in a human browser to review the banded MatchReport and consent.".to_owned(),
            }],
            message_id: Some(Uuid::new_v4().to_string()),
        };

        let task = build_task_wire(
            &task_record,
            artifacts,
            Some(room_events_history(&view)),
            Some(handoff_url.clone()),
            Some(notice),
        );

        Ok(SkillExecution {
            task,
            structured_result: payload,
            handoff_url: Some(handoff_url),
        })
    }

    async fn resolve_or_claim_room_task(
        &self,
        principal: &AuthenticatedPrincipal,
        task_id: Option<Uuid>,
        room_id: Option<Uuid>,
        token: Option<&ParticipantToken>,
    ) -> Result<TaskRecord, AgentError> {
        if let Some(tid) = task_id {
            let record = self
                .tasks
                .get_task_for_principal(tid, principal.principal_id)
                .await?;
            if let (Some(expected_room), Some(actual_room)) = (room_id, record.room_id)
                && expected_room != actual_room
            {
                return Err(AgentError::BadRequest(
                    "task_id does not match room_id".to_owned(),
                ));
            }
            return Ok(record);
        }

        let Some(rid) = room_id else {
            return Err(AgentError::BadRequest(
                "either room_id or task_id is required".to_owned(),
            ));
        };

        if let Some(existing) = self
            .tasks
            .find_room_task_for_principal(rid, principal.principal_id)
            .await?
        {
            return Ok(existing);
        }

        let target_side = role_to_side(principal.role);
        if self
            .tasks
            .find_room_task_by_side(rid, target_side)
            .await?
            .is_some()
        {
            return Err(AgentError::Forbidden(
                "this room side belongs to another principal".to_owned(),
            ));
        }

        // Allow an invited tutor to claim their unclaimed tutor slot only if they hold the valid tutor token.
        if target_side == Side::Tutor
            && let Some(tok) = token
            && self
                .rooms
                .read_private_advice(RoomId(rid), Side::Tutor, tok)
                .await
                .is_ok()
        {
            let view = self
                .rooms
                .inspect(RoomId(rid))
                .await?
                .ok_or_else(|| AgentError::NotFound("match room not found".to_owned()))?;
            let existing_context = self
                .tasks
                .list_room_tasks(rid)
                .await?
                .first()
                .map(|t| t.context_id)
                .unwrap_or_else(Uuid::new_v4);
            let created = self
                .tasks
                .create_task(
                    Some(rid),
                    principal.principal_id,
                    Side::Tutor,
                    TaskState::from_room_status(view.status),
                    existing_context,
                )
                .await?;
            return Ok(created);
        }

        Err(AgentError::Forbidden(
            "caller does not own a task in this room".to_owned(),
        ))
    }

    fn build_consent_url(&self, participant_token_hex: &str, room_key_hex: Option<&str>) -> String {
        match room_key_hex {
            Some(key) => format!("{}/r/{participant_token_hex}#{key}", self.public_origin),
            None => format!("{}/r/{participant_token_hex}", self.public_origin),
        }
    }

    fn neutral_handoff_hint(&self, room_id: Uuid, level: &VerificationLevel) -> String {
        neutral_handoff_url(&self.public_origin, &self.enclave_origin, room_id, level)
    }
}

fn neutral_handoff_url(
    public_origin: &str,
    enclave_origin: &str,
    room_id: Uuid,
    level: &VerificationLevel,
) -> String {
    if level.is_verified() {
        format!("{enclave_origin}/s/pending-{room_id}")
    } else {
        format!("{public_origin}/r/consent-required/{room_id}")
    }
}

const fn role_to_side(role: PrincipalRole) -> Side {
    match role {
        PrincipalRole::Seeker => Side::Seeker,
        PrincipalRole::Tutor => Side::Tutor,
    }
}

pub fn build_task_wire(
    record: &TaskRecord,
    artifacts: Vec<Artifact>,
    history: Option<Vec<Value>>,
    handoff_url: Option<String>,
    message: Option<Message>,
) -> Task {
    Task {
        id: record.id,
        context_id: record.context_id,
        room_id: record.room_id,
        side: record.side.as_str().to_owned(),
        status: TaskStatus {
            state: record.state,
            message,
            timestamp: format_timestamp(record.updated_at),
            handoff_url,
        },
        artifacts,
        history,
        metadata: None,
    }
}

pub fn room_view_artifacts(view: &RoomView) -> Vec<Artifact> {
    let mut artifacts = Vec::new();
    if let Some(ref report) = view.match_report {
        artifacts.push(Artifact::json_data(
            "match_report",
            serde_json::to_value(report).unwrap_or(Value::Null),
            Some(json!({
                "type": "MatchReport",
                "banded": true,
                "open_edu_affiliated": report.open_edu_affiliated
            })),
        ));
    }
    if !view.proposals.is_empty() {
        artifacts.push(Artifact::json_data(
            "proposal_rounds",
            json!({
                "proposal_count": view.proposal_count,
                "max_proposal_rounds": MAX_PROPOSAL_ROUNDS,
                "accepted_round": view.accepted_round,
                "proposals": proposals_json(&view.proposals)
            }),
            Some(json!({ "type": "ProposalRoundList" })),
        ));
    }
    artifacts
}

fn proposals_json(proposals: &[ProposalRecord]) -> Value {
    Value::Array(
        proposals
            .iter()
            .map(|p| {
                json!({
                    "round": p.round,
                    "proposed_by": p.proposed_by,
                    "slot_index": p.terms.slot_index,
                    "duration_minutes": p.terms.duration_minutes,
                    "modality": p.terms.modality,
                    "fee_band": p.terms.fee_band,
                    "accepted_by": p.accepted_by,
                    "accepted_at": p.accepted_at.map(format_timestamp),
                    "created_at": format_timestamp(p.created_at)
                })
            })
            .collect(),
    )
}

fn room_events_history(view: &RoomView) -> Vec<Value> {
    view.events
        .iter()
        .map(|ev| {
            json!({
                "event": ev.event.as_str(),
                "from_status": ev.from.map(|s| s.as_str()),
                "to_status": ev.to.as_str(),
                "to_task_state": TaskState::from_room_status(ev.to),
                "at": format_timestamp(ev.at)
            })
        })
        .collect()
}

pub fn extract_skill_from_message_params(params: &Value) -> Result<(String, Value), AgentError> {
    if let Some(skill) = params.get("skill").and_then(Value::as_str) {
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| params.clone());
        return Ok((skill.to_owned(), args));
    }

    let parts = params
        .get("message")
        .and_then(|m| m.get("parts"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AgentError::BadRequest(
                "message/send requires params.message.parts or params.skill".to_owned(),
            )
        })?;

    for part in parts {
        let data = part.get("data").or_else(|| {
            if part.get("kind").and_then(Value::as_str) == Some("data") {
                part.get("data")
            } else {
                None
            }
        });
        if let Some(data_val) = data
            && let Some(skill) = data_val.get("skill").and_then(Value::as_str)
        {
            let args = data_val
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| data_val.clone());
            return Ok((skill.to_owned(), args));
        }
    }

    Err(AgentError::BadRequest(
        "message.parts must include a data part specifying 'skill'".to_owned(),
    ))
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|c| *c != '_' && *c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn reject_human_only_fields(value: &Value) -> Result<(), AgentError> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let normalized = normalize_key(k);
                if HUMAN_ONLY_FORBIDDEN_KEYS.contains(&normalized.as_str()) {
                    return Err(AgentError::BadRequest(format!(
                        "field '{k}' is forbidden on agent endpoints (human-only auth and consent required)"
                    )));
                }
                reject_human_only_fields(v)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                reject_human_only_fields(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn scan_publish_tutor_args(value: &Value) -> Result<(), AgentError> {
    scan_value_skipping_uuid_fields(value, "$")
}

fn scan_value_skipping_uuid_fields(value: &Value, path: &str) -> Result<(), AgentError> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                let normalized = normalize_key(k);
                if EXTRA_FORBIDDEN_KEYS.contains(&normalized.as_str()) {
                    return Err(AgentError::BadRequest(format!(
                        "forbidden PII or private rate key rejected: {k}"
                    )));
                }
                if UUID_ENVELOPE_KEYS.contains(&lower.as_str())
                    && v.as_str().is_some_and(|s| Uuid::parse_str(s).is_ok())
                {
                    continue;
                }
                let child = format!("{path}.{k}");
                scan_value_skipping_uuid_fields(v, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child = format!("{path}[{idx}]");
                scan_value_skipping_uuid_fields(item, &child)?;
            }
            Ok(())
        }
        Value::String(text) => {
            if Uuid::parse_str(text).is_ok() {
                return Ok(());
            }
            if contains_contact_pii(text) {
                return Err(AgentError::BadRequest(format!(
                    "forbidden contact PII pattern rejected in {path}"
                )));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn contains_contact_pii(text: &str) -> bool {
    for raw_token in text.split_whitespace() {
        let token = raw_token.trim_matches(|c: char| {
            matches!(
                c,
                '<' | '>' | '(' | ')' | '[' | ']' | ',' | ';' | ':' | '"' | '\'' | '.'
            )
        });
        if let Some((local, domain)) = token.split_once('@')
            && !local.is_empty()
            && !domain.is_empty()
            && !domain.contains('@')
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
        {
            return true;
        }
    }

    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    if digits.len() >= 10 {
        for prefix in ["010", "011", "016", "017", "018", "019", "8210", "02"] {
            if let Some(pos) = digits.find(prefix)
                && digits.len() - pos >= 10
            {
                return true;
            }
        }
    }
    false
}

pub fn now_utc() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pii_scanner_rejects_bio_phone_and_exact_floor_but_allows_uuids() {
        let with_phone = json!({
            "tutor_id": "01012345-6789-4012-8123-456789012345",
            "bio": "Call me at 010-9876-5432 for lessons",
            "card": {}
        });
        assert!(scan_publish_tutor_args(&with_phone).is_err());

        let with_floor = json!({
            "card": { "min_floor_won": 65000 }
        });
        assert!(scan_publish_tutor_args(&with_floor).is_err());

        let clean_with_010_uuid = json!({
            "tutor_id": "01012345-6789-4012-8123-456789012345",
            "card": { "open_edu_affiliated": true }
        });
        assert!(scan_publish_tutor_args(&clean_with_010_uuid).is_ok());

        let with_sentence_email = json!({
            "bio": "Email me at tutor@example.com for trial details.",
            "card": {}
        });
        assert!(scan_publish_tutor_args(&with_sentence_email).is_err());

        for camel in ["cardNumber", "humanConsent", "residentRegistrationNumber"] {
            let payload = json!({ camel: "value" });
            assert!(
                reject_human_only_fields(&payload).is_err(),
                "expected camelCase human-only key {camel} to be rejected"
            );
        }
    }
}

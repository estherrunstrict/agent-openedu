use serde_json::{Value, json};

use super::a2a_handlers::{A2aEngine, AgentError};
use super::a2a_schema::{BLIND_MATCH_EXTENSION_URI, TaskState};
use super::oauth::AuthenticatedPrincipal;

pub const MCP_PROTOCOL_VERSION: &str = "2026-07-28";

#[derive(Clone)]
pub struct McpAdapter {
    engine: A2aEngine,
}

impl McpAdapter {
    pub fn new(engine: A2aEngine) -> Self {
        Self { engine }
    }

    pub fn initialize(&self) -> Value {
        json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {
                "tools": {
                    "listChanged": false
                },
                "elicitation": {
                    "url": {}
                }
            },
            "serverInfo": {
                "name": "agent-openedu",
                "version": "0.1.0"
            },
            "instructions": "Thin Remote MCP adapter over the agent.openedu4u.com A2A v1.0 Blind Match Hub. All fee figures use 20,000 KRW/hr coarse no_inversion banding. Every tutor card and MatchReport discloses open_edu_affiliated with zero ranking boost. Human consent and verification happen out of band via URL-mode elicitation."
        })
    }

    pub fn list_tools(&self) -> Value {
        json!({
            "tools": [
                {
                    "name": "search_tutors",
                    "description": "Search anonymous banded PublicTutorCard records ranked by the published Open Edu neutral formula (zero boost for open_edu_affiliated).",
                    "annotations": {
                        "title": "Search Tutors",
                        "readOnlyHint": true,
                        "destructiveHint": false,
                        "idempotentHint": true,
                        "openWorldHint": false
                    },
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "goal_track": { "type": "string" },
                            "learner_archetype": { "type": "string" },
                            "age_band": { "type": "string" },
                            "modality": { "type": "string", "enum": ["online", "in_person", "hybrid"] },
                            "district_band": { "type": "string" },
                            "max_fee_band_won": { "type": "integer", "minimum": 0, "maximum": 1000000 },
                            "min_density": { "type": "string" },
                            "verified_only": { "type": "boolean" },
                            "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                            "cursor": { "type": "string" }
                        }
                    }
                },
                {
                    "name": "publish_tutor_card",
                    "description": "Publish or update the authenticated tutor's anonymous banded PublicTutorCard. Rejects exact floors, phones, emails, and Kakao IDs.",
                    "annotations": {
                        "title": "Publish Tutor Card",
                        "readOnlyHint": false,
                        "destructiveHint": false,
                        "idempotentHint": true,
                        "openWorldHint": false
                    },
                    "inputSchema": {
                        "type": "object",
                        "required": ["card"],
                        "properties": {
                            "card": { "type": "object" },
                            "card_mode": { "type": "string", "enum": ["hosted", "federated_a2a"] },
                            "agent_card_url": { "type": "string" },
                            "verification_badge": { "type": "string", "enum": ["self_declared", "verified"] }
                        }
                    }
                },
                {
                    "name": "open_match_room",
                    "description": "Open a sealed blind match room at a fixed VerificationLevel and return the one-time unstored room key and participant tokens.",
                    "annotations": {
                        "title": "Open Match Room",
                        "readOnlyHint": false,
                        "destructiveHint": false,
                        "idempotentHint": false,
                        "openWorldHint": false
                    },
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "tutor_id": { "type": "string", "format": "uuid" },
                            "verification_level": { "type": "string" },
                            "requires_payment": { "type": "boolean" }
                        }
                    }
                },
                {
                    "name": "submit_sealed_constraints",
                    "description": "Encrypt and submit private seeker or tutor constraints under the unstored room key. Evaluates banded MatchReport once both sides submit.",
                    "annotations": {
                        "title": "Submit Sealed Constraints",
                        "readOnlyHint": false,
                        "destructiveHint": false,
                        "idempotentHint": false,
                        "openWorldHint": false
                    },
                    "inputSchema": {
                        "type": "object",
                        "required": ["participant_token", "room_key", "constraints"],
                        "properties": {
                            "room_id": { "type": "string", "format": "uuid" },
                            "task_id": { "type": "string", "format": "uuid" },
                            "participant_token": { "type": "string" },
                            "room_key": { "type": "string" },
                            "verification_level": { "type": "string" },
                            "constraints": { "type": "object" }
                        }
                    }
                },
                {
                    "name": "get_match_report",
                    "description": "Read the banded MatchReport, proposal history, and caller's own PrivateAdvice for an owned match room.",
                    "annotations": {
                        "title": "Get Match Report",
                        "readOnlyHint": true,
                        "destructiveHint": false,
                        "idempotentHint": true,
                        "openWorldHint": false
                    },
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "room_id": { "type": "string", "format": "uuid" },
                            "task_id": { "type": "string", "format": "uuid" },
                            "participant_token": { "type": "string" }
                        }
                    }
                },
                {
                    "name": "propose_trial_slot",
                    "description": "Submit one structured trial-slot proposal inside a negotiating match room (strictly capped at 5 rounds).",
                    "annotations": {
                        "title": "Propose Trial Slot",
                        "readOnlyHint": false,
                        "destructiveHint": false,
                        "idempotentHint": false,
                        "openWorldHint": false
                    },
                    "inputSchema": {
                        "type": "object",
                        "required": ["participant_token", "slot_index", "duration_minutes", "modality", "fee_band"],
                        "properties": {
                            "room_id": { "type": "string", "format": "uuid" },
                            "task_id": { "type": "string", "format": "uuid" },
                            "participant_token": { "type": "string" },
                            "slot_index": { "type": "integer", "minimum": 0, "maximum": 167 },
                            "duration_minutes": { "type": "integer", "minimum": 15, "maximum": 180 },
                            "modality": { "type": "string", "enum": ["online", "in_person", "hybrid"] },
                            "fee_band": {
                                "type": "object",
                                "required": ["min_won", "max_won"],
                                "properties": {
                                    "min_won": { "type": "integer" },
                                    "max_won": { "type": "integer" }
                                }
                            }
                        }
                    }
                },
                {
                    "name": "respond_proposal",
                    "description": "Accept, counter, or decline the latest trial-slot proposal in a match room.",
                    "annotations": {
                        "title": "Respond Proposal",
                        "readOnlyHint": false,
                        "destructiveHint": false,
                        "idempotentHint": false,
                        "openWorldHint": false
                    },
                    "inputSchema": {
                        "type": "object",
                        "required": ["participant_token", "action"],
                        "properties": {
                            "room_id": { "type": "string", "format": "uuid" },
                            "task_id": { "type": "string", "format": "uuid" },
                            "participant_token": { "type": "string" },
                            "action": { "type": "string", "enum": ["accept", "counter", "decline"] },
                            "terms": { "type": "object" },
                            "room_key": { "type": "string" }
                        }
                    }
                },
                {
                    "name": "request_human_consent",
                    "description": "Request the out-of-band human consent and verification handoff URL (URL-mode elicitation). Agents cannot approve consent.",
                    "annotations": {
                        "title": "Request Human Consent",
                        "readOnlyHint": true,
                        "destructiveHint": false,
                        "idempotentHint": true,
                        "openWorldHint": false
                    },
                    "inputSchema": {
                        "type": "object",
                        "required": ["participant_token"],
                        "properties": {
                            "room_id": { "type": "string", "format": "uuid" },
                            "task_id": { "type": "string", "format": "uuid" },
                            "participant_token": { "type": "string" },
                            "room_key": { "type": "string" }
                        }
                    }
                }
            ]
        })
    }

    pub async fn call_tool(
        &self,
        principal: &AuthenticatedPrincipal,
        name: &str,
        arguments: Value,
    ) -> Result<Value, AgentError> {
        let supported = [
            "search_tutors",
            "publish_tutor_card",
            "open_match_room",
            "submit_sealed_constraints",
            "get_match_report",
            "propose_trial_slot",
            "respond_proposal",
            "request_human_consent",
        ];
        if !supported.contains(&name) {
            return Err(AgentError::MethodNotFound(format!(
                "unknown MCP tool: {name}"
            )));
        }

        let extensions = vec![BLIND_MATCH_EXTENSION_URI.to_owned()];
        let exec = self
            .engine
            .execute_skill(principal, name, arguments, &extensions)
            .await?;

        let mut structured = exec.structured_result;
        let elicitation = if exec.task.status.state == TaskState::AuthRequired {
            let url = exec
                .handoff_url
                .clone()
                .or_else(|| exec.task.status.handoff_url.clone())
                .unwrap_or_default();
            Some(json!({
                "mode": "url",
                "elicitationId": exec.task.id,
                "url": url,
                "message": "Human verification and consent are required out of band. Open this URL in the human's browser to review the banded MatchReport and decide."
            }))
        } else {
            None
        };

        if let Some(ref elicit) = elicitation
            && let Some(obj) = structured.as_object_mut()
        {
            obj.insert("elicitation".to_owned(), elicit.clone());
        }

        let summary_text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".to_owned());
        let mut response = json!({
            "content": [
                {
                    "type": "text",
                    "text": summary_text
                }
            ],
            "structuredContent": structured,
            "isError": false,
            "_meta": {
                "a2aTaskId": exec.task.id,
                "a2aTaskState": exec.task.status.state,
                "a2aExtension": BLIND_MATCH_EXTENSION_URI
            }
        });

        if let Some(elicit) = elicitation
            && let Some(obj) = response.as_object_mut()
        {
            obj.insert("elicitation".to_owned(), elicit);
        }

        Ok(response)
    }
}

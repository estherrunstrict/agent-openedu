use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::rooms::state::RoomStatus;

pub const BLIND_MATCH_EXTENSION_URI: &str = "https://agent.openedu4u.com/ext/blind-match/v1";
pub const A2A_EXTENSIONS_HEADER: &str = "A2A-Extensions";
pub const A2A_PROTOCOL_VERSION: &str = "1.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskState {
    Submitted,
    Working,
    InputRequired,
    AuthRequired,
    Completed,
    Failed,
    Canceled,
    Rejected,
}

impl TaskState {
    pub const fn from_room_status(status: RoomStatus) -> Self {
        match status {
            RoomStatus::Created => Self::Submitted,
            RoomStatus::WaitingForCounterparty => Self::Working,
            RoomStatus::Negotiating => Self::InputRequired,
            RoomStatus::AwaitingHumanConsent | RoomStatus::PendingPayment | RoomStatus::Held => {
                Self::AuthRequired
            }
            RoomStatus::Connected => Self::Completed,
            RoomStatus::Declined => Self::Rejected,
            RoomStatus::Expired => Self::Canceled,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Submitted => "SUBMITTED",
            Self::Working => "WORKING",
            Self::InputRequired => "INPUT_REQUIRED",
            Self::AuthRequired => "AUTH_REQUIRED",
            Self::Completed => "COMPLETED",
            Self::Failed => "FAILED",
            Self::Canceled => "CANCELED",
            Self::Rejected => "REJECTED",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "SUBMITTED" => Some(Self::Submitted),
            "WORKING" => Some(Self::Working),
            "INPUT_REQUIRED" => Some(Self::InputRequired),
            "AUTH_REQUIRED" => Some(Self::AuthRequired),
            "COMPLETED" => Some(Self::Completed),
            "FAILED" => Some(Self::Failed),
            "CANCELED" => Some(Self::Canceled),
            "REJECTED" => Some(Self::Rejected),
            _ => None,
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Canceled | Self::Rejected
        )
    }
}

impl fmt::Display for TaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub fn format_timestamp(ts: OffsetDateTime) -> String {
    ts.format(&Rfc3339).unwrap_or_else(|_| ts.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCard {
    pub protocol_version: String,
    pub name: String,
    pub description: String,
    pub url: String,
    pub version: String,
    pub supported_interfaces: Vec<AgentInterface>,
    pub capabilities: AgentCapabilities,
    pub security_schemes: BTreeMap<String, Value>,
    pub security: Vec<BTreeMap<String, Vec<String>>>,
    pub default_input_modes: Vec<String>,
    pub default_output_modes: Vec<String>,
    pub skills: Vec<AgentSkill>,
    pub provider: AgentProvider,
    pub neutrality_disclosure: NeutralityDisclosure,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInterface {
    pub url: String,
    pub protocol_binding: String,
    pub protocol_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    pub streaming: bool,
    pub push_notifications: bool,
    pub state_transition_history: bool,
    pub extensions: Vec<AgentExtension>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentExtension {
    pub uri: String,
    pub description: String,
    pub required: bool,
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub input_modes: Vec<String>,
    pub output_modes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProvider {
    pub organization: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeutralityDisclosure {
    pub open_edu_affiliated_disclosed: bool,
    pub open_edu_ranking_boost: i32,
    pub formula_url: String,
    pub statement: String,
}

pub fn build_agent_card(public_origin: &str) -> AgentCard {
    let origin = public_origin.trim_end_matches('/');
    let a2a_url = format!("{origin}/a2a");
    let oauth_auth = format!("{origin}/oauth/authorize");
    let oauth_token = format!("{origin}/oauth/token");

    let mut security_schemes = BTreeMap::new();
    security_schemes.insert(
        "oauth2".to_owned(),
        json!({
            "type": "oauth2",
            "description": "OAuth 2.1 Authorization Code with PKCE S256",
            "flows": {
                "authorizationCode": {
                    "authorizationUrl": oauth_auth,
                    "tokenUrl": oauth_token,
                    "pkceRequired": true,
                    "scopes": {
                        "a2a": "Execute A2A blind-match tasks",
                        "mcp": "Invoke thin Remote MCP tools"
                    }
                }
            }
        }),
    );
    security_schemes.insert(
        "bearerAuth".to_owned(),
        json!({
            "type": "http",
            "scheme": "bearer",
            "bearerFormat": "opaque"
        }),
    );

    let mut oauth_req = BTreeMap::new();
    oauth_req.insert("oauth2".to_owned(), vec!["a2a".to_owned()]);
    let mut bearer_req = BTreeMap::new();
    bearer_req.insert("bearerAuth".to_owned(), vec![]);

    AgentCard {
        protocol_version: A2A_PROTOCOL_VERSION.to_owned(),
        name: "Open Edu Blind Match Hub".to_owned(),
        description: "A2A v1.0 blind-matching and verified handoff service connecting a learner's private AI agent with an English tutor's private AI agent without leaking private budgets, rate floors, or contact details prior to mutual human consent.".to_owned(),
        url: a2a_url.clone(),
        version: "0.1.0".to_owned(),
        supported_interfaces: vec![AgentInterface {
            url: a2a_url,
            protocol_binding: "JSONRPC".to_owned(),
            protocol_version: A2A_PROTOCOL_VERSION.to_owned(),
        }],
        capabilities: AgentCapabilities {
            streaming: true,
            push_notifications: true,
            state_transition_history: true,
            extensions: vec![AgentExtension {
                uri: BLIND_MATCH_EXTENSION_URI.to_owned(),
                description: "Blind-match protocol enforcing 20,000 KRW/hr coarse no_inversion banding, AES-256-GCM sealed constraints under an unstored room key, a 5-round proposal cap, and out-of-band human-only auth and consent.".to_owned(),
                required: false,
                params: json!({
                    "feeBandWidthWon": engine::NARROWEST_FEE_BAND,
                    "maxProposalRounds": crate::rooms::state::MAX_PROPOSAL_ROUNDS,
                    "roomTtlDays": 7,
                    "noInversionBanding": true,
                    "humanOnlyAuth": true,
                    "openEduAffiliatedDisclosed": true,
                    "openEduRankingBoost": 0
                }),
            }],
        },
        security_schemes,
        security: vec![oauth_req, bearer_req],
        default_input_modes: vec!["application/json".to_owned()],
        default_output_modes: vec!["application/json".to_owned()],
        skills: vec![
            AgentSkill {
                id: "discover_tutors".to_owned(),
                name: "Discover Tutors".to_owned(),
                description: "Search anonymous banded PublicTutorCard records ranked by deterministic formula with zero boost for open_edu_affiliated.".to_owned(),
                tags: vec!["discovery".to_owned(), "directory".to_owned(), "read-only".to_owned()],
                input_modes: vec!["application/json".to_owned()],
                output_modes: vec!["application/json".to_owned()],
            },
            AgentSkill {
                id: "register_tutor_agent".to_owned(),
                name: "Register Tutor Agent".to_owned(),
                description: "Publish or update an anonymous banded PublicTutorCard (rejecting any phone, email, kakao_id, or exact min_floor_won).".to_owned(),
                tags: vec!["tutor".to_owned(), "directory".to_owned()],
                input_modes: vec!["application/json".to_owned()],
                output_modes: vec!["application/json".to_owned()],
            },
            AgentSkill {
                id: "negotiate_match_room".to_owned(),
                name: "Negotiate Match Room".to_owned(),
                description: "Open a blind match room, submit AES-256-GCM sealed constraints, read banded MatchReport artifacts, and exchange up to 5 structured trial-slot proposal rounds.".to_owned(),
                tags: vec!["blind-match".to_owned(), "negotiation".to_owned(), "sealed".to_owned()],
                input_modes: vec!["application/json".to_owned()],
                output_modes: vec!["application/json".to_owned()],
            },
            AgentSkill {
                id: "verify_and_handoff".to_owned(),
                name: "Verify and Handoff".to_owned(),
                description: "Pause in AUTH_REQUIRED and emit an out-of-band human verification and consent handoff URL. Agents never submit human identity credentials or unilateral consent.".to_owned(),
                tags: vec!["handoff".to_owned(), "auth-required".to_owned(), "human-in-the-loop".to_owned()],
                input_modes: vec!["application/json".to_owned()],
                output_modes: vec!["application/json".to_owned()],
            },
        ],
        provider: AgentProvider {
            organization: "Open Edu".to_owned(),
            url: "https://openedu4u.com".to_owned(),
        },
        neutrality_disclosure: NeutralityDisclosure {
            open_edu_affiliated_disclosed: true,
            open_edu_ranking_boost: 0,
            formula_url: format!("{origin}/method"),
            statement: "Every tutor card and MatchReport discloses open_edu_affiliated explicitly. The deterministic ranking formula applies zero boost to Open Edu affiliated tutors.".to_owned(),
        },
    }
}

pub fn build_llms_txt(public_origin: &str) -> String {
    let origin = public_origin.trim_end_matches('/');
    format!(
        "# agent.openedu4u.com\n\
         \n\
         > A2A v1.0 blind-matching and verified handoff service connecting a learner's private AI agent with an English tutor's private AI agent.\n\
         \n\
         ## Protocol Endpoints\n\
         - A2A Agent Card: {origin}/.well-known/agent-card.json\n\
         - A2A JSON-RPC & SSE: {origin}/a2a\n\
         - A2A Extension: {BLIND_MATCH_EXTENSION_URI}\n\
         - Remote MCP (2026-07-28 Streamable HTTP): {origin}/mcp\n\
         - OAuth 2.1 Authorization Server Metadata: {origin}/.well-known/oauth-authorization-server\n\
         - OAuth 2.1 Protected Resource Metadata: {origin}/.well-known/oauth-protected-resource\n\
         \n\
         ## Blind-Match Invariants\n\
         - Coarse fee banding: 20,000 KRW/hr grid with no_inversion guarantees.\n\
         - Sealed constraints: AES-256-GCM under an unstored 32-byte room key, deleted on terminal transition.\n\
         - Bounded negotiation: maximum 5 structured proposal rounds and 7-day room TTL.\n\
         - Human-only auth and consent: tasks pause in AUTH_REQUIRED (or MCP URL-mode elicitation); AI agents never submit identity credentials, card data, or unilateral consent.\n\
         - Open Edu neutrality disclosure: open_edu_affiliated is disclosed on every card and MatchReport with zero ranking boost.\n"
    )
}

pub fn negotiate_extensions(header_value: Option<&str>) -> Vec<String> {
    let Some(raw) = header_value else {
        return Vec::new();
    };
    let mut active = Vec::new();
    for part in raw.split(',') {
        let uri = part.trim();
        if uri == BLIND_MATCH_EXTENSION_URI && !active.iter().any(|x| x == uri) {
            active.push(uri.to_owned());
        }
    }
    active
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatus {
    pub state: TaskState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<Message>,
    pub timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub role: String,
    pub parts: Vec<Part>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Part {
    Text { text: String },
    Data { data: Value },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub artifact_id: String,
    pub name: String,
    pub parts: Vec<Part>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

impl Artifact {
    pub fn json_data(name: impl Into<String>, data: Value, metadata: Option<Value>) -> Self {
        Self {
            artifact_id: Uuid::new_v4().to_string(),
            name: name.into(),
            parts: vec![Part::Data { data }],
            metadata,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: Uuid,
    pub context_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_id: Option<Uuid>,
    pub side: String,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<Artifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatusUpdateEvent {
    pub kind: String,
    pub task_id: Uuid,
    pub context_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_id: Option<Uuid>,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<Artifact>,
    #[serde(rename = "final")]
    pub is_final: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i32, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_room_status_to_a2a_task_state() {
        assert_eq!(
            TaskState::from_room_status(RoomStatus::Created),
            TaskState::Submitted
        );
        assert_eq!(
            TaskState::from_room_status(RoomStatus::WaitingForCounterparty),
            TaskState::Working
        );
        assert_eq!(
            TaskState::from_room_status(RoomStatus::Negotiating),
            TaskState::InputRequired
        );
        assert_eq!(
            TaskState::from_room_status(RoomStatus::AwaitingHumanConsent),
            TaskState::AuthRequired
        );
        assert_eq!(
            TaskState::from_room_status(RoomStatus::PendingPayment),
            TaskState::AuthRequired
        );
        assert_eq!(
            TaskState::from_room_status(RoomStatus::Held),
            TaskState::AuthRequired
        );
        assert_eq!(
            TaskState::from_room_status(RoomStatus::Connected),
            TaskState::Completed
        );
        assert_eq!(
            TaskState::from_room_status(RoomStatus::Declined),
            TaskState::Rejected
        );
        assert_eq!(
            TaskState::from_room_status(RoomStatus::Expired),
            TaskState::Canceled
        );
    }

    #[test]
    fn agent_card_declares_capabilities_extension_and_neutrality() {
        let card = build_agent_card("https://agent.openedu4u.com/");
        assert_eq!(card.url, "https://agent.openedu4u.com/a2a");
        assert!(card.capabilities.streaming);
        assert!(card.capabilities.push_notifications);
        assert!(card.capabilities.state_transition_history);
        assert_eq!(
            card.capabilities.extensions[0].uri,
            BLIND_MATCH_EXTENSION_URI
        );
        assert!(card.neutrality_disclosure.open_edu_affiliated_disclosed);
        assert_eq!(card.neutrality_disclosure.open_edu_ranking_boost, 0);
    }

    #[test]
    fn negotiates_known_blind_match_extension_only() {
        let negotiated = negotiate_extensions(Some(
            "https://example.com/unknown, https://agent.openedu4u.com/ext/blind-match/v1",
        ));
        assert_eq!(negotiated, vec![BLIND_MATCH_EXTENSION_URI.to_owned()]);
    }
}

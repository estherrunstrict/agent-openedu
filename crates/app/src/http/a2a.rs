//! A2A v1.0 discovery and JSON-RPC 2.0 endpoint.
//!
//! Adapted from Verify.co's `crates/app/src/http/a2a.rs`: forbids raw private fields at the
//! agent wire boundary so exact ceilings, floors, and PII never enter A2A payloads.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use engine::{SearchQuery, VerificationLevel};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::http::AppState;

const FORBIDDEN_AGENT_KEYS: &[&str] = &[
    "identity",
    "rrn",
    "phone",
    "phone_no",
    "email",
    "kakao_id",
    "address",
    "max_budget_won",
    "min_floor_won",
    "consent_signature",
];

fn contains_forbidden_key(v: &Value) -> Option<&'static str> {
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                if let Some(hit) = FORBIDDEN_AGENT_KEYS.iter().find(|&&f| f == k.as_str()) {
                    return Some(hit);
                }
                if let Some(hit) = contains_forbidden_key(child) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(contains_forbidden_key),
        _ => None,
    }
}

pub async fn agent_card(State(state): State<AppState>) -> impl IntoResponse {
    Json(json!({
        "name": "agent.openedu4u.com",
        "description": "Blind-matching and verified handoff hub for P2P English tutors and students.",
        "protocolVersion": "1.0",
        "url": format!("{}/a2a", state.config.public_origin),
        "extensions": ["https://agent.openedu4u.com/ext/blind-match/v1"],
        "skills": [
            { "id": "search_tutors", "name": "Search banded tutor cards" },
            { "id": "open_match_room", "name": "Open blind match room" },
            { "id": "get_room_status", "name": "Check room & A2A task status" }
        ]
    }))
}

#[derive(Deserialize)]
pub struct JsonRpcReq {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

pub async fn a2a_rpc(
    State(state): State<AppState>,
    Json(req): Json<JsonRpcReq>,
) -> impl IntoResponse {
    if req.jsonrpc != "2.0" {
        return (
            StatusCode::BAD_REQUEST,
            Json(
                json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32600, "message": "invalid jsonrpc version" } }),
            ),
        );
    }

    if let Some(forbidden) = contains_forbidden_key(&req.params) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "error": { "code": -32602, "message": format!("forbidden private key in A2A payload: {forbidden}") }
            })),
        );
    }

    match req.method.as_str() {
        "search_tutors" => {
            let query: SearchQuery = serde_json::from_value(req.params).unwrap_or_default();
            match state.directory.search_tutors(&query).await {
                Ok(candidates) => (
                    StatusCode::OK,
                    Json(
                        json!({ "jsonrpc": "2.0", "id": req.id, "result": { "candidates": candidates } }),
                    ),
                ),
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(
                        json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32000, "message": e } }),
                    ),
                ),
            }
        }
        "open_match_room" => {
            let tutor_id = req
                .params
                .get("tutor_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok());
            match state
                .rooms
                .create_room(tutor_id, VerificationLevel::SelfDeclared)
                .await
            {
                Ok(created) => (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": req.id,
                        "result": {
                            "room_id": created.room_id,
                            "task_state": "submitted",
                            "handoff_url": format!("{}/r/{}", state.config.public_origin, created.room_id),
                            "seeker_token": created.seeker_token,
                            "tutor_token": created.tutor_token,
                            "room_key_hex": created.room_key_hex
                        }
                    })),
                ),
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(
                        json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32000, "message": e } }),
                    ),
                ),
            }
        }
        "get_room_status" => {
            let Some(room_id) = req
                .params
                .get("room_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(
                        json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32602, "message": "valid room_id required" } }),
                    ),
                );
            };
            match state.rooms.get_room(room_id).await {
                Ok(Some(view)) => (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": req.id,
                        "result": {
                            "room": view,
                            "task_state": view.status.a2a_task_state()
                        }
                    })),
                ),
                Ok(None) => (
                    StatusCode::NOT_FOUND,
                    Json(
                        json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32004, "message": "room not found" } }),
                    ),
                ),
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(
                        json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32000, "message": e } }),
                    ),
                ),
            }
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(
                json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32601, "message": "method not found" } }),
            ),
        ),
    }
}

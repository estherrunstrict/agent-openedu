//! Thin Remote MCP adapter delegating to the same directory and room engine as A2A.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use engine::SearchQuery;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::AppState;

#[derive(Deserialize)]
pub struct McpCall {
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
}

pub async fn mcp_handler(
    State(state): State<AppState>,
    Json(call): Json<McpCall>,
) -> impl IntoResponse {
    match call.tool.as_str() {
        "search_tutors" => {
            let query: SearchQuery = serde_json::from_value(call.arguments).unwrap_or_default();
            match state.directory.search_tutors(&query).await {
                Ok(candidates) => (StatusCode::OK, Json(json!({ "candidates": candidates }))),
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": e })),
                ),
            }
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "unknown MCP tool" })),
        ),
    }
}

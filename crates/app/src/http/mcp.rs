use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::agent::AgentState;
use crate::agent::a2a_handlers::AgentError;
use crate::agent::a2a_schema::{JsonRpcRequest, JsonRpcResponse};
use crate::agent::mcp_adapter::MCP_PROTOCOL_VERSION;

use super::oauth::authenticate_bearer;

pub async fn mcp_handler(
    State(state): State<AgentState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let principal = match authenticate_bearer(&state, &headers).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    let req: JsonRpcRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(err) => {
            return with_mcp_headers(
                (
                    StatusCode::BAD_REQUEST,
                    Json(JsonRpcResponse::err(
                        Value::Null,
                        -32700,
                        format!("invalid MCP JSON-RPC payload: {err}"),
                        None,
                    )),
                )
                    .into_response(),
            );
        }
    };

    if req.jsonrpc != "2.0" {
        return with_mcp_headers(
            (
                StatusCode::BAD_REQUEST,
                Json(JsonRpcResponse::err(
                    req.id,
                    -32600,
                    "jsonrpc must be '2.0'",
                    None,
                )),
            )
                .into_response(),
        );
    }

    let id = req.id.clone();
    let resp = match req.method.as_str() {
        "initialize" => (
            StatusCode::OK,
            Json(JsonRpcResponse::ok(id, state.mcp.initialize())),
        )
            .into_response(),
        "notifications/initialized" | "ping" => {
            (StatusCode::OK, Json(JsonRpcResponse::ok(id, json!({})))).into_response()
        }
        "tools/list" => (
            StatusCode::OK,
            Json(JsonRpcResponse::ok(id, state.mcp.list_tools())),
        )
            .into_response(),
        "tools/call" => {
            let Some(name) = req.params.get("name").and_then(Value::as_str) else {
                return with_mcp_headers(mcp_err(
                    id,
                    AgentError::BadRequest("tools/call requires params.name".to_owned()),
                ));
            };
            let arguments = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match state.mcp.call_tool(&principal, name, arguments).await {
                Ok(result) => {
                    (StatusCode::OK, Json(JsonRpcResponse::ok(id, result))).into_response()
                }
                Err(err) => mcp_err(id, err),
            }
        }
        other => mcp_err(id, AgentError::MethodNotFound(other.to_owned())),
    };

    with_mcp_headers(resp)
}

fn mcp_err(id: Value, err: AgentError) -> Response {
    let status = err.status_code();
    let body = JsonRpcResponse::err(id, err.rpc_code(), err.to_string(), err.rpc_data());
    (status, Json(body)).into_response()
}

fn with_mcp_headers(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        HeaderName::from_static("mcp-protocol-version"),
        HeaderValue::from_static(MCP_PROTOCOL_VERSION),
    );
    resp
}

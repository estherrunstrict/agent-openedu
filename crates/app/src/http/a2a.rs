use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hyper::body::{Body as HttpBody, Bytes, Frame};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::agent::AgentState;
use crate::agent::a2a_handlers::{AgentError, extract_skill_from_message_params};
use crate::agent::a2a_schema::{
    A2A_EXTENSIONS_HEADER, JsonRpcRequest, JsonRpcResponse, TaskStatus, TaskStatusUpdateEvent,
    build_agent_card, build_llms_txt, format_timestamp, negotiate_extensions,
};

use super::oauth::authenticate_bearer;

pub async fn agent_card(State(state): State<AgentState>) -> Response {
    let card = build_agent_card(&state.config.public_origin);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "public, max-age=300")],
        Json(card),
    )
        .into_response()
}

pub async fn llms_txt(State(state): State<AgentState>) -> Response {
    let body = build_llms_txt(&state.config.public_origin);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        body,
    )
        .into_response()
}

pub async fn rpc_handler(
    State(state): State<AgentState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let principal = match authenticate_bearer(&state, &headers).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    let negotiated = negotiate_extensions(
        headers
            .get(A2A_EXTENSIONS_HEADER)
            .and_then(|v| v.to_str().ok()),
    );

    let req: JsonRpcRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(err) => {
            return attach_extensions(
                (
                    StatusCode::BAD_REQUEST,
                    Json(JsonRpcResponse::err(
                        Value::Null,
                        -32700,
                        format!("invalid JSON-RPC payload: {err}"),
                        None,
                    )),
                )
                    .into_response(),
                &negotiated,
            );
        }
    };

    if req.jsonrpc != "2.0" {
        return attach_extensions(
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
            &negotiated,
        );
    }

    let id = req.id.clone();
    let resp = match req.method.as_str() {
        "message/send" => match extract_skill_from_message_params(&req.params) {
            Ok((skill, args)) => match state
                .a2a
                .execute_skill(&principal, &skill, args, &negotiated)
                .await
            {
                Ok(exec) => rpc_ok(id, json!(exec.task)),
                Err(err) => rpc_err(id, err),
            },
            Err(err) => rpc_err(id, err),
        },
        "message/stream" => match extract_skill_from_message_params(&req.params) {
            Ok((skill, args)) => match state
                .a2a
                .execute_skill(&principal, &skill, args, &negotiated)
                .await
            {
                Ok(exec) => {
                    let event = TaskStatusUpdateEvent {
                        kind: "status-update".to_owned(),
                        task_id: exec.task.id,
                        context_id: exec.task.context_id,
                        room_id: exec.task.room_id,
                        status: exec.task.status.clone(),
                        artifacts: exec.task.artifacts.clone(),
                        is_final: true,
                    };
                    let (tx, rx) = mpsc::channel(4);
                    let frame =
                        format_sse_event("task.status", &JsonRpcResponse::ok(id, json!(event)));
                    let _ = tx.try_send(frame);
                    drop(tx);
                    sse_response(rx)
                }
                Err(err) => rpc_err(id, err),
            },
            Err(err) => rpc_err(id, err),
        },
        "tasks/get" => match parse_task_id(&req.params) {
            Ok(task_id) => match state.a2a.get_task(&principal, task_id).await {
                Ok(task) => rpc_ok(id, json!(task)),
                Err(err) => rpc_err(id, err),
            },
            Err(err) => rpc_err(id, err),
        },
        "tasks/cancel" => match parse_task_id(&req.params) {
            Ok(task_id) => {
                let participant_token = req
                    .params
                    .get("participant_token")
                    .or_else(|| {
                        req.params
                            .get("metadata")
                            .and_then(|m| m.get("participant_token"))
                    })
                    .and_then(Value::as_str);
                match state
                    .a2a
                    .cancel_task(&principal, task_id, participant_token)
                    .await
                {
                    Ok(task) => rpc_ok(id, json!(task)),
                    Err(err) => rpc_err(id, err),
                }
            }
            Err(err) => rpc_err(id, err),
        },
        "tasks/resubscribe" => match parse_task_id(&req.params) {
            Ok(task_id) => {
                // Subscribe before reading DB state so no transition between snapshot and live events is lost.
                let mut bus_rx = state.events.subscribe();
                match state.a2a.get_task(&principal, task_id).await {
                    Ok(snapshot) => {
                        let (tx, rx) = mpsc::channel(32);
                        let is_terminal = snapshot.status.state.is_terminal();
                        let initial_event = TaskStatusUpdateEvent {
                            kind: "status-update".to_owned(),
                            task_id: snapshot.id,
                            context_id: snapshot.context_id,
                            room_id: snapshot.room_id,
                            status: snapshot.status.clone(),
                            artifacts: snapshot.artifacts.clone(),
                            is_final: is_terminal,
                        };
                        let initial_frame = format_sse_event(
                            "task.status",
                            &JsonRpcResponse::ok(id.clone(), json!(initial_event)),
                        );
                        let _ = tx.try_send(initial_frame);

                        if !is_terminal {
                            tokio::spawn(async move {
                                loop {
                                    match bus_rx.recv().await {
                                        Ok(ev) if ev.task_id == task_id => {
                                            let terminal = ev.state.is_terminal();
                                            let update = TaskStatusUpdateEvent {
                                                kind: "status-update".to_owned(),
                                                task_id: ev.task_id,
                                                context_id: ev.context_id,
                                                room_id: ev.room_id,
                                                status: TaskStatus {
                                                    state: ev.state,
                                                    message: None,
                                                    timestamp: format_timestamp(ev.timestamp),
                                                    handoff_url: ev.handoff_url,
                                                },
                                                artifacts: ev.artifacts,
                                                is_final: terminal,
                                            };
                                            let frame = format_sse_event(
                                                "task.status",
                                                &JsonRpcResponse::ok(id.clone(), json!(update)),
                                            );
                                            if tx.send(frame).await.is_err() || terminal {
                                                break;
                                            }
                                        }
                                        Ok(_) => {}
                                        Err(RecvError::Lagged(_)) => {}
                                        Err(RecvError::Closed) => break,
                                    }
                                }
                            });
                        }
                        sse_response(rx)
                    }
                    Err(err) => rpc_err(id, err),
                }
            }
            Err(err) => rpc_err(id, err),
        },
        "tasks/pushNotificationConfig/set" => match parse_push_set(&req.params) {
            Ok((task_id, config_id, url, token)) => match state
                .a2a
                .set_push_config(&principal, task_id, config_id, &url, token.as_deref())
                .await
            {
                Ok(cfg) => rpc_ok(id, json!(cfg)),
                Err(err) => rpc_err(id, err),
            },
            Err(err) => rpc_err(id, err),
        },
        "tasks/pushNotificationConfig/get" => match parse_push_lookup(&req.params) {
            Ok((task_id, config_id)) => match state
                .a2a
                .get_push_config(&principal, task_id, config_id)
                .await
            {
                Ok(configs) => rpc_ok(id, json!({ "configs": configs })),
                Err(err) => rpc_err(id, err),
            },
            Err(err) => rpc_err(id, err),
        },
        "tasks/pushNotificationConfig/delete" => match parse_push_lookup(&req.params) {
            Ok((task_id, config_id)) => match state
                .a2a
                .delete_push_config(&principal, task_id, config_id)
                .await
            {
                Ok(deleted) => rpc_ok(id, json!({ "deleted": deleted })),
                Err(err) => rpc_err(id, err),
            },
            Err(err) => rpc_err(id, err),
        },
        other => rpc_err(id, AgentError::MethodNotFound(other.to_owned())),
    };

    attach_extensions(resp, &negotiated)
}

fn rpc_ok(id: Value, result: Value) -> Response {
    (StatusCode::OK, Json(JsonRpcResponse::ok(id, result))).into_response()
}

fn rpc_err(id: Value, err: AgentError) -> Response {
    let status = err.status_code();
    let body = JsonRpcResponse::err(id, err.rpc_code(), err.to_string(), err.rpc_data());
    (status, Json(body)).into_response()
}

fn attach_extensions(mut resp: Response, negotiated: &[String]) -> Response {
    if !negotiated.is_empty()
        && let Ok(val) = HeaderValue::from_str(&negotiated.join(", "))
    {
        resp.headers_mut()
            .insert(HeaderName::from_static("a2a-extensions"), val);
    }
    resp
}

fn parse_task_id(params: &Value) -> Result<Uuid, AgentError> {
    let raw = params
        .get("id")
        .or_else(|| params.get("taskId"))
        .or_else(|| params.get("task_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| AgentError::BadRequest("missing task id".to_owned()))?;
    Uuid::parse_str(raw).map_err(|_| AgentError::BadRequest("invalid task id UUID".to_owned()))
}

fn parse_push_set(
    params: &Value,
) -> Result<(Uuid, Option<Uuid>, String, Option<String>), AgentError> {
    let task_id = parse_task_id(params)?;
    let cfg = params
        .get("pushNotificationConfig")
        .or_else(|| params.get("config"))
        .unwrap_or(params);

    let config_id = cfg
        .get("id")
        .or_else(|| cfg.get("configId"))
        .or_else(|| cfg.get("config_id"))
        .and_then(Value::as_str)
        .map(|s| {
            Uuid::parse_str(s)
                .map_err(|_| AgentError::BadRequest("invalid push config id UUID".to_owned()))
        })
        .transpose()?;

    let url = cfg
        .get("url")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| AgentError::BadRequest("missing pushNotificationConfig.url".to_owned()))?;

    let token = cfg.get("token").and_then(Value::as_str).map(str::to_owned);

    Ok((task_id, config_id, url, token))
}

fn parse_push_lookup(params: &Value) -> Result<(Uuid, Option<Uuid>), AgentError> {
    let task_id = parse_task_id(params)?;
    let config_id = params
        .get("pushNotificationConfigId")
        .or_else(|| params.get("configId"))
        .or_else(|| params.get("config_id"))
        .and_then(Value::as_str)
        .map(|s| {
            Uuid::parse_str(s)
                .map_err(|_| AgentError::BadRequest("invalid push config id UUID".to_owned()))
        })
        .transpose()?;
    Ok((task_id, config_id))
}

fn format_sse_event(event_name: &str, payload: &JsonRpcResponse) -> Bytes {
    let data = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
    Bytes::from(format!("event: {event_name}\ndata: {data}\n\n"))
}

struct SseStreamBody {
    rx: mpsc::Receiver<Bytes>,
}

impl HttpBody for SseStreamBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

fn sse_response(rx: mpsc::Receiver<Bytes>) -> Response {
    let mut resp = Response::new(Body::new(SseStreamBody { rx }));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    resp
}

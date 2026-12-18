use enclave::{FakeProvider, Handle, SessionId};
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::{HeaderMap, Method, Response, StatusCode, header};

const DEV_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; \
    img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'self'; \
    frame-ancestors 'none'";

pub fn handle(
    provider: &FakeProvider,
    method: &Method,
    action: &str,
    handle_str: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: &[u8],
) -> Response<Full<Bytes>> {
    let Some(handle) = Handle::parse(handle_str) else {
        return json_error(StatusCode::NOT_FOUND, "not_found");
    };
    let wants_html = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/html"));

    match (method, action) {
        (&Method::GET, "approve") => {
            let session_hex = query
                .and_then(|q| query_param(q, "s"))
                .filter(|s| SessionId::parse_hex(s).is_some());
            let session_input = session_hex
                .map(|s| format!(r#"<input type="hidden" name="session" value="{s}">"#))
                .unwrap_or_default();
            let html = format!(
                r#"<!doctype html>
<html lang="ko">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="referrer" content="no-referrer">
<meta name="robots" content="noindex">
<title>테스트 간편인증 승인 · Open Edu</title>
</head>
<body data-page="dev-approve">
<main>
<h1>간편인증 테스트 승인</h1>
<form method="post" action="/dev/approve/{handle_str}">
<input type="hidden" name="decision" value="approve">
{session_input}
<button type="submit">승인</button>
</form>
<form method="post" action="/dev/cancel/{handle_str}">
<input type="hidden" name="decision" value="cancel">
{session_input}
<button type="submit">취소</button>
</form>
</main>
</body>
</html>"#
            );
            html_ok(html)
        }
        (&Method::POST, "approve") => {
            let form_text = std::str::from_utf8(body).unwrap_or("");
            let cancel = form_param(form_text, "decision") == Some("cancel");
            let session_hex =
                form_param(form_text, "session").filter(|s| SessionId::parse_hex(s).is_some());
            let ok = if cancel {
                provider.cancel(&handle)
            } else {
                provider.approve(&handle)
            };
            finish_dev_post(ok, cancel, session_hex, wants_html)
        }
        (&Method::POST, "cancel") => {
            let form_text = std::str::from_utf8(body).unwrap_or("");
            let session_hex =
                form_param(form_text, "session").filter(|s| SessionId::parse_hex(s).is_some());
            let ok = provider.cancel(&handle);
            finish_dev_post(ok, true, session_hex, wants_html)
        }
        _ => json_error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
    }
}

fn finish_dev_post(
    ok: bool,
    cancelled: bool,
    session_hex: Option<&str>,
    wants_html: bool,
) -> Response<Full<Bytes>> {
    if let Some(sid) = session_hex {
        return Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header(header::LOCATION, format!("/s/{sid}/approve"))
            .header(header::CACHE_CONTROL, "no-store")
            .body(Full::new(Bytes::new()))
            .expect("valid redirect");
    }
    if !ok {
        return json_error(StatusCode::CONFLICT, "already_answered");
    }
    if wants_html {
        let msg = if cancelled {
            "인증을 취소했어요."
        } else {
            "인증을 승인했어요."
        };
        return html_ok(format!(
            r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><title>테스트 승인 완료</title></head><body><main><h1>{msg}</h1></main></body></html>"#
        ));
    }
    json_ok(r#"{"ok":true}"#)
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then_some(v)
    })
}

fn form_param<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    body.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then_some(v)
    })
}

fn html_ok(html: String) -> Response<Full<Bytes>> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_SECURITY_POLICY, DEV_CSP)
        .body(Full::new(Bytes::from(html)))
        .expect("valid response")
}

fn json_ok(body: &'static str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from_static(body.as_bytes())))
        .expect("valid response")
}

fn json_error(status: StatusCode, code: &'static str) -> Response<Full<Bytes>> {
    let body = format!(r#"{{"error":"{code}"}}"#);
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(body)))
        .expect("valid response")
}

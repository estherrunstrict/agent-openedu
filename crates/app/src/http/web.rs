use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use uuid::Uuid;

use crate::http::AppState;

fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{title} — agent.openedu4u.com</title>
  <style>
    body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; margin: 0; color: #111; background: #fafafa; min-height: 100dvh; display: flex; flex-direction: column; }}
    main {{ max-width: 760px; width: 100%; margin: 0 auto; padding: 32px 20px; flex: 1; box-sizing: border-box; }}
    h1 {{ font-size: 1.75rem; margin-bottom: 0.5rem; }}
    p, li {{ line-height: 1.6; color: #333; }}
    .card {{ background: #fff; border: 1px solid #e5e7eb; border-radius: 12px; padding: 18px 20px; margin: 16px 0; }}
    footer {{ border-top: 1px solid #e5e7eb; padding: 18px 20px; font-size: 0.9rem; color: #555; text-align: center; }}
    footer a {{ color: #111; margin: 0 10px; text-decoration: none; }}
    code {{ background: #f3f4f6; padding: 2px 6px; border-radius: 4px; }}
  </style>
</head>
<body>
  <main>{body}</main>
  <footer>
    <a href="/">Home</a>
    <a href="/method">Method</a>
    <a href="/privacy">Privacy</a>
    <a href="/terms">Terms</a>
    <a href="/refund">Refund</a>
  </footer>
</body>
</html>"#
    ))
}

pub async fn home() -> impl IntoResponse {
    page(
        "P2P English Tutor Matching",
        r#"<h1>agent.openedu4u.com</h1>
        <p>Blind-matching and verified handoff for P2P English tutors and students.</p>
        <div class="card">
          <p><strong>Privacy by design:</strong> Exact budget ceilings and tutor rate floors are never shared or logged. Fees match on a coarse ₩20,000/hr band, and sealed inputs are deleted atomically when a room connects, declines, or expires.</p>
          <p><strong>Protocol endpoints:</strong> <code>/.well-known/agent-card.json</code>, <code>POST /a2a</code>, <code>POST /mcp</code>, <code>GET /api/health</code>.</p>
        </div>"#,
    )
}

pub async fn method() -> impl IntoResponse {
    page(
        "Matching Method",
        r#"<h1>Open Matching Method</h1>
        <div class="card">
          <p>Candidate ranking is deterministic and transparent:</p>
          <ul>
            <li>Goal track fit: 30 pts</li>
            <li>Preferred tutor archetype (Type A/B/C): 25 pts</li>
            <li>Coarse fee band fit (₩20,000/hr grid): up to 20 pts</li>
            <li>Slot density: up to 15 pts</li>
            <li>Verification badge: 10 pts</li>
          </ul>
          <p><strong>Neutrality guarantee:</strong> <code>open_edu_affiliated</code> is always displayed and gives <strong>0 bonus points</strong>.</p>
        </div>"#,
    )
}

pub async fn privacy(State(state): State<AppState>) -> impl IntoResponse {
    let days = state.config.result_retention_days;
    page(
        "Privacy Policy",
        &format!(
            r#"<h1>Privacy Policy (Draft — Pending Legal Review)</h1>
            <div class="card">
              <p>Active room constraints are encrypted with AES-256-GCM under an unstored room key and deleted atomically on room completion, decline, or 7-day expiry.</p>
              <p>Configured result retention window: <strong>{days} days</strong>.</p>
              <p>CODEF is not required for Phase 0 or standard Phase 1 verification.</p>
            </div>"#
        ),
    )
}

pub async fn terms() -> impl IntoResponse {
    page(
        "Terms of Service",
        r#"<h1>Terms of Service (Draft — Pending Legal Review)</h1>
        <div class="card">
          <p>Phase 0 pilot supports adult and corporate English matching on <code>SELF_DECLARED</code> rooms.</p>
          <p><strong>Three tutor verification tracks:</strong></p>
          <ul>
            <li><strong>Korean national:</strong> PASS/Kakao identity + free NTS business status check (plus 교육청 개인과외교습자 only where K-12 학원법 requires it).</li>
            <li><strong>Foreign resident in Korea:</strong> Passport/ARC identity + visa work-eligibility check (F-2/F-4/F-5/F-6 eligible; restricted E-2/tourist visas flagged privately).</li>
            <li><strong>Overseas online tutor:</strong> Global passport eKYC + RAM-only credential PDF check. Online-only; no Korean 사업자등록 or 개인과외교습자 required.</li>
          </ul>
          <p>K-12 tutoring opens after Gate G4 legal review (학원법, 아청법, 출입국관리법, 전자상거래법).</p>
        </div>"#,
    )
}

pub async fn refund(State(state): State<AppState>) -> impl IntoResponse {
    let deposit = state.config.trial_deposit_won;
    page(
        "Refund Policy",
        &format!(
            r#"<h1>Trial Deposit Refund Policy (Draft — Pending Legal Review)</h1>
            <div class="card">
              <p>Current configured trial deposit: <strong>₩{deposit}</strong>.</p>
              <p>Paid trial deposits refund automatically when a room expires after 7 days or is declined before mutual handoff.</p>
            </div>"#
        ),
    )
}

pub async fn room_page(
    State(state): State<AppState>,
    Path(room_id): Path<Uuid>,
) -> impl IntoResponse {
    match state.rooms.get_room(room_id).await {
        Ok(Some(view)) => (
            StatusCode::OK,
            page(
                "Match Room",
                &format!(
                    r#"<h1>Match Room</h1>
                    <div class="card">
                      <p>Room ID: <code>{}</code></p>
                      <p>Status: <strong>{}</strong></p>
                      <p>Proposal rounds used: <strong>{}/5</strong></p>
                      <p>Seeker consented: <strong>{}</strong> | Tutor consented: <strong>{}</strong></p>
                    </div>"#,
                    view.room_id,
                    view.status.as_str(),
                    view.proposal_round,
                    view.seeker_consented,
                    view.tutor_consented
                ),
            ),
        ),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            page("Not Found", "<h1>Room not found</h1>"),
        ),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            page("Error", "<h1>Could not load room</h1>"),
        ),
    }
}

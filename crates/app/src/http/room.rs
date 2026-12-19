use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use askama::Template;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use enclave::{
    Disclosures as EnclaveDisclosures, MatchPayload, MatchToken, MatchTokenOutcome, PartyToken,
    SessionSpec, Side as EnclaveSide, UnixSeconds, VerificationLevel as EnclaveVerificationLevel,
};
use engine::{CheckKind, CurriculumFitBand, FeeBand, FitTier, Modality, PrivateAdvice};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::agent::a2a_schema::TaskState;
use crate::agent::a2a_tasks::A2aTaskStore;
use crate::config::DEFAULT_ENCLAVE_DAILY_CAP;
use crate::enclave::{CombineInput, EnclaveClient};
use crate::http::funnel::ClientAddr;
use crate::http::limit::{RateLimiter, api_limit_response, page_limit_redirect};
use crate::http::pay::format_won;
use crate::rooms::repo::expire_room_in;
use crate::rooms::{
    EngineCompute, NONCE_BYTES, ParticipantToken, ProposalRecord, ROOM_TTL, RoomError, RoomId,
    RoomKey, RoomStatus, RoomStore, RoomView, Sealed, Side, SideHold, VerificationLevel,
    is_expirable, is_overdue,
};

const ACTION_BODY_LIMIT: usize = 32 * 1024;
const MAX_CONTACT_CHANNEL_LEN: usize = 128;
const CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_CACHE_ENTRIES: usize = 4_096;

pub const STRICT_WEB_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
    font-src 'self'; img-src 'self' data:; connect-src 'self'; base-uri 'none'; \
    form-action 'self'; frame-ancestors 'none'";

#[derive(Clone)]
pub struct RoomWebState {
    pub pool: PgPool,
    pub store: RoomStore,
    pub tasks: A2aTaskStore,
    pub enclave: Option<Arc<dyn EnclaveClient>>,
    pub public_origin: String,
    pub enclave_origin: String,
    pub verified_cache: Arc<VerifiedRoomCache>,
    pub rate_limiter: Arc<RateLimiter>,
}

impl RoomWebState {
    pub fn new(
        pool: PgPool,
        tasks: A2aTaskStore,
        enclave: Option<Arc<dyn EnclaveClient>>,
        public_origin: String,
        enclave_origin: String,
    ) -> Self {
        let store = RoomStore::new(pool.clone(), Arc::new(EngineCompute::new()));
        Self {
            pool,
            store,
            tasks,
            enclave,
            public_origin: public_origin.trim_end_matches('/').to_owned(),
            enclave_origin: enclave_origin.trim_end_matches('/').to_owned(),
            verified_cache: Arc::new(VerifiedRoomCache::default()),
            rate_limiter: Arc::new(RateLimiter::new(DEFAULT_ENCLAVE_DAILY_CAP)),
        }
    }

    pub fn with_rate_limiter(mut self, rate_limiter: Arc<RateLimiter>) -> Self {
        self.rate_limiter = rate_limiter;
        self
    }
}

struct VerifiedHold {
    flagged: BTreeSet<Side>,
    disclosed: BTreeSet<Side>,
    seeker_private: PrivateAdvice,
    tutor_private: PrivateAdvice,
}

struct VerifiedRoomEntry {
    seeker_party_token: Option<PartyToken>,
    tutor_party_token: Option<PartyToken>,
    seeker_participant_token: Option<ParticipantToken>,
    tutor_participant_token: Option<ParticipantToken>,
    self_declared_seeker_contact: Option<Zeroizing<String>>,
    self_declared_tutor_contact: Option<Zeroizing<String>>,
    hold: Option<VerifiedHold>,
    disclosures: EnclaveDisclosures,
    match_token: Option<MatchToken>,
    match_payload: Option<MatchPayload>,
    updated_at: Instant,
}

impl Default for VerifiedRoomEntry {
    fn default() -> Self {
        Self {
            seeker_party_token: None,
            tutor_party_token: None,
            seeker_participant_token: None,
            tutor_participant_token: None,
            self_declared_seeker_contact: None,
            self_declared_tutor_contact: None,
            hold: None,
            disclosures: EnclaveDisclosures::default(),
            match_token: None,
            match_payload: None,
            updated_at: Instant::now(),
        }
    }
}

struct PartyTokenSnapshot {
    party_token: PartyToken,
    participant_token: ParticipantToken,
    disclosed: bool,
}

#[derive(Default)]
pub struct VerifiedRoomCache {
    rooms: Mutex<HashMap<Uuid, VerifiedRoomEntry>>,
}

impl VerifiedRoomCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, VerifiedRoomEntry>> {
        self.rooms.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn entry_mut(
        map: &mut HashMap<Uuid, VerifiedRoomEntry>,
        room_id: Uuid,
    ) -> &mut VerifiedRoomEntry {
        let now = Instant::now();
        if map.len() >= MAX_CACHE_ENTRIES && !map.contains_key(&room_id) {
            map.retain(|_, entry| now.saturating_duration_since(entry.updated_at) < CACHE_TTL);
            if map.len() >= MAX_CACHE_ENTRIES
                && let Some(oldest_id) = map
                    .iter()
                    .min_by_key(|(_, entry)| entry.updated_at)
                    .map(|(id, _)| *id)
            {
                map.remove(&oldest_id);
            }
        }
        let entry = map.entry(room_id).or_default();
        entry.updated_at = now;
        entry
    }

    fn set_self_declared_contact(&self, room_id: Uuid, side: Side, contact: String) {
        let mut map = self.lock();
        let entry = Self::entry_mut(&mut map, room_id);
        let secret = Some(Zeroizing::new(contact));
        match side {
            Side::Seeker => entry.self_declared_seeker_contact = secret,
            Side::Tutor => entry.self_declared_tutor_contact = secret,
        }
    }

    fn get_self_declared_contacts(&self, room_id: Uuid) -> Option<(String, String)> {
        let map = self.lock();
        let entry = map.get(&room_id)?;
        let seeker = entry.self_declared_seeker_contact.as_ref()?;
        let tutor = entry.self_declared_tutor_contact.as_ref()?;
        Some((seeker.as_str().to_owned(), tutor.as_str().to_owned()))
    }

    fn get_self_declared_side_contact(&self, room_id: Uuid, side: Side) -> Option<String> {
        let map = self.lock();
        let entry = map.get(&room_id)?;
        match side {
            Side::Seeker => entry
                .self_declared_seeker_contact
                .as_ref()
                .map(|s| s.as_str().to_owned()),
            Side::Tutor => entry
                .self_declared_tutor_contact
                .as_ref()
                .map(|s| s.as_str().to_owned()),
        }
    }

    fn restore_party_token(
        &self,
        room_id: Uuid,
        side: Side,
        party_token: PartyToken,
        participant_token: ParticipantToken,
        disclosed: bool,
    ) {
        let mut map = self.lock();
        let entry = Self::entry_mut(&mut map, room_id);
        match side {
            Side::Seeker => {
                entry.seeker_party_token = Some(party_token);
                entry.seeker_participant_token = Some(participant_token);
                entry.disclosures.seeker = disclosed;
            }
            Side::Tutor => {
                entry.tutor_party_token = Some(party_token);
                entry.tutor_participant_token = Some(participant_token);
                entry.disclosures.tutor = disclosed;
            }
        }
    }

    fn snapshot_party_tokens(
        &self,
        room_id: Uuid,
    ) -> (Option<PartyTokenSnapshot>, Option<PartyTokenSnapshot>) {
        let map = self.lock();
        let Some(entry) = map.get(&room_id) else {
            return (None, None);
        };
        let seeker = match (&entry.seeker_party_token, &entry.seeker_participant_token) {
            (Some(pt), Some(tok)) => Some(PartyTokenSnapshot {
                party_token: pt.clone(),
                participant_token: tok.clone(),
                disclosed: entry.disclosures.seeker,
            }),
            _ => None,
        };
        let tutor = match (&entry.tutor_party_token, &entry.tutor_participant_token) {
            (Some(pt), Some(tok)) => Some(PartyTokenSnapshot {
                party_token: pt.clone(),
                participant_token: tok.clone(),
                disclosed: entry.disclosures.tutor,
            }),
            _ => None,
        };
        (seeker, tutor)
    }

    fn record_party_token(
        &self,
        room_id: Uuid,
        side: Side,
        party_token: PartyToken,
        participant_token: ParticipantToken,
    ) -> Option<(PartyToken, PartyToken, EnclaveDisclosures)> {
        let mut map = self.lock();
        let entry = Self::entry_mut(&mut map, room_id);
        match side {
            Side::Seeker => {
                entry.seeker_party_token = Some(party_token);
                entry.seeker_participant_token = Some(participant_token);
                entry.disclosures.seeker = false;
            }
            Side::Tutor => {
                entry.tutor_party_token = Some(party_token);
                entry.tutor_participant_token = Some(participant_token);
                entry.disclosures.tutor = false;
            }
        }
        match (&entry.seeker_party_token, &entry.tutor_party_token) {
            (Some(a), Some(b)) => Some((a.clone(), b.clone(), entry.disclosures)),
            _ => None,
        }
    }

    fn has_party_token(&self, room_id: Uuid, side: Side) -> bool {
        let map = self.lock();
        map.get(&room_id).is_some_and(|entry| match side {
            Side::Seeker => entry.seeker_party_token.is_some(),
            Side::Tutor => entry.tutor_party_token.is_some(),
        })
    }

    fn set_hold(&self, room_id: Uuid, hold: VerifiedHold) {
        let mut map = self.lock();
        let entry = Self::entry_mut(&mut map, room_id);
        entry.hold = Some(hold);
    }

    fn hold_snapshot(&self, room_id: Uuid, side: Side) -> Option<(bool, Vec<CheckKind>)> {
        let map = self.lock();
        let entry = map.get(&room_id)?;
        let hold = entry.hold.as_ref()?;
        let is_flagged = hold.flagged.contains(&side) && !hold.disclosed.contains(&side);
        let failed_checks = if is_flagged {
            match side {
                Side::Seeker => hold.seeker_private.failed_checks.clone(),
                Side::Tutor => hold.tutor_private.failed_checks.clone(),
            }
        } else {
            Vec::new()
        };
        Some((is_flagged, failed_checks))
    }

    fn is_held(&self, room_id: Uuid) -> bool {
        self.lock()
            .get(&room_id)
            .is_some_and(|entry| entry.hold.is_some())
    }

    fn prepare_disclose(
        &self,
        room_id: Uuid,
        side: Side,
    ) -> Option<(PartyToken, PartyToken, EnclaveDisclosures)> {
        let mut map = self.lock();
        let entry = map.get_mut(&room_id)?;
        let hold = entry.hold.as_ref()?;
        if !hold.flagged.contains(&side) {
            return None;
        }
        let mut disclosures = entry.disclosures;
        match side {
            Side::Seeker => disclosures.seeker = true,
            Side::Tutor => disclosures.tutor = true,
        }
        let a = entry.seeker_party_token.clone()?;
        let b = entry.tutor_party_token.clone()?;
        Some((a, b, disclosures))
    }

    fn commit_disclosures(&self, room_id: Uuid, disclosures: EnclaveDisclosures) {
        if let Some(entry) = self.lock().get_mut(&room_id) {
            entry.disclosures = disclosures;
        }
    }

    fn take_participant_tokens(
        &self,
        room_id: Uuid,
    ) -> (Option<ParticipantToken>, Option<ParticipantToken>) {
        let mut map = self.lock();
        let Some(entry) = map.get_mut(&room_id) else {
            return (None, None);
        };
        (
            entry.seeker_participant_token.take(),
            entry.tutor_participant_token.take(),
        )
    }

    fn store_connected_match(
        &self,
        room_id: Uuid,
        match_token: MatchToken,
        match_payload: MatchPayload,
    ) {
        let mut map = self.lock();
        let entry = Self::entry_mut(&mut map, room_id);
        entry.seeker_party_token = None;
        entry.tutor_party_token = None;
        entry.seeker_participant_token = None;
        entry.tutor_participant_token = None;
        entry.hold = None;
        entry.match_token = Some(match_token);
        entry.match_payload = Some(match_payload);
    }

    fn get_match_token(&self, room_id: Uuid) -> Option<(MatchToken, MatchPayload)> {
        let map = self.lock();
        let entry = map.get(&room_id)?;
        Some((entry.match_token.clone()?, entry.match_payload.clone()?))
    }

    fn update_match_token(&self, room_id: Uuid, token: MatchToken, payload: MatchPayload) {
        let mut map = self.lock();
        let entry = Self::entry_mut(&mut map, room_id);
        entry.match_token = Some(token);
        entry.match_payload = Some(payload);
    }

    fn clear_room(&self, room_id: Uuid) {
        self.lock().remove(&room_id);
    }
}

pub fn routes(state: RoomWebState) -> Router {
    Router::new()
        .route("/static/room.css", get(room_css))
        .route("/static/room.js", get(room_js))
        .route("/r/{token}", get(room_entry))
        .route(
            "/r/{token}/consent",
            get(consent_page)
                .post(consent_submit)
                .layer(DefaultBodyLimit::max(ACTION_BODY_LIMIT)),
        )
        .route(
            "/r/{token}/decline",
            post(decline_submit).layer(DefaultBodyLimit::max(ACTION_BODY_LIMIT)),
        )
        .route("/r/{token}/return", get(return_page))
        .route(
            "/r/{token}/verified-submit",
            post(verified_submit).layer(DefaultBodyLimit::max(ACTION_BODY_LIMIT)),
        )
        .route("/r/{token}/waiting", get(waiting_page))
        .route("/r/{token}/hold", get(hold_page))
        .route(
            "/r/{token}/disclose",
            post(disclose_submit).layer(DefaultBodyLimit::max(ACTION_BODY_LIMIT)),
        )
        .route(
            "/r/{token}/reverify-start",
            post(reverify_start).layer(DefaultBodyLimit::max(ACTION_BODY_LIMIT)),
        )
        .route("/r/{token}/report", get(report_page))
        .route(
            "/r/{token}/report/unseal",
            post(report_unseal).layer(DefaultBodyLimit::max(ACTION_BODY_LIMIT)),
        )
        .route(
            "/r/{token}/report/refresh",
            post(report_refresh).layer(DefaultBodyLimit::max(ACTION_BODY_LIMIT)),
        )
        .route("/api/r/{token}/status", get(room_status_api))
        .with_state(state)
}

pub fn missing_response() -> Response {
    render_html(MissingPage, StatusCode::NOT_FOUND)
}

pub async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(STRICT_WEB_CSP));
    response
}

async fn room_css() -> Response {
    static_asset(
        include_bytes!("../../static/room.css"),
        "text/css; charset=utf-8",
    )
}

async fn room_js() -> Response {
    static_asset(
        include_bytes!("../../static/room.js"),
        "text/javascript; charset=utf-8",
    )
}

fn static_asset(bytes: &'static [u8], content_type: &'static str) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=300"),
            ),
        ],
        bytes,
    )
        .into_response()
}

struct Seat {
    token: ParticipantToken,
    token_hex: String,
    room_id: RoomId,
    side: Side,
    key_check: Vec<u8>,
    view: RoomView,
    payment_status: Option<String>,
    has_sealed_party_handoff: bool,
}

#[derive(sqlx::FromRow)]
struct SeatLookupRow {
    room_id: Uuid,
    side: String,
    key_check: Vec<u8>,
    payment_status: Option<String>,
    has_sealed_party_handoff: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct SealedPartyHandoff {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contact_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    party_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    participant_token: Option<String>,
    #[serde(default)]
    disclosed: bool,
    #[serde(default)]
    flagged: bool,
}

#[derive(Serialize, Deserialize)]
struct SealedMatchHandoff {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seeker_contact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tutor_contact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    match_token: Option<MatchToken>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    match_payload: Option<MatchPayload>,
}

enum UnsealLoadError {
    WrongKey,
    Db(sqlx::Error),
}

impl RoomWebState {
    async fn load_seat(&self, raw_token: &str) -> Result<Option<Seat>, RoomError> {
        let Some(token) = ParticipantToken::parse(raw_token) else {
            return Ok(None);
        };
        let row: Option<SeatLookupRow> = sqlx::query_as(
            "SELECT rp.room_id, rp.side, r.key_check,
                    (SELECT p.status FROM payments p
                     WHERE p.room_id = r.id
                     ORDER BY p.created_at DESC
                     LIMIT 1) AS payment_status,
                    EXISTS (
                        SELECT 1 FROM room_sealed_party_handoffs ph
                        WHERE ph.room_id = r.id AND ph.side = rp.side
                    ) AS has_sealed_party_handoff
             FROM room_parties rp
             JOIN match_rooms r ON r.id = rp.room_id
             WHERE rp.token_hash = $1",
        )
        .bind(token.hash().as_bytes())
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let side: Side = row.side.parse().map_err(RoomError::Unreadable)?;
        let room_id = RoomId(row.room_id);
        let Some(mut view) = self.store.inspect(room_id).await? else {
            return Ok(None);
        };
        let now = OffsetDateTime::now_utc();
        let ttl_anchor = view.paid_at.unwrap_or(view.created_at);
        let mut has_sealed_party_handoff = row.has_sealed_party_handoff;
        if is_expirable(view.status) && is_overdue(ttl_anchor, now) {
            if let Ok(mut tx) = self.pool.begin().await
                && expire_room_in(&mut tx, room_id, now).await.unwrap_or(false)
            {
                let _ = tx.commit().await;
                self.verified_cache.clear_room(room_id.0);
                has_sealed_party_handoff = false;
            }
            if let Some(fresh) = self.store.inspect(room_id).await? {
                view = fresh;
            }
        }
        Ok(Some(Seat {
            token_hex: token.to_hex(),
            token,
            room_id,
            side,
            key_check: row.key_check,
            view,
            payment_status: row.payment_status,
            has_sealed_party_handoff,
        }))
    }

    fn verify_room_key(seat: &Seat, raw_key: &str) -> Result<RoomKey, ()> {
        let key = RoomKey::parse(raw_key.trim()).ok_or(())?;
        let aad = key_check_aad(seat.room_id);
        key.cipher()
            .verify_key_check(&aad, &seat.key_check)
            .map_err(|_| ())?;
        Ok(key)
    }

    fn is_room_held(&self, seat: &Seat) -> bool {
        seat.view.status == RoomStatus::Held || self.verified_cache.is_held(seat.room_id.0)
    }

    fn has_side_submitted(&self, seat: &Seat) -> bool {
        seat.view.consented_by.contains(&seat.side)
            || seat.has_sealed_party_handoff
            || self
                .verified_cache
                .has_party_token(seat.room_id.0, seat.side)
    }

    async fn save_sealed_party_handoff(
        &self,
        room_id: RoomId,
        side: Side,
        key: &RoomKey,
        handoff: &SealedPartyHandoff,
    ) -> Result<(), sqlx::Error> {
        let plain = Zeroizing::new(
            serde_json::to_vec(handoff).expect("SealedPartyHandoff serializes cleanly"),
        );
        let sealed = key.cipher().seal(&party_handoff_aad(room_id, side), &plain);
        sqlx::query(
            "INSERT INTO room_sealed_party_handoffs (room_id, side, nonce, ciphertext, updated_at)
             VALUES ($1, $2, $3, $4, now())
             ON CONFLICT (room_id, side)
             DO UPDATE SET nonce = EXCLUDED.nonce,
                           ciphertext = EXCLUDED.ciphertext,
                           updated_at = now()",
        )
        .bind(room_id.0)
        .bind(side.as_str())
        .bind(&sealed.nonce[..])
        .bind(&sealed.ciphertext)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn load_sealed_party_handoff(
        &self,
        room_id: RoomId,
        side: Side,
        key: &RoomKey,
    ) -> Result<Option<SealedPartyHandoff>, UnsealLoadError> {
        let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
            "SELECT nonce, ciphertext FROM room_sealed_party_handoffs WHERE room_id = $1 AND side = $2",
        )
        .bind(room_id.0)
        .bind(side.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(UnsealLoadError::Db)?;
        let Some((nonce, ciphertext)) = row else {
            return Ok(None);
        };
        let nonce: [u8; NONCE_BYTES] = nonce.try_into().map_err(|_| UnsealLoadError::WrongKey)?;
        let plain = key
            .cipher()
            .open(
                &party_handoff_aad(room_id, side),
                &Sealed { nonce, ciphertext },
            )
            .map_err(|_| UnsealLoadError::WrongKey)?;
        let parsed = serde_json::from_slice(&plain).map_err(|_| UnsealLoadError::WrongKey)?;
        Ok(Some(parsed))
    }

    async fn delete_sealed_party_handoffs(&self, room_id: RoomId) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM room_sealed_party_handoffs WHERE room_id = $1")
            .bind(room_id.0)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn save_sealed_match_handoff(
        &self,
        room_id: RoomId,
        key: &RoomKey,
        handoff: &SealedMatchHandoff,
    ) -> Result<(), sqlx::Error> {
        let plain = Zeroizing::new(
            serde_json::to_vec(handoff).expect("SealedMatchHandoff serializes cleanly"),
        );
        let sealed = key.cipher().seal(&match_handoff_aad(room_id), &plain);
        sqlx::query(
            "INSERT INTO room_sealed_match_handoffs (room_id, nonce, ciphertext, updated_at)
             VALUES ($1, $2, $3, now())
             ON CONFLICT (room_id)
             DO UPDATE SET nonce = EXCLUDED.nonce,
                           ciphertext = EXCLUDED.ciphertext,
                           updated_at = now()",
        )
        .bind(room_id.0)
        .bind(&sealed.nonce[..])
        .bind(&sealed.ciphertext)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn load_sealed_match_handoff(
        &self,
        room_id: RoomId,
        key: &RoomKey,
    ) -> Result<Option<SealedMatchHandoff>, UnsealLoadError> {
        let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
            "SELECT nonce, ciphertext FROM room_sealed_match_handoffs WHERE room_id = $1",
        )
        .bind(room_id.0)
        .fetch_optional(&self.pool)
        .await
        .map_err(UnsealLoadError::Db)?;
        let Some((nonce, ciphertext)) = row else {
            return Ok(None);
        };
        let nonce: [u8; NONCE_BYTES] = nonce.try_into().map_err(|_| UnsealLoadError::WrongKey)?;
        let plain = key
            .cipher()
            .open(&match_handoff_aad(room_id), &Sealed { nonce, ciphertext })
            .map_err(|_| UnsealLoadError::WrongKey)?;
        let parsed = serde_json::from_slice(&plain).map_err(|_| UnsealLoadError::WrongKey)?;
        Ok(Some(parsed))
    }

    async fn has_sealed_match_handoff(&self, room_id: RoomId) -> bool {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM room_sealed_match_handoffs WHERE room_id = $1)",
        )
        .bind(room_id.0)
        .fetch_one(&self.pool)
        .await
        .unwrap_or(false)
    }

    async fn sync_tasks(&self, room_id: Uuid, state: TaskState) {
        let _ = self
            .tasks
            .sync_room_tasks_and_notify(room_id, state, Vec::new(), |_| None)
            .await;
    }

    async fn start_enclave_session(
        &self,
        seat: &Seat,
        ip: IpAddr,
        route: &'static str,
    ) -> Result<String, Response> {
        let Some(ref enclave) = self.enclave else {
            return Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "enclave_unavailable",
            ));
        };
        let permit = self
            .rate_limiter
            .acquire_enclave_session(ip)
            .map_err(|hit| api_limit_response(route, hit))?;
        let enclave_side = match seat.side {
            Side::Seeker => EnclaveSide::Seeker,
            Side::Tutor => EnclaveSide::Tutor,
        };
        let enclave_level = match &seat.view.level {
            VerificationLevel::SelfDeclared => EnclaveVerificationLevel::SelfDeclared,
            VerificationLevel::Verified(checks) => EnclaveVerificationLevel::Verified {
                checks: checks.clone(),
            },
        };
        let ttl_anchor = seat.view.paid_at.unwrap_or(seat.view.created_at);
        let room_expires_at = UnixSeconds((ttl_anchor + ROOM_TTL).unix_timestamp());
        let spec = SessionSpec {
            room_id: enclave::RoomId::from_bytes(*seat.room_id.0.as_bytes()),
            side: enclave_side,
            level: enclave_level,
            room_expires_at,
        };
        let return_url = format!("{}/r/{}/return", self.public_origin, seat.token_hex);
        let opened = match enclave.create_web_session(&spec, &return_url).await {
            Ok(opened) => opened,
            Err(_) => {
                self.rate_limiter.release_enclave_session(permit);
                return Err(api_error(StatusCode::BAD_GATEWAY, "enclave_unavailable"));
            }
        };
        Ok(format!(
            "{}/s/{}",
            self.enclave_origin,
            opened.session_id.to_hex()
        ))
    }

    async fn finalize_verified_combine(
        &self,
        seat: &Seat,
        room_key: &RoomKey,
        token_a: PartyToken,
        token_b: PartyToken,
        disclosures: EnclaveDisclosures,
    ) -> Result<(&'static str, String), (StatusCode, &'static str)> {
        let Some(ref enclave) = self.enclave else {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "enclave_unavailable"));
        };
        let (out, payload) = enclave
            .combine_verified(&CombineInput {
                token_a,
                token_b,
                disclosures,
            })
            .await
            .map_err(|_| (StatusCode::BAD_GATEWAY, "enclave_combine_failed"))?;

        if out.held {
            let flagged: BTreeSet<Side> = out.flagged.iter().map(|s| map_side(*s)).collect();
            let disclosed: BTreeSet<Side> = out.disclosed.iter().map(|s| map_side(*s)).collect();
            let (seeker_snap, tutor_snap) =
                self.verified_cache.snapshot_party_tokens(seat.room_id.0);
            if let Some(snap) = seeker_snap {
                let _ = self
                    .save_sealed_party_handoff(
                        seat.room_id,
                        Side::Seeker,
                        room_key,
                        &SealedPartyHandoff {
                            party_token: Some(snap.party_token.as_str().to_owned()),
                            participant_token: Some(snap.participant_token.to_hex()),
                            disclosed: snap.disclosed,
                            flagged: flagged.contains(&Side::Seeker),
                            ..Default::default()
                        },
                    )
                    .await;
            }
            if let Some(snap) = tutor_snap {
                let _ = self
                    .save_sealed_party_handoff(
                        seat.room_id,
                        Side::Tutor,
                        room_key,
                        &SealedPartyHandoff {
                            party_token: Some(snap.party_token.as_str().to_owned()),
                            participant_token: Some(snap.participant_token.to_hex()),
                            disclosed: snap.disclosed,
                            flagged: flagged.contains(&Side::Tutor),
                            ..Default::default()
                        },
                    )
                    .await;
            }
            self.verified_cache.set_hold(
                seat.room_id.0,
                VerifiedHold {
                    flagged,
                    disclosed,
                    seeker_private: out.seeker_private,
                    tutor_private: out.tutor_private,
                },
            );
            self.sync_tasks(seat.room_id.0, TaskState::AuthRequired)
                .await;
            return Ok(("HELD", format!("/r/{}/hold", seat.token_hex)));
        }

        let Some(match_token) = out.match_token else {
            return Err((StatusCode::BAD_GATEWAY, "enclave_combine_failed"));
        };

        let (seeker_contact, tutor_contact) = match &payload.outcome {
            MatchTokenOutcome::Connected {
                contact_release, ..
            } => (
                Some(contact_release.seeker_contact.clone()),
                Some(contact_release.tutor_contact.clone()),
            ),
            MatchTokenOutcome::Held => (None, None),
        };

        let (seeker_tok, tutor_tok) = self.verified_cache.take_participant_tokens(seat.room_id.0);
        if let Some(tok) = seeker_tok {
            let _ = self.store.consent(seat.room_id, Side::Seeker, &tok).await;
        }
        if let Some(tok) = tutor_tok {
            let _ = self.store.consent(seat.room_id, Side::Tutor, &tok).await;
        }
        let _ = self
            .store
            .consent(seat.room_id, seat.side, &seat.token)
            .await;

        self.save_sealed_match_handoff(
            seat.room_id,
            room_key,
            &SealedMatchHandoff {
                seeker_contact,
                tutor_contact,
                match_token: Some(match_token.clone()),
                match_payload: Some(payload.clone()),
            },
        )
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "internal"))?;
        let _ = self.delete_sealed_party_handoffs(seat.room_id).await;

        self.verified_cache
            .store_connected_match(seat.room_id.0, match_token, payload);
        self.sync_tasks(seat.room_id.0, TaskState::Completed).await;

        Ok(("CONNECTED", format!("/r/{}/report", seat.token_hex)))
    }
}

#[derive(Template)]
#[template(path = "consent.html")]
struct ConsentPage {
    token: String,
    room_status: String,
    side_label: &'static str,
    is_verified: bool,
    open_edu_affiliated: bool,
    fit_tier_label: &'static str,
    curriculum_fit_label: &'static str,
    fee_band_display: String,
    trial_slot_display: String,
    verification_level_label: String,
    verification_checks_display: String,
    affiliation_display: &'static str,
    days_left: i64,
}

#[derive(Template)]
#[template(path = "return.html")]
struct ReturnPage {
    token: String,
    is_error: bool,
    error_title: &'static str,
    error_body: &'static str,
}

#[derive(Template)]
#[template(path = "waiting.html")]
struct WaitingPage {
    token: String,
    room_status: String,
    status_chip: &'static str,
    heading: &'static str,
    summary: &'static str,
    status_label: &'static str,
    verification_level_label: String,
    days_left: i64,
}

#[derive(Template)]
#[template(path = "hold.html")]
struct HoldPage {
    token: String,
    room_status: String,
    is_flagged: bool,
    failed_checks: Vec<&'static str>,
    days_left: i64,
}

#[derive(Template)]
#[template(path = "report.html")]
struct ReportPage {
    token: String,
    is_verified: bool,
    open_edu_affiliated: bool,
    has_mutual_contact: bool,
    has_sealed_handoff: bool,
    seeker_contact: String,
    tutor_contact: String,
    trial_slot_display: String,
    fee_band_display: String,
    fit_tier_label: &'static str,
    curriculum_fit_label: &'static str,
    affiliation_display: &'static str,
    verification_badge_label: String,
    disclosed_checks: Vec<&'static str>,
    has_match_token: bool,
    token_expires_display: String,
}

#[derive(Template)]
#[template(path = "expired.html")]
struct ExpiredPage {
    page_title: &'static str,
    status_chip: &'static str,
    heading: &'static str,
    summary: &'static str,
    room_status: &'static str,
    refund_status_label: &'static str,
}

#[derive(Template)]
#[template(path = "missing.html")]
struct MissingPage;

fn render_html(page: impl Template, status: StatusCode) -> Response {
    match page.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(err) => {
            tracing::error!(error = %err, "room template render failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn render_terminal(seat: &Seat) -> Response {
    let refund_status_label = match seat.payment_status.as_deref() {
        Some("REFUNDED") => "전액 환불 완료",
        Some("REFUND_DUE" | "CONFIRMED") => "전액 자동 환불 예정",
        _ => "결제된 예치금 없음 (Phase 0 무료)",
    };
    match seat.view.status {
        RoomStatus::Expired => render_html(
            ExpiredPage {
                page_title: "방이 만료되었어요",
                status_chip: "7일 유효기간 만료",
                heading: "매칭 방이 만료되었어요",
                summary: "7일 이내에 양측 최종 승인이 완료되지 않아 방이 자동으로 만료되었어요. 봉인된 조건은 모두 파기되었어요.",
                room_status: "EXPIRED",
                refund_status_label,
            },
            StatusCode::OK,
        ),
        _ => render_html(
            ExpiredPage {
                page_title: "매칭이 종료되었어요",
                status_chip: "매칭 거절·종료",
                heading: "매칭이 종료되었어요",
                summary: "어느 한쪽의 거절로 매칭이 종료되었으며 봉인된 조건은 즉시 파기되었어요.",
                room_status: "DECLINED",
                refund_status_label,
            },
            StatusCode::OK,
        ),
    }
}

async fn room_entry(State(state): State<RoomWebState>, Path(raw_token): Path<String>) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return missing_response(),
        Err(err) => {
            tracing::error!(error = %err, "room lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
        return render_terminal(&seat);
    }
    if seat.view.status == RoomStatus::PendingPayment {
        return match seat.side {
            Side::Seeker => {
                Redirect::to(&format!("/r/{}/checkout", seat.token_hex)).into_response()
            }
            Side::Tutor => Redirect::to(&format!("/r/{}/waiting", seat.token_hex)).into_response(),
        };
    }
    if seat.view.status == RoomStatus::Connected {
        return Redirect::to(&format!("/r/{}/report", seat.token_hex)).into_response();
    }
    if state.is_room_held(&seat) {
        return Redirect::to(&format!("/r/{}/hold", seat.token_hex)).into_response();
    }
    if seat.view.status == RoomStatus::AwaitingHumanConsent && !state.has_side_submitted(&seat) {
        return render_consent_page(&seat);
    }
    Redirect::to(&format!("/r/{}/waiting", seat.token_hex)).into_response()
}

async fn consent_page(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
    client: ClientAddr,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return missing_response(),
        Err(err) => {
            tracing::error!(error = %err, "consent seat lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
        return render_terminal(&seat);
    }
    if seat.view.status == RoomStatus::Connected {
        return Redirect::to(&format!("/r/{}/report", seat.token_hex)).into_response();
    }
    if state.is_room_held(&seat) {
        return Redirect::to(&format!("/r/{}/hold", seat.token_hex)).into_response();
    }
    if seat.view.status == RoomStatus::AwaitingHumanConsent && state.has_side_submitted(&seat) {
        return Redirect::to(&format!("/r/{}/waiting", seat.token_hex)).into_response();
    }
    if seat.view.status != RoomStatus::AwaitingHumanConsent {
        return Redirect::to(&format!("/r/{}/waiting", seat.token_hex)).into_response();
    }
    if seat.view.level.is_verified()
        && let Some(hit) = state.rate_limiter.peek_enclave_session(client.bucket_ip())
    {
        return page_limit_redirect("/r/{token}/consent", hit);
    }
    render_consent_page(&seat)
}

fn render_consent_page(seat: &Seat) -> Response {
    let report = seat.view.match_report.as_ref();
    let accepted = accepted_proposal(&seat.view);
    let open_edu_affiliated = report.is_some_and(|r| r.open_edu_affiliated);
    let fee_band_display = accepted
        .map(|p| format_fee_band(p.terms.fee_band))
        .or_else(|| report.and_then(|r| r.suggested_fee_band.map(format_fee_band)))
        .unwrap_or_else(|| "구간 협의 완료".to_owned());
    let trial_slot_display = accepted
        .map(format_proposal_slot)
        .unwrap_or_else(|| "체험 일정 협의 완료".to_owned());
    let checks_ko: Vec<&'static str> = seat
        .view
        .level
        .check_names()
        .into_iter()
        .map(check_name_ko)
        .collect();
    let verification_checks_display = if checks_ko.is_empty() {
        "본인 확인".to_owned()
    } else {
        checks_ko.join(", ")
    };

    render_html(
        ConsentPage {
            token: seat.token_hex.clone(),
            room_status: seat.view.status.as_str().to_owned(),
            side_label: side_label(seat.side),
            is_verified: seat.view.level.is_verified(),
            open_edu_affiliated,
            fit_tier_label: report
                .map_or("적합도 확인 완료", |r| fit_tier_label(r.fit_tier)),
            curriculum_fit_label: report.map_or("커리큘럼 적합", |r| {
                curriculum_fit_label(r.curriculum_fit_band)
            }),
            fee_band_display,
            trial_slot_display,
            verification_level_label: verification_level_label(&seat.view.level),
            verification_checks_display,
            affiliation_display: affiliation_label(open_edu_affiliated),
            days_left: days_left(&seat.view, OffsetDateTime::now_utc()),
        },
        StatusCode::OK,
    )
}

#[derive(Deserialize)]
struct ConsentSubmitBody {
    room_key: String,
    #[serde(default)]
    contact_channel: Option<String>,
}

async fn consent_submit(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
    client: ClientAddr,
    Json(body): Json<ConsentSubmitBody>,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "not_found"),
        Err(err) => {
            tracing::error!(error = %err, "consent submit lookup failed");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
        return api_error(StatusCode::GONE, "room_closed");
    }
    if seat.view.status != RoomStatus::AwaitingHumanConsent {
        return api_error(StatusCode::CONFLICT, "invalid_state");
    }
    let Ok(room_key) = RoomWebState::verify_room_key(&seat, &body.room_key) else {
        return api_error(StatusCode::BAD_REQUEST, "invalid_room_key");
    };

    if seat.view.level.is_verified() {
        return match state
            .start_enclave_session(&seat, client.bucket_ip(), "/r/{token}/consent")
            .await
        {
            Ok(redirect_url) => Json(json!({
                "status": "ENCLAVE_REDIRECT",
                "redirect_url": redirect_url,
            }))
            .into_response(),
            Err(resp) => resp,
        };
    }

    let cleaned_contact = body.contact_channel.as_deref().and_then(|raw_contact| {
        let trimmed = raw_contact.trim();
        (!trimmed.is_empty()
            && trimmed.len() <= MAX_CONTACT_CHANNEL_LEN
            && !trimmed.bytes().any(|b| b.is_ascii_control()))
        .then(|| trimmed.to_owned())
    });

    if let Some(ref contact) = cleaned_contact {
        state
            .verified_cache
            .set_self_declared_contact(seat.room_id.0, seat.side, contact.clone());
        if let Err(err) = state
            .save_sealed_party_handoff(
                seat.room_id,
                seat.side,
                &room_key,
                &SealedPartyHandoff {
                    contact_channel: Some(contact.clone()),
                    ..Default::default()
                },
            )
            .await
        {
            tracing::error!(error = %err, "failed to seal self-declared party contact");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    }

    match state
        .store
        .consent(seat.room_id, seat.side, &seat.token)
        .await
    {
        Ok(outcome) => {
            if outcome.to == RoomStatus::Connected {
                let mut seeker_contact = state
                    .verified_cache
                    .get_self_declared_side_contact(seat.room_id.0, Side::Seeker);
                let mut tutor_contact = state
                    .verified_cache
                    .get_self_declared_side_contact(seat.room_id.0, Side::Tutor);
                if seeker_contact.is_none()
                    && let Ok(Some(h)) = state
                        .load_sealed_party_handoff(seat.room_id, Side::Seeker, &room_key)
                        .await
                {
                    seeker_contact = h.contact_channel;
                    if let Some(ref c) = seeker_contact {
                        state.verified_cache.set_self_declared_contact(
                            seat.room_id.0,
                            Side::Seeker,
                            c.clone(),
                        );
                    }
                }
                if tutor_contact.is_none()
                    && let Ok(Some(h)) = state
                        .load_sealed_party_handoff(seat.room_id, Side::Tutor, &room_key)
                        .await
                {
                    tutor_contact = h.contact_channel;
                    if let Some(ref c) = tutor_contact {
                        state.verified_cache.set_self_declared_contact(
                            seat.room_id.0,
                            Side::Tutor,
                            c.clone(),
                        );
                    }
                }
                if seeker_contact.is_some()
                    && tutor_contact.is_some()
                    && let Err(err) = state
                        .save_sealed_match_handoff(
                            seat.room_id,
                            &room_key,
                            &SealedMatchHandoff {
                                seeker_contact,
                                tutor_contact,
                                match_token: None,
                                match_payload: None,
                            },
                        )
                        .await
                {
                    tracing::error!(error = %err, "failed to seal self-declared match handoff");
                }
                let _ = state.delete_sealed_party_handoffs(seat.room_id).await;
                state.sync_tasks(seat.room_id.0, TaskState::Completed).await;
                Json(json!({
                    "status": "CONNECTED",
                    "redirect_url": format!("/r/{}/report", seat.token_hex),
                }))
                .into_response()
            } else {
                Json(json!({
                    "status": "WAITING",
                    "redirect_url": format!("/r/{}/waiting", seat.token_hex),
                }))
                .into_response()
            }
        }
        Err(RoomError::Expired) => api_error(StatusCode::GONE, "expired"),
        Err(RoomError::Closed(_)) => api_error(StatusCode::CONFLICT, "closed"),
        Err(err) => {
            tracing::error!(error = %err, "room consent failed");
            api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

async fn decline_submit(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "not_found"),
        Err(err) => {
            tracing::error!(error = %err, "decline lookup failed");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
        state.verified_cache.clear_room(seat.room_id.0);
        return Json(json!({
            "status": seat.view.status.as_str(),
            "redirect_url": format!("/r/{}", seat.token_hex),
        }))
        .into_response();
    }
    match state
        .store
        .decline(seat.room_id, seat.side, &seat.token)
        .await
    {
        Ok(_) => {
            state.verified_cache.clear_room(seat.room_id.0);
            state.sync_tasks(seat.room_id.0, TaskState::Canceled).await;
            Json(json!({
                "status": "DECLINED",
                "redirect_url": format!("/r/{}", seat.token_hex),
            }))
            .into_response()
        }
        Err(RoomError::Expired) => {
            state.verified_cache.clear_room(seat.room_id.0);
            api_error(StatusCode::GONE, "expired")
        }
        Err(RoomError::Closed(_)) => api_error(StatusCode::CONFLICT, "closed"),
        Err(err) => {
            tracing::error!(error = %err, "room decline failed");
            api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

#[derive(Deserialize)]
struct ReturnQuery {
    #[serde(default)]
    e: Option<String>,
}

async fn return_page(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
    Query(query): Query<ReturnQuery>,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return missing_response(),
        Err(err) => {
            tracing::error!(error = %err, "return page lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
        return render_terminal(&seat);
    }
    let (is_error, error_title, error_body) = match query.e.as_deref() {
        Some("cancelled") => (
            true,
            "간편인증을 취소했어요",
            "인증을 취소해 진행이 멈췄어요. 동의 화면에서 다시 시도할 수 있어요.",
        ),
        Some("timeout") => (
            true,
            "간편인증 승인 시간이 지났어요",
            "휴대폰 승인 대기 시간이 초과되었어요. 동의 화면에서 다시 요청해 주세요.",
        ),
        Some("session_expired") => (
            true,
            "보안 인증 세션이 만료되었어요",
            "인증 세션 유효시간(10분)이 지났어요. 동의 화면에서 새 인증을 시작해 주세요.",
        ),
        Some(_) => (
            true,
            "간편인증을 완료하지 못했어요",
            "인증 기관 응답을 받지 못했어요. 잠시 후 동의 화면에서 다시 시도해 주세요.",
        ),
        None => (false, "", ""),
    };

    render_html(
        ReturnPage {
            token: seat.token_hex,
            is_error,
            error_title,
            error_body,
        },
        StatusCode::OK,
    )
}

#[derive(Deserialize)]
struct VerifiedSubmitBody {
    room_key: String,
    party_token: String,
}

async fn verified_submit(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
    Json(body): Json<VerifiedSubmitBody>,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "not_found"),
        Err(err) => {
            tracing::error!(error = %err, "verified submit lookup failed");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
        return api_error(StatusCode::GONE, "room_closed");
    }
    if !matches!(
        seat.view.status,
        RoomStatus::AwaitingHumanConsent | RoomStatus::Held
    ) {
        return api_error(StatusCode::CONFLICT, "invalid_state");
    }
    if !seat.view.level.is_verified() {
        return api_error(StatusCode::BAD_REQUEST, "level_mismatch");
    }
    let Ok(room_key) = RoomWebState::verify_room_key(&seat, &body.room_key) else {
        return api_error(StatusCode::BAD_REQUEST, "invalid_room_key");
    };
    let Some(enclave) = state.enclave.as_ref() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "enclave_unavailable");
    };

    let party_token = PartyToken::from_wire(body.party_token);
    let header = match party_token.verify_header(enclave.verifying_key(), UnixSeconds::now()) {
        Ok(header) => header,
        Err(_) => return api_error(StatusCode::BAD_REQUEST, "invalid_party_token"),
    };
    let expected_room = enclave::RoomId::from_bytes(*seat.room_id.0.as_bytes());
    let expected_side = match seat.side {
        Side::Seeker => EnclaveSide::Seeker,
        Side::Tutor => EnclaveSide::Tutor,
    };
    let expected_level = match &seat.view.level {
        VerificationLevel::SelfDeclared => EnclaveVerificationLevel::SelfDeclared,
        VerificationLevel::Verified(checks) => EnclaveVerificationLevel::Verified {
            checks: checks.clone(),
        },
    };
    if header.room_id != expected_room
        || header.side != expected_side
        || header.level != expected_level
    {
        return api_error(StatusCode::BAD_REQUEST, "token_binding_mismatch");
    }

    let other_side = seat.side.other();
    if !state
        .verified_cache
        .has_party_token(seat.room_id.0, other_side)
        && let Ok(Some(other_handoff)) = state
            .load_sealed_party_handoff(seat.room_id, other_side, &room_key)
            .await
        && let (Some(other_pt_raw), Some(other_part_raw)) =
            (other_handoff.party_token, other_handoff.participant_token)
        && let Some(other_part_tok) = ParticipantToken::parse(&other_part_raw)
    {
        state.verified_cache.restore_party_token(
            seat.room_id.0,
            other_side,
            PartyToken::from_wire(other_pt_raw),
            other_part_tok,
            other_handoff.disclosed,
        );
    }

    let party_token_wire = party_token.as_str().to_owned();
    let both = state.verified_cache.record_party_token(
        seat.room_id.0,
        seat.side,
        party_token,
        seat.token.clone(),
    );

    match both {
        None => {
            if let Err(err) = state
                .save_sealed_party_handoff(
                    seat.room_id,
                    seat.side,
                    &room_key,
                    &SealedPartyHandoff {
                        party_token: Some(party_token_wire),
                        participant_token: Some(seat.token_hex.clone()),
                        ..Default::default()
                    },
                )
                .await
            {
                tracing::error!(error = %err, "failed to seal verified party handoff");
                return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
            }
            Json(json!({
                "status": "WAITING",
                "redirect_url": format!("/r/{}/waiting", seat.token_hex),
            }))
            .into_response()
        }
        Some((token_a, token_b, disclosures)) => {
            match state
                .finalize_verified_combine(&seat, &room_key, token_a, token_b, disclosures)
                .await
            {
                Ok((status, redirect_url)) => Json(json!({
                    "status": status,
                    "redirect_url": redirect_url,
                }))
                .into_response(),
                Err((status, code)) => api_error(status, code),
            }
        }
    }
}

async fn waiting_page(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return missing_response(),
        Err(err) => {
            tracing::error!(error = %err, "waiting lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
        return render_terminal(&seat);
    }
    if seat.view.status == RoomStatus::Connected {
        return Redirect::to(&format!("/r/{}/report", seat.token_hex)).into_response();
    }
    if state.is_room_held(&seat) {
        return Redirect::to(&format!("/r/{}/hold", seat.token_hex)).into_response();
    }

    let (status_chip, heading, summary, status_label) = match seat.view.status {
        RoomStatus::AwaitingHumanConsent => (
            "내 승인 완료 · 상대방 대기 중",
            "상대방의 최종 승인을 기다리고 있어요",
            "상대방도 승인을 완료하면 합의된 체험 일정과 상호 연락처가 함께 열려요.",
            "상대방 승인 대기 중",
        ),
        RoomStatus::PendingPayment => (
            "예치금 결제 대기 중",
            "학습자 측 예치금 결제를 기다리고 있어요",
            "예치금 결제가 확인되면 매칭 방 협의가 시작돼요.",
            "결제 대기 중",
        ),
        _ => (
            "AI 에이전트 협의 중",
            "에이전트들이 매칭 조건을 조율하고 있어요",
            "양측 에이전트가 체험 일정에 합의하면 최종 동의 화면이 열려요.",
            "에이전트 협의 진행 중",
        ),
    };

    render_html(
        WaitingPage {
            token: seat.token_hex,
            room_status: seat.view.status.as_str().to_owned(),
            status_chip,
            heading,
            summary,
            status_label,
            verification_level_label: verification_level_label(&seat.view.level),
            days_left: days_left(&seat.view, OffsetDateTime::now_utc()),
        },
        StatusCode::OK,
    )
}

async fn hold_page(State(state): State<RoomWebState>, Path(raw_token): Path<String>) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return missing_response(),
        Err(err) => {
            tracing::error!(error = %err, "hold lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
        return render_terminal(&seat);
    }
    if seat.view.status == RoomStatus::Connected {
        return Redirect::to(&format!("/r/{}/report", seat.token_hex)).into_response();
    }

    let (is_flagged, failed_kinds) = if let Some(snapshot) = state
        .verified_cache
        .hold_snapshot(seat.room_id.0, seat.side)
    {
        snapshot
    } else if seat.view.status == RoomStatus::Held {
        let hold_flagged = seat
            .view
            .hold_state
            .is_some_and(|h| matches!(h.for_side(seat.side), SideHold::Flagged));
        if hold_flagged {
            let advice = state
                .store
                .read_private_advice(seat.room_id, seat.side, &seat.token)
                .await
                .ok()
                .flatten();
            let failed = advice.map(|a| a.failed_checks).unwrap_or_default();
            (true, failed)
        } else {
            (false, Vec::new())
        }
    } else {
        return Redirect::to(&format!("/r/{}", seat.token_hex)).into_response();
    };

    let failed_checks = if is_flagged {
        failed_kinds.into_iter().map(failed_check_label).collect()
    } else {
        Vec::new()
    };

    render_html(
        HoldPage {
            token: seat.token_hex,
            room_status: "HELD".to_owned(),
            is_flagged,
            failed_checks,
            days_left: days_left(&seat.view, OffsetDateTime::now_utc()),
        },
        StatusCode::OK,
    )
}

#[derive(Deserialize)]
struct KeyOnlyBody {
    room_key: String,
}

async fn disclose_submit(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
    Json(body): Json<KeyOnlyBody>,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "not_found"),
        Err(err) => {
            tracing::error!(error = %err, "disclose lookup failed");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    let Ok(room_key) = RoomWebState::verify_room_key(&seat, &body.room_key) else {
        return api_error(StatusCode::BAD_REQUEST, "invalid_room_key");
    };

    let mut prepared = state
        .verified_cache
        .prepare_disclose(seat.room_id.0, seat.side);
    if prepared.is_none()
        && seat.view.level.is_verified()
        && seat.view.status == RoomStatus::AwaitingHumanConsent
        && let (Ok(Some(seeker_h)), Ok(Some(tutor_h))) = (
            state
                .load_sealed_party_handoff(seat.room_id, Side::Seeker, &room_key)
                .await,
            state
                .load_sealed_party_handoff(seat.room_id, Side::Tutor, &room_key)
                .await,
        )
        && let (Some(s_pt), Some(s_tok_raw), Some(t_pt), Some(t_tok_raw)) = (
            seeker_h.party_token,
            seeker_h.participant_token,
            tutor_h.party_token,
            tutor_h.participant_token,
        )
        && let (Some(s_tok), Some(t_tok)) = (
            ParticipantToken::parse(&s_tok_raw),
            ParticipantToken::parse(&t_tok_raw),
        )
    {
        let side_flagged = match seat.side {
            Side::Seeker => seeker_h.flagged,
            Side::Tutor => tutor_h.flagged,
        };
        if side_flagged {
            state.verified_cache.restore_party_token(
                seat.room_id.0,
                Side::Seeker,
                PartyToken::from_wire(s_pt.clone()),
                s_tok,
                seeker_h.disclosed,
            );
            state.verified_cache.restore_party_token(
                seat.room_id.0,
                Side::Tutor,
                PartyToken::from_wire(t_pt.clone()),
                t_tok,
                tutor_h.disclosed,
            );
            let mut disclosures = EnclaveDisclosures {
                seeker: seeker_h.disclosed,
                tutor: tutor_h.disclosed,
            };
            match seat.side {
                Side::Seeker => disclosures.seeker = true,
                Side::Tutor => disclosures.tutor = true,
            }
            prepared = Some((
                PartyToken::from_wire(s_pt),
                PartyToken::from_wire(t_pt),
                disclosures,
            ));
        }
    }

    if let Some((token_a, token_b, disclosures)) = prepared {
        state
            .verified_cache
            .commit_disclosures(seat.room_id.0, disclosures);
        return match state
            .finalize_verified_combine(&seat, &room_key, token_a, token_b, disclosures)
            .await
        {
            Ok((status, redirect_url)) => Json(json!({
                "status": status,
                "redirect_url": redirect_url,
            }))
            .into_response(),
            Err((status, code)) => api_error(status, code),
        };
    }

    if seat.view.status == RoomStatus::Held {
        return match state
            .store
            .disclose(seat.room_id, seat.side, &seat.token, &room_key)
            .await
        {
            Ok(outcome) => {
                let redirect_url = if outcome.to == RoomStatus::Held {
                    format!("/r/{}/hold", seat.token_hex)
                } else {
                    format!("/r/{}/waiting", seat.token_hex)
                };
                Json(json!({
                    "status": outcome.to.as_str(),
                    "redirect_url": redirect_url,
                }))
                .into_response()
            }
            Err(RoomError::Expired) => api_error(StatusCode::GONE, "expired"),
            Err(RoomError::WrongKey) => api_error(StatusCode::BAD_REQUEST, "invalid_room_key"),
            Err(RoomError::Rejected(_)) => api_error(StatusCode::CONFLICT, "not_allowed"),
            Err(err) => {
                tracing::error!(error = %err, "room disclose failed");
                api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
            }
        };
    }

    api_error(StatusCode::CONFLICT, "not_held")
}

async fn reverify_start(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
    client: ClientAddr,
    Json(body): Json<KeyOnlyBody>,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "not_found"),
        Err(err) => {
            tracing::error!(error = %err, "reverify lookup failed");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    if !seat.view.level.is_verified() || !state.is_room_held(&seat) {
        return api_error(StatusCode::CONFLICT, "not_held");
    }
    if RoomWebState::verify_room_key(&seat, &body.room_key).is_err() {
        return api_error(StatusCode::BAD_REQUEST, "invalid_room_key");
    }
    match state
        .start_enclave_session(&seat, client.bucket_ip(), "/r/{token}/reverify-start")
        .await
    {
        Ok(redirect_url) => Json(json!({
            "status": "ENCLAVE_REDIRECT",
            "redirect_url": redirect_url,
        }))
        .into_response(),
        Err(resp) => resp,
    }
}

async fn report_page(State(state): State<RoomWebState>, Path(raw_token): Path<String>) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return missing_response(),
        Err(err) => {
            tracing::error!(error = %err, "report lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
        return render_terminal(&seat);
    }
    if state.is_room_held(&seat) {
        return Redirect::to(&format!("/r/{}/hold", seat.token_hex)).into_response();
    }
    if seat.view.status != RoomStatus::Connected {
        return Redirect::to(&format!("/r/{}/waiting", seat.token_hex)).into_response();
    }

    let cached_match = state.verified_cache.get_match_token(seat.room_id.0);
    let mut disclosed_checks = Vec::new();
    let mut has_match_token = false;
    let mut token_expires_display = String::new();
    let mut report_override = None;
    let mut mutual_contact: Option<(String, String)> = None;

    if let Some((_, payload)) = cached_match {
        has_match_token = true;
        token_expires_display = format_unix_utc(payload.expires_at);
        if let MatchTokenOutcome::Connected {
            report,
            contact_release,
            disclosed_checks: disclosed,
        } = payload.outcome
        {
            report_override = Some(*report);
            mutual_contact = Some((
                contact_release.seeker_contact,
                contact_release.tutor_contact,
            ));
            disclosed_checks = disclosed.into_iter().map(failed_check_label).collect();
        }
    } else {
        mutual_contact = state
            .verified_cache
            .get_self_declared_contacts(seat.room_id.0);
    }

    let report = seat.view.match_report.as_ref().or(report_override.as_ref());
    let accepted = accepted_proposal(&seat.view);
    let open_edu_affiliated = report.is_some_and(|r| r.open_edu_affiliated);
    let fee_band_display = accepted
        .map(|p| format_fee_band(p.terms.fee_band))
        .or_else(|| report.and_then(|r| r.suggested_fee_band.map(format_fee_band)))
        .unwrap_or_else(|| "구간 합의 완료".to_owned());
    let trial_slot_display = accepted
        .map(format_proposal_slot)
        .unwrap_or_else(|| "체험 일정 합의 완료".to_owned());
    let (has_mutual_contact, seeker_contact, tutor_contact) = match mutual_contact {
        Some((s, t)) => (true, s, t),
        None => (false, String::new(), String::new()),
    };
    let has_sealed_handoff = if !has_match_token && !has_mutual_contact {
        state.has_sealed_match_handoff(seat.room_id).await
    } else {
        false
    };

    render_html(
        ReportPage {
            token: seat.token_hex,
            is_verified: seat.view.level.is_verified(),
            open_edu_affiliated,
            has_mutual_contact,
            has_sealed_handoff,
            seeker_contact,
            tutor_contact,
            trial_slot_display,
            fee_band_display,
            fit_tier_label: report.map_or("적합", |r| fit_tier_label(r.fit_tier)),
            curriculum_fit_label: report.map_or("커리큘럼 적합", |r| {
                curriculum_fit_label(r.curriculum_fit_band)
            }),
            affiliation_display: affiliation_label(open_edu_affiliated),
            verification_badge_label: verification_level_label(&seat.view.level),
            disclosed_checks,
            has_match_token,
            token_expires_display,
        },
        StatusCode::OK,
    )
}

async fn report_unseal(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
    Json(body): Json<KeyOnlyBody>,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "not_found"),
        Err(err) => {
            tracing::error!(error = %err, "report unseal lookup failed");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
        return api_error(StatusCode::GONE, "room_closed");
    }
    if seat.view.status != RoomStatus::Connected {
        return api_error(StatusCode::CONFLICT, "not_connected");
    }
    let Ok(room_key) = RoomWebState::verify_room_key(&seat, &body.room_key) else {
        return api_error(StatusCode::BAD_REQUEST, "invalid_room_key");
    };
    let handoff = match state
        .load_sealed_match_handoff(seat.room_id, &room_key)
        .await
    {
        Ok(Some(handoff)) => handoff,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "no_sealed_handoff"),
        Err(UnsealLoadError::WrongKey) => {
            return api_error(StatusCode::BAD_REQUEST, "invalid_room_key");
        }
        Err(UnsealLoadError::Db(err)) => {
            tracing::error!(error = %err, "report unseal query failed");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };

    if let Some(match_token) = handoff.match_token {
        let expected_room = enclave::RoomId::from_bytes(*seat.room_id.0.as_bytes());
        let (verified_token, payload) = if let Some(ref enclave) = state.enclave {
            match match_token.verify(enclave.verifying_key(), UnixSeconds::now()) {
                Ok(payload) => (match_token, payload),
                Err(enclave::TokenError::Expired) => {
                    match enclave
                        .refresh_verified(&match_token, UnixSeconds::now())
                        .await
                    {
                        Ok((refreshed, refreshed_payload)) => {
                            let (s_contact, t_contact) = match &refreshed_payload.outcome {
                                MatchTokenOutcome::Connected {
                                    contact_release, ..
                                } => (
                                    Some(contact_release.seeker_contact.clone()),
                                    Some(contact_release.tutor_contact.clone()),
                                ),
                                MatchTokenOutcome::Held => (None, None),
                            };
                            let _ = state
                                .save_sealed_match_handoff(
                                    seat.room_id,
                                    &room_key,
                                    &SealedMatchHandoff {
                                        seeker_contact: s_contact,
                                        tutor_contact: t_contact,
                                        match_token: Some(refreshed.clone()),
                                        match_payload: Some(refreshed_payload.clone()),
                                    },
                                )
                                .await;
                            (refreshed, refreshed_payload)
                        }
                        Err(_) => {
                            let Some(saved_payload) = handoff.match_payload else {
                                return api_error(StatusCode::BAD_GATEWAY, "invalid_match_token");
                            };
                            (match_token, saved_payload)
                        }
                    }
                }
                Err(_) => return api_error(StatusCode::BAD_REQUEST, "invalid_match_token"),
            }
        } else if let Some(payload) = handoff.match_payload {
            (match_token, payload)
        } else {
            return api_error(StatusCode::SERVICE_UNAVAILABLE, "enclave_unavailable");
        };

        if payload.room_id != expected_room {
            return api_error(StatusCode::BAD_REQUEST, "token_binding_mismatch");
        }
        state
            .verified_cache
            .store_connected_match(seat.room_id.0, verified_token, payload);
    } else {
        if let Some(seeker_contact) = handoff.seeker_contact {
            state.verified_cache.set_self_declared_contact(
                seat.room_id.0,
                Side::Seeker,
                seeker_contact,
            );
        }
        if let Some(tutor_contact) = handoff.tutor_contact {
            state.verified_cache.set_self_declared_contact(
                seat.room_id.0,
                Side::Tutor,
                tutor_contact,
            );
        }
    }

    Json(json!({ "ok": true })).into_response()
}

#[derive(Default, Deserialize)]
struct RefreshBody {
    #[serde(default)]
    room_key: Option<String>,
}

async fn report_refresh(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
    body: Bytes,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "not_found"),
        Err(err) => {
            tracing::error!(error = %err, "report refresh lookup failed");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    if seat.view.status != RoomStatus::Connected {
        return api_error(StatusCode::CONFLICT, "not_connected");
    }
    let parsed_body: RefreshBody = if body.iter().all(u8::is_ascii_whitespace) {
        RefreshBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(_) => return api_error(StatusCode::BAD_REQUEST, "invalid_input"),
        }
    };
    let verified_key = match parsed_body.room_key.as_deref() {
        Some(raw) => match RoomWebState::verify_room_key(&seat, raw) {
            Ok(key) => Some(key),
            Err(()) => return api_error(StatusCode::BAD_REQUEST, "invalid_room_key"),
        },
        None => None,
    };
    let Some(ref enclave) = state.enclave else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "enclave_unavailable");
    };
    let mut current_token = state
        .verified_cache
        .get_match_token(seat.room_id.0)
        .map(|(tok, _)| tok);
    if current_token.is_none()
        && let Some(ref key) = verified_key
        && let Ok(Some(handoff)) = state.load_sealed_match_handoff(seat.room_id, key).await
    {
        current_token = handoff.match_token;
    }
    let Some(current_token) = current_token else {
        return api_error(StatusCode::NOT_FOUND, "no_match_token");
    };
    match enclave
        .refresh_verified(&current_token, UnixSeconds::now())
        .await
    {
        Ok((refreshed, payload)) => {
            let display = format_unix_utc(payload.expires_at);
            if let Some(ref key) = verified_key {
                let (seeker_contact, tutor_contact) = match &payload.outcome {
                    MatchTokenOutcome::Connected {
                        contact_release, ..
                    } => (
                        Some(contact_release.seeker_contact.clone()),
                        Some(contact_release.tutor_contact.clone()),
                    ),
                    MatchTokenOutcome::Held => (None, None),
                };
                let _ = state
                    .save_sealed_match_handoff(
                        seat.room_id,
                        key,
                        &SealedMatchHandoff {
                            seeker_contact,
                            tutor_contact,
                            match_token: Some(refreshed.clone()),
                            match_payload: Some(payload.clone()),
                        },
                    )
                    .await;
            }
            state
                .verified_cache
                .update_match_token(seat.room_id.0, refreshed, payload);
            Json(json!({
                "ok": true,
                "expires_at_display": display,
            }))
            .into_response()
        }
        Err(_) => api_error(StatusCode::BAD_GATEWAY, "refresh_failed"),
    }
}

async fn room_status_api(
    State(state): State<RoomWebState>,
    Path(raw_token): Path<String>,
) -> Response {
    let seat = match state.load_seat(&raw_token).await {
        Ok(Some(seat)) => seat,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "not_found"),
        Err(err) => {
            tracing::error!(error = %err, "status api lookup failed");
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    let (status, redirect_url) =
        if matches!(seat.view.status, RoomStatus::Expired | RoomStatus::Declined) {
            (seat.view.status.as_str(), format!("/r/{}", seat.token_hex))
        } else if seat.view.status == RoomStatus::Connected {
            ("CONNECTED", format!("/r/{}/report", seat.token_hex))
        } else if state.is_room_held(&seat) {
            ("HELD", format!("/r/{}/hold", seat.token_hex))
        } else if seat.view.status == RoomStatus::AwaitingHumanConsent
            && !state.has_side_submitted(&seat)
        {
            (
                "AWAITING_HUMAN_CONSENT",
                format!("/r/{}/consent", seat.token_hex),
            )
        } else {
            (
                seat.view.status.as_str(),
                format!("/r/{}/waiting", seat.token_hex),
            )
        };
    Json(json!({
        "status": status,
        "redirect_url": redirect_url,
    }))
    .into_response()
}

fn api_error(status: StatusCode, code: &'static str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

fn key_check_aad(room_id: RoomId) -> Vec<u8> {
    let mut aad = Vec::with_capacity(27 + 16);
    aad.extend_from_slice(b"agent-openedu:v1:key-check:");
    aad.extend_from_slice(room_id.0.as_bytes());
    aad
}

fn party_handoff_aad(room_id: RoomId, side: Side) -> Vec<u8> {
    let mut aad = Vec::with_capacity(31 + 16 + 1 + side.as_str().len());
    aad.extend_from_slice(b"agent-openedu:v1:party-handoff:");
    aad.extend_from_slice(room_id.0.as_bytes());
    aad.push(b':');
    aad.extend_from_slice(side.as_str().as_bytes());
    aad
}

fn match_handoff_aad(room_id: RoomId) -> Vec<u8> {
    let mut aad = Vec::with_capacity(31 + 16);
    aad.extend_from_slice(b"agent-openedu:v1:match-handoff:");
    aad.extend_from_slice(room_id.0.as_bytes());
    aad
}

fn map_side(side: EnclaveSide) -> Side {
    match side {
        EnclaveSide::Seeker => Side::Seeker,
        EnclaveSide::Tutor => Side::Tutor,
    }
}

fn days_left(view: &RoomView, now: OffsetDateTime) -> i64 {
    let anchor = view.paid_at.unwrap_or(view.created_at);
    let left = (anchor + ROOM_TTL - now).whole_seconds();
    ((left + 86_399) / 86_400).clamp(1, ROOM_TTL.whole_days())
}

fn accepted_proposal(view: &RoomView) -> Option<&ProposalRecord> {
    if let Some(round) = view.accepted_round
        && let Some(rec) = view.proposals.iter().find(|p| p.round == round)
    {
        return Some(rec);
    }
    view.proposals
        .iter()
        .find(|p| p.accepted_by.is_some())
        .or_else(|| view.proposals.last())
}

fn format_fee_band(band: FeeBand) -> String {
    format!(
        "{} ~ {}",
        format_won(band.min_won.get()),
        format_won(band.max_won.get())
    )
}

fn format_proposal_slot(rec: &ProposalRecord) -> String {
    let days = ["월", "화", "수", "목", "금", "토", "일"];
    let day = days[usize::from(rec.terms.slot_index / 24) % 7];
    let hour = rec.terms.slot_index % 24;
    let modality = match rec.terms.modality {
        Modality::Online => "온라인",
        Modality::InPerson => "대면",
        Modality::Hybrid => "온·오프라인 병행",
    };
    format!(
        "매주 {day}요일 {hour:02}:00 · {}분 · {modality}",
        rec.terms.duration_minutes
    )
}

fn format_unix_utc(ts: UnixSeconds) -> String {
    OffsetDateTime::from_unix_timestamp(ts.0)
        .map(|dt| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02} UTC",
                dt.year(),
                u8::from(dt.month()),
                dt.day(),
                dt.hour(),
                dt.minute()
            )
        })
        .unwrap_or_else(|_| "24시간 유효".to_owned())
}

fn side_label(side: Side) -> &'static str {
    match side {
        Side::Seeker => "학습자·학부모",
        Side::Tutor => "튜터",
    }
}

fn fit_tier_label(tier: FitTier) -> &'static str {
    match tier {
        FitTier::StrongFit => "매우 높은 적합도 (StrongFit)",
        FitTier::GoodFit => "높은 적합도 (GoodFit)",
        FitTier::PartialFit => "부분 적합 (PartialFit)",
        FitTier::NoFit => "조건 불일치 (NoFit)",
    }
}

fn curriculum_fit_label(band: CurriculumFitBand) -> &'static str {
    match band {
        CurriculumFitBand::Strong => "매우 적합",
        CurriculumFitBand::Good => "적합",
        CurriculumFitBand::Partial => "보통",
        CurriculumFitBand::NoMatch => "불일치",
    }
}

fn affiliation_label(open_edu_affiliated: bool) -> &'static str {
    if open_edu_affiliated {
        "오픈에듀 소속 튜터 (가산점 0점)"
    } else {
        "독립 튜터 (동일 공개 공식)"
    }
}

fn verification_level_label(level: &VerificationLevel) -> String {
    match level {
        VerificationLevel::SelfDeclared => "자가 입력 (SELF_DECLARED)".to_owned(),
        VerificationLevel::Verified(checks) => {
            if checks.is_empty() {
                "간편인증 검증 (VERIFIED)".to_owned()
            } else {
                let labels: Vec<&'static str> =
                    level.check_names().into_iter().map(check_name_ko).collect();
                format!("간편인증 검증 ({})", labels.join(" · "))
            }
        }
    }
}

fn check_name_ko(raw: &str) -> &'static str {
    match raw {
        "identity" => "간편인증 본인 확인",
        "business_registration" => "국세청 사업자등록 상태",
        "personal_tutor_registration" => "교육청 개인과외교습자 등록",
        _ => "자격 확인",
    }
}

fn failed_check_label(kind: CheckKind) -> &'static str {
    match kind {
        CheckKind::Identity => "본인 확인 필요",
        CheckKind::BusinessRegistration => "사업자등록 확인 필요",
        CheckKind::PersonalTutorRegistration => "개인과외교습자 등록 확인 필요",
    }
}

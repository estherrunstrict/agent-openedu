use engine::{
    MatchReport, Modality, SeekerConstraints, TutorConstraints, VerificationLevel, evaluate_match,
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::rooms::seal::{RoomKey, generate_participant_token};
use crate::rooms::state::{RoomEvent, RoomSnapshot, RoomStatus, Side, transition};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedRoom {
    pub room_id: Uuid,
    pub seeker_token: String,
    pub tutor_token: String,
    pub room_key_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomView {
    pub room_id: Uuid,
    pub status: RoomStatus,
    pub proposal_round: i32,
    pub seeker_consented: bool,
    pub tutor_consented: bool,
    pub match_report: Option<MatchReport>,
}

#[derive(Clone)]
pub struct RoomStore {
    pool: PgPool,
    deposit_required: bool,
}

impl RoomStore {
    pub fn new(pool: PgPool, deposit_required: bool) -> Self {
        Self {
            pool,
            deposit_required,
        }
    }

    pub async fn create_room(
        &self,
        tutor_id: Option<Uuid>,
        level: VerificationLevel,
    ) -> Result<CreatedRoom, String> {
        let room_id = Uuid::new_v4();
        let key = RoomKey::generate();
        let key_check = key.key_check();
        let (seeker_token, seeker_hash) = generate_participant_token();
        let (tutor_token, tutor_hash) = generate_participant_token();
        let level_json = serde_json::to_value(&level).map_err(|e| e.to_string())?;

        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx::query(
            "INSERT INTO match_rooms (id, tutor_id, status, verification_level, key_check)
             VALUES ($1, $2, 'created', $3, $4)",
        )
        .bind(room_id)
        .bind(tutor_id)
        .bind(level_json)
        .bind(key_check.as_slice())
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query(
            "INSERT INTO room_parties (room_id, side, token_hash) VALUES ($1, 'seeker', $2), ($1, 'tutor', $3)",
        )
        .bind(room_id)
        .bind(seeker_hash.as_slice())
        .bind(tutor_hash.as_slice())
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query(
            "INSERT INTO room_events (room_id, event_kind, actor_side) VALUES ($1, 'room_created', 'system')",
        )
        .bind(room_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;

        Ok(CreatedRoom {
            room_id,
            seeker_token,
            tutor_token,
            room_key_hex: key.as_bytes().iter().map(|b| format!("{b:02x}")).collect(),
        })
    }

    pub async fn get_room(&self, room_id: Uuid) -> Result<Option<RoomView>, String> {
        let row = sqlx::query(
            "SELECT status, proposal_round, seeker_consented, tutor_consented, match_report_json
             FROM match_rooms WHERE id = $1",
        )
        .bind(room_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        let Some(row) = row else {
            return Ok(None);
        };
        let status_s: String = row.get("status");
        let report_val: Option<serde_json::Value> = row.get("match_report_json");
        let match_report = report_val.and_then(|v| serde_json::from_value(v).ok());

        Ok(Some(RoomView {
            room_id,
            status: RoomStatus::parse(&status_s).ok_or("unknown room status")?,
            proposal_round: row.get("proposal_round"),
            seeker_consented: row.get("seeker_consented"),
            tutor_consented: row.get("tutor_consented"),
            match_report,
        }))
    }

    pub async fn submit_seeker(
        &self,
        room_id: Uuid,
        key: &RoomKey,
        level: VerificationLevel,
        constraints: &SeekerConstraints,
    ) -> Result<RoomStatus, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        let row = sqlx::query(
            "SELECT status, verification_level, key_check, proposal_round, seeker_consented, tutor_consented
             FROM match_rooms WHERE id = $1 FOR UPDATE",
        )
        .bind(room_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "room not found".to_string())?;

        let key_check: Vec<u8> = row.get("key_check");
        if !key.verify_key_check(&key_check) {
            return Err("invalid room key".to_string());
        }
        let status_s: String = row.get("status");
        let status = RoomStatus::parse(&status_s).ok_or("bad status")?;
        let stored_level: VerificationLevel =
            serde_json::from_value(row.get("verification_level")).map_err(|e| e.to_string())?;

        let snapshot = RoomSnapshot {
            status,
            verification_level: stored_level,
            proposal_round: row.get("proposal_round"),
            seeker_consented: row.get("seeker_consented"),
            tutor_consented: row.get("tutor_consented"),
            deposit_required: self.deposit_required,
        };
        let next =
            transition(&snapshot, &RoomEvent::FirstSubmit { level }).map_err(|e| e.to_string())?;

        let aad = format!("{room_id}:seeker");
        let (nonce, ct) = key.seal_json(aad.as_bytes(), constraints)?;

        sqlx::query(
            "INSERT INTO sealed_inputs (room_id, side, nonce, ciphertext) VALUES ($1, 'seeker', $2, $3)",
        )
        .bind(room_id)
        .bind(nonce.as_slice())
        .bind(ct.as_slice())
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query(
            "UPDATE room_parties SET submitted = true WHERE room_id = $1 AND side = 'seeker'",
        )
        .bind(room_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query("UPDATE match_rooms SET status = $2, updated_at = now() WHERE id = $1")
            .bind(room_id)
            .bind(next.next_status.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;

        sqlx::query(
            "INSERT INTO room_events (room_id, event_kind, actor_side) VALUES ($1, 'first_submitted', 'seeker')",
        )
        .bind(room_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(next.next_status)
    }

    pub async fn submit_tutor(
        &self,
        room_id: Uuid,
        key: &RoomKey,
        level: VerificationLevel,
        constraints: &TutorConstraints,
    ) -> Result<(RoomStatus, MatchReport), String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        let row = sqlx::query(
            "SELECT status, verification_level, key_check, proposal_round, seeker_consented, tutor_consented
             FROM match_rooms WHERE id = $1 FOR UPDATE",
        )
        .bind(room_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "room not found".to_string())?;

        let key_check: Vec<u8> = row.get("key_check");
        if !key.verify_key_check(&key_check) {
            return Err("invalid room key".to_string());
        }
        let status_s: String = row.get("status");
        let status = RoomStatus::parse(&status_s).ok_or("bad status")?;
        let stored_level: VerificationLevel =
            serde_json::from_value(row.get("verification_level")).map_err(|e| e.to_string())?;

        let snapshot = RoomSnapshot {
            status,
            verification_level: stored_level,
            proposal_round: row.get("proposal_round"),
            seeker_consented: row.get("seeker_consented"),
            tutor_consented: row.get("tutor_consented"),
            deposit_required: self.deposit_required,
        };
        let next =
            transition(&snapshot, &RoomEvent::SecondSubmit { level }).map_err(|e| e.to_string())?;

        let seeker_row = sqlx::query(
            "SELECT nonce, ciphertext FROM sealed_inputs WHERE room_id = $1 AND side = 'seeker'",
        )
        .bind(room_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        let s_nonce: Vec<u8> = seeker_row.get("nonce");
        let s_ct: Vec<u8> = seeker_row.get("ciphertext");
        let seeker_aad = format!("{room_id}:seeker");
        let seeker: SeekerConstraints = key.open_json(seeker_aad.as_bytes(), &s_nonce, &s_ct)?;

        let outcome = evaluate_match(&seeker, constraints).map_err(|e| e.to_string())?;
        let report_json = serde_json::to_value(&outcome.report).map_err(|e| e.to_string())?;

        let tutor_aad = format!("{room_id}:tutor");
        let (t_nonce, t_ct) = key.seal_json(tutor_aad.as_bytes(), constraints)?;

        sqlx::query(
            "INSERT INTO sealed_inputs (room_id, side, nonce, ciphertext) VALUES ($1, 'tutor', $2, $3)",
        )
        .bind(room_id)
        .bind(t_nonce.as_slice())
        .bind(t_ct.as_slice())
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query(
            "UPDATE room_parties SET submitted = true WHERE room_id = $1 AND side = 'tutor'",
        )
        .bind(room_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query(
            "UPDATE match_rooms SET status = $2, match_report_json = $3, updated_at = now() WHERE id = $1",
        )
        .bind(room_id)
        .bind(next.next_status.as_str())
        .bind(report_json)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query(
            "INSERT INTO room_events (room_id, event_kind, actor_side) VALUES ($1, 'second_submitted', 'tutor')",
        )
        .bind(room_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;
        Ok((next.next_status, outcome.report))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn propose_round(
        &self,
        room_id: Uuid,
        proposer: Side,
        slot_label: &str,
        duration_minutes: i32,
        modality: Modality,
        proposed_fee_won: i64,
    ) -> Result<i32, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        let row = sqlx::query(
            "SELECT status, verification_level, proposal_round, seeker_consented, tutor_consented
             FROM match_rooms WHERE id = $1 FOR UPDATE",
        )
        .bind(room_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "room not found".to_string())?;

        let status = RoomStatus::parse(&row.get::<String, _>("status")).ok_or("bad status")?;
        let level: VerificationLevel =
            serde_json::from_value(row.get("verification_level")).map_err(|e| e.to_string())?;
        let round: i32 = row.get("proposal_round");
        let snapshot = RoomSnapshot {
            status,
            verification_level: level,
            proposal_round: round,
            seeker_consented: row.get("seeker_consented"),
            tutor_consented: row.get("tutor_consented"),
            deposit_required: self.deposit_required,
        };
        transition(&snapshot, &RoomEvent::ProposeRound).map_err(|e| e.to_string())?;

        let next_round = round + 1;
        let modality_s = match modality {
            Modality::Online => "online",
            Modality::InPerson => "in_person",
            Modality::Hybrid => "hybrid",
        };

        sqlx::query(
            "INSERT INTO proposal_rounds (id, room_id, round_num, proposer, slot_label, duration_minutes, modality, proposed_fee_won, status)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'proposed')",
        )
        .bind(Uuid::new_v4())
        .bind(room_id)
        .bind(next_round)
        .bind(proposer.as_str())
        .bind(slot_label)
        .bind(duration_minutes)
        .bind(modality_s)
        .bind(proposed_fee_won)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query("UPDATE match_rooms SET proposal_round = $2, updated_at = now() WHERE id = $1")
            .bind(room_id)
            .bind(next_round)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(next_round)
    }

    pub async fn accept_proposal(&self, room_id: Uuid) -> Result<RoomStatus, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        let row = sqlx::query(
            "SELECT status, verification_level, proposal_round, seeker_consented, tutor_consented
             FROM match_rooms WHERE id = $1 FOR UPDATE",
        )
        .bind(room_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "room not found".to_string())?;

        let status = RoomStatus::parse(&row.get::<String, _>("status")).ok_or("bad status")?;
        let level: VerificationLevel =
            serde_json::from_value(row.get("verification_level")).map_err(|e| e.to_string())?;
        let snapshot = RoomSnapshot {
            status,
            verification_level: level,
            proposal_round: row.get("proposal_round"),
            seeker_consented: row.get("seeker_consented"),
            tutor_consented: row.get("tutor_consented"),
            deposit_required: self.deposit_required,
        };
        let next = transition(&snapshot, &RoomEvent::AcceptProposal).map_err(|e| e.to_string())?;

        sqlx::query("UPDATE match_rooms SET status = $2, updated_at = now() WHERE id = $1")
            .bind(room_id)
            .bind(next.next_status.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(next.next_status)
    }

    pub async fn record_consent(&self, room_id: Uuid, side: Side) -> Result<RoomStatus, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        let row = sqlx::query(
            "SELECT status, verification_level, proposal_round, seeker_consented, tutor_consented
             FROM match_rooms WHERE id = $1 FOR UPDATE",
        )
        .bind(room_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "room not found".to_string())?;

        let status = RoomStatus::parse(&row.get::<String, _>("status")).ok_or("bad status")?;
        let level: VerificationLevel =
            serde_json::from_value(row.get("verification_level")).map_err(|e| e.to_string())?;
        let seeker_consented = row.get::<bool, _>("seeker_consented") || side == Side::Seeker;
        let tutor_consented = row.get::<bool, _>("tutor_consented") || side == Side::Tutor;

        let snapshot = RoomSnapshot {
            status,
            verification_level: level,
            proposal_round: row.get("proposal_round"),
            seeker_consented: row.get("seeker_consented"),
            tutor_consented: row.get("tutor_consented"),
            deposit_required: self.deposit_required,
        };
        let next =
            transition(&snapshot, &RoomEvent::HumanConsent { side }).map_err(|e| e.to_string())?;

        sqlx::query(
            "UPDATE match_rooms
             SET status = $2, seeker_consented = $3, tutor_consented = $4, updated_at = now()
             WHERE id = $1",
        )
        .bind(room_id)
        .bind(next.next_status.as_str())
        .bind(seeker_consented)
        .bind(tutor_consented)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query("UPDATE room_parties SET consented = true WHERE room_id = $1 AND side = $2")
            .bind(room_id)
            .bind(side.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;

        if next.delete_sealed_inputs {
            sqlx::query("DELETE FROM sealed_inputs WHERE room_id = $1")
                .bind(room_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }

        sqlx::query(
            "INSERT INTO room_events (room_id, event_kind, actor_side) VALUES ($1, 'human_consented', $2)",
        )
        .bind(room_id)
        .bind(side.as_str())
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(next.next_status)
    }

    pub async fn expire_stale_rooms(&self) -> Result<u64, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE match_rooms
             SET status = 'expired', updated_at = now()
             WHERE status NOT IN ('connected', 'declined', 'expired') AND expires_at <= now()
             RETURNING id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        let count = ids.len() as u64;
        if !ids.is_empty() {
            sqlx::query("DELETE FROM sealed_inputs WHERE room_id = ANY($1)")
                .bind(&ids)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(count)
    }
}

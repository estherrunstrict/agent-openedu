use engine::{Modality, PublicTutorCard, RankedCandidate, SearchQuery, rank_candidates};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(Clone)]
pub struct DirectoryStore {
    pool: PgPool,
}

impl DirectoryStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn upsert_tutor_card(
        &self,
        tutor_id: Uuid,
        display_label: &str,
        api_key_seed: &str,
        card: &PublicTutorCard,
    ) -> Result<(), String> {
        let card_json = serde_json::to_value(card).map_err(|e| e.to_string())?;
        let key_hash = Sha256::digest(api_key_seed.as_bytes());
        let modality_s = match card.modality {
            Modality::Online => "online",
            Modality::InPerson => "in_person",
            Modality::Hybrid => "hybrid",
        };
        let district_json = serde_json::to_value(card.district_band).map_err(|e| e.to_string())?;
        let district_s = district_json.as_str().unwrap_or("any_online");

        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx::query(
            "INSERT INTO agent_principals (id, role, api_key_hash)
             VALUES ($1, 'tutor', $2)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(tutor_id)
        .bind(key_hash.as_slice())
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query(
            "INSERT INTO tutor_cards
             (tutor_id, display_label, card_json, fee_band_min_won, fee_band_max_won, modality, district_band, open_edu_affiliated, verification_badge, active)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, true)
             ON CONFLICT (tutor_id) DO UPDATE SET
               display_label = EXCLUDED.display_label,
               card_json = EXCLUDED.card_json,
               fee_band_min_won = EXCLUDED.fee_band_min_won,
               fee_band_max_won = EXCLUDED.fee_band_max_won,
               modality = EXCLUDED.modality,
               district_band = EXCLUDED.district_band,
               open_edu_affiliated = EXCLUDED.open_edu_affiliated,
               verification_badge = EXCLUDED.verification_badge,
               active = true,
               updated_at = now()",
        )
        .bind(tutor_id)
        .bind(display_label)
        .bind(card_json)
        .bind(card.fee_band.min_won.value())
        .bind(card.fee_band.max_won.value())
        .bind(modality_s)
        .bind(district_s)
        .bind(card.open_edu_affiliated)
        .bind(&card.verification_badge)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn pause_tutor_card(&self, tutor_id: Uuid) -> Result<(), String> {
        sqlx::query(
            "UPDATE tutor_cards SET active = false, updated_at = now() WHERE tutor_id = $1",
        )
        .bind(tutor_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn search_tutors(&self, query: &SearchQuery) -> Result<Vec<RankedCandidate>, String> {
        let rows = sqlx::query(
            "SELECT tutor_id, card_json FROM tutor_cards WHERE active = true ORDER BY tutor_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        let mut cards = Vec::with_capacity(rows.len());
        for row in rows {
            let id: Uuid = row.get("tutor_id");
            let val: serde_json::Value = row.get("card_json");
            let card: PublicTutorCard = serde_json::from_value(val).map_err(|e| e.to_string())?;
            cards.push((id.to_string(), card));
        }

        Ok(rank_candidates(query, &cards))
    }
}

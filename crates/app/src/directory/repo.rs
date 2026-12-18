use engine::{
    AvailabilityDensity, DiscoveryQuery, DistrictBand, IndexedTutorCard, Modality, PublicTutorCard,
    VerificationBadge, rank_candidates,
};
use serde_json::{Map, Value};
use sqlx::types::Json;
use sqlx::{PgPool, Postgres, QueryBuilder, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{
    CardMode, DirectoryError, MAX_SEARCH_LIMIT, PrincipalRole, PrincipalStatus,
    RegisteredPrincipal, SearchCursor, SearchPage, SeedSummary, SeedTutorEntry,
    availability_density_as_str, deterministic_seed_api_key_hash, district_band_as_str,
    hash_api_key, validate_agent_card_url, validate_public_card, validate_raw_card_json,
};

const SEED_BATCH_SIZE: usize = 1000;

#[derive(Debug, Clone)]
pub struct DirectoryStore {
    pool: PgPool,
}

impl DirectoryStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn register_principal(
        &self,
        id: Uuid,
        role: PrincipalRole,
        api_key: &str,
        card_mode: CardMode,
        agent_card_url: Option<&str>,
    ) -> Result<RegisteredPrincipal, DirectoryError> {
        validate_agent_card_url(agent_card_url)?;
        let api_key_hash = hash_api_key(api_key);

        let row = sqlx::query(
            r#"
            INSERT INTO agent_principals (id, role, api_key_hash, agent_card_url, card_mode, status)
            VALUES ($1, $2, $3, $4, $5, 'active')
            ON CONFLICT (id) DO UPDATE
            SET role = EXCLUDED.role,
                api_key_hash = EXCLUDED.api_key_hash,
                agent_card_url = EXCLUDED.agent_card_url,
                card_mode = EXCLUDED.card_mode,
                status = 'active'
            RETURNING id, role, card_mode, agent_card_url, status, created_at
            "#,
        )
        .bind(id)
        .bind(role.as_str())
        .bind(api_key_hash.as_slice())
        .bind(agent_card_url)
        .bind(card_mode.as_str())
        .fetch_one(&self.pool)
        .await?;

        let role_str: String = row.try_get("role")?;
        let mode_str: String = row.try_get("card_mode")?;
        let status_str: String = row.try_get("status")?;
        let created_at: OffsetDateTime = row.try_get("created_at")?;

        Ok(RegisteredPrincipal {
            id: row.try_get("id")?,
            role: PrincipalRole::parse(&role_str)?,
            card_mode: CardMode::parse(&mode_str)?,
            agent_card_url: row.try_get("agent_card_url")?,
            status: PrincipalStatus::parse(&status_str)?,
            created_at,
        })
    }

    pub async fn upsert_tutor_card_raw(
        &self,
        tutor_id: Uuid,
        raw_card: &Value,
        verification_badge: VerificationBadge,
    ) -> Result<PublicTutorCard, DirectoryError> {
        let card = validate_raw_card_json(raw_card)?;
        self.upsert_tutor_card(tutor_id, &card, verification_badge)
            .await?;
        Ok(card)
    }

    pub async fn upsert_tutor_card(
        &self,
        tutor_id: Uuid,
        card: &PublicTutorCard,
        verification_badge: VerificationBadge,
    ) -> Result<(), DirectoryError> {
        let canonical = validate_public_card(card)?;

        let role: Option<String> =
            sqlx::query_scalar("SELECT role FROM agent_principals WHERE id = $1")
                .bind(tutor_id)
                .fetch_optional(&self.pool)
                .await?;
        match role.as_deref() {
            Some("tutor") => {}
            Some(_) => {
                return Err(DirectoryError::PrincipalNotTutor {
                    principal_id: tutor_id,
                });
            }
            None => return Err(DirectoryError::NotFound { tutor_id }),
        }

        sqlx::query(
            r#"
            INSERT INTO tutor_cards (
                tutor_id,
                card_json,
                fee_band_min_won,
                fee_band_max_won,
                modality,
                district_band,
                open_edu_affiliated,
                verification_badge,
                active,
                updated_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, true, now())
            ON CONFLICT (tutor_id) DO UPDATE
            SET card_json = EXCLUDED.card_json,
                fee_band_min_won = EXCLUDED.fee_band_min_won,
                fee_band_max_won = EXCLUDED.fee_band_max_won,
                modality = EXCLUDED.modality,
                district_band = EXCLUDED.district_band,
                open_edu_affiliated = EXCLUDED.open_edu_affiliated,
                verification_badge = EXCLUDED.verification_badge,
                active = true,
                updated_at = now()
            "#,
        )
        .bind(tutor_id)
        .bind(Json(&canonical))
        .bind(canonical.fee_band.min_won.get())
        .bind(canonical.fee_band.max_won.get())
        .bind(canonical.modality.to_string())
        .bind(district_band_as_str(canonical.district_band))
        .bind(canonical.open_edu_affiliated)
        .bind(verification_badge.to_string())
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn pause_tutor_card(&self, tutor_id: Uuid) -> Result<bool, DirectoryError> {
        let result = sqlx::query(
            r#"
            UPDATE tutor_cards
            SET active = false, updated_at = now()
            WHERE tutor_id = $1
            "#,
        )
        .bind(tutor_id)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    pub async fn search_tutors(
        &self,
        query: &DiscoveryQuery,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<SearchPage, DirectoryError> {
        if limit == 0 || limit > MAX_SEARCH_LIMIT {
            return Err(DirectoryError::InvalidLimit {
                limit,
                max: MAX_SEARCH_LIMIT,
            });
        }
        let parsed_cursor = cursor.map(SearchCursor::parse).transpose()?;

        if query.modality == Some(Modality::InPerson)
            && query.district_band == Some(DistrictBand::OnlineOnly)
        {
            return Ok(SearchPage {
                candidates: Vec::new(),
                next_cursor: None,
                total_matched: 0,
            });
        }

        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT tutor_id, card_json, verification_badge FROM tutor_cards WHERE active = true",
        );

        match query.modality {
            Some(Modality::Online) => {
                qb.push(" AND modality IN ('online', 'hybrid')");
            }
            Some(Modality::InPerson) => {
                qb.push(" AND modality IN ('in_person', 'hybrid')");
            }
            Some(Modality::Hybrid) | None => {}
        }

        if let Some(district) = query.district_band {
            qb.push(" AND district_band = ");
            qb.push_bind(district_band_as_str(district));
        }

        if let Some(max_won) = query.max_fee_band_won {
            qb.push(" AND fee_band_min_won <= ");
            qb.push_bind(max_won.get());
        }

        if query.verified_only {
            qb.push(" AND verification_badge = 'verified'");
        }

        let mut containment = Map::new();
        if let Some(track) = query.goal_track {
            containment.insert(
                "supported_tracks".to_string(),
                Value::Array(vec![Value::String(track.to_string())]),
            );
        }
        if let Some(age_band) = query.age_band {
            let age_val =
                serde_json::to_value(age_band).map_err(|err| DirectoryError::InvalidCard {
                    reason: err.to_string(),
                })?;
            containment.insert(
                "supported_age_bands".to_string(),
                Value::Array(vec![age_val]),
            );
        }
        if !containment.is_empty() {
            qb.push(" AND card_json @> ");
            qb.push_bind(Json(Value::Object(containment)));
        }

        if let Some(min_density) = query.min_density
            && min_density > AvailabilityDensity::None
        {
            let allowed: Vec<&'static str> = [
                AvailabilityDensity::Limited,
                AvailabilityDensity::Moderate,
                AvailabilityDensity::Open,
                AvailabilityDensity::Wide,
            ]
            .into_iter()
            .filter(|&d| d >= min_density)
            .map(availability_density_as_str)
            .collect();
            qb.push(" AND card_json->>'availability_density' = ANY(");
            qb.push_bind(allowed);
            qb.push(")");
        }

        let rows = qb.build().fetch_all(&self.pool).await?;

        let mut indexed = Vec::with_capacity(rows.len());
        for row in rows {
            let tutor_id: Uuid = row.try_get("tutor_id")?;
            let card: Json<PublicTutorCard> = row.try_get("card_json")?;
            let badge_str: String = row.try_get("verification_badge")?;
            let verification_badge = parse_verification_badge(&badge_str)?;
            indexed.push(IndexedTutorCard {
                tutor_id: tutor_id.to_string(),
                card: card.0,
                verification_badge,
            });
        }

        let ranked = rank_candidates(query, &indexed);
        let total_matched = ranked.len();

        let cursor_id_str = parsed_cursor.map(|c| c.tutor_id.to_string());
        let mut after_cursor = ranked.into_iter().filter(|candidate| {
            let Some(cur) = parsed_cursor else {
                return true;
            };
            let cur_id = cursor_id_str.as_deref().unwrap_or_default();
            candidate.score < cur.score
                || (candidate.score == cur.score && candidate.tutor_id.as_str() > cur_id)
        });

        let mut page_items: Vec<_> = after_cursor.by_ref().take(limit + 1).collect();
        let has_more = page_items.len() > limit;
        if has_more {
            page_items.truncate(limit);
        }

        let next_cursor = if has_more {
            page_items.last().and_then(|last| {
                Uuid::parse_str(&last.tutor_id)
                    .ok()
                    .map(|id| SearchCursor::new(last.score, id).encode())
            })
        } else {
            None
        };

        Ok(SearchPage {
            candidates: page_items,
            next_cursor,
            total_matched,
        })
    }

    pub async fn seed_bulk(
        &self,
        entries: &[SeedTutorEntry],
    ) -> Result<SeedSummary, DirectoryError> {
        let mut validated = Vec::with_capacity(entries.len());
        for entry in entries {
            validate_agent_card_url(entry.agent_card_url.as_deref())?;
            let card = validate_public_card(&entry.card)?;
            validated.push((entry, card));
        }

        let mut tx = self.pool.begin().await?;

        for chunk in validated.chunks(SEED_BATCH_SIZE) {
            let n = chunk.len();
            let mut ids = Vec::with_capacity(n);
            let mut key_hashes = Vec::with_capacity(n);
            let mut card_urls: Vec<Option<String>> = Vec::with_capacity(n);
            let mut card_modes = Vec::with_capacity(n);
            let mut cards_json = Vec::with_capacity(n);
            let mut fee_mins = Vec::with_capacity(n);
            let mut fee_maxs = Vec::with_capacity(n);
            let mut modalities = Vec::with_capacity(n);
            let mut districts = Vec::with_capacity(n);
            let mut affiliated = Vec::with_capacity(n);
            let mut badges = Vec::with_capacity(n);

            for (entry, card) in chunk {
                ids.push(entry.tutor_id);
                key_hashes.push(deterministic_seed_api_key_hash(entry.tutor_id).to_vec());
                card_urls.push(entry.agent_card_url.clone());
                card_modes.push(entry.card_mode.as_str().to_string());
                cards_json.push(Json(card.clone()));
                fee_mins.push(card.fee_band.min_won.get());
                fee_maxs.push(card.fee_band.max_won.get());
                modalities.push(card.modality.to_string());
                districts.push(district_band_as_str(card.district_band).to_string());
                affiliated.push(card.open_edu_affiliated);
                badges.push(entry.verification_badge.to_string());
            }

            sqlx::query(
                r#"
                INSERT INTO agent_principals (id, role, api_key_hash, agent_card_url, card_mode, status)
                SELECT id, 'tutor', api_key_hash, agent_card_url, card_mode, 'active'
                FROM UNNEST($1::uuid[], $2::bytea[], $3::text[], $4::text[])
                    AS t(id, api_key_hash, agent_card_url, card_mode)
                ON CONFLICT (id) DO UPDATE
                SET role = 'tutor',
                    agent_card_url = EXCLUDED.agent_card_url,
                    card_mode = EXCLUDED.card_mode,
                    status = 'active'
                "#,
            )
            .bind(&ids)
            .bind(&key_hashes)
            .bind(&card_urls)
            .bind(&card_modes)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                INSERT INTO tutor_cards (
                    tutor_id,
                    card_json,
                    fee_band_min_won,
                    fee_band_max_won,
                    modality,
                    district_band,
                    open_edu_affiliated,
                    verification_badge,
                    active,
                    updated_at
                )
                SELECT
                    tutor_id,
                    card_json,
                    fee_band_min_won,
                    fee_band_max_won,
                    modality,
                    district_band,
                    open_edu_affiliated,
                    verification_badge,
                    true,
                    now()
                FROM UNNEST(
                    $1::uuid[],
                    $2::jsonb[],
                    $3::bigint[],
                    $4::bigint[],
                    $5::text[],
                    $6::text[],
                    $7::boolean[],
                    $8::text[]
                ) AS t(
                    tutor_id,
                    card_json,
                    fee_band_min_won,
                    fee_band_max_won,
                    modality,
                    district_band,
                    open_edu_affiliated,
                    verification_badge
                )
                ON CONFLICT (tutor_id) DO UPDATE
                SET card_json = EXCLUDED.card_json,
                    fee_band_min_won = EXCLUDED.fee_band_min_won,
                    fee_band_max_won = EXCLUDED.fee_band_max_won,
                    modality = EXCLUDED.modality,
                    district_band = EXCLUDED.district_band,
                    open_edu_affiliated = EXCLUDED.open_edu_affiliated,
                    verification_badge = EXCLUDED.verification_badge,
                    active = true,
                    updated_at = now()
                "#,
            )
            .bind(&ids)
            .bind(&cards_json)
            .bind(&fee_mins)
            .bind(&fee_maxs)
            .bind(&modalities)
            .bind(&districts)
            .bind(&affiliated)
            .bind(&badges)
            .execute(&mut *tx)
            .await?;
        }

        let total_active_cards: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tutor_cards WHERE active = true")
                .fetch_one(&mut *tx)
                .await?;

        tx.commit().await?;

        Ok(SeedSummary {
            processed: validated.len(),
            total_active_cards,
        })
    }
}

fn parse_verification_badge(raw: &str) -> Result<VerificationBadge, DirectoryError> {
    match raw {
        "self_declared" => Ok(VerificationBadge::SelfDeclared),
        "verified" => Ok(VerificationBadge::Verified),
        other => Err(DirectoryError::InvalidCard {
            reason: format!("unknown verification_badge in database: {other}"),
        }),
    }
}

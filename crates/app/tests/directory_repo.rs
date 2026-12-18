use app::directory::{CardMode, DirectoryError, DirectoryStore, PrincipalRole, parse_seed_entries};
use engine::{
    AgeBand, AvailabilityDensity, CheckKind, DiscoveryQuery, DistrictBand, FeeBand, GoalTrack,
    LearnerArchetype, Modality, PublicTutorCard, TutorArchetype, VerificationBadge, Won,
};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

fn sample_card(open_edu_affiliated: bool) -> PublicTutorCard {
    PublicTutorCard {
        tutor_archetype: TutorArchetype::TypeAWarm,
        supported_tracks: vec![GoalTrack::FluencyFirst, GoalTrack::BusinessConversation],
        supported_age_bands: vec![AgeBand::AdultExec, AgeBand::High],
        modality: Modality::Online,
        district_band: DistrictBand::GangnamSeocho,
        fee_band: FeeBand {
            min_won: Won::new(60_000).unwrap(),
            max_won: Won::new(80_000).unwrap(),
        },
        availability_density: AvailabilityDensity::Open,
        open_edu_affiliated,
        verification_checked: vec![CheckKind::Identity],
    }
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn app_boundary_rejects_forbidden_pii_and_writes_zero_rows(pool: PgPool) {
    let store = DirectoryStore::new(pool.clone());
    let tutor_id = Uuid::new_v4();
    store
        .register_principal(
            tutor_id,
            PrincipalRole::Tutor,
            "secret-tutor-key-1",
            CardMode::Hosted,
            None,
        )
        .await
        .unwrap();

    let mut base = serde_json::to_value(sample_card(false)).unwrap();
    for forbidden_key in ["min_floor_won", "phone", "email", "kakao_id"] {
        let mut payload = base.clone();
        payload
            .as_object_mut()
            .unwrap()
            .insert(forbidden_key.to_string(), json!("redacted-test"));
        let err = store
            .upsert_tutor_card_raw(tutor_id, &payload, VerificationBadge::SelfDeclared)
            .await
            .unwrap_err();
        assert!(
            matches!(err, DirectoryError::ForbiddenPii { .. }),
            "expected ForbiddenPii for key {forbidden_key}, got {err:?}"
        );
    }

    let mut nested = base.clone();
    nested
        .as_object_mut()
        .unwrap()
        .insert("extra".to_string(), json!({ "phone": "010-1234-5678" }));
    let err = store
        .upsert_tutor_card_raw(tutor_id, &nested, VerificationBadge::SelfDeclared)
        .await
        .unwrap_err();
    assert!(matches!(err, DirectoryError::ForbiddenPii { .. }));

    base.as_object_mut()
        .unwrap()
        .insert("unknown_note".to_string(), json!("010-9876-5432"));
    let err = store
        .upsert_tutor_card_raw(tutor_id, &base, VerificationBadge::SelfDeclared)
        .await
        .unwrap_err();
    assert!(matches!(err, DirectoryError::ForbiddenPattern { .. }));

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tutor_cards")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "rejected payloads must never persist any row");
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn database_check_constraints_reject_raw_sql_pii_and_unbanded_fees(pool: PgPool) {
    let store = DirectoryStore::new(pool.clone());
    let tutor_id = Uuid::new_v4();
    store
        .register_principal(
            tutor_id,
            PrincipalRole::Tutor,
            "secret-tutor-key-2",
            CardMode::Hosted,
            None,
        )
        .await
        .unwrap();

    let bad_payloads = [
        json!({ "min_floor_won": 55000 }),
        json!({ "phone": "010-1111-2222" }),
        json!({ "email": "tutor@example.invalid" }),
        json!({ "kakao_id": "secret_id" }),
        json!({ "nested": { "min_floor_won": 55000 } }),
        json!({ "note": "reach me at 010-2222-3333" }),
    ];

    for payload in bad_payloads {
        let err = sqlx::query(
            r#"
            INSERT INTO tutor_cards (
                tutor_id, card_json, fee_band_min_won, fee_band_max_won,
                modality, district_band, open_edu_affiliated, verification_badge
            )
            VALUES ($1, $2, 60000, 80000, 'online', 'gangnam_seocho', false, 'self_declared')
            "#,
        )
        .bind(tutor_id)
        .bind(sqlx::types::Json(&payload))
        .execute(&pool)
        .await
        .unwrap_err();
        let db_err = err.as_database_error().expect("expected postgres error");
        assert_eq!(db_err.code().as_deref(), Some("23514"));
    }

    let unbanded_err = sqlx::query(
        r#"
        INSERT INTO tutor_cards (
            tutor_id, card_json, fee_band_min_won, fee_band_max_won,
            modality, district_band, open_edu_affiliated, verification_badge
        )
        VALUES ($1, $2, 55000, 75000, 'online', 'gangnam_seocho', false, 'self_declared')
        "#,
    )
    .bind(tutor_id)
    .bind(sqlx::types::Json(sample_card(false)))
    .execute(&pool)
    .await
    .unwrap_err();
    assert_eq!(
        unbanded_err
            .as_database_error()
            .and_then(|e| e.code())
            .as_deref(),
        Some("23514")
    );
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn principal_registration_hashes_api_key_with_sha256(pool: PgPool) {
    let store = DirectoryStore::new(pool.clone());
    let tutor_id = Uuid::new_v4();
    let plaintext = "never-store-this-plaintext-api-key";

    store
        .register_principal(
            tutor_id,
            PrincipalRole::Tutor,
            plaintext,
            CardMode::FederatedA2a,
            Some("https://tutor.example.invalid/.well-known/agent-card.json"),
        )
        .await
        .unwrap();

    let stored_hash: Vec<u8> =
        sqlx::query_scalar("SELECT api_key_hash FROM agent_principals WHERE id = $1")
            .bind(tutor_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_hash.len(), 32);
    assert_ne!(stored_hash.as_slice(), plaintext.as_bytes());
    assert_eq!(
        stored_hash.as_slice(),
        app::directory::hash_api_key(plaintext).as_slice()
    );
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn upsert_is_idempotent_and_pause_hides_tutor_from_search(pool: PgPool) {
    let store = DirectoryStore::new(pool.clone());
    let tutor_id = Uuid::new_v4();
    store
        .register_principal(
            tutor_id,
            PrincipalRole::Tutor,
            "tutor-key-idempotent",
            CardMode::Hosted,
            None,
        )
        .await
        .unwrap();

    let card = sample_card(true);
    store
        .upsert_tutor_card(tutor_id, &card, VerificationBadge::Verified)
        .await
        .unwrap();
    store
        .upsert_tutor_card(tutor_id, &card, VerificationBadge::Verified)
        .await
        .unwrap();

    let row_count: i64 = sqlx::query_scalar("SELECT count(*) FROM tutor_cards")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row_count, 1);

    let query = DiscoveryQuery {
        goal_track: Some(GoalTrack::FluencyFirst),
        modality: Some(Modality::Online),
        ..DiscoveryQuery::default()
    };
    let before_pause = store.search_tutors(&query, 10, None).await.unwrap();
    assert_eq!(before_pause.candidates.len(), 1);

    assert!(store.pause_tutor_card(tutor_id).await.unwrap());
    assert!(store.pause_tutor_card(tutor_id).await.unwrap());

    let after_pause = store.search_tutors(&query, 10, None).await.unwrap();
    assert!(after_pause.candidates.is_empty());
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn open_edu_affiliated_never_alters_score_or_rank_order(pool: PgPool) {
    let store = DirectoryStore::new(pool);
    let id_indep = Uuid::parse_str("00000000-0000-4000-8000-000000000100").unwrap();
    let id_affil = Uuid::parse_str("00000000-0000-4000-8000-000000000200").unwrap();

    store
        .register_principal(
            id_affil,
            PrincipalRole::Tutor,
            "k-affil",
            CardMode::Hosted,
            None,
        )
        .await
        .unwrap();
    store
        .register_principal(
            id_indep,
            PrincipalRole::Tutor,
            "k-indep",
            CardMode::Hosted,
            None,
        )
        .await
        .unwrap();

    store
        .upsert_tutor_card(id_affil, &sample_card(true), VerificationBadge::Verified)
        .await
        .unwrap();
    store
        .upsert_tutor_card(id_indep, &sample_card(false), VerificationBadge::Verified)
        .await
        .unwrap();

    let query = DiscoveryQuery {
        goal_track: Some(GoalTrack::FluencyFirst),
        learner_archetype: Some(LearnerArchetype::HesitantLearner),
        modality: Some(Modality::Online),
        district_band: Some(DistrictBand::GangnamSeocho),
        max_fee_band_won: Some(Won::new(80_000).unwrap()),
        ..DiscoveryQuery::default()
    };

    let page = store.search_tutors(&query, 10, None).await.unwrap();
    assert_eq!(page.candidates.len(), 2);
    assert_eq!(page.candidates[0].score, page.candidates[1].score);
    assert_eq!(page.candidates[0].tutor_id, id_indep.to_string());
    assert!(!page.candidates[0].card.open_edu_affiliated);
    assert_eq!(page.candidates[1].tutor_id, id_affil.to_string());
    assert!(page.candidates[1].card.open_edu_affiliated);
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn cursor_pagination_and_seed_fixture_are_deterministic_and_idempotent(pool: PgPool) {
    let store = DirectoryStore::new(pool);
    let seed_json = include_str!("../../../fixtures/directory/tutors-seed.json");
    let entries = parse_seed_entries(seed_json).unwrap();
    assert_eq!(entries.len(), 16);

    let first_seed = store.seed_bulk(&entries).await.unwrap();
    let second_seed = store.seed_bulk(&entries).await.unwrap();
    assert_eq!(first_seed.total_active_cards, 16);
    assert_eq!(second_seed.total_active_cards, 16);

    let query = DiscoveryQuery {
        modality: Some(Modality::Online),
        ..DiscoveryQuery::default()
    };
    let full = store.search_tutors(&query, 50, None).await.unwrap();
    assert!(full.candidates.len() > 5);

    let mut paginated_ids = Vec::new();
    let mut cursor = None;
    loop {
        let page = store
            .search_tutors(&query, 3, cursor.as_deref())
            .await
            .unwrap();
        for c in &page.candidates {
            paginated_ids.push(c.tutor_id.clone());
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }

    let full_ids: Vec<String> = full.candidates.into_iter().map(|c| c.tutor_id).collect();
    assert_eq!(paginated_ids, full_ids);

    let bad_cursor = store.search_tutors(&query, 3, Some("not-a-cursor")).await;
    assert!(matches!(bad_cursor, Err(DirectoryError::InvalidCursor(_))));
}

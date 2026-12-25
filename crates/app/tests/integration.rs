use app::config::Config;
use app::directory::DirectoryStore;
use app::http::{AppState, build_router};
use app::rooms::{RoomKey, RoomStatus, RoomStore, Side};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use engine::{
    AgeBand, AnxietyBand, DistrictBand, GoalTrack, LearnerArchetype, LearnerProfile, Modality,
    SeekerConstraints, SlotMask, TutorArchetype, TutorCategory, TutorConstraints,
    VerificationLevel, Won, WtcBand, project_public_card,
};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

fn test_config() -> Config {
    Config {
        env: "development".to_string(),
        database_url: "postgres://localhost/unused".to_string(),
        public_origin: "http://127.0.0.1:3000".to_string(),
        enclave_url: "http://127.0.0.1:4000".to_string(),
        enclave_attestation: "local".to_string(),
        payment_gateway: "fake".to_string(),
        trial_deposit_won: 0,
        result_retention_days: 30,
    }
}

fn sample_tutor(min_floor: i64, affiliated: bool) -> TutorConstraints {
    TutorConstraints {
        min_floor_won: Won(min_floor),
        archetype: TutorArchetype::TypeCMentoring,
        supported_tracks: vec![GoalTrack::BusinessConversation],
        supported_ages: vec![AgeBand::AdultExec],
        slot_mask: SlotMask([0b1111, 0, 0]),
        modality: Modality::Online,
        district_band: DistrictBand::AnyOnline,
        open_edu_affiliated: affiliated,
        verification_level: VerificationLevel::SelfDeclared,
        tutor_category: TutorCategory::KoreanNational,
        checks: Default::default(),
    }
}

fn sample_seeker(max_budget: i64) -> SeekerConstraints {
    SeekerConstraints {
        max_budget_won: Won(max_budget),
        learner: LearnerProfile {
            anxiety_band: AnxietyBand::Moderate,
            wtc_band: WtcBand::Moderate,
            dimension_scores: [3, 3, 3, 3, 3],
            archetype: LearnerArchetype::SteadyBuilder,
        },
        age_band: AgeBand::AdultExec,
        goal_track: GoalTrack::BusinessConversation,
        slot_mask: SlotMask([0b1111, 0, 0]),
        modality: Modality::Online,
        district_band: DistrictBand::AnyOnline,
        checks: Default::default(),
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn full_room_lifecycle_deletes_sealed_inputs(pool: PgPool) {
    let dir = DirectoryStore::new(pool.clone());
    let rooms = RoomStore::new(pool.clone(), false);

    let tutor_id = Uuid::new_v4();
    let card = project_public_card(&sample_tutor(50_000, true)).unwrap();
    dir.upsert_tutor_card(tutor_id, "Tutor A", "seed-a", &card)
        .await
        .unwrap();

    let created = rooms
        .create_room(Some(tutor_id), VerificationLevel::SelfDeclared)
        .await
        .unwrap();
    let mut key_bytes = [0u8; 32];
    for i in 0..32 {
        key_bytes[i] = u8::from_str_radix(&created.room_key_hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    let key = RoomKey::from_bytes(key_bytes);

    let s1 = rooms
        .submit_seeker(
            created.room_id,
            &key,
            VerificationLevel::SelfDeclared,
            &sample_seeker(90_000),
        )
        .await
        .unwrap();
    assert_eq!(s1, RoomStatus::WaitingForCounterparty);

    let (s2, report) = rooms
        .submit_tutor(
            created.room_id,
            &key,
            VerificationLevel::SelfDeclared,
            &sample_tutor(50_000, true),
        )
        .await
        .unwrap();
    assert_eq!(s2, RoomStatus::Negotiating);
    assert!(report.open_edu_affiliated);

    let r1 = rooms
        .propose_round(
            created.room_id,
            Side::Seeker,
            "Tue 19:00",
            60,
            Modality::Online,
            60_000,
        )
        .await
        .unwrap();
    assert_eq!(r1, 1);

    let s3 = rooms.accept_proposal(created.room_id).await.unwrap();
    assert_eq!(s3, RoomStatus::AwaitingHumanConsent);

    let s4 = rooms
        .record_consent(created.room_id, Side::Seeker)
        .await
        .unwrap();
    assert_eq!(s4, RoomStatus::AwaitingHumanConsent);

    let s5 = rooms
        .record_consent(created.room_id, Side::Tutor)
        .await
        .unwrap();
    assert_eq!(s5, RoomStatus::Connected);

    let sealed_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sealed_inputs WHERE room_id = $1")
            .bind(created.room_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sealed_count, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a2a_rejects_forbidden_keys_and_serves_health(pool: PgPool) {
    let state = AppState {
        directory: DirectoryStore::new(pool.clone()),
        rooms: RoomStore::new(pool.clone(), false),
        pool,
        config: test_config(),
    };
    let app = build_router(state);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let bad = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "search_tutors",
        "params": { "min_floor_won": 50000 }
    });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a2a")
                .header("content-type", "application/json")
                .body(Body::from(bad.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn prod_config_fails_closed() {
    let mut cfg = test_config();
    cfg.env = "production".to_string();
    assert!(cfg.validate().is_err());

    cfg.enclave_attestation = "nitro".to_string();
    cfg.payment_gateway = "toss".to_string();
    cfg.public_origin = "https://agent.openedu4u.com".to_string();
    cfg.enclave_url = "https://auth.agent.openedu4u.com".to_string();
    assert!(cfg.validate().is_ok());
}

#[tokio::test]
async fn rate_limiter_blocks_after_limit() {
    let limiter = app::http::limit::RateLimiter::new(2, std::time::Duration::from_secs(60));
    assert!(limiter.check("client-a").await);
    assert!(limiter.check("client-a").await);
    assert!(!limiter.check("client-a").await);
    assert!(limiter.check("client-b").await);
}

#[sqlx::test(migrations = "../../migrations")]
async fn directory_filters_by_tutor_category(pool: PgPool) {
    let dir = DirectoryStore::new(pool);
    let kr_id = Uuid::new_v4();
    let os_id = Uuid::new_v4();

    let kr_card = project_public_card(&sample_tutor(60_000, true)).unwrap();
    let mut os_tutor = sample_tutor(45_000, false);
    os_tutor.tutor_category = TutorCategory::OverseasForeign;
    os_tutor.modality = Modality::Online;
    let os_card = project_public_card(&os_tutor).unwrap();

    dir.upsert_tutor_card(kr_id, "KR", "k1", &kr_card)
        .await
        .unwrap();
    dir.upsert_tutor_card(os_id, "OS", "o1", &os_card)
        .await
        .unwrap();

    let q = engine::SearchQuery {
        tutor_category: Some(TutorCategory::OverseasForeign),
        ..Default::default()
    };
    let res = dir.search_tutors(&q).await.unwrap();
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].id, os_id.to_string());
    assert_eq!(res[0].card.tutor_category, TutorCategory::OverseasForeign);
}

use app::cli::seed::{SeedOutcome, SeedRoom, insert_seed};
use app::cli::stats::{load, parse_day, start_of};
use sqlx::PgPool;
use time::{Date, Duration, Month, OffsetDateTime, Time};
use uuid::Uuid;

fn fixed_now() -> OffsetDateTime {
    Date::from_calendar_date(2026, Month::December, 20)
        .unwrap()
        .with_time(Time::from_hms(12, 0, 0).unwrap())
        .assume_utc()
}

fn hours(h: i64) -> Duration {
    Duration::hours(h)
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn empty_db_and_future_since_return_zeros_cleanly(pool: PgPool) {
    let now = fixed_now();
    let empty = load(&pool, None, None, now).await.unwrap();
    assert_eq!(empty.rooms_created, 0);
    assert_eq!(empty.agent_agreed, 0);
    assert_eq!(empty.connected_within_7d, 0);
    assert_eq!(empty.pending_within_7d, 0);
    assert_eq!(empty.accept_rate(), 0.0);
    assert_eq!(empty.median_hours_to_connect, 0.0);
    assert_eq!(empty.refund_completion_rate(), 0.0);

    let rendered = empty.render(None);
    assert!(rendered.contains("rooms_created 0"));
    assert!(rendered.contains("accept_rate 0.00"));
    assert!(rendered.contains("median_hours_to_connect 0"));
    assert!(rendered.contains("refund_completion_rate 0.00"));

    insert_seed(
        &pool,
        &[SeedRoom {
            created_at: now - Duration::days(3),
            agreed: true,
            outcome: SeedOutcome::Connected(hours(4)),
        }],
    )
    .await
    .unwrap();

    let future_day = parse_day("2027-01-01").unwrap();
    let future = load(&pool, Some(start_of(future_day)), None, now)
        .await
        .unwrap();
    assert_eq!(future.rooms_created, 0);
    assert_eq!(future.accept_rate(), 0.0);
    let future_rendered = future.render(Some(future_day));
    assert!(future_rendered.contains("rooms_created 0"));
    assert!(future_rendered.contains("accept_rate 0.00"));
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn three_rooms_two_connected_prints_accept_rate_0_67(pool: PgPool) {
    let now = fixed_now();
    let rooms = [
        SeedRoom {
            created_at: now - Duration::days(10),
            agreed: true,
            outcome: SeedOutcome::Connected(hours(2)),
        },
        SeedRoom {
            created_at: now - Duration::days(9),
            agreed: true,
            outcome: SeedOutcome::Connected(hours(6)),
        },
        SeedRoom {
            created_at: now - Duration::days(8),
            agreed: true,
            outcome: SeedOutcome::Expired,
        },
    ];
    insert_seed(&pool, &rooms).await.unwrap();

    let funnel = load(&pool, None, None, now).await.unwrap();
    assert_eq!(funnel.rooms_created, 3);
    assert_eq!(funnel.agent_agreed, 3);
    assert_eq!(funnel.connected_within_7d, 2);
    assert_eq!(funnel.expired, 1);
    assert_eq!(funnel.pending_within_7d, 0);
    assert_eq!(funnel.settled(), 3);

    let rendered = funnel.render(None);
    assert!(rendered.contains("rooms_created 3"));
    assert!(rendered.contains("connected_within_7d 2"));
    assert!(rendered.contains("accept_rate 0.67"));
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn pending_excluded_from_denominator_and_late_excluded_from_numerator(pool: PgPool) {
    let now = fixed_now();
    let rooms = [
        SeedRoom {
            created_at: now - Duration::days(12),
            agreed: true,
            outcome: SeedOutcome::Connected(hours(3)),
        },
        SeedRoom {
            created_at: now - Duration::days(11),
            agreed: true,
            outcome: SeedOutcome::Connected(hours(12)),
        },
        SeedRoom {
            created_at: now - Duration::days(10),
            agreed: true,
            outcome: SeedOutcome::Connected(hours(180)),
        },
        SeedRoom {
            created_at: now - Duration::days(10),
            agreed: false,
            outcome: SeedOutcome::Expired,
        },
        SeedRoom {
            created_at: now - Duration::days(2),
            agreed: true,
            outcome: SeedOutcome::Pending,
        },
        SeedRoom {
            created_at: now - Duration::days(1),
            agreed: false,
            outcome: SeedOutcome::Pending,
        },
    ];
    insert_seed(&pool, &rooms).await.unwrap();

    let funnel = load(&pool, None, None, now).await.unwrap();
    assert_eq!(funnel.rooms_created, 6);
    assert_eq!(funnel.agent_agreed, 4);
    assert_eq!(funnel.connected_within_7d, 2);
    assert_eq!(funnel.late_connected, 1);
    assert_eq!(funnel.expired, 1);
    assert_eq!(funnel.pending_within_7d, 2);
    assert_eq!(funnel.settled(), 4);
    assert!((funnel.accept_rate() - 0.50).abs() < 1e-9);
    assert!(funnel.render(None).contains("accept_rate 0.50"));
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn median_hours_to_connect_is_exact_for_1_5_30(pool: PgPool) {
    let now = fixed_now();
    let rooms = [
        SeedRoom {
            created_at: now - Duration::days(5),
            agreed: true,
            outcome: SeedOutcome::Connected(hours(1)),
        },
        SeedRoom {
            created_at: now - Duration::days(5),
            agreed: true,
            outcome: SeedOutcome::Connected(hours(5)),
        },
        SeedRoom {
            created_at: now - Duration::days(5),
            agreed: true,
            outcome: SeedOutcome::Connected(hours(30)),
        },
    ];
    insert_seed(&pool, &rooms).await.unwrap();

    let funnel = load(&pool, None, None, now).await.unwrap();
    assert!((funnel.median_hours_to_connect - 5.0).abs() < 1e-6);
    assert!(funnel.render(None).contains("median_hours_to_connect 5  "));
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn refund_completion_rate_and_since_filter_work_on_real_postgres(pool: PgPool) {
    let now = fixed_now();
    let old_room = SeedRoom {
        created_at: now - Duration::days(20),
        agreed: true,
        outcome: SeedOutcome::Expired,
    };
    let recent_rooms = [
        SeedRoom {
            created_at: now - Duration::days(8),
            agreed: true,
            outcome: SeedOutcome::Expired,
        },
        SeedRoom {
            created_at: now - Duration::days(8),
            agreed: true,
            outcome: SeedOutcome::Declined,
        },
        SeedRoom {
            created_at: now - Duration::days(8),
            agreed: true,
            outcome: SeedOutcome::Expired,
        },
        SeedRoom {
            created_at: now - Duration::days(8),
            agreed: true,
            outcome: SeedOutcome::Connected(hours(4)),
        },
    ];
    let old_ids = insert_seed(&pool, &[old_room]).await.unwrap();
    let recent_ids = insert_seed(&pool, &recent_rooms).await.unwrap();

    for (room_id, status, refunded_at) in [
        (old_ids[0], "REFUND_FAILED", None),
        (recent_ids[0], "REFUNDED", Some(now - Duration::days(1))),
        (recent_ids[1], "REFUNDED", Some(now - Duration::days(1))),
        (recent_ids[2], "REFUND_FAILED", None),
        (recent_ids[3], "CONFIRMED", None),
    ] {
        sqlx::query(
            "INSERT INTO payments (id, room_id, provider, payment_key, amount_won, status, refunded_at)
             VALUES ($1, $2, 'fake', $3, 20000, $4, $5)",
        )
        .bind(Uuid::new_v4())
        .bind(room_id)
        .bind(format!("pk-{}", Uuid::new_v4()))
        .bind(status)
        .bind(refunded_at)
        .execute(&pool)
        .await
        .unwrap();
    }

    let since_day = parse_day("2026-12-10").unwrap();
    let filtered = load(&pool, Some(start_of(since_day)), None, now)
        .await
        .unwrap();
    assert_eq!(filtered.rooms_created, 4);
    assert_eq!(filtered.refunded, 2);
    assert_eq!(filtered.refund_eligible, 3);
    assert!(
        filtered
            .render(Some(since_day))
            .contains("refund_completion_rate 0.67")
    );
}

#[test]
fn stats_source_queries_only_room_events_and_payments() {
    let src = include_str!("../src/cli/stats.rs");
    assert!(src.contains("FROM room_events"));
    assert!(src.contains("FROM payments"));
    assert!(!src.contains("sealed_inputs"));
    assert!(!src.contains("room_parties"));
    assert!(!src.contains("match_rooms"));
}

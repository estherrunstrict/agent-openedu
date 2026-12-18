use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use app::rooms::{
    BoxFuture, CheckContext, Compute, ComputeError, Disclosures, EngineCompute, HoldState, Invite,
    MAX_PROPOSAL_ROUNDS, Outcome, ProposalTerms, RoomError, RoomKey, RoomStatus, RoomStore,
    SeekerInput, Side, Submission, TransitionError, TransitionOutcome, TutorInput,
    VerificationLevel,
};
use engine::{CheckKind, FeeBand, Modality, Won, evaluate_match};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;

struct CountingCompute {
    engine: EngineCompute,
    calls: AtomicUsize,
    fail: bool,
}

impl Compute for CountingCompute {
    fn check(
        &self,
        submission: &Submission,
        ctx: &CheckContext,
    ) -> Result<VerificationLevel, ComputeError> {
        self.engine.check(submission, ctx)
    }

    fn compute<'a>(
        &'a self,
        seeker: &'a Submission,
        tutor: &'a Submission,
        disclosures: Disclosures,
    ) -> BoxFuture<'a, Result<Outcome, ComputeError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            return Box::pin(async { Err(ComputeError::Other("refused by test")) });
        }
        self.engine.compute(seeker, tutor, disclosures)
    }
}

fn repo_path(relative: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}

fn pair_fixture() -> Value {
    serde_json::from_slice(&std::fs::read(repo_path("fixtures/engine/pair-fit.json")).unwrap())
        .unwrap()
}

fn seeker_input() -> SeekerInput {
    SeekerInput::from_json(pair_fixture()["seeker"].clone()).unwrap()
}

fn tutor_input() -> TutorInput {
    TutorInput::from_json(pair_fixture()["tutor"].clone()).unwrap()
}

fn verified_flagged_pair() -> (SeekerInput, TutorInput) {
    let mut pair = pair_fixture();
    pair["seeker"]["credential_checks"] = json!({
        "identity": "clear",
        "business_registration": "not_checked",
        "personal_tutor_registration": "not_checked"
    });
    pair["tutor"]["credential_checks"] = json!({
        "identity": "found",
        "business_registration": "not_checked",
        "personal_tutor_registration": "not_checked"
    });
    (
        SeekerInput::from_json(pair["seeker"].clone()).unwrap(),
        TutorInput::from_json(pair["tutor"].clone()).unwrap(),
    )
}

fn sample_terms(slot: u8) -> ProposalTerms {
    ProposalTerms {
        slot_index: slot,
        duration_minutes: 60,
        modality: Modality::Online,
        fee_band: FeeBand {
            min_won: Won::new(60_000).unwrap(),
            max_won: Won::new(80_000).unwrap(),
        },
    }
}

fn setup(pool: PgPool, fail: bool) -> (RoomStore, Arc<CountingCompute>, PgPool) {
    let compute = Arc::new(CountingCompute {
        engine: EngineCompute::new(),
        calls: AtomicUsize::new(0),
        fail,
    });
    (RoomStore::new(pool.clone(), compute.clone()), compute, pool)
}

fn token_for(invite: &Invite, side: Side) -> &app::rooms::ParticipantToken {
    match side {
        Side::Seeker => &invite.token_seeker,
        Side::Tutor => &invite.token_tutor,
    }
}

async fn submit_self_declared(
    store: &RoomStore,
    invite: &Invite,
    side: Side,
    key: &RoomKey,
) -> Result<TransitionOutcome, RoomError> {
    let level = VerificationLevel::self_declared();
    let submission = match side {
        Side::Seeker => Submission::seeker(level, seeker_input()),
        Side::Tutor => Submission::tutor(level, tutor_input()),
    };
    store
        .submit(
            invite.room_id,
            side,
            token_for(invite, side),
            key,
            &submission,
        )
        .await
}

async fn sealed_rows(pool: &PgPool, invite: &Invite) -> Vec<(String, Vec<u8>)> {
    sqlx::query_as("SELECT side, ciphertext FROM sealed_inputs WHERE room_id = $1 ORDER BY side")
        .bind(invite.room_id.0)
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn events(pool: &PgPool, invite: &Invite) -> Vec<String> {
    sqlx::query_scalar("SELECT event FROM room_events WHERE room_id = $1 ORDER BY id")
        .bind(invite.room_id.0)
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn status(store: &RoomStore, invite: &Invite) -> RoomStatus {
    store.inspect(invite.room_id).await.unwrap().unwrap().status
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn full_lifecycle_reaches_connected_and_deletes_sealed_inputs(pool: PgPool) {
    let (store, compute, pool) = setup(pool, false);
    let invite = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();

    let first = submit_self_declared(&store, &invite, Side::Seeker, &invite.key)
        .await
        .unwrap();
    assert_eq!(
        (first.from, first.to),
        (RoomStatus::Created, RoomStatus::WaitingForCounterparty)
    );
    let rows = sealed_rows(&pool, &invite).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "seeker");
    assert!(!rows[0].1.windows(5).any(|w| w == b"95000"));

    let second = submit_self_declared(&store, &invite, Side::Tutor, &invite.key)
        .await
        .unwrap();
    assert_eq!(
        (second.from, second.to),
        (RoomStatus::WaitingForCounterparty, RoomStatus::Negotiating)
    );
    assert_eq!(compute.calls.load(Ordering::SeqCst), 1);
    assert!(sealed_rows(&pool, &invite).await.is_empty());

    let expected = evaluate_match(seeker_input().engine(), tutor_input().engine()).unwrap();
    let view = store.inspect(invite.room_id).await.unwrap().unwrap();
    assert_eq!(view.match_report, Some(expected.report));
    assert_eq!(
        store
            .read_private_advice(invite.room_id, Side::Seeker, &invite.token_seeker)
            .await
            .unwrap(),
        Some(expected.seeker_private)
    );
    assert_eq!(
        store
            .read_private_advice(invite.room_id, Side::Tutor, &invite.token_tutor)
            .await
            .unwrap(),
        Some(expected.tutor_private)
    );

    let prop = store
        .propose(
            invite.room_id,
            Side::Seeker,
            &invite.token_seeker,
            sample_terms(18),
        )
        .await
        .unwrap();
    assert_eq!(prop.round, Some(1));
    assert_eq!(prop.to, RoomStatus::Negotiating);

    let acc = store
        .accept(invite.room_id, Side::Tutor, &invite.token_tutor)
        .await
        .unwrap();
    assert_eq!(
        (acc.from, acc.to, acc.round),
        (
            RoomStatus::Negotiating,
            RoomStatus::AwaitingHumanConsent,
            Some(1)
        )
    );

    let c1 = store
        .consent(invite.room_id, Side::Seeker, &invite.token_seeker)
        .await
        .unwrap();
    assert_eq!(c1.to, RoomStatus::AwaitingHumanConsent);

    let c2 = store
        .consent(invite.room_id, Side::Tutor, &invite.token_tutor)
        .await
        .unwrap();
    assert_eq!(
        (c2.from, c2.to),
        (RoomStatus::AwaitingHumanConsent, RoomStatus::Connected)
    );

    assert!(sealed_rows(&pool, &invite).await.is_empty());
    let final_view = store.inspect(invite.room_id).await.unwrap().unwrap();
    assert_eq!(final_view.status, RoomStatus::Connected);
    assert!(final_view.connected_at.is_some());
    assert_eq!(
        events(&pool, &invite).await,
        [
            "ROOM_CREATED",
            "FIRST_SUBMITTED",
            "SECOND_SUBMITTED",
            "PROPOSAL_SUBMITTED",
            "PROPOSAL_ACCEPTED",
            "HUMAN_CONSENTED",
            "HUMAN_CONSENTED",
        ]
    );
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn tutor_first_submit_still_evaluates_in_seeker_tutor_order(pool: PgPool) {
    let (store, _, _) = setup(pool, false);
    let invite = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    submit_self_declared(&store, &invite, Side::Tutor, &invite.key)
        .await
        .unwrap();
    submit_self_declared(&store, &invite, Side::Seeker, &invite.key)
        .await
        .unwrap();

    let expected = evaluate_match(seeker_input().engine(), tutor_input().engine()).unwrap();
    let view = store.inspect(invite.room_id).await.unwrap().unwrap();
    assert_eq!(view.status, RoomStatus::Negotiating);
    assert_eq!(view.match_report, Some(expected.report));
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn wrong_room_key_leaves_room_and_ciphertext_intact(pool: PgPool) {
    let (store, compute, pool) = setup(pool, false);
    let invite = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();

    let mut hex = invite.key.to_hex();
    let flipped = if hex.starts_with('0') { "1" } else { "0" };
    hex.replace_range(0..1, flipped);
    let wrong = RoomKey::parse(&hex).unwrap();

    let err = submit_self_declared(&store, &invite, Side::Seeker, &wrong)
        .await
        .unwrap_err();
    assert!(matches!(err, RoomError::WrongKey), "{err:?}");
    assert_eq!(status(&store, &invite).await, RoomStatus::Created);
    assert!(sealed_rows(&pool, &invite).await.is_empty());

    submit_self_declared(&store, &invite, Side::Seeker, &invite.key)
        .await
        .unwrap();
    let before = sealed_rows(&pool, &invite).await;

    let err = submit_self_declared(&store, &invite, Side::Tutor, &wrong)
        .await
        .unwrap_err();
    assert!(matches!(err, RoomError::WrongKey), "{err:?}");
    assert_eq!(
        status(&store, &invite).await,
        RoomStatus::WaitingForCounterparty
    );
    assert_eq!(sealed_rows(&pool, &invite).await, before);
    assert_eq!(compute.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        events(&pool, &invite).await,
        ["ROOM_CREATED", "FIRST_SUBMITTED"]
    );

    submit_self_declared(&store, &invite, Side::Tutor, &invite.key)
        .await
        .unwrap();
    assert_eq!(status(&store, &invite).await, RoomStatus::Negotiating);
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn concurrent_second_submits_evaluate_once(pool: PgPool) {
    let (store, compute, pool) = setup(pool, false);
    for _ in 0..10 {
        let invite = store
            .create(&VerificationLevel::self_declared())
            .await
            .unwrap();
        submit_self_declared(&store, &invite, Side::Seeker, &invite.key)
            .await
            .unwrap();
        let (one, two) = tokio::join!(
            submit_self_declared(&store, &invite, Side::Tutor, &invite.key),
            submit_self_declared(&store, &invite, Side::Tutor, &invite.key),
        );
        let successes = [&one, &two].iter().filter(|r| r.is_ok()).count();
        assert_eq!(successes, 1, "{one:?} {two:?}");
        let loser = if one.is_ok() { two } else { one };
        assert!(
            matches!(loser, Err(RoomError::Closed(RoomStatus::Negotiating))),
            "{loser:?}"
        );
        let second_events = events(&pool, &invite)
            .await
            .iter()
            .filter(|e| *e == "SECOND_SUBMITTED")
            .count();
        assert_eq!(second_events, 1);
    }
    assert_eq!(compute.calls.load(Ordering::SeqCst), 10);
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn round_six_is_rejected_with_round_limit_exceeded(pool: PgPool) {
    let (store, _, _) = setup(pool, false);
    let invite = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    submit_self_declared(&store, &invite, Side::Seeker, &invite.key)
        .await
        .unwrap();
    submit_self_declared(&store, &invite, Side::Tutor, &invite.key)
        .await
        .unwrap();

    for round in 1..=MAX_PROPOSAL_ROUNDS {
        let side = if round % 2 == 1 {
            Side::Seeker
        } else {
            Side::Tutor
        };
        let out = store
            .propose(
                invite.room_id,
                side,
                token_for(&invite, side),
                sample_terms(16 + round),
            )
            .await
            .unwrap();
        assert_eq!(out.round, Some(round));
    }

    let err = store
        .propose(
            invite.room_id,
            Side::Tutor,
            &invite.token_tutor,
            sample_terms(25),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            RoomError::Rejected(TransitionError::RoundLimitExceeded {
                max: MAX_PROPOSAL_ROUNDS
            })
        ),
        "{err:?}"
    );

    let self_accept = store
        .accept(invite.room_id, Side::Seeker, &invite.token_seeker)
        .await
        .unwrap_err();
    assert!(
        matches!(
            self_accept,
            RoomError::Rejected(TransitionError::NotAllowed { .. })
        ),
        "{self_accept:?}"
    );
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn level_mismatch_is_rejected_without_mutating_room(pool: PgPool) {
    let (store, _, pool) = setup(pool, false);
    let room_level = VerificationLevel::verified([CheckKind::Identity]);
    let invite = store.create(&room_level).await.unwrap();

    let bad = Submission::seeker(VerificationLevel::self_declared(), seeker_input());
    let err = store
        .submit(
            invite.room_id,
            Side::Seeker,
            &invite.token_seeker,
            &invite.key,
            &bad,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            RoomError::Rejected(TransitionError::LevelMismatch { .. })
        ),
        "{err:?}"
    );
    assert_eq!(status(&store, &invite).await, RoomStatus::Created);
    assert!(sealed_rows(&pool, &invite).await.is_empty());
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn decline_and_expire_delete_sealed_inputs_atomically(pool: PgPool) {
    let (store, compute, pool) = setup(pool, false);

    let waiting = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    submit_self_declared(&store, &waiting, Side::Seeker, &waiting.key)
        .await
        .unwrap();
    assert_eq!(sealed_rows(&pool, &waiting).await.len(), 1);
    let declined = store
        .decline(waiting.room_id, Side::Tutor, &waiting.token_tutor)
        .await
        .unwrap();
    assert_eq!(declined.to, RoomStatus::Declined);
    assert!(sealed_rows(&pool, &waiting).await.is_empty());

    let negotiating = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    submit_self_declared(&store, &negotiating, Side::Seeker, &negotiating.key)
        .await
        .unwrap();
    submit_self_declared(&store, &negotiating, Side::Tutor, &negotiating.key)
        .await
        .unwrap();
    let declined_neg = store
        .decline(negotiating.room_id, Side::Seeker, &negotiating.token_seeker)
        .await
        .unwrap();
    assert_eq!(declined_neg.to, RoomStatus::Declined);
    assert!(sealed_rows(&pool, &negotiating).await.is_empty());

    let overdue = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    submit_self_declared(&store, &overdue, Side::Seeker, &overdue.key)
        .await
        .unwrap();
    let fresh = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    submit_self_declared(&store, &fresh, Side::Seeker, &fresh.key)
        .await
        .unwrap();

    sqlx::query("UPDATE match_rooms SET created_at = created_at - interval '7 days' WHERE id = $1")
        .bind(overdue.room_id.0)
        .execute(&pool)
        .await
        .unwrap();

    let swept = store.expire_due(OffsetDateTime::now_utc()).await.unwrap();
    assert_eq!(swept, 1);
    assert_eq!(status(&store, &overdue).await, RoomStatus::Expired);
    assert!(sealed_rows(&pool, &overdue).await.is_empty());
    assert_eq!(
        status(&store, &fresh).await,
        RoomStatus::WaitingForCounterparty
    );
    assert_eq!(sealed_rows(&pool, &fresh).await.len(), 1);

    let lazy_overdue = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    submit_self_declared(&store, &lazy_overdue, Side::Seeker, &lazy_overdue.key)
        .await
        .unwrap();
    sqlx::query("UPDATE match_rooms SET created_at = created_at - interval '8 days' WHERE id = $1")
        .bind(lazy_overdue.room_id.0)
        .execute(&pool)
        .await
        .unwrap();
    let calls_before = compute.calls.load(Ordering::SeqCst);
    let err = submit_self_declared(&store, &lazy_overdue, Side::Tutor, &lazy_overdue.key)
        .await
        .unwrap_err();
    assert!(matches!(err, RoomError::Expired), "{err:?}");
    assert_eq!(status(&store, &lazy_overdue).await, RoomStatus::Expired);
    assert!(sealed_rows(&pool, &lazy_overdue).await.is_empty());
    assert_eq!(compute.calls.load(Ordering::SeqCst), calls_before);
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn verified_hold_retains_sealed_inputs_until_disclosed_or_declined(pool: PgPool) {
    let (store, _, pool) = setup(pool, false);
    let level = VerificationLevel::verified([CheckKind::Identity]);
    let (seeker, tutor) = verified_flagged_pair();

    let invite = store.create(&level).await.unwrap();
    store
        .submit(
            invite.room_id,
            Side::Seeker,
            &invite.token_seeker,
            &invite.key,
            &Submission::seeker(level.clone(), seeker.clone()),
        )
        .await
        .unwrap();
    let held = store
        .submit(
            invite.room_id,
            Side::Tutor,
            &invite.token_tutor,
            &invite.key,
            &Submission::tutor(level.clone(), tutor.clone()),
        )
        .await
        .unwrap();
    assert_eq!(held.to, RoomStatus::Held);
    assert_eq!(sealed_rows(&pool, &invite).await.len(), 2);
    let view = store.inspect(invite.room_id).await.unwrap().unwrap();
    assert_eq!(view.hold_state, Some(HoldState::FlaggedTutor));

    let disclosed = store
        .disclose(
            invite.room_id,
            Side::Tutor,
            &invite.token_tutor,
            &invite.key,
        )
        .await
        .unwrap();
    assert_eq!(disclosed.to, RoomStatus::Negotiating);
    assert!(sealed_rows(&pool, &invite).await.is_empty());

    let held_decline = store.create(&level).await.unwrap();
    store
        .submit(
            held_decline.room_id,
            Side::Seeker,
            &held_decline.token_seeker,
            &held_decline.key,
            &Submission::seeker(level.clone(), seeker),
        )
        .await
        .unwrap();
    store
        .submit(
            held_decline.room_id,
            Side::Tutor,
            &held_decline.token_tutor,
            &held_decline.key,
            &Submission::tutor(level, tutor),
        )
        .await
        .unwrap();
    assert_eq!(sealed_rows(&pool, &held_decline).await.len(), 2);
    let dec = store
        .decline(held_decline.room_id, Side::Tutor, &held_decline.token_tutor)
        .await
        .unwrap();
    assert_eq!(dec.to, RoomStatus::Declined);
    assert!(sealed_rows(&pool, &held_decline).await.is_empty());
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn failing_compute_rolls_back_without_losing_ciphertext(pool: PgPool) {
    let (store, compute, pool) = setup(pool, true);
    let invite = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    submit_self_declared(&store, &invite, Side::Seeker, &invite.key)
        .await
        .unwrap();
    let before = sealed_rows(&pool, &invite).await;

    let err = submit_self_declared(&store, &invite, Side::Tutor, &invite.key)
        .await
        .unwrap_err();
    assert!(matches!(err, RoomError::Compute(_)), "{err:?}");
    assert_eq!(compute.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        status(&store, &invite).await,
        RoomStatus::WaitingForCounterparty
    );
    assert_eq!(sealed_rows(&pool, &invite).await, before);
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn token_only_authorizes_its_own_room_and_side(pool: PgPool) {
    let (store, _, _) = setup(pool, false);
    let a = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    let b = store
        .create(&VerificationLevel::self_declared())
        .await
        .unwrap();
    let submission = Submission::seeker(VerificationLevel::self_declared(), seeker_input());

    for (room_id, token) in [(a.room_id, &a.token_tutor), (a.room_id, &b.token_seeker)] {
        let err = store
            .submit(room_id, Side::Seeker, token, &a.key, &submission)
            .await
            .unwrap_err();
        assert!(matches!(err, RoomError::UnknownToken), "{err:?}");
    }
}

#[sqlx::test(migrator = "app::MIGRATOR")]
async fn room_events_contains_zero_amount_or_pii_columns(pool: PgPool) {
    let cols: Vec<String> = sqlx::query_scalar(
        "SELECT column_name
         FROM information_schema.columns
         WHERE table_schema = current_schema() AND table_name = 'room_events'
         ORDER BY ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        cols,
        [
            "id",
            "room_id",
            "event",
            "from_status",
            "to_status",
            "created_at"
        ]
    );
}

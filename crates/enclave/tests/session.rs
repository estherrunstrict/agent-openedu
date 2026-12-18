use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use enclave::{
    AuthMethod, BirthDate, Carrier, CheckKind, CheckStatus, Clock, DEFAULT_SESSION_TTL_SECS,
    DisclosureChoice, EnclaveKeys, FakeProvider, Identity, KeyRing, PartyAnswers, PartyConstraints,
    ProviderError, RoomId, Secret, SeekerSubmission, SessionError, SessionId, SessionLimits,
    SessionPhase, SessionSpec, SessionStore, Side, TutorSubmission, UnixSeconds, VerificationLevel,
};
use engine::{
    AgeBand, AnxietyBand, DimensionScore, DimensionScores, DistrictBand, GoalTrack,
    LearnerArchetype, LearnerProfile, Modality, SlotMask, TutorArchetype, Won, WtcBand,
};

struct TestClock(AtomicI64);

impl TestClock {
    fn new(secs: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(secs)))
    }

    fn set(&self, secs: i64) {
        self.0.store(secs, Ordering::SeqCst);
    }

    fn advance(&self, delta: i64) {
        self.0.fetch_add(delta, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now(&self) -> UnixSeconds {
        UnixSeconds(self.0.load(Ordering::SeqCst))
    }
}

fn identity(persona: &str) -> Secret<Identity> {
    Secret::new(Identity {
        name: format!("테스트 {persona}"),
        birth_date: BirthDate {
            year: 1991,
            month: 4,
            day: 17,
        },
        phone: "01012345678".into(),
        carrier: Carrier::Kt,
    })
}

fn seeker_answers() -> PartyAnswers {
    PartyAnswers::Seeker(SeekerSubmission {
        max_budget_won: Won::new(92_000).unwrap(),
        learner_profile: LearnerProfile {
            anxiety_band: AnxietyBand::Moderate,
            wtc_band: WtcBand::Moderate,
            dimensions: DimensionScores {
                logical: DimensionScore::new(4).unwrap(),
                creative: DimensionScore::new(3).unwrap(),
                inquiry: DimensionScore::new(4).unwrap(),
                resilience: DimensionScore::new(4).unwrap(),
                expression: DimensionScore::new(3).unwrap(),
            },
            archetype: LearnerArchetype::CautiousParticipant,
        },
        goal_track: GoalTrack::BusinessConversation,
        slot_mask: SlotMask::from_slots(&[18, 19, 42]).unwrap(),
        modality: Modality::Online,
        district_band: DistrictBand::OnlineOnly,
        age_band: AgeBand::AdultExec,
        contact_channel: "kakao:seeker_test".into(),
    })
}

fn tutor_answers() -> PartyAnswers {
    PartyAnswers::Tutor(TutorSubmission {
        min_floor_won: Won::new(67_000).unwrap(),
        tutor_archetype: TutorArchetype::TypeCMentoring,
        supported_tracks: vec![GoalTrack::BusinessConversation],
        supported_age_bands: vec![AgeBand::AdultExec],
        slot_mask: SlotMask::from_slots(&[18, 19, 42]).unwrap(),
        modality: Modality::Online,
        district_band: DistrictBand::OnlineOnly,
        open_edu_affiliated: false,
        contact_channel: "kakao:tutor_test".into(),
    })
}

const START_TS: i64 = 1_797_331_200;

fn spec(side: Side, level: VerificationLevel) -> SessionSpec {
    SessionSpec {
        room_id: RoomId::generate(),
        side,
        level,
        room_expires_at: UnixSeconds(START_TS + 7 * 86_400),
    }
}

async fn wait_for_finishing(store: &SessionStore, sid: &SessionId) {
    for _ in 0..1_000 {
        if matches!(
            store.inspect(sid).map(|s| s.phase),
            Ok(SessionPhase::Finishing)
        ) {
            return;
        }
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("session did not enter Finishing phase");
}

#[tokio::test]
async fn full_session_mints_token_and_deletes_session_immediately() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS);
    let store = SessionStore::with_clock(
        provider.clone(),
        SessionStore::DEFAULT_LIMITS,
        clock.clone(),
    );
    let ring = KeyRing::single(EnclaveKeys::ephemeral());

    let s = spec(Side::Seeker, VerificationLevel::all_checks());
    let (sid, expires_at) = store.create(s.clone()).unwrap();
    assert_eq!(expires_at, UnixSeconds(START_TS + DEFAULT_SESSION_TTL_SECS));

    let handle = store
        .start_auth(&sid, identity("seeker-verified"), AuthMethod::Kakao)
        .await
        .unwrap();
    assert!(provider.approve(&handle));
    store.set_answers(&sid, seeker_answers()).unwrap();

    let preview = store.finish(&sid).await.unwrap();
    assert!(!preview.requires_disclosure);
    assert!(preview.failed_checks.is_empty());
    assert_eq!(preview.own_fee_band.min_won, Won::new(80_000).unwrap());

    assert_eq!(
        store.finish(&sid).await.unwrap_err(),
        SessionError::AlreadyFinished
    );

    let (token, header) = store.issue_token(&sid, ring.active()).unwrap();
    assert_eq!(header.room_id, s.room_id);
    assert_eq!(header.side, Side::Seeker);
    assert_eq!(header.expires_at, s.room_expires_at);
    assert_eq!(store.active_count(), 0);

    assert_eq!(
        store.set_answers(&sid, seeker_answers()),
        Err(SessionError::NotFound)
    );
    assert_eq!(
        store.finish(&sid).await.unwrap_err(),
        SessionError::NotFound
    );
    assert_eq!(
        store.issue_token(&sid, ring.active()).unwrap_err(),
        SessionError::NotFound
    );

    let opened = token.open(&ring, clock.now()).unwrap();
    assert_eq!(opened.header, header);
    assert_eq!(opened.disclosure, DisclosureChoice::Hold);
    assert_eq!(opened.contact_channel.expose(), "kakao:seeker_test");
}

#[tokio::test]
async fn unknown_session_is_rejected_on_every_method() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS);
    let store = SessionStore::with_clock(provider, SessionStore::DEFAULT_LIMITS, clock);
    let keys = EnclaveKeys::ephemeral();
    let unknown = SessionId::generate();

    assert_eq!(
        store
            .start_auth(&unknown, identity("seeker-verified"), AuthMethod::Kakao)
            .await
            .unwrap_err(),
        SessionError::NotFound
    );
    assert_eq!(
        store.set_answers(&unknown, seeker_answers()),
        Err(SessionError::NotFound)
    );
    assert_eq!(
        store.finish(&unknown).await.unwrap_err(),
        SessionError::NotFound
    );
    assert_eq!(
        store.set_disclosure(&unknown, DisclosureChoice::Disclose),
        Err(SessionError::NotFound)
    );
    assert_eq!(
        store.issue_token(&unknown, &keys).unwrap_err(),
        SessionError::NotFound
    );
}

#[tokio::test]
async fn session_expires_after_ten_minutes_and_is_removed() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS);
    let store = SessionStore::with_clock(
        provider.clone(),
        SessionStore::DEFAULT_LIMITS,
        clock.clone(),
    );
    let keys = EnclaveKeys::ephemeral();

    let (sid, expires_at) = store
        .create(spec(Side::Seeker, VerificationLevel::all_checks()))
        .unwrap();
    clock.set(expires_at.0);
    assert_eq!(
        store.set_answers(&sid, seeker_answers()),
        Err(SessionError::Expired)
    );
    assert_eq!(store.active_count(), 0);
    assert_eq!(
        store.issue_token(&sid, &keys).unwrap_err(),
        SessionError::NotFound
    );
}

#[tokio::test]
async fn finish_rejects_session_that_expires_while_awaiting_approval() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS);
    let store = Arc::new(SessionStore::with_clock(
        provider.clone(),
        SessionLimits {
            session_ttl_secs: 60,
            max_sessions: 16,
        },
        clock.clone(),
    ));

    let (sid, _) = store
        .create(spec(Side::Tutor, VerificationLevel::all_checks()))
        .unwrap();
    let handle = store
        .start_auth(&sid, identity("verified-native"), AuthMethod::Kakao)
        .await
        .unwrap();
    store.set_answers(&sid, tutor_answers()).unwrap();

    let store_task = store.clone();
    let sid_task = sid.clone();
    let task = tokio::spawn(async move { store_task.finish(&sid_task).await });

    wait_for_finishing(&store, &sid).await;
    clock.advance(61);
    assert!(provider.approve(&handle));

    assert_eq!(task.await.unwrap().unwrap_err(), SessionError::Expired);
    assert_eq!(store.active_count(), 0);
}

#[tokio::test]
async fn concurrent_second_finish_is_rejected_while_first_waits() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS);
    let store = Arc::new(SessionStore::with_clock(
        provider.clone(),
        SessionStore::DEFAULT_LIMITS,
        clock,
    ));

    let (sid, _) = store
        .create(spec(Side::Tutor, VerificationLevel::all_checks()))
        .unwrap();
    let handle = store
        .start_auth(&sid, identity("verified-native"), AuthMethod::Kakao)
        .await
        .unwrap();
    store.set_answers(&sid, tutor_answers()).unwrap();

    let store_first = store.clone();
    let sid_first = sid.clone();
    let first = tokio::spawn(async move { store_first.finish(&sid_first).await });

    wait_for_finishing(&store, &sid).await;
    assert_eq!(
        store.finish(&sid).await.unwrap_err(),
        SessionError::AlreadyFinished
    );

    assert!(provider.approve(&handle));
    let preview = first.await.unwrap().unwrap();
    assert!(!preview.requires_disclosure);
}

#[tokio::test]
async fn flagged_tutor_requires_explicit_disclosure_before_minting() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS);
    let store = SessionStore::with_clock(
        provider.clone(),
        SessionStore::DEFAULT_LIMITS,
        clock.clone(),
    );
    let ring = KeyRing::single(EnclaveKeys::ephemeral());

    let (sid, _) = store
        .create(spec(Side::Tutor, VerificationLevel::all_checks()))
        .unwrap();
    let handle = store
        .start_auth(&sid, identity("unregistered-tutor"), AuthMethod::Pass)
        .await
        .unwrap();
    assert!(provider.approve(&handle));
    store.set_answers(&sid, tutor_answers()).unwrap();

    let preview = store.finish(&sid).await.unwrap();
    assert!(preview.requires_disclosure);
    assert_eq!(
        preview.failed_checks,
        vec![
            CheckKind::BusinessRegistration,
            CheckKind::PersonalTutorRegistration
        ]
    );
    assert_eq!(store.preview(&sid).unwrap(), preview);

    assert_eq!(
        store.issue_token(&sid, ring.active()).unwrap_err(),
        SessionError::DisclosureRequired
    );

    store
        .set_disclosure(&sid, DisclosureChoice::Disclose)
        .unwrap();
    let (token, _) = store.issue_token(&sid, ring.active()).unwrap();
    let opened = token.open(&ring, clock.now()).unwrap();
    assert_eq!(opened.disclosure, DisclosureChoice::Disclose);
}

#[tokio::test]
async fn clean_session_refuses_disclosure_and_mismatched_side_answers() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS);
    let store = SessionStore::with_clock(provider.clone(), SessionStore::DEFAULT_LIMITS, clock);

    let (sid, _) = store
        .create(spec(Side::Seeker, VerificationLevel::all_checks()))
        .unwrap();
    assert_eq!(
        store.set_answers(&sid, tutor_answers()),
        Err(SessionError::SideMismatch)
    );

    let handle = store
        .start_auth(&sid, identity("seeker-verified"), AuthMethod::Kakao)
        .await
        .unwrap();
    assert!(provider.approve(&handle));
    store.set_answers(&sid, seeker_answers()).unwrap();
    store.finish(&sid).await.unwrap();

    assert_eq!(
        store.set_disclosure(&sid, DisclosureChoice::Disclose),
        Err(SessionError::NotFlagged)
    );
}

#[tokio::test]
async fn subset_level_masks_unrequested_checks() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS);
    let store = SessionStore::with_clock(
        provider.clone(),
        SessionStore::DEFAULT_LIMITS,
        clock.clone(),
    );
    let ring = KeyRing::single(EnclaveKeys::ephemeral());

    let subset = VerificationLevel::with_checks([CheckKind::Identity]);
    let (sid, _) = store.create(spec(Side::Tutor, subset.clone())).unwrap();
    let handle = store
        .start_auth(&sid, identity("unregistered-tutor"), AuthMethod::Kakao)
        .await
        .unwrap();
    assert!(provider.approve(&handle));
    store.set_answers(&sid, tutor_answers()).unwrap();

    let preview = store.finish(&sid).await.unwrap();
    assert!(!preview.requires_disclosure);
    assert!(preview.failed_checks.is_empty());

    let (token, header) = store.issue_token(&sid, ring.active()).unwrap();
    assert_eq!(header.level, subset);
    let opened = token.open(&ring, clock.now()).unwrap();
    let PartyConstraints::Tutor(t) = opened.input.constraints() else {
        panic!("expected tutor");
    };
    assert_eq!(t.credential_checks.identity, CheckStatus::Clear);
    assert_eq!(
        t.credential_checks.business_registration,
        CheckStatus::NotChecked
    );
    assert_eq!(
        t.credential_checks.personal_tutor_registration,
        CheckStatus::NotChecked
    );
}

#[tokio::test]
async fn capacity_limit_and_eviction_drop_expired_sessions() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS + 1000);
    let store = SessionStore::with_clock(
        provider,
        SessionLimits {
            session_ttl_secs: 60,
            max_sessions: 2,
        },
        clock.clone(),
    );

    let (sid1, _) = store
        .create(spec(Side::Seeker, VerificationLevel::all_checks()))
        .unwrap();
    clock.set(START_TS);
    let _ = store.set_answers(&sid1, seeker_answers());
    store
        .create(spec(Side::Tutor, VerificationLevel::all_checks()))
        .unwrap();
    assert_eq!(
        store
            .create(spec(Side::Seeker, VerificationLevel::all_checks()))
            .unwrap_err(),
        SessionError::CapacityReached
    );

    clock.set(START_TS + 61);
    store
        .create(spec(Side::Seeker, VerificationLevel::all_checks()))
        .unwrap();
    assert_eq!(store.active_count(), 2);
}

#[tokio::test]
async fn cancelled_provider_removes_session_and_returns_cancelled() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS);
    let store = SessionStore::with_clock(provider.clone(), SessionStore::DEFAULT_LIMITS, clock);

    let (sid, _) = store
        .create(spec(Side::Tutor, VerificationLevel::all_checks()))
        .unwrap();
    let handle = store
        .start_auth(&sid, identity("verified-native"), AuthMethod::Kakao)
        .await
        .unwrap();
    assert!(provider.cancel(&handle));
    store.set_answers(&sid, tutor_answers()).unwrap();

    assert_eq!(
        store.finish(&sid).await.unwrap_err(),
        SessionError::Provider(ProviderError::Cancelled)
    );
    assert_eq!(store.active_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn abandoned_background_fetch_stops_at_session_expiry() {
    let provider = Arc::new(FakeProvider::new().with_timeout(Duration::from_secs(3600)));
    let clock = TestClock::new(START_TS);
    let store = SessionStore::with_clock(
        provider.clone(),
        SessionLimits {
            session_ttl_secs: 1,
            max_sessions: 16,
        },
        clock.clone(),
    );

    let (sid, expires_at) = store
        .create(spec(Side::Tutor, VerificationLevel::all_checks()))
        .unwrap();
    let handle = store
        .start_auth(&sid, identity("verified-native"), AuthMethod::Kakao)
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(!provider.approve(&handle));

    clock.set(expires_at.0);
    assert_eq!(store.evict_expired(), 1);
    assert_eq!(store.active_count(), 0);
}

#[tokio::test]
async fn start_auth_failure_reverts_session_to_open_for_retry() {
    let provider = Arc::new(FakeProvider::new());
    let clock = TestClock::new(START_TS);
    let store = SessionStore::with_clock(provider.clone(), SessionStore::DEFAULT_LIMITS, clock);

    let (sid, _) = store
        .create(spec(Side::Tutor, VerificationLevel::all_checks()))
        .unwrap();
    let err = store
        .start_auth(&sid, identity("unknown-typo"), AuthMethod::Kakao)
        .await
        .unwrap_err();
    assert_eq!(err, SessionError::Provider(ProviderError::NotFound));
    assert_eq!(store.active_count(), 1);
    assert_eq!(store.inspect(&sid).unwrap().phase, SessionPhase::Open);

    let handle = store
        .start_auth(&sid, identity("verified-native"), AuthMethod::Kakao)
        .await
        .unwrap();
    assert!(provider.approve(&handle));
}

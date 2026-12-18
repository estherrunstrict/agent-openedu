use std::time::{Duration, Instant};

use enclave::{
    AuthMethod, BirthDate, Carrier, CheckStatus, CredentialChecks, CredentialProvider,
    FakeProvider, Identity, PERSONAS, PartyAnswers, PartyConstraints, Pending, ProviderError,
    Secret, SeekerSubmission, TutorSubmission, to_party_constraints,
};
use engine::{
    AgeBand, AnxietyBand, DimensionScore, DimensionScores, DistrictBand, GoalTrack,
    LearnerArchetype, LearnerProfile, Modality, SlotMask, TutorArchetype, Won, WtcBand,
};

fn identity(name: &str) -> Secret<Identity> {
    Secret::new(Identity {
        name: name.to_owned(),
        birth_date: BirthDate {
            year: 1991,
            month: 4,
            day: 17,
        },
        phone: "01012345678".into(),
        carrier: Carrier::Kt,
    })
}

fn tutor_answers() -> PartyAnswers {
    PartyAnswers::Tutor(TutorSubmission {
        min_floor_won: Won::new(65_000).unwrap(),
        tutor_archetype: TutorArchetype::TypeCMentoring,
        supported_tracks: vec![GoalTrack::BusinessConversation],
        supported_age_bands: vec![AgeBand::AdultExec],
        slot_mask: SlotMask::from_slots(&[18, 19, 42]).unwrap(),
        modality: Modality::Online,
        district_band: DistrictBand::OnlineOnly,
        open_edu_affiliated: false,
        contact_channel: "kakao:tutor_fixture".into(),
    })
}

fn seeker_answers() -> PartyAnswers {
    PartyAnswers::Seeker(SeekerSubmission {
        max_budget_won: Won::new(90_000).unwrap(),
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
        contact_channel: "kakao:seeker_fixture".into(),
    })
}

async fn start(provider: &FakeProvider, persona: &str) -> Result<Pending, ProviderError> {
    provider
        .start(&identity(&format!("테스트 {persona}")), AuthMethod::Kakao)
        .await
}

async fn fetch_approved(
    provider: &FakeProvider,
    persona: &str,
    answers: PartyAnswers,
) -> Result<PartyConstraints, ProviderError> {
    let pending = start(provider, persona).await?;
    assert!(provider.approve(pending.handle()), "{persona}");
    let record = provider.fetch(pending).await?;
    let (constraints, _contact) = to_party_constraints(record, answers).unwrap();
    Ok(constraints)
}

const ALL_CLEAR: CredentialChecks = CredentialChecks {
    identity: CheckStatus::Clear,
    business_registration: CheckStatus::Clear,
    personal_tutor_registration: CheckStatus::Clear,
};

#[tokio::test]
async fn every_approving_persona_converts_with_expected_checks() {
    let provider = FakeProvider::new();
    let expected: [(&str, bool, CredentialChecks, bool); 6] = [
        ("verified-native", false, ALL_CLEAR, false),
        ("verified-bilingual", false, ALL_CLEAR, false),
        ("openedu-staff", false, ALL_CLEAR, true),
        (
            "unregistered-tutor",
            false,
            CredentialChecks {
                identity: CheckStatus::Clear,
                business_registration: CheckStatus::Found,
                personal_tutor_registration: CheckStatus::Found,
            },
            false,
        ),
        (
            "expired-visa",
            false,
            CredentialChecks {
                identity: CheckStatus::Found,
                business_registration: CheckStatus::Clear,
                personal_tutor_registration: CheckStatus::Clear,
            },
            false,
        ),
        ("seeker-verified", true, ALL_CLEAR, false),
    ];

    for (persona, is_seeker, checks, expected_affiliated) in expected {
        let answers = if is_seeker {
            seeker_answers()
        } else {
            tutor_answers()
        };
        let constraints = fetch_approved(&provider, persona, answers).await.unwrap();
        assert_eq!(constraints.credential_checks(), &checks, "{persona}");
        if let PartyConstraints::Tutor(t) = constraints {
            assert_eq!(t.open_edu_affiliated, expected_affiliated, "{persona}");
        }
    }
    assert_eq!(PERSONAS.len(), 8);
}

#[tokio::test]
async fn cancel_persona_is_cancelled_immediately() {
    let provider = FakeProvider::new();
    let pending = start(&provider, "cancel").await.unwrap();
    assert!(!provider.approve(pending.handle()));
    let started = Instant::now();
    assert_eq!(
        provider.fetch(pending).await.unwrap_err(),
        ProviderError::Cancelled
    );
    assert!(started.elapsed() < Duration::from_millis(100));
}

#[tokio::test]
async fn timeout_persona_ignores_approval_and_times_out() {
    let provider = FakeProvider::new().with_timeout(Duration::from_millis(150));
    let pending = start(&provider, "timeout").await.unwrap();
    assert!(!provider.approve(pending.handle()));
    let started = Instant::now();
    assert_eq!(
        provider.fetch(pending).await.unwrap_err(),
        ProviderError::TimedOut
    );
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(150) && waited < Duration::from_millis(400));
}

#[tokio::test]
async fn cancel_on_phone_cancels_approving_persona() {
    let provider = FakeProvider::new();
    let pending = start(&provider, "verified-native").await.unwrap();
    assert!(provider.cancel(pending.handle()));
    assert!(!provider.approve(pending.handle()));
    assert_eq!(
        provider.fetch(pending).await.unwrap_err(),
        ProviderError::Cancelled
    );
}

#[tokio::test]
async fn approval_after_wait_starts_is_observed() {
    let provider = std::sync::Arc::new(FakeProvider::new());
    let pending = start(&provider, "verified-bilingual").await.unwrap();
    let handle = pending.handle().clone();
    let approver = provider.clone();
    let tap = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        approver.approve(&handle)
    });
    let record = provider.fetch(pending).await.unwrap();
    assert!(tap.await.unwrap());
    assert_eq!(format!("{record:?}"), "VerifyRecord(..)");
}

#[tokio::test]
async fn handles_are_unguessable_redacted_and_provider_bound() {
    let (a, b) = (FakeProvider::new(), FakeProvider::new());
    let pending = start(&a, "verified-native").await.unwrap();
    let id = pending.handle().to_string();
    assert!(id.starts_with("fake-") && id.len() == 5 + 32, "{id}");
    assert_eq!(format!("{:?}", pending.handle()), "Handle(..)");
    assert!(!b.approve(pending.handle()));
    assert_eq!(b.fetch(pending).await.unwrap_err(), ProviderError::NotFound);
}

#[tokio::test]
async fn dropped_wait_forgets_phone_channel() {
    let provider = FakeProvider::new();
    let pending = start(&provider, "verified-native").await.unwrap();
    let handle = pending.handle().clone();
    let wait = provider.fetch(pending);
    let _ = tokio::time::timeout(Duration::from_millis(20), wait).await;
    assert!(!provider.approve(&handle));
}

#[tokio::test]
async fn unknown_personas_and_names_return_not_found() {
    let provider = FakeProvider::new();
    for name in [
        "테스트 nobody",
        "verified-native",
        "테스트verified-native",
        "네이티브강사(가상)",
        "",
    ] {
        assert_eq!(
            provider
                .start(&identity(name), AuthMethod::Pass)
                .await
                .unwrap_err(),
            ProviderError::NotFound,
            "{name:?}"
        );
    }
}

#[tokio::test]
async fn every_fixture_is_synthetic_and_valid() {
    for (key, text) in PERSONAS {
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        let name = value["name"].as_str().unwrap();
        assert!(name.ends_with("(가상)"), "{key}: {name}");
        FakeProvider::new().with_persona(key, text).unwrap();
    }
}

#[tokio::test]
async fn malformed_fixture_is_rejected() {
    let err = FakeProvider::new()
        .with_persona("broken", "{\"name\": \"x(가상)\"}")
        .err()
        .unwrap();
    assert_eq!(err, ProviderError::Malformed { field: "fixture" });
}

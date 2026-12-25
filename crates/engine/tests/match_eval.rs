use engine::{
    AgeBand, AnxietyBand, DistrictBand, FeeCompatibility, FitTier, GoalTrack, LearnerArchetype,
    LearnerProfile, Modality, SeekerConstraints, SlotMask, TutorArchetype, TutorCategory,
    TutorConstraints, VerificationLevel, VerificationTrack, Won, evaluate_match,
    project_public_card,
};

fn base_seeker(max_budget: i64) -> SeekerConstraints {
    SeekerConstraints {
        max_budget_won: Won(max_budget),
        learner: LearnerProfile {
            anxiety_band: AnxietyBand::Moderate,
            wtc_band: engine::WtcBand::Moderate,
            dimension_scores: [3, 3, 4, 2, 3],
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

fn base_tutor(min_floor: i64, affiliated: bool) -> TutorConstraints {
    TutorConstraints {
        min_floor_won: Won(min_floor),
        archetype: TutorArchetype::TypeCMentoring,
        supported_tracks: vec![GoalTrack::BusinessConversation, GoalTrack::Presentation],
        supported_ages: vec![AgeBand::AdultExec],
        slot_mask: SlotMask([0b1100, 0, 0]),
        modality: Modality::Online,
        district_band: DistrictBand::AnyOnline,
        open_edu_affiliated: affiliated,
        verification_level: VerificationLevel::SelfDeclared,
        tutor_category: TutorCategory::KoreanNational,
        checks: Default::default(),
    }
}

#[test]
fn strong_fit_and_no_forbidden_keys() {
    let outcome = evaluate_match(&base_seeker(85_000), &base_tutor(55_000, true)).unwrap();
    assert_eq!(outcome.report.fit_tier, FitTier::StrongFit);
    assert_eq!(
        outcome.report.fee_compatibility,
        FeeCompatibility::StrongOverlap
    );
    assert_eq!(outcome.report.overlapping_slot_count, 2);

    let json = serde_json::to_string(&outcome.report).unwrap();
    assert!(!json.contains("max_budget"));
    assert!(!json.contains("min_floor"));
    assert!(!json.contains("failed_checks"));
    assert!(!json.contains("85000"));
    assert!(!json.contains("55000"));
}

#[test]
fn affiliation_never_changes_score_or_tier() {
    let a = evaluate_match(&base_seeker(80_000), &base_tutor(60_000, true)).unwrap();
    let b = evaluate_match(&base_seeker(80_000), &base_tutor(60_000, false)).unwrap();
    assert_eq!(a.report.fit_tier, b.report.fit_tier);
    assert_eq!(a.report.fee_compatibility, b.report.fee_compatibility);
    assert_eq!(a.report.suggested_fee_band, b.report.suggested_fee_band);
    assert_eq!(a.report.curriculum_fit_band, b.report.curriculum_fit_band);
    assert!(a.report.open_edu_affiliated);
    assert!(!b.report.open_edu_affiliated);
}

#[test]
fn out_of_range_and_no_slots_are_no_fit() {
    let gap = evaluate_match(&base_seeker(35_000), &base_tutor(85_000, false)).unwrap();
    assert_eq!(gap.report.fit_tier, FitTier::NoFit);
    assert_eq!(gap.report.fee_compatibility, FeeCompatibility::OutOfRange);
    assert!(gap.report.suggested_fee_band.is_none());

    let mut s = base_seeker(90_000);
    s.slot_mask = SlotMask([0, 0, 0]);
    let no_slot = evaluate_match(&s, &base_tutor(50_000, false)).unwrap();
    assert_eq!(no_slot.report.fit_tier, FitTier::NoFit);
    assert_eq!(no_slot.report.overlapping_slot_count, 0);
}

#[test]
fn public_card_omits_exact_floor() {
    let card = project_public_card(&base_tutor(67_500, true)).unwrap();
    let json = serde_json::to_string(&card).unwrap();
    assert!(!json.contains("min_floor"));
    assert!(!json.contains("67500"));
    assert_eq!(card.fee_band.min_won, Won(60_000));
    assert_eq!(card.fee_band.max_won, Won(80_000));
}

#[test]
fn rejects_out_of_bounds_money() {
    assert!(evaluate_match(&base_seeker(-1), &base_tutor(50_000, false)).is_err());
    assert!(evaluate_match(&base_seeker(1_500_000), &base_tutor(50_000, false)).is_err());
}

#[test]
fn overseas_tutor_requires_online_and_uses_overseas_track() {
    let mut tutor = base_tutor(50_000, false);
    tutor.tutor_category = TutorCategory::OverseasForeign;
    tutor.modality = Modality::InPerson;
    assert!(project_public_card(&tutor).is_err());

    tutor.modality = Modality::Online;
    tutor.verification_level = VerificationLevel::Verified {
        checks: Default::default(),
    };
    let card = project_public_card(&tutor).unwrap();
    assert_eq!(card.tutor_category, TutorCategory::OverseasForeign);
    assert_eq!(card.verification_track, VerificationTrack::OverseasVerified);
}

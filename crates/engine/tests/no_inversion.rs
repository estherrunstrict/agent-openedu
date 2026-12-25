use std::collections::HashSet;

use engine::{
    AgeBand, AnxietyBand, DistrictBand, GoalTrack, LearnerArchetype, LearnerProfile,
    MAX_HOURLY_WON, Modality, NARROWEST_FEE_BAND, SeekerConstraints, SlotMask, TutorArchetype,
    TutorCategory, TutorConstraints, VerificationLevel, Won, WtcBand, evaluate_match,
};

fn seeker_with_budget(w: i64) -> SeekerConstraints {
    SeekerConstraints {
        max_budget_won: Won(w),
        learner: LearnerProfile {
            anxiety_band: AnxietyBand::Low,
            wtc_band: WtcBand::High,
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

fn tutor_with_floor(w: i64) -> TutorConstraints {
    TutorConstraints {
        min_floor_won: Won(w),
        archetype: TutorArchetype::TypeCMentoring,
        supported_tracks: vec![GoalTrack::BusinessConversation],
        supported_ages: vec![AgeBand::AdultExec],
        slot_mask: SlotMask([0b1111, 0, 0]),
        modality: Modality::Online,
        district_band: DistrictBand::AnyOnline,
        open_edu_affiliated: false,
        verification_level: VerificationLevel::SelfDeclared,
        tutor_category: TutorCategory::KoreanNational,
        checks: Default::default(),
    }
}

/// Sweeps 10,000 seeker-tutor pairs and confirms that for every coarse band,
/// all distinct exact tutor floors inside that band produce identical `MatchReport`s
/// even across repeated-room budget probes.
#[test]
fn no_inversion_10000_pairs_and_repeated_probes() {
    let mut seed: u64 = 0x5EED_0E04_2026_0001;
    let mut next_u64 = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        seed
    };

    let mut pair_count = 0usize;
    let mut unique_reports = HashSet::new();

    for _ in 0..10_000 {
        let seeker_budget = (next_u64() as i64).rem_euclid(MAX_HOURLY_WON + 1);
        let tutor_floor = (next_u64() as i64).rem_euclid(MAX_HOURLY_WON);
        let band_start = (tutor_floor / NARROWEST_FEE_BAND) * NARROWEST_FEE_BAND;
        let band_low = band_start;
        let band_high = band_start + NARROWEST_FEE_BAND - 1;

        let r_mid = evaluate_match(
            &seeker_with_budget(seeker_budget),
            &tutor_with_floor(tutor_floor),
        )
        .unwrap()
        .report;
        let r_low = evaluate_match(
            &seeker_with_budget(seeker_budget),
            &tutor_with_floor(band_low),
        )
        .unwrap()
        .report;
        let r_high = evaluate_match(
            &seeker_with_budget(seeker_budget),
            &tutor_with_floor(band_high),
        )
        .unwrap()
        .report;

        assert_eq!(r_mid, r_low, "report varied inside same ₩20,000 tutor band");
        assert_eq!(
            r_mid, r_high,
            "report varied inside same ₩20,000 tutor band"
        );

        unique_reports.insert(serde_json::to_string(&r_mid).unwrap());
        pair_count += 1;
    }

    assert_eq!(pair_count, 10_000);
    assert!(unique_reports.len() >= 4);

    // Repeated-room probe: seeker sweeps every ₩1,000 from 0 to 200,000 against two tutors
    // in the same band (60,000 and 79,999). Both must yield identical report sequences.
    for probe in (0..=200_000).step_by(1_000) {
        let a = evaluate_match(&seeker_with_budget(probe), &tutor_with_floor(60_000))
            .unwrap()
            .report;
        let b = evaluate_match(&seeker_with_budget(probe), &tutor_with_floor(79_999))
            .unwrap()
            .report;
        assert_eq!(
            a, b,
            "repeated-room probe distinguished floors inside one band at {probe}"
        );
    }
}

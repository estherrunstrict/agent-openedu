use engine::{
    CheckKind, CheckStatus, CredentialChecks, DimensionScore, FeeCompatibility, FitTier,
    MAX_HOURLY_WON, MatchError, MatchOutcome, NARROWEST_FEE_BAND, SeekerConstraints, SlotMask,
    TutorConstraints, Won, evaluate_match, project_public_card,
};
use serde::Deserialize;
use serde_json::Value;

const PAIR_FIT: &str = include_str!("../../../fixtures/engine/pair-fit.json");
const PAIR_FIT_EXPECTED: &str = include_str!("../../../fixtures/engine/pair-fit.expected.json");
const PAIR_GAP: &str = include_str!("../../../fixtures/engine/pair-gap.json");
const PAIR_GAP_EXPECTED: &str = include_str!("../../../fixtures/engine/pair-gap.expected.json");

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PairFixture {
    seeker: SeekerConstraints,
    tutor: TutorConstraints,
}

fn load_pair(json: &str) -> PairFixture {
    serde_json::from_str(json).expect("fixture parses cleanly")
}

fn collect_keys(value: &Value, keys: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                keys.push(key.clone());
                collect_keys(child, keys);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_keys(item, keys);
            }
        }
        _ => {}
    }
}

#[test]
fn fixtures_match_expected_outputs() {
    for (name, input, expected) in [
        ("pair-fit", PAIR_FIT, PAIR_FIT_EXPECTED),
        ("pair-gap", PAIR_GAP, PAIR_GAP_EXPECTED),
    ] {
        let pair = load_pair(input);
        let outcome = evaluate_match(&pair.seeker, &pair.tutor).expect("fixture evaluates");
        let expected_outcome: MatchOutcome =
            serde_json::from_str(expected).expect("expected fixture parses");
        assert_eq!(outcome, expected_outcome, "{name} structural equality");

        let rendered = serde_json::to_string_pretty(&outcome).expect("serialize outcome");
        assert_eq!(rendered.trim(), expected.trim(), "{name} JSON formatting");
    }
}

#[test]
fn evaluation_and_public_card_are_deterministic_across_list_order() {
    let pair = load_pair(PAIR_FIT);
    let first = evaluate_match(&pair.seeker, &pair.tutor).unwrap();
    let second = evaluate_match(&pair.seeker, &pair.tutor).unwrap();
    assert_eq!(first, second);

    let mut reordered = pair.tutor.clone();
    reordered.supported_tracks.reverse();
    reordered.supported_age_bands.reverse();
    reordered
        .supported_tracks
        .push(pair.tutor.supported_tracks[0]);

    let reordered_outcome = evaluate_match(&pair.seeker, &reordered).unwrap();
    assert_eq!(first, reordered_outcome);
    assert_eq!(
        project_public_card(&pair.tutor),
        project_public_card(&reordered)
    );
}

#[test]
fn open_edu_affiliation_never_alters_fit_or_advice() {
    let mut pair = load_pair(PAIR_FIT);
    pair.tutor.open_edu_affiliated = true;
    let affiliated = evaluate_match(&pair.seeker, &pair.tutor).unwrap();

    pair.tutor.open_edu_affiliated = false;
    let independent = evaluate_match(&pair.seeker, &pair.tutor).unwrap();

    assert!(affiliated.report.open_edu_affiliated);
    assert!(!independent.report.open_edu_affiliated);
    assert_eq!(affiliated.report.fit_tier, independent.report.fit_tier);
    assert_eq!(
        affiliated.report.fee_compatibility,
        independent.report.fee_compatibility
    );
    assert_eq!(
        affiliated.report.suggested_fee_band,
        independent.report.suggested_fee_band
    );
    assert_eq!(
        affiliated.report.overlapping_slot_count,
        independent.report.overlapping_slot_count
    );
    assert_eq!(
        affiliated.report.curriculum_fit_band,
        independent.report.curriculum_fit_band
    );
    assert_eq!(
        affiliated.report.verification_summary,
        independent.report.verification_summary
    );
    assert_eq!(affiliated.seeker_private, independent.seeker_private);
    assert_eq!(affiliated.tutor_private, independent.tutor_private);
}

#[test]
fn zero_overlapping_slots_produces_no_fit() {
    let mut pair = load_pair(PAIR_FIT);
    pair.seeker.slot_mask = SlotMask::from_slots(&[0, 1, 2]).unwrap();
    pair.tutor.slot_mask = SlotMask::from_slots(&[100, 101, 102]).unwrap();

    let outcome = evaluate_match(&pair.seeker, &pair.tutor).unwrap();
    assert_eq!(outcome.report.fit_tier, FitTier::NoFit);
    assert_eq!(outcome.report.overlapping_slot_count, 0);
}

#[test]
fn symmetric_credential_checks_enforced_and_failures_stay_private() {
    let mut pair = load_pair(PAIR_FIT);
    pair.seeker.credential_checks = CredentialChecks {
        identity: CheckStatus::Clear,
        business_registration: CheckStatus::NotChecked,
        personal_tutor_registration: CheckStatus::NotChecked,
    };
    pair.tutor.credential_checks = CredentialChecks::NONE;

    let err = evaluate_match(&pair.seeker, &pair.tutor).unwrap_err();
    assert_eq!(
        err,
        MatchError::CredentialChecksMismatch {
            differ: vec![CheckKind::Identity],
        }
    );

    pair.tutor.credential_checks = CredentialChecks {
        identity: CheckStatus::Found,
        business_registration: CheckStatus::NotChecked,
        personal_tutor_registration: CheckStatus::NotChecked,
    };
    let outcome = evaluate_match(&pair.seeker, &pair.tutor).unwrap();
    assert_eq!(
        outcome.report.verification_summary.checked,
        vec![CheckKind::Identity]
    );
    assert!(!outcome.report.verification_summary.all_clear);
    assert!(outcome.seeker_private.failed_checks.is_empty());
    assert_eq!(
        outcome.tutor_private.failed_checks,
        vec![CheckKind::Identity]
    );

    let report_json = serde_json::to_value(&outcome.report).unwrap();
    let mut keys = Vec::new();
    collect_keys(&report_json, &mut keys);
    for forbidden in [
        "max_budget",
        "max_budget_won",
        "min_floor",
        "min_floor_won",
        "failed_checks",
    ] {
        assert!(
            !keys.iter().any(|k| k == forbidden),
            "MatchReport JSON must never contain key {forbidden:?}; got {keys:?}"
        );
    }
}

#[test]
fn public_tutor_card_omits_min_floor_and_exact_slots() {
    let pair = load_pair(PAIR_FIT);
    let card = project_public_card(&pair.tutor);
    assert_eq!(card.fee_band.min_won.get(), 60_000);
    assert_eq!(card.fee_band.max_won.get(), 80_000);
    assert_eq!(card.open_edu_affiliated, pair.tutor.open_edu_affiliated);

    let card_json = serde_json::to_value(&card).unwrap();
    let mut keys = Vec::new();
    collect_keys(&card_json, &mut keys);
    for forbidden in ["min_floor", "min_floor_won", "slot_mask", "failed_checks"] {
        assert!(
            !keys.iter().any(|k| k == forbidden),
            "PublicTutorCard JSON must never contain key {forbidden:?}; got {keys:?}"
        );
    }
}

#[test]
fn invalid_bounds_are_rejected_at_type_and_serde_boundaries() {
    assert!(Won::new(-1).is_err());
    assert!(Won::new(MAX_HOURLY_WON + 1).is_err());
    assert!(Won::new(0).is_ok());
    assert!(Won::new(MAX_HOURLY_WON).is_ok());

    assert!(DimensionScore::new(0).is_err());
    assert!(DimensionScore::new(6).is_err());
    assert!(SlotMask::new([0, 0, 1u64 << 40]).is_err());
    assert!(SlotMask::from_slots(&[168]).is_err());

    let negative_json = PAIR_FIT.replace("95000", "-1000");
    assert!(serde_json::from_str::<PairFixture>(&negative_json).is_err());

    let over_cap_json = PAIR_FIT.replace("95000", "1000001");
    assert!(serde_json::from_str::<PairFixture>(&over_cap_json).is_err());
}

#[test]
fn match_report_changes_only_on_20k_coarse_band_edges() {
    let mut pair = load_pair(PAIR_FIT);
    pair.tutor.min_floor_won = Won::new(65_000).unwrap();

    let mut prev_report = None;
    let mut transitions = Vec::new();
    for budget in (40_000..=100_000).step_by(1_000) {
        pair.seeker.max_budget_won = Won::new(budget).unwrap();
        let report = evaluate_match(&pair.seeker, &pair.tutor).unwrap().report;
        if let Some(prev) = prev_report
            && prev != report
        {
            transitions.push(budget);
        }
        prev_report = Some(report);
    }

    assert!(!transitions.is_empty());
    for edge in &transitions {
        assert_eq!(
            edge % NARROWEST_FEE_BAND,
            0,
            "MatchReport changed off the 20k grid at {edge}"
        );
    }
    assert_eq!(transitions, vec![60_000, 80_000, 100_000]);

    pair.seeker.max_budget_won = Won::new(39_000).unwrap();
    assert_eq!(
        evaluate_match(&pair.seeker, &pair.tutor)
            .unwrap()
            .report
            .fee_compatibility,
        FeeCompatibility::OutOfRange
    );
}

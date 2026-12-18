use std::time::Instant;

use engine::{
    AgeBand, AnxietyBand, CheckStatus, CredentialChecks, DimensionScore, DimensionScores,
    DistrictBand, GoalTrack, LearnerArchetype, LearnerProfile, MAX_HOURLY_WON, Modality,
    NARROWEST_FEE_BAND, SeekerConstraints, SlotMask, TutorArchetype, TutorConstraints, Won,
    WtcBand, evaluate_match,
};

const PAIRS: usize = 10_000;
const SWEEP_PAIRS: usize = 200;
const SWEEP_STEP: i64 = NARROWEST_FEE_BAND / 4;
const DEFAULT_SEED: u64 = 0x5EED_2026_1218;

const DISTRICTS: [DistrictBand; 11] = [
    DistrictBand::GangnamSeocho,
    DistrictBand::SongpaGangdong,
    DistrictBand::YongsanMapo,
    DistrictBand::JongnoJung,
    DistrictBand::MokdongYangcheon,
    DistrictBand::NowonJunggye,
    DistrictBand::SeoulOther,
    DistrictBand::BundangPangyo,
    DistrictBand::GyeonggiIncheon,
    DistrictBand::RegionalOther,
    DistrictBand::OnlineOnly,
];

const ANXIETY_BANDS: [AnxietyBand; 3] =
    [AnxietyBand::Low, AnxietyBand::Moderate, AnxietyBand::High];
const WTC_BANDS: [WtcBand; 3] = [WtcBand::Low, WtcBand::Moderate, WtcBand::High];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.below((hi - lo + 1) as u64) as i64
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
}

fn seed() -> u64 {
    match std::env::var("NO_INVERSION_SEED") {
        Ok(s) => s
            .strip_prefix("0x")
            .map_or_else(|| s.parse(), |hex| u64::from_str_radix(hex, 16))
            .expect("NO_INVERSION_SEED is a u64"),
        Err(_) => DEFAULT_SEED,
    }
}

fn sample_won(rng: &mut Rng) -> Won {
    let raw = match rng.below(10) {
        0 => rng.pick(&[
            0,
            1,
            19_999,
            20_000,
            979_999,
            980_000,
            999_999,
            MAX_HOURLY_WON,
        ]),
        1..=6 => rng.range(20_000, 180_000),
        _ => rng.range(0, MAX_HOURLY_WON),
    };
    Won::new(raw).unwrap()
}

fn sample_slots(rng: &mut Rng) -> SlotMask {
    let w0 = rng.next() & 0x00FF_FFFF;
    let w1 = rng.next() & 0x00FF_FFFF;
    let w2 = rng.next() & 0x0000_00FF;
    SlotMask::new([w0, w1, w2]).unwrap()
}

fn sample_checks(rng: &mut Rng, enabled: [bool; 3]) -> CredentialChecks {
    let mut status = |on: bool| match (on, rng.below(5)) {
        (false, _) => CheckStatus::NotChecked,
        (true, 0) => CheckStatus::Found,
        (true, _) => CheckStatus::Clear,
    };
    CredentialChecks {
        identity: status(enabled[0]),
        business_registration: status(enabled[1]),
        personal_tutor_registration: status(enabled[2]),
    }
}

fn sample_pair(rng: &mut Rng) -> (SeekerConstraints, TutorConstraints) {
    let anxiety = rng.pick(&ANXIETY_BANDS);
    let wtc = rng.pick(&WTC_BANDS);
    let score = |r: &mut Rng| DimensionScore::new(r.range(1, 5) as u8).unwrap();
    let dimensions = DimensionScores {
        logical: score(rng),
        creative: score(rng),
        inquiry: score(rng),
        resilience: score(rng),
        expression: score(rng),
    };
    let goal_track = rng.pick(&GoalTrack::ALL);
    let age_band = rng.pick(&AgeBand::ALL);
    let checked = [rng.below(3) > 0, rng.below(3) > 0, rng.below(4) == 0];

    let seeker = SeekerConstraints {
        max_budget_won: sample_won(rng),
        learner_profile: LearnerProfile {
            anxiety_band: anxiety,
            wtc_band: wtc,
            dimensions,
            archetype: LearnerArchetype::from_bands(anxiety, wtc),
        },
        goal_track,
        slot_mask: sample_slots(rng),
        modality: rng.pick(&Modality::ALL),
        district_band: rng.pick(&DISTRICTS),
        age_band,
        credential_checks: sample_checks(rng, checked),
    };

    let mut supported_tracks = vec![goal_track];
    if rng.below(5) == 0 {
        supported_tracks.clear();
    }
    supported_tracks.push(rng.pick(&GoalTrack::ALL));

    let mut supported_age_bands = vec![age_band];
    if rng.below(6) == 0 {
        supported_age_bands.clear();
    }
    supported_age_bands.push(rng.pick(&AgeBand::ALL));

    let tutor = TutorConstraints {
        min_floor_won: sample_won(rng),
        tutor_archetype: rng.pick(&TutorArchetype::ALL),
        supported_tracks,
        supported_age_bands,
        slot_mask: sample_slots(rng),
        modality: rng.pick(&Modality::ALL),
        district_band: rng.pick(&DISTRICTS),
        open_edu_affiliated: rng.below(2) == 0,
        credential_checks: sample_checks(rng, checked),
    };

    (seeker, tutor)
}

fn reach(truth: i64, limit: i64, same: &impl Fn(i64) -> bool) -> i64 {
    let dir = if limit >= truth { 1 } else { -1 };
    let mut good = truth;
    let mut step: i64 = 1_000;
    while good != limit {
        let probe = if dir > 0 {
            good.saturating_add(step).min(limit)
        } else {
            good.saturating_sub(step).max(limit)
        };
        if same(probe) {
            good = probe;
            step = step.saturating_mul(2);
            continue;
        }
        let mut bad = probe;
        while (bad - good).abs() > 1 {
            let mid = good + (bad - good) / 2;
            if same(mid) {
                good = mid;
            } else {
                bad = mid;
            }
        }
        break;
    }
    good
}

fn span(truth: i64, same: impl Fn(i64) -> bool) -> i64 {
    reach(truth, MAX_HOURLY_WON, &same) - reach(truth, 0, &same) + 1
}

#[test]
fn no_inversion_holds_for_10000_generated_pairs() {
    let started = Instant::now();
    let seed = seed();
    let mut rng = Rng(seed);
    let mut fit_counts = [0usize; 4];
    let mut fee_counts = [0usize; 4];
    let mut min_tutor_span = i64::MAX;
    let mut min_seeker_span = i64::MAX;

    for i in 0..PAIRS {
        let (seeker, tutor) = sample_pair(&mut rng);
        let baseline = evaluate_match(&seeker, &tutor).unwrap();
        fit_counts[baseline.report.fit_tier as usize] += 1;
        fee_counts[baseline.report.fee_compatibility as usize] += 1;

        let seeker_view = (baseline.report.clone(), baseline.seeker_private.clone());
        let tutor_span = span(tutor.min_floor_won.get(), |candidate_floor| {
            let mut probe = tutor.clone();
            probe.min_floor_won = Won::new(candidate_floor).unwrap();
            let out = evaluate_match(&seeker, &probe).unwrap();
            (out.report, out.seeker_private) == seeker_view
        });
        assert!(
            tutor_span >= NARROWEST_FEE_BAND,
            "seed {seed:#x}, pair {i}: tutor floor pinned to {tutor_span} won (< {NARROWEST_FEE_BAND})"
        );
        min_tutor_span = min_tutor_span.min(tutor_span);

        let tutor_view = (baseline.report, baseline.tutor_private);
        let seeker_span = span(seeker.max_budget_won.get(), |candidate_budget| {
            let mut probe = seeker.clone();
            probe.max_budget_won = Won::new(candidate_budget).unwrap();
            let out = evaluate_match(&probe, &tutor).unwrap();
            (out.report, out.tutor_private) == tutor_view
        });
        assert!(
            seeker_span >= NARROWEST_FEE_BAND,
            "seed {seed:#x}, pair {i}: seeker budget pinned to {seeker_span} won (< {NARROWEST_FEE_BAND})"
        );
        min_seeker_span = min_seeker_span.min(seeker_span);
    }

    println!(
        "no_inversion (pairs): seed={seed:#x} pairs={PAIRS} elapsed={:.2?} min_tutor_span={min_tutor_span} min_seeker_span={min_seeker_span} band={NARROWEST_FEE_BAND}",
        started.elapsed()
    );
    println!(
        "no_inversion (coverage): fit_tiers Strong/Good/Partial/No={fit_counts:?} fee_compat Strong/Tight/SmallGap/OutOfRange={fee_counts:?}"
    );

    assert!(
        fit_counts.iter().all(|c| *c >= 100),
        "generator must cover every FitTier: {fit_counts:?}"
    );
    assert!(
        fee_counts.iter().all(|c| *c >= 100),
        "generator must cover every FeeCompatibility: {fee_counts:?}"
    );
}

#[test]
fn no_inversion_holds_under_repeated_room_budget_sweeps() {
    let started = Instant::now();
    let seed = seed();
    let mut rng = Rng(seed ^ 0xA1_5EE9);
    let mut min_tutor_sweep_span = i64::MAX;
    let mut min_seeker_sweep_span = i64::MAX;

    let probe_points: Vec<Won> = (0..=MAX_HOURLY_WON)
        .step_by(SWEEP_STEP as usize)
        .map(|w| Won::new(w).unwrap())
        .collect();

    for i in 0..SWEEP_PAIRS {
        let (seeker, tutor) = sample_pair(&mut rng);

        let seeker_transcript: Vec<_> = probe_points
            .iter()
            .map(|&budget| {
                let mut s = seeker.clone();
                s.max_budget_won = budget;
                let out = evaluate_match(&s, &tutor).unwrap();
                (budget, out.report, out.seeker_private)
            })
            .collect();

        let tutor_span = span(tutor.min_floor_won.get(), |candidate_floor| {
            let mut t = tutor.clone();
            t.min_floor_won = Won::new(candidate_floor).unwrap();
            seeker_transcript.iter().all(|(budget, report, advice)| {
                let mut s = seeker.clone();
                s.max_budget_won = *budget;
                let out = evaluate_match(&s, &t).unwrap();
                &out.report == report && &out.seeker_private == advice
            })
        });
        assert!(
            tutor_span >= NARROWEST_FEE_BAND,
            "seed {seed:#x}, sweep {i}: repeated seeker rooms pinned tutor floor to {tutor_span} won (< {NARROWEST_FEE_BAND})"
        );
        min_tutor_sweep_span = min_tutor_sweep_span.min(tutor_span);

        let tutor_transcript: Vec<_> = probe_points
            .iter()
            .map(|&floor| {
                let mut t = tutor.clone();
                t.min_floor_won = floor;
                let out = evaluate_match(&seeker, &t).unwrap();
                (floor, out.report, out.tutor_private)
            })
            .collect();

        let seeker_span = span(seeker.max_budget_won.get(), |candidate_budget| {
            let mut s = seeker.clone();
            s.max_budget_won = Won::new(candidate_budget).unwrap();
            tutor_transcript.iter().all(|(floor, report, advice)| {
                let mut t = tutor.clone();
                t.min_floor_won = *floor;
                let out = evaluate_match(&s, &t).unwrap();
                &out.report == report && &out.tutor_private == advice
            })
        });
        assert!(
            seeker_span >= NARROWEST_FEE_BAND,
            "seed {seed:#x}, sweep {i}: repeated tutor rooms pinned seeker budget to {seeker_span} won (< {NARROWEST_FEE_BAND})"
        );
        min_seeker_sweep_span = min_seeker_sweep_span.min(seeker_span);
    }

    println!(
        "no_inversion (repeated-room sweep): seed={seed:#x} pairs={SWEEP_PAIRS} probes_per_pair={} step={SWEEP_STEP} elapsed={:.2?} min_tutor_span={min_tutor_sweep_span} min_seeker_span={min_seeker_sweep_span} band={NARROWEST_FEE_BAND}",
        probe_points.len(),
        started.elapsed()
    );
}

#[test]
fn no_inversion_detector_catches_unbanded_fee_leak() {
    let mut rng = Rng(DEFAULT_SEED);
    let probe_points: Vec<Won> = (0..=MAX_HOURLY_WON)
        .step_by(SWEEP_STEP as usize)
        .map(|w| Won::new(w).unwrap())
        .collect();

    let mut caught = 0usize;
    for _ in 0..20 {
        let (seeker, tutor) = sample_pair(&mut rng);
        let leaky_oracle = |s: &SeekerConstraints, t: &TutorConstraints| {
            let report = evaluate_match(s, t).unwrap().report;
            (report, s.max_budget_won.get() >= t.min_floor_won.get())
        };
        let transcript: Vec<_> = probe_points
            .iter()
            .map(|&budget| {
                let mut s = seeker.clone();
                s.max_budget_won = budget;
                (budget, leaky_oracle(&s, &tutor))
            })
            .collect();
        let tutor_span = span(tutor.min_floor_won.get(), |candidate_floor| {
            let mut t = tutor.clone();
            t.min_floor_won = Won::new(candidate_floor).unwrap();
            transcript.iter().all(|(budget, observed)| {
                let mut s = seeker.clone();
                s.max_budget_won = *budget;
                leaky_oracle(&s, &t) == *observed
            })
        });
        if tutor_span < NARROWEST_FEE_BAND {
            caught += 1;
        }
    }
    assert!(
        caught > 0,
        "repeated-room detector failed to catch raw exact-fee comparison leak"
    );
}

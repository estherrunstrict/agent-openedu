use serde::{Deserialize, Serialize};

use crate::types::{MAX_HOURLY_WON, Won};

pub const NARROWEST_FEE_BAND: i64 = 20_000;
const BAND_COUNT: i64 = MAX_HOURLY_WON / NARROWEST_FEE_BAND;
const MAX_BAND_INDEX: i64 = BAND_COUNT - 1;

// Every band in 0..=MAX_HOURLY_WON must hold at least NARROWEST_FEE_BAND distinct Won values.
const _: () = assert!(MAX_HOURLY_WON % NARROWEST_FEE_BAND == 0);
const _: () = assert!(BAND_COUNT >= 2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeeBand {
    pub min_won: Won,
    pub max_won: Won,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeeCompatibility {
    StrongOverlap,
    TightOverlap,
    SmallGap,
    OutOfRange,
}

pub(crate) fn band_index(won: Won) -> i64 {
    // Clamp MAX_HOURLY_WON into the top [980_000, 1_000_000] band so the upper cap never forms a 1-won singleton.
    (won.get() / NARROWEST_FEE_BAND).min(MAX_BAND_INDEX)
}

pub(crate) fn band_from_index(index: i64) -> FeeBand {
    let clamped = index.clamp(0, MAX_BAND_INDEX);
    let min = clamped * NARROWEST_FEE_BAND;
    let max = (clamped + 1) * NARROWEST_FEE_BAND;
    FeeBand {
        min_won: Won::new(min).expect("clamped band min within 0..=MAX_HOURLY_WON"),
        max_won: Won::new(max).expect("clamped band max within 0..=MAX_HOURLY_WON"),
    }
}

pub fn coarse_fee(won: Won) -> FeeBand {
    band_from_index(band_index(won))
}

pub(crate) fn evaluate_fee(seeker_max: Won, tutor_min: Won) -> (FeeCompatibility, Option<FeeBand>) {
    let seeker_idx = band_index(seeker_max);
    let tutor_idx = band_index(tutor_min);
    let diff = seeker_idx - tutor_idx;
    if diff >= 1 {
        let mid_idx = tutor_idx + (diff / 2);
        (
            FeeCompatibility::StrongOverlap,
            Some(band_from_index(mid_idx)),
        )
    } else if diff == 0 {
        (
            FeeCompatibility::TightOverlap,
            Some(band_from_index(seeker_idx)),
        )
    } else if diff == -1 {
        (FeeCompatibility::SmallGap, None)
    } else {
        (FeeCompatibility::OutOfRange, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coarse_fee_aligns_on_20k_grid_and_clamps_top_cap() {
        let b0 = coarse_fee(Won::new(0).unwrap());
        assert_eq!((b0.min_won.get(), b0.max_won.get()), (0, 20_000));

        let b0_hi = coarse_fee(Won::new(19_999).unwrap());
        assert_eq!(b0, b0_hi);

        let b1 = coarse_fee(Won::new(20_000).unwrap());
        assert_eq!((b1.min_won.get(), b1.max_won.get()), (20_000, 40_000));

        let b_top_lo = coarse_fee(Won::new(980_000).unwrap());
        let b_top_hi = coarse_fee(Won::new(MAX_HOURLY_WON).unwrap());
        assert_eq!(b_top_lo, b_top_hi);
        assert_eq!(
            (b_top_hi.min_won.get(), b_top_hi.max_won.get()),
            (980_000, 1_000_000)
        );
    }

    #[test]
    fn fee_overlap_depends_only_on_coarse_bands() {
        let (compat, suggested) =
            evaluate_fee(Won::new(95_000).unwrap(), Won::new(65_000).unwrap());
        assert_eq!(compat, FeeCompatibility::StrongOverlap);
        assert_eq!(
            suggested,
            Some(FeeBand {
                min_won: Won::new(60_000).unwrap(),
                max_won: Won::new(80_000).unwrap(),
            })
        );

        let (tight, tight_band) =
            evaluate_fee(Won::new(61_000).unwrap(), Won::new(79_000).unwrap());
        assert_eq!(tight, FeeCompatibility::TightOverlap);
        assert_eq!(
            tight_band,
            Some(FeeBand {
                min_won: Won::new(60_000).unwrap(),
                max_won: Won::new(80_000).unwrap(),
            })
        );

        let (gap, gap_band) = evaluate_fee(Won::new(59_000).unwrap(), Won::new(60_000).unwrap());
        assert_eq!(gap, FeeCompatibility::SmallGap);
        assert_eq!(gap_band, None);

        let (far, far_band) = evaluate_fee(Won::new(39_000).unwrap(), Won::new(80_000).unwrap());
        assert_eq!(far, FeeCompatibility::OutOfRange);
        assert_eq!(far_band, None);
    }
}

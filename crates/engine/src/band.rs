use serde::{Deserialize, Serialize};

use crate::types::{MAX_HOURLY_WON, Won};

/// Minimum coarse band width in KRW per hour.
/// Neither party's exact figure may be narrowed below this width from any `MatchReport`.
pub const NARROWEST_FEE_BAND: i64 = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FeeBand {
    pub min_won: Won,
    pub max_won: Won,
}

impl FeeBand {
    pub fn bucket_index(self) -> i64 {
        self.min_won.0 / NARROWEST_FEE_BAND
    }

    pub fn overlaps(self, other: FeeBand) -> bool {
        self.min_won.0 < other.max_won.0 && other.min_won.0 < self.max_won.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeeCompatibility {
    StrongOverlap,
    TightOverlap,
    SmallGap,
    OutOfRange,
}

/// Snaps an exact hourly KRW amount onto the coarse ₩20,000/hr grid.
/// Bucket `k` covers `[k * 20_000, (k + 1) * 20_000)`.
pub fn coarse_fee(amount: Won) -> FeeBand {
    let clamped = amount.0.clamp(0, MAX_HOURLY_WON);
    let bucket = clamped / NARROWEST_FEE_BAND;
    let min_won = bucket * NARROWEST_FEE_BAND;
    let max_won = min_won + NARROWEST_FEE_BAND;
    FeeBand {
        min_won: Won(min_won),
        max_won: Won(max_won),
    }
}

/// Compares ONLY the coarse-banded versions of seeker max budget and tutor min floor.
/// Because both inputs pass through `coarse_fee` first, the output carries zero sub-band signal.
pub fn compare_fee_bands(seeker_max: Won, tutor_min: Won) -> (FeeCompatibility, Option<FeeBand>) {
    let s_band = coarse_fee(seeker_max);
    let t_band = coarse_fee(tutor_min);
    let diff = s_band.bucket_index() - t_band.bucket_index();

    if diff >= 1 {
        let mid_bucket = (s_band.bucket_index() + t_band.bucket_index()) / 2;
        let suggested = FeeBand {
            min_won: Won(mid_bucket * NARROWEST_FEE_BAND),
            max_won: Won((mid_bucket + 1) * NARROWEST_FEE_BAND),
        };
        (FeeCompatibility::StrongOverlap, Some(suggested))
    } else if diff == 0 {
        (FeeCompatibility::TightOverlap, Some(s_band))
    } else if diff == -1 {
        (FeeCompatibility::SmallGap, Some(t_band))
    } else {
        (FeeCompatibility::OutOfRange, None)
    }
}

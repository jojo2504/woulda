//! Average true range.

use crate::data::Bar;
use crate::indicator::Series;
use crate::indicator::{Indicator, finite, pad, tail_of, true_ranges, wilder_series};

/// Average true range: Wilder smoothing of the true range.
///
/// `TR = max(high - low, |high - prev close|, |low - prev close|)`. The first
/// bar's true range is `high - low` (there is no previous close).
///
/// Warm-up: needs `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Atr {
    period: usize,
}

impl Atr {
    /// ATR over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Atr period must be at least 1");
        Self { period }
    }
}

impl Default for Atr {
    /// ATR(14).
    fn default() -> Self {
        Self::new(14)
    }
}

impl Indicator for Atr {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<f64>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    // Wilder smoothing depends on the whole history: compute every bar in one pass.
    // `true_ranges` turns bad highs, lows and closes into NaN, which poisons
    // every later average.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let atr = wilder_series(&true_ranges(series), self.period);
        pad(series.len(), atr.into_iter().map(finite))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    #[test]
    fn warm_up() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 9.0, 11.0)]);
        assert_eq!(Atr::new(2).value(&bars[..1]), None);
        assert!(Atr::new(2).value(&bars).is_some());
    }

    #[test]
    fn wilder_average_of_true_range() {
        // TR0 = 10 - 8 = 2.
        // TR1 = max(12 - 9, |12 - 9|, |9 - 9|) = 3.
        // TR2 = max(13 - 10, |13 - 11|, |10 - 11|) = 3.
        // Seed = mean(2, 3) = 2.5. Then 2.5 + 0.5 * (3 - 2.5) = 2.75.
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 9.0, 11.0), (13.0, 10.0, 12.0)]);
        approx(Atr::new(2).value(&bars).unwrap(), 2.75);
    }

    #[test]
    fn non_finite_is_none() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (f64::NAN, 9.0, 11.0)]);
        assert_eq!(Atr::new(2).value(&bars), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Atr::new(0);
    }
}

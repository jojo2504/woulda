//! Keltner Channels.

use crate::data::Bar;
use crate::indicator::Series;
use crate::indicator::{
    Bands, Indicator, Source, ema_series, finite, pad, tail_of, true_ranges, wilder_series,
};

/// Keltner Channels: EMA of closes, plus and minus `multiplier` times the
/// Wilder ATR.
///
/// `middle = EMA(close, period)`, `atr = Wilder(true range, atr_period)`,
/// `upper/lower = middle +/- multiplier * atr`.
///
/// Warm-up: `max(period, atr_period)` bars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keltner {
    period: usize,
    atr_period: usize,
    multiplier: f64,
}

impl Keltner {
    /// Channel with an EMA of `period` closes and an ATR of `atr_period`,
    /// `multiplier` ATRs wide.
    ///
    /// # Panics
    ///
    /// Panics if a period is 0, or if `multiplier` is not finite or is negative.
    pub fn new(period: usize, atr_period: usize, multiplier: f64) -> Self {
        assert!(
            period > 0 && atr_period > 0,
            "Keltner periods must be at least 1"
        );
        assert!(
            multiplier.is_finite() && multiplier >= 0.0,
            "Keltner multiplier must be finite and >= 0"
        );
        Self {
            period,
            atr_period,
            multiplier,
        }
    }
}

impl Default for Keltner {
    /// Keltner(20, 10, 2.0).
    fn default() -> Self {
        Self::new(20, 10, 2.0)
    }
}

impl Indicator for Keltner {
    type Output = Bands;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<Bands> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<Bands>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    // EMA and ATR depend on the whole history: compute every bar in one pass.
    fn history(&self, series: &Series<'_>) -> Vec<Option<Bands>> {
        let len = series.len();
        let ema = ema_series(&Source::Close.values(series), self.period);
        let atr = wilder_series(&true_ranges(series), self.atr_period);
        let middle = pad(len, ema.into_iter().map(Some));
        let atr = pad(len, atr.into_iter().map(Some));
        middle
            .into_iter()
            .zip(atr)
            .map(|(middle, atr)| {
                let (middle, atr) = (middle?, atr?);
                let width = self.multiplier * atr;
                Some(Bands {
                    upper: finite(middle + width)?,
                    middle: finite(middle)?,
                    lower: finite(middle - width)?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes, hlc};

    // Hand-computed for Keltner(2, 2, 2.0) on (high, low, close):
    // (10, 8, 9), (12, 11, 11.5), (13, 10, 12).
    // Closes EMA(2), alpha 2/3: seed (9 + 11.5) / 2 = 10.25 at idx 1,
    //   then 10.25 + 2/3 * (12 - 10.25) = 137/12 at idx 2. So middle = 137/12.
    // True ranges: [10 - 8 = 2 (no prev close), max(1, |12 - 9|, |11 - 9|) = 3,
    //   max(3, |13 - 11.5|, |10 - 11.5|) = 3].
    // Wilder ATR(2), alpha 1/2: seed (2 + 3) / 2 = 2.5, then 2.5 + 0.5 * (3 - 2.5) = 2.75.
    // upper = 137/12 + 2 * 2.75 = 203/12. lower = 137/12 - 5.5 = 71/12.
    fn three_bars() -> Vec<Bar> {
        hlc(&[(10.0, 8.0, 9.0), (12.0, 11.0, 11.5), (13.0, 10.0, 12.0)])
    }

    #[test]
    fn hand_computed_bands() {
        let b = Keltner::new(2, 2, 2.0).value(&three_bars()).unwrap();
        approx(b.middle, 137.0 / 12.0);
        approx(b.upper, 203.0 / 12.0);
        approx(b.lower, 71.0 / 12.0);
    }

    #[test]
    fn warm_up_is_max_of_both_periods() {
        let bars = three_bars();
        // period 2, atr_period 3: needs 3 bars for the ATR.
        let k = Keltner::new(2, 3, 2.0);
        assert_eq!(k.value(&bars[..2]), None);
        assert!(k.value(&bars[..3]).is_some());
        // period 3, atr_period 2: needs 3 bars for the EMA.
        let k = Keltner::new(3, 2, 2.0);
        assert_eq!(k.value(&bars[..2]), None);
        assert!(k.value(&bars[..3]).is_some());
    }

    #[test]
    fn flat_series_collapses_bands() {
        let b = Keltner::new(2, 2, 2.0).value(&closes(&[5.0; 3])).unwrap();
        assert_eq!(b.upper, b.middle);
        assert_eq!(b.lower, b.middle);
        approx(b.middle, 5.0);
    }

    #[test]
    fn non_finite_is_none() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 11.0, f64::NAN)]);
        assert_eq!(Keltner::new(2, 2, 2.0).value(&bars), None);
    }

    #[test]
    fn default_params() {
        let k = Keltner::default();
        assert_eq!((k.period, k.atr_period, k.multiplier), (20, 10, 2.0));
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Keltner::new(0, 2, 2.0);
    }

    #[test]
    #[should_panic]
    fn negative_multiplier_panics() {
        Keltner::new(2, 2, -1.0);
    }
}

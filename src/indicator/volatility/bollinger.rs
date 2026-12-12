//! Bollinger Bands.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{
    Bands, Indicator, Source, finite, mean_and_std, rolling_mean_and_std_history,
};
use crate::indicator::{Series, cached_history};

/// Bollinger Bands: mean of the last `period` values, plus and minus `k`
/// population standard deviations.
///
/// Warm-up: needs `period` bars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bollinger<I = Source> {
    period: usize,
    k: f64,
    input: I,
}

impl Bollinger {
    /// Bands over `period` closes, `k` deviations wide.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0, or if `k` is not finite or is negative.
    pub fn new(period: usize, k: f64) -> Self {
        assert!(period > 0, "Bollinger period must be at least 1");
        assert!(
            k.is_finite() && k >= 0.0,
            "Bollinger k must be finite and >= 0"
        );
        Self {
            period,
            k,
            input: Source::Close,
        }
    }
}

impl<I> Bollinger<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator, e.g. `.on(Source::Volume)` or `.on(Rsi::default())`.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Bollinger<J> {
        Bollinger {
            period: self.period,
            k: self.k,
            input,
        }
    }
}

impl Default for Bollinger {
    /// Bollinger(20, 2.0) on close.
    fn default() -> Self {
        Self::new(20, 2.0)
    }
}

impl<I: Indicator<Output = f64>> Bollinger<I> {
    /// Result for one full window of input values, oldest first.
    #[inline]
    fn of_window(&self, window: &[f64]) -> Option<Bands> {
        let (middle, sd) = mean_and_std(window)?;
        let width = self.k * sd;
        Some(Bands {
            upper: finite(middle + width)?,
            middle,
            lower: finite(middle - width)?,
        })
    }
}

impl<I: Indicator<Output = f64>> Indicator for Bollinger<I> {
    type Output = Bands;

    fn key(&self) -> Option<String> {
        Some(format!(
            "{:?}({})",
            (self.period, self.k),
            self.input.key()?
        ))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.input.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<Bands> {
        self.of_window(&self.input.tail(series, self.period)?)
    }

    // Rolling O(n) pass for period > 8; exact per-window pass for small periods.
    fn history(&self, series: &Series<'_>) -> Vec<Option<Bands>> {
        let k = self.k;
        rolling_mean_and_std_history(
            &cached_history(&self.input, series),
            self.period,
            |middle, sd| {
                let width = k * sd;
                Some(Bands {
                    upper: finite(middle + width)?,
                    middle,
                    lower: finite(middle - width)?,
                })
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, bar, closes};

    #[test]
    fn warm_up() {
        assert_eq!(Bollinger::new(3, 2.0).value(&closes(&[1.0, 2.0])), None);
        assert!(
            Bollinger::new(3, 2.0)
                .value(&closes(&[1.0, 2.0, 3.0]))
                .is_some()
        );
    }

    // Hand-computed: last 3 closes [2, 4, 6]. Mean 4. Population variance
    // (4 + 0 + 4) / 3 = 8/3. sd = sqrt(8/3), so 2 * sd = sqrt(32/3).
    #[test]
    fn hand_computed_window() {
        let b = Bollinger::new(3, 2.0)
            .value(&closes(&[10.0, 2.0, 4.0, 6.0]))
            .unwrap();
        approx(b.middle, 4.0);
        approx(b.upper, 4.0 + (32.0f64 / 3.0).sqrt());
        approx(b.lower, 4.0 - (32.0f64 / 3.0).sqrt());
    }

    #[test]
    fn flat_series_collapses_bands() {
        let b = Bollinger::default().value(&closes(&[5.0; 20])).unwrap();
        assert_eq!(b.upper, b.middle);
        assert_eq!(b.lower, b.middle);
        approx(b.middle, 5.0);
    }

    #[test]
    fn other_source() {
        // Volumes 10 and 30: mean 20, population sd 10, so bands at 30 and 10.
        let s = vec![bar(0.0, 0.0, 0.0, 0.0, 10), bar(0.0, 0.0, 0.0, 0.0, 30)];
        let b = Bollinger::new(2, 1.0).on(Source::Volume).value(&s).unwrap();
        approx(b.middle, 20.0);
        approx(b.upper, 30.0);
        approx(b.lower, 10.0);
    }

    #[test]
    fn non_finite_is_none() {
        assert_eq!(
            Bollinger::new(2, 2.0).value(&closes(&[f64::NAN, 1.0])),
            None
        );
    }

    #[test]
    fn default_params() {
        let b = Bollinger::default();
        assert_eq!((b.period, b.k), (20, 2.0));
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Bollinger::new(0, 2.0);
    }

    #[test]
    #[should_panic]
    fn negative_k_panics() {
        Bollinger::new(3, -1.0);
    }
}

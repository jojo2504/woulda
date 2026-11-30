//! Stochastic RSI.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::momentum::Rsi;
use crate::indicator::{Indicator, Source, finite, mean, tail_of, window_history};
use crate::indicator::{Series, cached_history};

/// Stochastic RSI: the stochastic oscillator applied to the RSI.
///
/// `raw = 100 * (rsi - min(rsi)) / (max(rsi) - min(rsi))` over
/// `stoch_period` values (50 when flat, like
/// [`Stochastic`](crate::indicator::momentum::Stochastic)),
/// `k = SMA(raw, k_smooth)`, `d = SMA(k, d_period)`.
///
/// Warm-up: `rsi_period + stoch_period + k_smooth + d_period - 2` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StochRsi<I = Source> {
    rsi_period: usize,
    rsi: Rsi<I>,
    stoch_period: usize,
    k_smooth: usize,
    d_period: usize,
}

/// One Stochastic RSI reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StochRsiOutput {
    /// %K: smoothed stochastic of the RSI.
    pub k: f64,
    /// %D: SMA of %K.
    pub d: f64,
}

impl StochRsi {
    /// Stochastic RSI on close.
    ///
    /// # Panics
    ///
    /// Panics if any period is 0.
    pub fn new(rsi_period: usize, stoch_period: usize, k_smooth: usize, d_period: usize) -> Self {
        assert!(
            rsi_period > 0 && stoch_period > 0 && k_smooth > 0 && d_period > 0,
            "StochRsi periods must be at least 1"
        );
        Self {
            rsi_period,
            rsi: Rsi::new(rsi_period),
            stoch_period,
            k_smooth,
            d_period,
        }
    }
}

impl<I> StochRsi<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> StochRsi<J> {
        StochRsi {
            rsi_period: self.rsi_period,
            rsi: Rsi::new(self.rsi_period).on(input),
            stoch_period: self.stoch_period,
            k_smooth: self.k_smooth,
            d_period: self.d_period,
        }
    }
}

impl Default for StochRsi {
    /// StochRsi(14, 14, 3, 3) on close.
    fn default() -> Self {
        Self::new(14, 14, 3, 3)
    }
}

impl<I: Indicator<Output = f64>> Indicator for StochRsi<I> {
    type Output = StochRsiOutput;

    fn key(&self) -> Option<String> {
        Some(format!(
            "{:?}({})",
            (self.stoch_period, self.k_smooth, self.d_period),
            self.rsi.key()?
        ))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.rsi.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<StochRsiOutput> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<StochRsiOutput>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<StochRsiOutput>> {
        let rsi = cached_history(&self.rsi, series);
        let raw = window_history(&rsi, self.stoch_period, |w| {
            let high = w.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let low = w.iter().copied().fold(f64::INFINITY, f64::min);
            let last = *w.last()?;
            finite(if high == low {
                50.0
            } else {
                100.0 * (last - low) / (high - low)
            })
        });
        let k = window_history(&raw, self.k_smooth, mean);
        let d = window_history(&k, self.d_period, mean);
        k.into_iter()
            .zip(d)
            .map(|(k, d)| Some(StochRsiOutput { k: k?, d: d? }))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    fn bars() -> Vec<Bar> {
        closes(&[10.0, 11.0, 10.5, 12.0, 11.0, 11.5, 13.0, 12.5])
    }

    #[test]
    fn warm_up() {
        // 2 + 3 + 1 + 1 - 2 = 5 bars.
        let s = StochRsi::new(2, 3, 1, 1);
        assert_eq!(s.value(&bars()[..4]), None);
        assert!(s.value(&bars()[..5]).is_some());
    }

    #[test]
    fn matches_stochastic_of_rsi() {
        let s = StochRsi::new(2, 3, 1, 1);
        let rsi: Vec<f64> = (6..=8)
            .map(|end| Rsi::new(2).value(&bars()[..end]).unwrap())
            .collect();
        let (hi, lo) = (
            rsi.iter().copied().fold(f64::MIN, f64::max),
            rsi.iter().copied().fold(f64::MAX, f64::min),
        );
        let out = s.value(&bars()).unwrap();
        approx(out.k, 100.0 * (rsi[2] - lo) / (hi - lo));
        approx(out.d, out.k);
    }

    #[test]
    fn rising_series_is_flat_50() {
        // RSI stays at 100: flat range.
        let bars = closes(&(1..=10).map(f64::from).collect::<Vec<_>>());
        let out = StochRsi::new(2, 3, 2, 2).value(&bars).unwrap();
        approx(out.k, 50.0);
        approx(out.d, 50.0);
    }
}

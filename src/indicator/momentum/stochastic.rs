//! Stochastic oscillator.

use std::collections::VecDeque;

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Series, finite, last_n, mean};

/// Stochastic oscillator.
///
/// Raw %K at bar `i` is `100 * (close - LL) / (HH - LL)`, where HH and LL are
/// the highest high and lowest low of the `k_period` bars ending at `i`.
/// Raw %K is 50 when HH equals LL. `k` is the mean of raw %K over `k_smooth`
/// bars. `d` is the mean of the last `d_period` values of `k`.
///
/// Output is in `[0, 100]`.
///
/// Warm-up: `k_period + k_smooth + d_period - 2` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stochastic {
    k_period: usize,
    k_smooth: usize,
    d_period: usize,
}

/// Output of [`Stochastic`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StochasticOutput {
    /// Smoothed %K.
    pub k: f64,
    /// %D: mean of the last `d_period` %K values.
    pub d: f64,
}

impl Stochastic {
    /// Stochastic with raw %K over `k_period` bars, %K smoothed over
    /// `k_smooth` bars and %D over `d_period` %K values.
    ///
    /// # Panics
    ///
    /// Panics if any period is 0.
    pub fn new(k_period: usize, k_smooth: usize, d_period: usize) -> Self {
        assert!(k_period > 0, "Stochastic k_period must be at least 1");
        assert!(k_smooth > 0, "Stochastic k_smooth must be at least 1");
        assert!(d_period > 0, "Stochastic d_period must be at least 1");
        Self {
            k_period,
            k_smooth,
            d_period,
        }
    }

    /// Bars needed before the first output.
    fn warm_up(&self) -> usize {
        self.k_period + self.k_smooth + self.d_period - 2
    }
}

impl Default for Stochastic {
    /// Stochastic(14, 1, 3).
    fn default() -> Self {
        Self::new(14, 1, 3)
    }
}

impl Indicator for Stochastic {
    type Output = StochasticOutput;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<StochasticOutput> {
        // Every value below depends only on the last warm-up bars.
        let window = last_n(series, self.warm_up())?;
        // `f64::max` and `f64::min` ignore NaN, so reject it explicitly.
        if window
            .iter()
            .any(|b| !(b.high().is_finite() && b.low().is_finite() && b.close().is_finite()))
        {
            return None;
        }
        // k_smooth + d_period - 1 raw values.
        let raw = window
            .windows(self.k_period)
            .map(raw_k)
            .collect::<Option<Vec<f64>>>()?;
        // Exactly d_period smoothed %K values.
        let k_values = raw
            .windows(self.k_smooth)
            .map(mean)
            .collect::<Option<Vec<f64>>>()?;
        let tail = k_values.len().checked_sub(self.d_period)?;

        Some(StochasticOutput {
            k: *k_values.last()?,
            d: finite(mean(k_values.get(tail..)?)?)?,
        })
    }

    /// O(n) single pass via monotonic deques for HH/LL (eliminating O(n * k_period)
    /// work and per-bar Vec allocations while remaining bit-exact with `value`).
    fn history(&self, series: &Series<'_>) -> Vec<Option<StochasticOutput>> {
        let n = series.len();
        let warmup = self.warm_up();
        if n < warmup {
            return vec![None; n];
        }
        let kp = self.k_period;
        let ks = self.k_smooth;
        let dp = self.d_period;

        let mut raw = Vec::with_capacity(n);
        let mut good_run = Vec::with_capacity(n);
        let mut hi_q: VecDeque<(usize, f64)> = VecDeque::with_capacity(kp);
        let mut lo_q: VecDeque<(usize, f64)> = VecDeque::with_capacity(kp);
        let mut run = 0usize;
        for (i, b) in series.iter().enumerate() {
            let (h, l, c) = (b.high(), b.low(), b.close());
            if h.is_finite() && l.is_finite() && c.is_finite() {
                while hi_q.back().is_some_and(|&(_, v)| v <= h) {
                    hi_q.pop_back();
                }
                hi_q.push_back((i, h));
                while lo_q.back().is_some_and(|&(_, v)| v >= l) {
                    lo_q.pop_back();
                }
                lo_q.push_back((i, l));
                run += 1;
            } else {
                hi_q.clear();
                lo_q.clear();
                run = 0;
            }
            good_run.push(run);
            let start = (i + 1).saturating_sub(kp);
            while hi_q.front().is_some_and(|&(j, _)| j < start) {
                hi_q.pop_front();
            }
            while lo_q.front().is_some_and(|&(j, _)| j < start) {
                lo_q.pop_front();
            }
            if run >= kp {
                let high = hi_q.front().unwrap().1;
                let low = lo_q.front().unwrap().1;
                let v = if high == low {
                    50.0
                } else {
                    100.0 * (c - low) / (high - low)
                };
                raw.push(if v.is_finite() { v } else { f64::NAN });
            } else {
                raw.push(f64::NAN);
            }
        }

        let mut k_vals = vec![f64::NAN; n];
        let k_start = kp + ks - 2;
        for i in k_start..n {
            if good_run[i] >= kp + ks - 1
                && let Some(m) = mean(&raw[i + 1 - ks..=i])
            {
                k_vals[i] = m;
            }
        }

        let mut out = Vec::with_capacity(n);
        out.resize(warmup - 1, None);
        for i in (warmup - 1)..n {
            if good_run[i] >= warmup {
                let k = k_vals[i];
                let d = mean(&k_vals[i + 1 - dp..=i]);
                out.push(match (finite(k), d) {
                    (Some(k), Some(d)) => Some(StochasticOutput { k, d }),
                    _ => None,
                });
            } else {
                out.push(None);
            }
        }
        out
    }
}

/// Raw %K of one window: the last close within the window's high-low range.
/// 50 when the range is flat.
fn raw_k(window: &[Bar]) -> Option<f64> {
    let high = window
        .iter()
        .map(|b| b.high())
        .fold(f64::NEG_INFINITY, f64::max);
    let low = window.iter().map(|b| b.low()).fold(f64::INFINITY, f64::min);
    let close = window.last()?.close();
    let raw = if high == low {
        50.0
    } else {
        100.0 * (close - low) / (high - low)
    };
    finite(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    // Bars used by the hand checks (high, low, close):
    //   b1 (10, 8, 9), b2 (12, 9, 11), b3 (11, 7, 8), b4 (13, 10, 12)
    const FOUR: [(f64, f64, f64); 4] = [
        (10.0, 8.0, 9.0),
        (12.0, 9.0, 11.0),
        (11.0, 7.0, 8.0),
        (13.0, 10.0, 12.0),
    ];

    fn four_bars() -> Vec<Bar> {
        hlc(&FOUR)
    }

    #[test]
    fn warm_up() {
        // (3, 1, 2) needs 4 bars.
        assert_eq!(Stochastic::new(3, 1, 2).value(&four_bars()[..3]), None);
        assert!(Stochastic::new(3, 1, 2).value(&four_bars()).is_some());
    }

    #[test]
    fn hand_computed_k_smooth_1() {
        // Window b1..b3: HH 12, LL 7, close 8, raw = 100 * 1 / 5 = 20.
        // Window b2..b4: HH 13, LL 7, close 12, raw = 100 * 5 / 6 = 250/3.
        // k_smooth 1, so %K = raw: k = 250/3.
        // d = mean(20, 250/3) = 155/3.
        let out = Stochastic::new(3, 1, 2).value(&four_bars()).unwrap();
        approx(out.k, 250.0 / 3.0);
        approx(out.d, 155.0 / 3.0);
    }

    #[test]
    fn hand_computed_k_smooth_2() {
        // Add b5 (14, 11, 12). Stochastic(3, 2, 2), warm-up 5 bars.
        // Raw: b3 window = 20; b4 window = 250/3; b5 window (b3..b5):
        //   HH 14, LL 7, close 12, raw = 500/7.
        // %K: mean(20, 250/3) = 155/3; mean(250/3, 500/7) = 1625/21.
        // k = 1625/21. d = mean(155/3, 1625/21) = 1355/21.
        let bars = hlc(&[FOUR[0], FOUR[1], FOUR[2], FOUR[3], (14.0, 11.0, 12.0)]);
        let out = Stochastic::new(3, 2, 2).value(&bars).unwrap();
        approx(out.k, 1625.0 / 21.0);
        approx(out.d, 1355.0 / 21.0);
    }

    #[test]
    fn flat_range_is_50() {
        let bars = hlc(&[(5.0, 5.0, 5.0); 4]);
        let out = Stochastic::new(3, 1, 2).value(&bars).unwrap();
        approx(out.k, 50.0);
        approx(out.d, 50.0);
    }

    #[test]
    fn nan_is_none() {
        let bars = hlc(&[FOUR[0], (f64::NAN, 9.0, 11.0), FOUR[2], FOUR[3]]);
        assert_eq!(Stochastic::new(3, 1, 2).value(&bars), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Stochastic::new(3, 0, 2);
    }
}

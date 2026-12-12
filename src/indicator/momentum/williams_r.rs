//! Williams %R.

use std::collections::VecDeque;

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Series, finite, last_n};

/// Williams %R: `-100 * (HH - close) / (HH - LL)` over the last `period`
/// bars (current included), where HH and LL are the highest high and the
/// lowest low of that window.
///
/// Output is in `[-100, 0]`. If HH equals LL, the result is -50.
///
/// Warm-up: `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WilliamsR {
    period: usize,
}

impl WilliamsR {
    /// %R over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "WilliamsR period must be at least 1");
        Self { period }
    }
}

impl Default for WilliamsR {
    /// Williams %R(14).
    fn default() -> Self {
        Self::new(14)
    }
}

impl Indicator for WilliamsR {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let window = last_n(series, self.period)?;
        // `f64::max` and `f64::min` ignore NaN, so reject it explicitly.
        if window
            .iter()
            .any(|b| !(b.high().is_finite() && b.low().is_finite() && b.close().is_finite()))
        {
            return None;
        }
        let high = window
            .iter()
            .map(|b| b.high())
            .fold(f64::NEG_INFINITY, f64::max);
        let low = window.iter().map(|b| b.low()).fold(f64::INFINITY, f64::min);
        let close = window.last()?.close();

        let r = if high == low {
            -50.0
        } else {
            -100.0 * (high - close) / (high - low)
        };
        finite(r)
    }

    /// O(n) single pass via two monotonic deques (bit-exact with `value`).
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let n = series.len();
        let p = self.period;
        if n < p {
            return vec![None; n];
        }
        let mut out = Vec::with_capacity(n);
        let mut hi_q: VecDeque<(usize, f64)> = VecDeque::with_capacity(p);
        let mut lo_q: VecDeque<(usize, f64)> = VecDeque::with_capacity(p);
        let mut good_run = 0usize;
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
                good_run += 1;
            } else {
                hi_q.clear();
                lo_q.clear();
                good_run = 0;
            }
            let start = (i + 1).saturating_sub(p);
            while hi_q.front().is_some_and(|&(j, _)| j < start) {
                hi_q.pop_front();
            }
            while lo_q.front().is_some_and(|&(j, _)| j < start) {
                lo_q.pop_front();
            }
            if good_run >= p {
                let high = hi_q.front().unwrap().1;
                let low = lo_q.front().unwrap().1;
                let r = if high == low {
                    -50.0
                } else {
                    -100.0 * (high - c) / (high - low)
                };
                out.push(finite(r));
            } else {
                out.push(None);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    #[test]
    fn warm_up() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 9.0, 11.0)]);
        assert_eq!(WilliamsR::new(3).value(&bars), None);
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 9.0, 11.0), (11.0, 7.0, 8.0)]);
        assert!(WilliamsR::new(3).value(&bars).is_some());
    }

    #[test]
    fn hand_computed() {
        // Window of 3 bars: (10, 8, 9), (12, 9, 11), (11, 7, 8).
        // HH = 12, LL = 7, close = 8. The oldest bar (100, 0, 50) is outside it.
        // %R = -100 * (12 - 8) / (12 - 7) = -80.
        let bars = hlc(&[
            (100.0, 0.0, 50.0),
            (10.0, 8.0, 9.0),
            (12.0, 9.0, 11.0),
            (11.0, 7.0, 8.0),
        ]);
        approx(WilliamsR::new(3).value(&bars).unwrap(), -80.0);
    }

    #[test]
    fn close_at_high_is_0() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 8.0, 12.0)]);
        approx(WilliamsR::new(2).value(&bars).unwrap(), 0.0);
    }

    #[test]
    fn flat_range_is_minus_50() {
        let bars = hlc(&[(5.0, 5.0, 5.0); 3]);
        approx(WilliamsR::new(3).value(&bars).unwrap(), -50.0);
    }

    #[test]
    fn nan_is_none() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (f64::NAN, 9.0, 11.0)]);
        assert_eq!(WilliamsR::new(2).value(&bars), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        WilliamsR::new(0);
    }
}

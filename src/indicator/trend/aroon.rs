//! Aroon.

use std::collections::VecDeque;

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Series, finite, last_n};

/// Aroon: how recently the highest high and the lowest low of the last
/// `period + 1` bars happened, from 100 (this bar) to 0 (`period` bars ago).
/// On ties, the most recent bar counts.
///
/// `up = 100 * (period - bars since high) / period`, same for `down` with
/// the low, `oscillator = up - down`.
///
/// Warm-up: `period + 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Aroon {
    period: usize,
}

/// One Aroon reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AroonOutput {
    /// Aroon up.
    pub up: f64,
    /// Aroon down.
    pub down: f64,
    /// `up - down`.
    pub oscillator: f64,
}

impl Aroon {
    /// Aroon over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Aroon period must be at least 1");
        Self { period }
    }
}

impl Default for Aroon {
    /// Aroon(14).
    fn default() -> Self {
        Self::new(14)
    }
}

impl Indicator for Aroon {
    type Output = AroonOutput;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<AroonOutput> {
        let window = last_n(series, self.period + 1)?;
        let (mut high, mut low) = (0, 0);
        for (i, b) in window.iter().enumerate() {
            if finite(b.high())? >= window[high].high() {
                high = i;
            }
            if finite(b.low())? <= window[low].low() {
                low = i;
            }
        }
        // Index `i` of the window is `period - i` bars ago.
        let n = self.period as f64;
        let up = 100.0 * high as f64 / n;
        let down = 100.0 * low as f64 / n;
        Some(AroonOutput {
            up,
            down,
            oscillator: up - down,
        })
    }

    /// O(n) single pass via monotonic deques (ties keep the most recent bar,
    /// bit-exact with `value`).
    fn history(&self, series: &Series<'_>) -> Vec<Option<AroonOutput>> {
        let len = series.len();
        let win = self.period + 1;
        if len < win {
            return vec![None; len];
        }
        let n = self.period as f64;
        let mut out = Vec::with_capacity(len);
        let mut hi_q: VecDeque<(usize, f64)> = VecDeque::with_capacity(win);
        let mut lo_q: VecDeque<(usize, f64)> = VecDeque::with_capacity(win);
        let mut good_run = 0usize;
        for (i, b) in series.iter().enumerate() {
            let (h, l) = (b.high(), b.low());
            if h.is_finite() && l.is_finite() {
                // `<=` and `>=` evict equal older values so the front keeps
                // the most recent tie, matching `value`.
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
            let start = (i + 1).saturating_sub(win);
            while hi_q.front().is_some_and(|&(j, _)| j < start) {
                hi_q.pop_front();
            }
            while lo_q.front().is_some_and(|&(j, _)| j < start) {
                lo_q.pop_front();
            }
            if good_run >= win {
                let high_pos = hi_q.front().unwrap().0 - start;
                let low_pos = lo_q.front().unwrap().0 - start;
                let up = 100.0 * high_pos as f64 / n;
                let down = 100.0 * low_pos as f64 / n;
                out.push(Some(AroonOutput {
                    up,
                    down,
                    oscillator: up - down,
                }));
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
        let bars = hlc(&[(2.0, 1.0, 1.5), (3.0, 2.0, 2.5), (4.0, 3.0, 3.5)]);
        assert_eq!(Aroon::new(2).value(&bars[..2]), None);
        assert!(Aroon::new(2).value(&bars).is_some());
    }

    #[test]
    fn hand_computed() {
        // Window of 5 bars: high at index 1 (3 bars ago), low at index 4 (now).
        let bars = hlc(&[
            (5.0, 3.0, 4.0),
            (9.0, 4.0, 5.0),
            (6.0, 3.0, 4.0),
            (5.0, 2.5, 3.0),
            (4.0, 1.0, 2.0),
        ]);
        let out = Aroon::new(4).value(&bars).unwrap();
        approx(out.up, 25.0);
        approx(out.down, 100.0);
        approx(out.oscillator, -75.0);
    }

    #[test]
    fn non_finite_is_none() {
        let bars = hlc(&[(2.0, 1.0, 1.5), (f64::NAN, 2.0, 2.5)]);
        assert_eq!(Aroon::new(1).value(&bars), None);
    }
}

//! Ultimate oscillator.

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Series, finite, last_n};

/// Ultimate oscillator: buying pressure over true range, averaged over
/// three periods with weights 4, 2 and 1, from 0 to 100.
///
/// `BP = close - min(low, prev close)`,
/// `TR = max(high, prev close) - min(low, prev close)`,
/// `avg(n) = sum(BP, n) / sum(TR, n)`,
/// `UO = 100 * (4 * avg(short) + 2 * avg(medium) + avg(long)) / 7`.
///
/// Warm-up: `long + 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UltimateOscillator {
    short: usize,
    medium: usize,
    long: usize,
}

impl UltimateOscillator {
    /// Ultimate oscillator with the three periods.
    ///
    /// # Panics
    ///
    /// Panics unless `0 < short <= medium <= long`.
    pub fn new(short: usize, medium: usize, long: usize) -> Self {
        assert!(
            0 < short && short <= medium && medium <= long,
            "UltimateOscillator needs 0 < short <= medium <= long"
        );
        Self {
            short,
            medium,
            long,
        }
    }
}

impl Default for UltimateOscillator {
    /// UltimateOscillator(7, 14, 28).
    fn default() -> Self {
        Self::new(7, 14, 28)
    }
}

impl Indicator for UltimateOscillator {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let window = last_n(series, self.long + 1)?;
        // (BP, TR) per bar, oldest first.
        let parts: Vec<(f64, f64)> = window
            .windows(2)
            .map(|w| {
                let prev = w[0].close();
                let low = w[1].low().min(prev);
                (w[1].close() - low, w[1].high().max(prev) - low)
            })
            .collect();
        let avg = |n: usize| {
            let (bp, tr) = parts[parts.len() - n..]
                .iter()
                .fold((0.0, 0.0), |(a, b), (bp, tr)| (a + bp, b + tr));
            bp / tr
        };
        let uo = 100.0 * (4.0 * avg(self.short) + 2.0 * avg(self.medium) + avg(self.long)) / 7.0;
        // `min`/`max` drop NaN: check every input.
        if window
            .iter()
            .any(|b| !(b.high().is_finite() && b.low().is_finite() && b.close().is_finite()))
        {
            return None;
        }
        finite(uo)
    }

    /// Precomputes `(BP, TR)` once, eliminating per-bar Vec allocations while
    /// remaining bit-exact with `value`.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let n = series.len();
        let win = self.long + 1;
        if n < win {
            return vec![None; n];
        }
        let mut parts = Vec::with_capacity(n - 1);
        for w in series.windows(2) {
            let prev = w[0].close();
            let low = w[1].low().min(prev);
            parts.push((w[1].close() - low, w[1].high().max(prev) - low));
        }
        let mut good_run = Vec::with_capacity(n);
        let mut run = 0usize;
        for b in series.iter() {
            if b.high().is_finite() && b.low().is_finite() && b.close().is_finite() {
                run += 1;
            } else {
                run = 0;
            }
            good_run.push(run);
        }
        let mut out = Vec::with_capacity(n);
        out.resize(self.long, None);
        for i in self.long..n {
            if good_run[i] < win {
                out.push(None);
                continue;
            }
            let end = i;
            let avg = |k: usize| {
                let (bp, tr) = parts[end - k..end]
                    .iter()
                    .fold((0.0, 0.0), |(a, b), (bp, tr)| (a + bp, b + tr));
                bp / tr
            };
            let uo =
                100.0 * (4.0 * avg(self.short) + 2.0 * avg(self.medium) + avg(self.long)) / 7.0;
            out.push(finite(uo));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    fn bars() -> Vec<Bar> {
        hlc(&[(10.0, 8.0, 9.0), (12.0, 9.0, 11.0), (11.0, 9.5, 10.0)])
    }

    #[test]
    fn warm_up() {
        let uo = UltimateOscillator::new(1, 1, 2);
        assert_eq!(uo.value(&bars()[..2]), None);
        assert!(uo.value(&bars()).is_some());
    }

    #[test]
    fn hand_computed() {
        // Bar 1: low' = min(9, 9) = 9, BP = 2, TR = 12 - 9 = 3.
        // Bar 2: low' = min(9.5, 11) = 9.5, BP = 0.5, TR = max(11, 11) - 9.5 = 1.5.
        // avg(1) = 1/3, avg(2) = 2.5 / 4.5.
        let short = 0.5 / 1.5;
        let long = 2.5 / 4.5;
        approx(
            UltimateOscillator::new(1, 1, 2).value(&bars()).unwrap(),
            100.0 * (4.0 * short + 2.0 * short + long) / 7.0,
        );
    }

    #[test]
    fn non_finite_is_none() {
        let mut b = bars();
        b[1] = hlc(&[(12.0, 9.0, f64::NAN)])[0];
        assert_eq!(UltimateOscillator::new(1, 1, 2).value(&b), None);
    }
}

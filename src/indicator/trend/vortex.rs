//! Vortex indicator.

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Series, finite, last_n, true_ranges};

/// Vortex indicator: upward and downward movement over `period` bars,
/// relative to the true range.
///
/// `VI+ = sum(|high - prev low|) / sum(TR)`,
/// `VI- = sum(|low - prev high|) / sum(TR)`.
///
/// Warm-up: `period + 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vortex {
    period: usize,
}

/// One Vortex reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VortexOutput {
    /// VI+.
    pub plus: f64,
    /// VI-.
    pub minus: f64,
}

impl Vortex {
    /// Vortex over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Vortex period must be at least 1");
        Self { period }
    }
}

impl Default for Vortex {
    /// Vortex(14).
    fn default() -> Self {
        Self::new(14)
    }
}

impl Indicator for Vortex {
    type Output = VortexOutput;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<VortexOutput> {
        let window = last_n(series, self.period + 1)?;
        // The first bar only gives the previous high, low and close.
        let tr: f64 = true_ranges(window)[1..].iter().sum();
        let (mut plus, mut minus) = (0.0, 0.0);
        for pair in window.windows(2) {
            plus += (pair[1].high() - pair[0].low()).abs();
            minus += (pair[1].low() - pair[0].high()).abs();
        }
        Some(VortexOutput {
            plus: finite(plus / tr)?,
            minus: finite(minus / tr)?,
        })
    }

    /// Precomputes `(TR, VM+, VM-)` once, eliminating per-bar `true_ranges`
    /// allocations while remaining bit-exact with `value`.
    fn history(&self, series: &Series<'_>) -> Vec<Option<VortexOutput>> {
        let n = series.len();
        let p = self.period;
        if n <= p {
            return vec![None; n];
        }
        let trs = true_ranges(series);
        let mut vms = Vec::with_capacity(n - 1);
        for pair in series.windows(2) {
            vms.push((
                (pair[1].high() - pair[0].low()).abs(),
                (pair[1].low() - pair[0].high()).abs(),
            ));
        }
        let mut out = Vec::with_capacity(n);
        out.resize(p, None);
        for i in p..n {
            let tr: f64 = trs[i + 1 - p..=i].iter().sum();
            let (mut plus, mut minus) = (0.0, 0.0);
            for &(vp, vm) in &vms[i - p..i] {
                plus += vp;
                minus += vm;
            }
            out.push(match (finite(plus / tr), finite(minus / tr)) {
                (Some(plus), Some(minus)) => Some(VortexOutput { plus, minus }),
                _ => None,
            });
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
        let bars = hlc(&[(2.0, 1.0, 1.5), (3.0, 2.0, 2.5)]);
        assert_eq!(Vortex::new(1).value(&bars[..1]), None);
        assert!(Vortex::new(1).value(&bars).is_some());
    }

    #[test]
    fn hand_computed() {
        // Bar 1: VM+ = |13 - 8| = 5, VM- = |9 - 10| = 1, TR = max(4, 4, 0) = 4.
        // Bar 2: VM+ = |12 - 9| = 3, VM- = |10 - 13| = 3, TR = max(2, 1, 1) = 2.
        let bars = hlc(&[(10.0, 8.0, 9.0), (13.0, 9.0, 11.0), (12.0, 10.0, 11.0)]);
        let out = Vortex::new(2).value(&bars).unwrap();
        approx(out.plus, 8.0 / 6.0);
        approx(out.minus, 4.0 / 6.0);
    }

    #[test]
    fn flat_range_is_none() {
        let bars = hlc(&[(5.0, 5.0, 5.0), (5.0, 5.0, 5.0)]);
        assert_eq!(Vortex::new(1).value(&bars), None);
    }
}

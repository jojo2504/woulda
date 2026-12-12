//! Money flow index.

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Series, Source, finite, last_n};

/// Money flow index: a volume-weighted RSI on the typical price, from 0 to 100.
///
/// Flow is `typical price * volume`. Over the last `period` bar-to-bar
/// changes, positive flow sums the bars whose typical price rose, and negative
/// flow sums the bars whose typical price fell. A bar with an unchanged price
/// counts in neither sum. `MFI = 100 - 100 / (1 + positive / negative)`.
/// With no negative flow, MFI is 100 if there is positive flow, else 50.
///
/// Warm-up: `period + 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mfi {
    period: usize,
}

impl Mfi {
    /// MFI over `period` changes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Mfi period must be at least 1");
        Self { period }
    }
}

impl Default for Mfi {
    /// MFI(14).
    fn default() -> Self {
        Self::new(14)
    }
}

impl Indicator for Mfi {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let window = last_n(series, self.period.checked_add(1)?)?;
        if window.iter().any(|b| !Source::Typical.read(b).is_finite()) {
            return None;
        }
        let mut positive = 0.0;
        let mut negative = 0.0;
        for pair in window.windows(2) {
            if let [prev, cur] = pair {
                let tp_prev = Source::Typical.read(prev);
                let tp = Source::Typical.read(cur);
                let flow = tp * cur.volume() as f64;
                if tp > tp_prev {
                    positive += flow;
                } else if tp < tp_prev {
                    negative += flow;
                }
            }
        }
        let mfi = if negative == 0.0 {
            if positive > 0.0 { 100.0 } else { 50.0 }
        } else {
            100.0 - 100.0 / (1.0 + positive / negative)
        };
        finite(mfi)
    }

    /// Precomputes typical prices and signed flows once (bit-exact with `value`).
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let n = series.len();
        let p = self.period;
        if n <= p {
            return vec![None; n];
        }
        let mut tps = Vec::with_capacity(n);
        let mut good_run = Vec::with_capacity(n);
        let mut run = 0usize;
        for b in series.iter() {
            let tp = Source::Typical.read(b);
            tps.push(tp);
            if tp.is_finite() {
                run += 1;
            } else {
                run = 0;
            }
            good_run.push(run);
        }
        let mut flows = Vec::with_capacity(n - 1);
        for i in 1..n {
            let tp_prev = tps[i - 1];
            let tp = tps[i];
            let flow = tp * series[i].volume() as f64;
            if tp > tp_prev {
                flows.push((flow, 0.0));
            } else if tp < tp_prev {
                flows.push((0.0, flow));
            } else {
                flows.push((0.0, 0.0));
            }
        }
        let mut out = Vec::with_capacity(n);
        out.resize(p, None);
        for i in p..n {
            if good_run[i] <= p {
                out.push(None);
                continue;
            }
            let (mut pos, mut neg) = (0.0, 0.0);
            for &(pf, nf) in &flows[i - p..i] {
                pos += pf;
                neg += nf;
            }
            let mfi = if neg == 0.0 {
                if pos > 0.0 { 100.0 } else { 50.0 }
            } else {
                100.0 - 100.0 / (1.0 + pos / neg)
            };
            out.push(finite(mfi));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, bar};

    /// Bar whose typical price is `tp` (high = low = close = tp).
    fn tp_bar(tp: f64, volume: u64) -> Bar {
        bar(tp, tp, tp, tp, volume)
    }

    #[test]
    fn warm_up() {
        let s = [tp_bar(10.0, 100), tp_bar(12.0, 200), tp_bar(11.0, 300)];
        assert_eq!(Mfi::new(2).value(&s[..2]), None);
        assert!(Mfi::new(2).value(&s).is_some());
    }

    #[test]
    fn hand_computed() {
        // tp 10 (vol 100), 12 (vol 200), 11 (vol 300), period 2
        // up at bar 1: flow 12 * 200 = 2400 -> positive 2400
        // down at bar 2: flow 11 * 300 = 3300 -> negative 3300
        // MFI = 100 - 100 / (1 + 2400 / 3300) = 800 / 19
        let s = [tp_bar(10.0, 100), tp_bar(12.0, 200), tp_bar(11.0, 300)];
        approx(Mfi::new(2).value(&s).unwrap(), 800.0 / 19.0);
    }

    #[test]
    fn only_last_period_changes_count() {
        // The first change (a big drop) falls outside the window of 2 changes.
        let s = [
            tp_bar(100.0, 1000),
            tp_bar(10.0, 1),
            tp_bar(12.0, 200),
            tp_bar(11.0, 300),
        ];
        approx(Mfi::new(2).value(&s).unwrap(), 800.0 / 19.0);
    }

    #[test]
    fn only_rises_is_100() {
        let s = [tp_bar(1.0, 1), tp_bar(2.0, 1), tp_bar(3.0, 1)];
        approx(Mfi::new(2).value(&s).unwrap(), 100.0);
    }

    #[test]
    fn flat_price_is_50() {
        let s = [tp_bar(5.0, 100), tp_bar(5.0, 100), tp_bar(5.0, 100)];
        approx(Mfi::new(2).value(&s).unwrap(), 50.0);
    }

    #[test]
    fn rising_with_zero_volume_is_50() {
        // Price rose, but no volume, so positive flow is 0 and there is no negative flow.
        let s = [tp_bar(1.0, 0), tp_bar(2.0, 0), tp_bar(3.0, 0)];
        approx(Mfi::new(2).value(&s).unwrap(), 50.0);
    }

    #[test]
    fn non_finite_is_none() {
        let s = [tp_bar(1.0, 1), tp_bar(f64::NAN, 1), tp_bar(3.0, 1)];
        assert_eq!(Mfi::new(2).value(&s), None);
    }

    #[test]
    fn default_is_14() {
        assert_eq!(Mfi::default(), Mfi::new(14));
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Mfi::new(0);
    }
}

//! Parabolic SAR (stop and reverse).

use crate::data::{Bar, BarData};
use crate::indicator::Series;
use crate::indicator::{Indicator, finite, tail_of};

/// Parabolic SAR: a trailing stop that moves toward price each bar.
///
/// `SAR' = SAR + AF * (EP - SAR)`, clamped to the prior two bars' lows (uptrend)
/// or highs (downtrend). `EP` is the extreme point, `AF` starts at `step` and
/// grows by `step` per new extreme, up to `max`. A breach flips the trend and
/// resets `AF`.
///
/// Warm-up: needs 2 bars. Walks the full series.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Psar {
    step: f64,
    max: f64,
}

impl Psar {
    /// SAR with acceleration `step` and cap `max`.
    ///
    /// # Panics
    ///
    /// Panics unless `step` and `max` are finite and `0 < step <= max`.
    pub fn new(step: f64, max: f64) -> Self {
        assert!(
            step.is_finite() && max.is_finite() && 0.0 < step && step <= max,
            "Psar needs finite values with 0 < step <= max"
        );
        Self { step, max }
    }
}

impl Default for Psar {
    /// Parabolic SAR with step 0.02 and max 0.2.
    fn default() -> Self {
        Self::new(0.02, 0.2)
    }
}

impl Indicator for Psar {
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

    // The SAR walks the whole series: emit every bar's value in one pass.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let mut out = vec![None; series.len()];
        // A non-finite bar ends the walk: it and every later bar stay `None`.
        let valid = series
            .iter()
            .position(|b| !(b.high().is_finite() && b.low().is_finite() && b.close().is_finite()))
            .unwrap_or(series.len());
        let [b0, b1, ..] = &series[..valid] else {
            return out;
        };

        // Initial trend from the first two bars.
        let mut up = b1.close() >= b0.close();
        let (mut sar, mut ep) = if up {
            (b0.low().min(b1.low()), b0.high().max(b1.high()))
        } else {
            (b0.high().max(b1.high()), b0.low().min(b1.low()))
        };
        let mut af = self.step;
        if let Some(slot) = out.get_mut(1) {
            *slot = finite(sar);
        }

        // Each window is (bar i-2, bar i-1, bar i) for i in 2..valid.
        for (w, slot) in series[..valid].windows(3).zip(out.iter_mut().skip(2)) {
            let [p2, p1, cur] = w else { continue };
            let mut next = sar + af * (ep - sar);
            if up {
                next = next.min(p1.low()).min(p2.low());
                if cur.low() < next {
                    up = false;
                    next = ep;
                    ep = cur.low();
                    af = self.step;
                } else if cur.high() > ep {
                    ep = cur.high();
                    af = (af + self.step).min(self.max);
                }
            } else {
                next = next.max(p1.high()).max(p2.high());
                if cur.high() > next {
                    up = true;
                    next = ep;
                    ep = cur.high();
                    af = self.step;
                } else if cur.low() < ep {
                    ep = cur.low();
                    af = (af + self.step).min(self.max);
                }
            }
            sar = next;
            *slot = finite(sar);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    /// Closes rise by 1 each bar; high = close + 1, low = close - 1.
    fn uptrend(n: usize) -> Vec<Bar> {
        let v: Vec<(f64, f64, f64)> = (0..n)
            .map(|i| {
                let c = 10.0 + i as f64;
                (c + 1.0, c - 1.0, c)
            })
            .collect();
        hlc(&v)
    }

    #[test]
    fn warm_up() {
        assert_eq!(Psar::default().value(&uptrend(1)), None);
        assert!(Psar::default().value(&uptrend(2)).is_some());
    }

    #[test]
    fn hand_computed_steps() {
        // Bars (high, low, close): (10,8,9), (11,9,10), (12,10,11), (13,11,12).
        // Bar 1: close up, so sar = min(8, 9) = 8, ep = max(10, 11) = 11, af = 0.02.
        // Bar 2: next = 8 + 0.02 * (11 - 8) = 8.06, clamped to min(9, 8) = 8.0.
        //        high 12 > ep, so ep = 12, af = 0.04. SAR = 8.0.
        // Bar 3: next = 8 + 0.04 * (12 - 8) = 8.16, clamped to min(10, 9) = 8.16.
        //        high 13 > ep, so ep = 13, af = 0.06. SAR = 8.16.
        let bars = hlc(&[
            (10.0, 8.0, 9.0),
            (11.0, 9.0, 10.0),
            (12.0, 10.0, 11.0),
            (13.0, 11.0, 12.0),
        ]);
        let psar = Psar::default();
        approx(psar.value(&bars[..3]).unwrap(), 8.0);
        approx(psar.value(&bars).unwrap(), 8.16);
    }

    #[test]
    fn uptrend_sar_rises_below_price() {
        let bars = uptrend(10);
        let sar = Psar::default().value(&bars).unwrap();
        let prev = Psar::default().value(&bars[..9]).unwrap();
        assert!(sar < bars.last().unwrap().low());
        assert!(sar > prev);
    }

    #[test]
    fn reversal_flips_sar_above_price() {
        // Hand-computed: after the 4 bars of hand_computed_steps, SAR = 8.16, ep = 13, af = 0.06.
        // Bar 4 (high 8, low 5): next = 8.16 + 0.06 * (13 - 8.16) = 8.4504.
        // Low 5 < 8.4504, so the trend flips down and SAR = ep = 13.
        let mut bars = hlc(&[
            (10.0, 8.0, 9.0),
            (11.0, 9.0, 10.0),
            (12.0, 10.0, 11.0),
            (13.0, 11.0, 12.0),
        ]);
        bars.extend(hlc(&[(8.0, 5.0, 5.5)]));
        let sar = Psar::default().value(&bars).unwrap();
        approx(sar, 13.0);
        assert!(sar > bars.last().unwrap().high());
    }

    #[test]
    fn non_finite_is_none() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (f64::NAN, 9.0, 10.0)]);
        assert_eq!(Psar::default().value(&bars), None);
    }

    #[test]
    #[should_panic]
    fn step_above_max_panics() {
        Psar::new(0.3, 0.2);
    }
}

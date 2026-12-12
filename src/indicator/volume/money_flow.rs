//! Accumulation/distribution, Chaikin money flow and Chaikin oscillator.

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Series, cached_history, defined, ema_series, finite, last_n};
use crate::indicator::{pad, tail_of};

/// Money flow volume of one bar: where the close sits in the bar's range,
/// from -1 (at the low) to 1 (at the high), times the volume. 0 when the
/// range is flat.
fn money_flow_volume(bar: &Bar) -> f64 {
    let (h, l, c) = (bar.high(), bar.low(), bar.close());
    let multiplier = if h == l {
        0.0
    } else {
        ((c - l) - (h - c)) / (h - l)
    };
    multiplier * bar.volume() as f64
}

/// Accumulation/distribution line: running total of the money flow volume.
///
/// `ADL = ADL[1] + ((close - low) - (high - close)) / (high - low) * volume`.
///
/// Warm-up: none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Adl;

impl Indicator for Adl {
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

    // A running total: compute every bar in one pass. NaN stays NaN.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let mut adl = 0.0;
        series
            .iter()
            .map(|bar| {
                adl += money_flow_volume(bar);
                finite(adl)
            })
            .collect()
    }
}

/// Chaikin money flow: money flow volume over volume, for `period` bars,
/// from -1 to 1.
///
/// `CMF = sum(money flow volume) / sum(volume)`.
///
/// Warm-up: `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cmf {
    period: usize,
}

impl Cmf {
    /// CMF over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Cmf period must be at least 1");
        Self { period }
    }
}

impl Default for Cmf {
    /// CMF(20).
    fn default() -> Self {
        Self::new(20)
    }
}

impl Indicator for Cmf {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let window = last_n(series, self.period)?;
        let flow: f64 = window.iter().map(money_flow_volume).sum();
        let volume: f64 = window.iter().map(|b| b.volume() as f64).sum();
        finite(flow / volume)
    }

    /// O(n) rolling sums of money flow volume and volume.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let n = series.len();
        let p = self.period;
        if n < p {
            return vec![None; n];
        }
        let mut mfvs = Vec::with_capacity(n);
        let mut out = Vec::with_capacity(n);
        let mut sum_flow = 0.0;
        let mut sum_vol = 0.0;
        let mut bad_in_win = 0usize;
        for (i, b) in series.iter().enumerate() {
            let mfv = money_flow_volume(b);
            let vol = b.volume() as f64;
            mfvs.push((mfv, vol));
            if mfv.is_finite() {
                sum_flow += mfv;
            } else {
                bad_in_win += 1;
            }
            sum_vol += vol;
            if i >= p {
                let (old_mfv, old_vol) = mfvs[i - p];
                if old_mfv.is_finite() {
                    sum_flow -= old_mfv;
                } else {
                    bad_in_win -= 1;
                }
                sum_vol -= old_vol;
            }
            if i + 1 >= p && bad_in_win == 0 {
                out.push(finite(sum_flow / sum_vol));
            } else {
                out.push(None);
            }
        }
        out
    }
}

/// Chaikin oscillator: `EMA(ADL, fast) - EMA(ADL, slow)`.
///
/// Warm-up: `slow` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChaikinOscillator {
    fast: usize,
    slow: usize,
}

impl ChaikinOscillator {
    /// Chaikin oscillator with the given fast and slow EMA periods.
    ///
    /// # Panics
    ///
    /// Panics unless `0 < fast < slow`.
    pub fn new(fast: usize, slow: usize) -> Self {
        assert!(
            0 < fast && fast < slow,
            "ChaikinOscillator needs 0 < fast < slow"
        );
        Self { fast, slow }
    }
}

impl Default for ChaikinOscillator {
    /// ChaikinOscillator(3, 10).
    fn default() -> Self {
        Self::new(3, 10)
    }
}

impl Indicator for ChaikinOscillator {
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

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let adl = defined(&cached_history(&Adl, series));
        let fast = ema_series(&adl, self.fast);
        let slow = ema_series(&adl, self.slow);
        // Both end at the last bar: skip the fast EMA's extra head.
        let fast = &fast[fast.len() - slow.len()..];
        let out: Vec<Option<f64>> = fast.iter().zip(&slow).map(|(f, s)| finite(f - s)).collect();
        pad(series.len(), out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, bar};

    fn bars() -> Vec<Bar> {
        vec![
            bar(9.0, 10.0, 8.0, 10.0, 100), // at the high: +100
            bar(9.0, 10.0, 8.0, 8.0, 50),   // at the low: -50
            bar(9.0, 10.0, 8.0, 9.5, 200),  // 3/4 up: +100
        ]
    }

    #[test]
    fn adl_running_total() {
        approx(Adl.value(&bars()).unwrap(), 150.0);
        approx(Adl.value(&bars()[..2]).unwrap(), 50.0);
    }

    #[test]
    fn flat_bar_adds_nothing() {
        assert_eq!(Adl.value(&[bar(5.0, 5.0, 5.0, 5.0, 100)]), Some(0.0));
    }

    #[test]
    fn cmf_hand_computed() {
        approx(Cmf::new(2).value(&bars()).unwrap(), 50.0 / 250.0);
        assert_eq!(Cmf::new(4).value(&bars()), None);
    }

    #[test]
    fn cmf_no_volume_is_none() {
        assert_eq!(Cmf::new(1).value(&[bar(9.0, 10.0, 8.0, 9.0, 0)]), None);
    }

    #[test]
    fn chaikin_hand_computed() {
        // ADL: 100, 50, 150. EMA(1) = 150, EMA(3) seed = 100.
        let osc = ChaikinOscillator::new(1, 3);
        assert_eq!(osc.value(&bars()[..2]), None);
        approx(osc.value(&bars()).unwrap(), 50.0);
    }
}

//! SuperTrend.

use crate::data::{Bar, BarData};
use crate::indicator::Series;
use crate::indicator::{Indicator, tail_of, true_ranges, wilder_series};

/// SuperTrend: a trailing line `multiplier` ATRs from the median price,
/// below the price in an uptrend and above it in a downtrend. The trend
/// flips when the close crosses the line. Same rules as TradingView's
/// `ta.supertrend` (Wilder ATR, starts in a downtrend).
///
/// Warm-up: `period` bars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Supertrend {
    period: usize,
    multiplier: f64,
}

/// One SuperTrend reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SupertrendOutput {
    /// The line: the lower band in an uptrend, the upper band in a downtrend.
    pub line: f64,
    /// Whether the trend is up.
    pub uptrend: bool,
}

impl Supertrend {
    /// SuperTrend with an ATR over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0 or `multiplier` is not positive.
    pub fn new(period: usize, multiplier: f64) -> Self {
        assert!(period > 0, "Supertrend period must be at least 1");
        assert!(
            multiplier > 0.0 && multiplier.is_finite(),
            "Supertrend multiplier must be positive"
        );
        Self { period, multiplier }
    }
}

impl Default for Supertrend {
    /// SuperTrend(10, 3).
    fn default() -> Self {
        Self::new(10, 3.0)
    }
}

impl Indicator for Supertrend {
    type Output = SupertrendOutput;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<SupertrendOutput> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<SupertrendOutput>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    // Each band depends on the previous one: compute every bar in one pass.
    fn history(&self, series: &Series<'_>) -> Vec<Option<SupertrendOutput>> {
        let atr = wilder_series(&true_ranges(series), self.period);
        let mut out = vec![None; series.len()];
        // (lower, upper, uptrend, close) of the previous bar.
        let mut prev: Option<(f64, f64, bool, f64)> = None;
        for (j, atr) in atr.into_iter().enumerate() {
            let i = j + self.period - 1;
            let bar = &series[i];
            let (close, mid) = (bar.close(), (bar.high() + bar.low()) / 2.0);
            let mut lower = mid - self.multiplier * atr;
            let mut upper = mid + self.multiplier * atr;
            if ![lower, upper, close].iter().all(|v| v.is_finite()) {
                // A bad bar breaks the chain: every later value is `None`.
                break;
            }
            let uptrend = match prev {
                None => false,
                Some((prev_lower, prev_upper, prev_up, prev_close)) => {
                    // A band only moves toward the price, unless the
                    // previous close broke through it.
                    if lower < prev_lower && prev_close >= prev_lower {
                        lower = prev_lower;
                    }
                    if upper > prev_upper && prev_close <= prev_upper {
                        upper = prev_upper;
                    }
                    if prev_up {
                        close >= lower
                    } else {
                        close > upper
                    }
                }
            };
            prev = Some((lower, upper, uptrend, close));
            out[i] = Some(SupertrendOutput {
                line: if uptrend { lower } else { upper },
                uptrend,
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
    fn warm_up_starts_down() {
        let bars = hlc(&[(11.0, 9.0, 10.0), (11.0, 9.0, 10.0)]);
        let st = Supertrend::new(2, 1.0);
        assert_eq!(st.value(&bars[..1]), None);
        // ATR 2, median 10: upper band 12, downtrend.
        let out = st.value(&bars).unwrap();
        assert!(!out.uptrend);
        approx(out.line, 12.0);
    }

    #[test]
    fn flips_up_when_close_crosses_upper_band() {
        let st = Supertrend::new(2, 1.0);
        // Bar 2: TR = max(2, |14 - 10|, |12 - 10|) = 4, ATR = 2 + (4 - 2)/2 = 3.
        // median 13, upper 16 (prev 12, kept at 12), close 13.5 > 12: up.
        // Lower band 13 - 3 = 10.
        let bars = hlc(&[(11.0, 9.0, 10.0), (11.0, 9.0, 10.0), (14.0, 12.0, 13.5)]);
        let out = st.value(&bars).unwrap();
        assert!(out.uptrend);
        approx(out.line, 10.0);
    }

    #[test]
    fn lower_band_only_rises_in_uptrend() {
        let st = Supertrend::new(2, 1.0);
        // Bar 3 dips but closes above the band: the lower band stays at 10.
        let bars = hlc(&[
            (11.0, 9.0, 10.0),
            (11.0, 9.0, 10.0),
            (14.0, 12.0, 13.5),
            (13.0, 10.5, 11.0),
        ]);
        let out = st.value(&bars).unwrap();
        assert!(out.uptrend);
        approx(out.line, 10.0);
    }
}

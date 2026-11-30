//! Ichimoku cloud.

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, finite, last_n};

/// Ichimoku Kinko Hyo. Each line is the midpoint of the highest high and
/// the lowest low over its period.
///
/// The cloud (`span_a`, `span_b`) is the one drawn at the current bar, so
/// it was computed `displacement - 1` bars ago, as TradingView plots it.
/// The lagging span (the close drawn back in time) is the close itself.
///
/// Warm-up: `max(base, span_b) + displacement - 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ichimoku {
    conversion: usize,
    base: usize,
    span_b: usize,
    displacement: usize,
}

/// One Ichimoku reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IchimokuOutput {
    /// Tenkan-sen: midpoint over the conversion period.
    pub conversion: f64,
    /// Kijun-sen: midpoint over the base period.
    pub base: f64,
    /// Senkou span A at this bar: mean of conversion and base, displaced.
    pub span_a: f64,
    /// Senkou span B at this bar: midpoint over the span B period, displaced.
    pub span_b: f64,
}

impl Ichimoku {
    /// Ichimoku with the given periods.
    ///
    /// # Panics
    ///
    /// Panics if any argument is 0.
    pub fn new(conversion: usize, base: usize, span_b: usize, displacement: usize) -> Self {
        assert!(
            conversion > 0 && base > 0 && span_b > 0 && displacement > 0,
            "Ichimoku periods must be at least 1"
        );
        Self {
            conversion,
            base,
            span_b,
            displacement,
        }
    }
}

impl Default for Ichimoku {
    /// Ichimoku(9, 26, 52, 26).
    fn default() -> Self {
        Self::new(9, 26, 52, 26)
    }
}

/// `(highest high + lowest low) / 2` over the last `period` bars.
fn midpoint(series: &[Bar], period: usize) -> Option<f64> {
    let mut high = f64::NEG_INFINITY;
    let mut low = f64::INFINITY;
    for b in last_n(series, period)? {
        high = high.max(finite(b.high())?);
        low = low.min(finite(b.low())?);
    }
    finite((high + low) / 2.0)
}

impl Indicator for Ichimoku {
    type Output = IchimokuOutput;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<IchimokuOutput> {
        let past = series.get(..series.len().checked_sub(self.displacement - 1)?)?;
        Some(IchimokuOutput {
            conversion: midpoint(series, self.conversion)?,
            base: midpoint(series, self.base)?,
            span_a: finite((midpoint(past, self.conversion)? + midpoint(past, self.base)?) / 2.0)?,
            span_b: midpoint(past, self.span_b)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    fn bars() -> Vec<Bar> {
        // Highs 2, 4, 6, 8, 10; lows 1, 3, 5, 7, 9.
        hlc(&(1..=5)
            .map(|i| (2.0 * i as f64, 2.0 * i as f64 - 1.0, 2.0 * i as f64 - 0.5))
            .collect::<Vec<_>>())
    }

    #[test]
    fn warm_up() {
        let ich = Ichimoku::new(1, 2, 3, 2);
        // max(2, 3) + 2 - 1 = 4 bars.
        assert_eq!(ich.value(&bars()[..3]), None);
        assert!(ich.value(&bars()[..4]).is_some());
    }

    #[test]
    fn hand_computed() {
        let out = Ichimoku::new(1, 2, 3, 2).value(&bars()).unwrap();
        approx(out.conversion, (10.0 + 9.0) / 2.0);
        approx(out.base, (10.0 + 7.0) / 2.0);
        // Cloud from one bar back (bars 0..=3).
        approx(out.span_a, ((8.0 + 7.0) / 2.0 + (8.0 + 5.0) / 2.0) / 2.0);
        approx(out.span_b, (8.0 + 3.0) / 2.0);
    }
}

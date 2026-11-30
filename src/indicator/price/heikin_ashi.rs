//! Heikin Ashi candles.

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Series, finite, tail_of};

/// Heikin Ashi candles: smoothed bars that filter out noise.
///
/// `close = (open + high + low + close) / 4`,
/// `open = (prev HA open + prev HA close) / 2` (first bar:
/// `(open + close) / 2`), `high = max(high, HA open, HA close)`,
/// `low = min(low, HA open, HA close)`.
///
/// Warm-up: none, but the open depends on every earlier bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeikinAshi;

/// One Heikin Ashi candle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candle {
    /// Heikin Ashi open.
    pub open: f64,
    /// Heikin Ashi high.
    pub high: f64,
    /// Heikin Ashi low.
    pub low: f64,
    /// Heikin Ashi close.
    pub close: f64,
}

impl Candle {
    /// Whether the candle closed above its open.
    pub fn is_green(&self) -> bool {
        self.close > self.open
    }
}

impl Indicator for HeikinAshi {
    type Output = Candle;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<Candle> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<Candle>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    // Each open depends on the previous candle: compute every bar in one pass.
    fn history(&self, series: &Series<'_>) -> Vec<Option<Candle>> {
        let mut prev: Option<(f64, f64)> = None;
        series
            .iter()
            .map(|b| {
                let (o, h, l, c) = (b.open(), b.high(), b.low(), b.close());
                let close = (o + h + l + c) / 4.0;
                let open = match prev {
                    Some((po, pc)) => (po + pc) / 2.0,
                    None => (o + c) / 2.0,
                };
                // NaN carries over to the next open, so it stays NaN.
                prev = Some((open, close));
                Some(Candle {
                    open: finite(open)?,
                    high: finite(h)?.max(open).max(close),
                    low: finite(l)?.min(open).min(close),
                    close: finite(close)?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, bar};

    #[test]
    fn hand_computed() {
        let bars = vec![
            bar(10.0, 12.0, 9.0, 11.0, 0),
            bar(11.0, 14.0, 10.5, 13.5, 0),
        ];
        let first = HeikinAshi.value(&bars[..1]).unwrap();
        approx(first.open, 10.5);
        approx(first.close, 10.5);
        let second = HeikinAshi.value(&bars).unwrap();
        approx(second.open, 10.5);
        approx(second.close, 12.25);
        approx(second.high, 14.0);
        approx(second.low, 10.5);
        assert!(second.is_green());
    }

    #[test]
    fn non_finite_poisons_later_bars() {
        let bars = vec![
            bar(10.0, 12.0, 9.0, f64::NAN, 0),
            bar(11.0, 14.0, 10.5, 13.5, 0),
        ];
        assert_eq!(HeikinAshi.value(&bars), None);
    }
}

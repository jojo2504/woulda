//! Elder ray index.

use crate::data::{Bar, BarData};
use crate::indicator::average::Ema;
use crate::indicator::{Indicator, Series, cached_history, finite, tail_of};

/// Elder ray: how far the high and the low are from an EMA of the close.
///
/// `bull = high - EMA(close, period)`, `bear = low - EMA(close, period)`.
///
/// Warm-up: `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElderRay {
    period: usize,
}

/// One Elder ray reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ElderRayOutput {
    /// Bull power: `high - EMA`.
    pub bull: f64,
    /// Bear power: `low - EMA`.
    pub bear: f64,
}

impl ElderRay {
    /// Elder ray with an EMA over `period` closes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "ElderRay period must be at least 1");
        Self { period }
    }
}

impl Default for ElderRay {
    /// ElderRay(13).
    fn default() -> Self {
        Self::new(13)
    }
}

impl Indicator for ElderRay {
    type Output = ElderRayOutput;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<ElderRayOutput> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<ElderRayOutput>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<ElderRayOutput>> {
        let ema = cached_history(&Ema::new(self.period), series);
        series
            .iter()
            .zip(ema.iter())
            .map(|(bar, ema)| {
                let ema = (*ema)?;
                Some(ElderRayOutput {
                    bull: finite(bar.high() - ema)?,
                    bear: finite(bar.low() - ema)?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    #[test]
    fn hand_computed() {
        // EMA(2) of closes 9, 11: seed 10.
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 9.0, 11.0)]);
        assert_eq!(ElderRay::new(2).value(&bars[..1]), None);
        let out = ElderRay::new(2).value(&bars).unwrap();
        approx(out.bull, 2.0);
        approx(out.bear, -1.0);
    }
}

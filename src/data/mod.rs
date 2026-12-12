//! Market data: bars, intervals, and the checks run before a backtest.
//!
//! # Timestamp convention
//!
//! A bar's timestamp is the start of its slot on the interval grid, in UTC
//! seconds (see [`Interval::slot`]). Before a run, every timestamp is snapped
//! to that grid, so bars from different tickers that cover the same period
//! share one timestamp even when the data source reports them a few seconds
//! (or a few hours, for daily bars) apart.
//!
//! Each bar also keeps [`Bar::known_at`], when it was complete. A rule on
//! one ticker only sees another ticker's bars that were complete by its own
//! bar's end, so tickers on exchanges with different hours never see each
//! other's future, even when their bars share a slot.

#[cfg(feature = "yahoo")]
pub mod yahoo;

use thiserror::Error;

/// Duration of one bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Interval {
    /// 1 minute.
    M1,
    /// 5 minutes.
    M5,
    /// 15 minutes.
    M15,
    /// 30 minutes.
    M30,
    /// 1 hour.
    H1,
    /// 1 day.
    D1,
    /// 1 week.
    W1,
}

impl Interval {
    /// Length of one bar, in seconds.
    pub fn seconds(self) -> i64 {
        match self {
            Interval::M1 => 60,
            Interval::M5 => 300,
            Interval::M15 => 900,
            Interval::M30 => 1_800,
            Interval::H1 => 3_600,
            Interval::D1 => 86_400,
            Interval::W1 => 604_800,
        }
    }

    /// [`slot`](Self::slot) for an exchange whose local time is UTC +
    /// `offset` seconds. Daily and weekly bars go to the slot of their
    /// local date (labelled at 00:00 UTC of that date), so Sydney and New
    /// York bars of the same trading day share a slot. Intraday slots stay
    /// on the UTC grid.
    pub fn slot_at(self, timestamp: i64, offset: i64) -> i64 {
        match self {
            Interval::D1 | Interval::W1 => self.slot(timestamp.saturating_add(offset)),
            _ => self.slot(timestamp),
        }
    }

    /// Start of the slot that contains `timestamp` (UTC seconds).
    ///
    /// Slots up to one day start at multiples of the interval since the Unix
    /// epoch, so daily slots start at 00:00 UTC. Weekly slots start on
    /// Monday 00:00 UTC.
    ///
    /// Daily bars are assigned to the UTC date of their reported timestamp.
    /// For exchanges whose session crosses UTC midnight (Sydney, Auckland),
    /// set their offset with
    /// [`Config::with_session_offset`](crate::backtest::Config::with_session_offset),
    /// which uses [`slot_at`](Self::slot_at).
    pub fn slot(self, timestamp: i64) -> i64 {
        // 1970-01-01 was a Thursday. The first Monday is 4 days later.
        let origin = if self == Interval::W1 { 4 * 86_400 } else { 0 };
        let len = self.seconds();
        (timestamp - origin).div_euclid(len) * len + origin
    }
}

/// Why a bar was rejected before a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DataIssue {
    /// Two bars of one ticker fall in the same slot after snapping.
    #[error("two bars in the same slot")]
    Duplicate,
    /// A price is NaN or infinite.
    #[error("a price is not finite")]
    NonFinite,
    /// A price is zero or negative.
    #[error("a price is zero or negative")]
    NonPositive,
    /// `high` is below `low`.
    #[error("high is below low")]
    HighBelowLow,
    /// `open` or `close` is outside `[low, high]`.
    #[error("open or close is outside [low, high]")]
    OutsideRange,
}

/// Anything that can be read as an OHLCV bar. Implement it to feed your
/// own data to [`Engine::add_data`](crate::backtest::Engine::add_data).
pub trait BarData {
    /// Bar time, UTC seconds.
    fn timestamp(&self) -> i64;
    /// Opening price.
    fn open(&self) -> f64;
    /// Highest price.
    fn high(&self) -> f64;
    /// Lowest price.
    fn low(&self) -> f64;
    /// Traded volume.
    fn volume(&self) -> u64;
    /// Closing price.
    fn close(&self) -> f64;
    /// Close adjusted for splits and dividends.
    fn adjclose(&self) -> f64;

    /// Copies the values into a [`Bar`].
    fn to_bar(&self) -> Bar {
        Bar {
            timestamp: self.timestamp(),
            open: self.open(),
            high: self.high(),
            low: self.low(),
            volume: self.volume(),
            close: self.close(),
            adjclose: self.adjclose(),
            known_at: self.timestamp(),
        }
    }
}

/// One OHLCV bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bar {
    timestamp: i64,
    open: f64,
    high: f64,
    low: f64,
    volume: u64,
    close: f64,
    adjclose: f64,
    known_at: i64,
}

impl Bar {
    /// When the bar was complete, UTC seconds: its original timestamp
    /// (from the data source, before snapping) plus one interval. Used to
    /// decide what one ticker may see of another: see
    /// [`View::series_of`](crate::backtest::View::series_of).
    pub fn known_at(&self) -> i64 {
        self.known_at
    }

    /// Copy of this bar with synthetic OHLC bounds, used for entry-bar
    /// bracket exit checks starting from the entry's fill price.
    pub(crate) fn with_ohl(&self, open: f64, high: f64, low: f64) -> Self {
        Self {
            open,
            high,
            low,
            ..*self
        }
    }
}

macro_rules! impl_bar_data {
    ($struct_ty:ty, [ $($field:ident : $ret:ty),+ $(,)? ]) => {
        impl BarData for $struct_ty {
            $(
                fn $field(&self) -> $ret {
                    self.$field
                }
            )+
        }
    };
}

impl_bar_data!(Bar, [
    timestamp: i64,
    open: f64,
    high: f64,
    low: f64,
    volume: u64,
    close: f64,
    adjclose: f64,
]);

impl Bar {
    /// Checks the prices of one bar. Fast path checks all invariants in one
    /// branch; cold path diagnoses the exact [`DataIssue`].
    #[inline]
    fn check(&self) -> Result<(), DataIssue> {
        let (o, h, l, c, a) = (self.open, self.high, self.low, self.close, self.adjclose);
        // If l > 0 and l <= o <= h and l <= c <= h and h < INF and 0 < a < INF,
        // all five prices are finite and positive (NaN fails every comparison)
        // and high >= low with open/close in [low, high].
        if l > 0.0
            && l <= o
            && o <= h
            && l <= c
            && c <= h
            && h < f64::INFINITY
            && a > 0.0
            && a < f64::INFINITY
        {
            return Ok(());
        }
        Err(self.diagnose_issue())
    }

    #[cold]
    fn diagnose_issue(&self) -> DataIssue {
        let prices = [self.open, self.high, self.low, self.close, self.adjclose];
        if prices.iter().any(|p| !p.is_finite()) {
            return DataIssue::NonFinite;
        }
        if prices.iter().any(|&p| p <= 0.0) {
            return DataIssue::NonPositive;
        }
        if self.high < self.low {
            return DataIssue::HighBelowLow;
        }
        DataIssue::OutsideRange
    }
}

/// What happened to a ticker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CorporateActionKind {
    /// Cash paid per share to holders as of the ex-date: longs receive it,
    /// shorts pay it. In the instrument's currency.
    Dividend {
        /// Cash per share.
        amount: f64,
    },
    /// Every share becomes `ratio` shares (`4.0` for a 4-for-1 split,
    /// `0.1` for a 1-for-10 reverse split). Positions and open orders are
    /// adjusted.
    ///
    /// Only for unadjusted prices: Yahoo Finance prices already include
    /// splits, so do not add splits to Yahoo data.
    Split {
        /// New shares per old share.
        ratio: f64,
    },
    /// The ticker stops trading. Its position is closed at `price` (or the
    /// last close), its open orders are cancelled, and later bars are ignored.
    Delisting {
        /// Cash paid per share, if known.
        price: Option<f64>,
    },
}

/// A corporate action, effective from the start of the slot containing
/// `timestamp` (before that slot's fills).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CorporateAction {
    /// When it takes effect, UTC seconds (the ex-date for a dividend).
    pub timestamp: i64,
    /// What happens.
    pub kind: CorporateActionKind,
}

impl CorporateAction {
    /// Amounts and ratios are finite and positive.
    pub(crate) fn is_valid(&self) -> bool {
        let positive = |x: f64| x.is_finite() && x > 0.0;
        match self.kind {
            CorporateActionKind::Dividend { amount } => positive(amount),
            CorporateActionKind::Split { ratio } => positive(ratio),
            CorporateActionKind::Delisting { price } => price.is_none_or(positive),
        }
    }
}

/// Which bars a run keeps, in UTC seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Window {
    /// First slot loaded (warm-up included).
    pub load_start: i64,
    /// First traded slot.
    pub start: i64,
    /// First slot excluded.
    pub end: i64,
    /// Keep at most this many bars before `start`.
    pub warmup_bars: Option<usize>,
    /// Bars whose slot has not ended by then are unfinished and dropped.
    pub now: i64,
}

/// Bars kept for a run, and the bars dropped as bad under the lenient policy.
pub(crate) type Prepared = (Vec<Bar>, Vec<(i64, DataIssue)>);

/// Snaps, filters, and checks sortedness in a single pass with a compile-time
/// constant interval length `LEN` and weekly `ORIGIN` so LLVM lowers
/// `div_euclid` to multiply-shift instead of a slow 64-bit `idiv`.
#[inline]
fn snap_and_filter<const LEN: i64, const ORIGIN: i64, const USE_OFFSET: bool>(
    bars: &[Bar],
    offset: i64,
    window: Window,
    lenient: bool,
) -> Result<(Vec<Bar>, Vec<(i64, DataIssue)>, bool), (i64, DataIssue)> {
    if window.now < i64::MIN + LEN {
        return Ok((Vec::new(), Vec::new(), true));
    }
    let max_slot_excl = if window.now <= i64::MAX - LEN {
        window
            .end
            .min(window.now.saturating_sub(LEN).saturating_add(1))
    } else {
        window.end
    };
    if max_slot_excl <= window.load_start {
        return Ok((Vec::new(), Vec::new(), true));
    }
    let range_span = max_slot_excl.wrapping_sub(window.load_start) as u64;
    let mut kept = Vec::with_capacity(bars.len());
    let mut prev_slot = i64::MIN;
    // Fast path: while strictly sorted, validate on the fly so already-clean
    // data finishes in a single pass with no sort and no second pass.
    let mut warnings = Vec::new();
    for (idx, b) in bars.iter().enumerate() {
        let orig = b.timestamp;
        let shifted = if USE_OFFSET {
            orig.saturating_add(offset)
        } else {
            orig
        };
        let slot = if ORIGIN == 0 {
            if shifted >= 0 {
                // Unsigned multiply-shift division avoids signed Euclidean fixup.
                ((shifted as u64) / (LEN as u64) * (LEN as u64)) as i64
            } else {
                shifted.div_euclid(LEN) * LEN
            }
        } else {
            let delta = shifted - ORIGIN;
            if delta >= 0 {
                ((delta as u64) / (LEN as u64) * (LEN as u64)) as i64 + ORIGIN
            } else {
                delta.div_euclid(LEN) * LEN + ORIGIN
            }
        };
        if (slot.wrapping_sub(window.load_start) as u64) >= range_span {
            continue;
        }
        let snapped = Bar {
            timestamp: slot,
            known_at: orig.saturating_add(LEN),
            ..*b
        };
        if !kept.is_empty() && slot <= prev_slot {
            // Out of order or duplicate: switch to generic sort+validate path.
            if !warnings.is_empty() {
                // Lenient already dropped an earlier invalid bar; rebuild from
                // scratch to preserve exact warning order after sorting.
                kept.clear();
                warnings.clear();
                for b2 in bars {
                    let o2 = b2.timestamp;
                    let sh2 = if USE_OFFSET {
                        o2.saturating_add(offset)
                    } else {
                        o2
                    };
                    let s2 = if ORIGIN == 0 {
                        sh2.div_euclid(LEN) * LEN
                    } else {
                        (sh2 - ORIGIN).div_euclid(LEN) * LEN + ORIGIN
                    };
                    if s2 >= window.load_start
                        && s2 < window.end
                        && s2.saturating_add(LEN) <= window.now
                    {
                        kept.push(Bar {
                            timestamp: s2,
                            known_at: o2.saturating_add(LEN),
                            ..*b2
                        });
                    }
                }
                return Ok((kept, warnings, false));
            }
            kept.push(snapped);
            // Finish collecting the rest without checking; sort path handles all.
            for b2 in &bars[idx + 1..] {
                let o2 = b2.timestamp;
                let sh2 = if USE_OFFSET {
                    o2.saturating_add(offset)
                } else {
                    o2
                };
                let s2 = if ORIGIN == 0 {
                    sh2.div_euclid(LEN) * LEN
                } else {
                    (sh2 - ORIGIN).div_euclid(LEN) * LEN + ORIGIN
                };
                if s2 >= window.load_start
                    && s2 < window.end
                    && s2.saturating_add(LEN) <= window.now
                {
                    kept.push(Bar {
                        timestamp: s2,
                        known_at: o2.saturating_add(LEN),
                        ..*b2
                    });
                }
            }
            return Ok((kept, warnings, false));
        }
        match snapped.check() {
            Ok(()) => {
                prev_slot = slot;
                kept.push(snapped);
            }
            Err(issue) if lenient => {
                prev_slot = slot;
                warnings.push((slot, issue));
            }
            Err(issue) => return Err((slot, issue)),
        }
    }
    Ok((kept, warnings, true))
}

/// Prepares one ticker's bars for a run: snaps timestamps to the
/// `interval` grid, drops unfinished bars and slots outside the window,
/// sorts, validates, and trims the warm-up. Values are never altered.
///
/// With `lenient`, bad bars and duplicates are dropped and returned as
/// warnings; otherwise the first one is the error, with its slot.
pub(crate) fn prepare(
    bars: &[Bar],
    interval: Interval,
    offset: i64,
    window: Window,
    lenient: bool,
) -> Result<Prepared, (i64, DataIssue)> {
    let len = interval.seconds();
    let (mut kept, mut warnings, already_clean) = match interval {
        Interval::M1 => snap_and_filter::<60, 0, false>(bars, offset, window, lenient)?,
        Interval::M5 => snap_and_filter::<300, 0, false>(bars, offset, window, lenient)?,
        Interval::M15 => snap_and_filter::<900, 0, false>(bars, offset, window, lenient)?,
        Interval::M30 => snap_and_filter::<1_800, 0, false>(bars, offset, window, lenient)?,
        Interval::H1 => snap_and_filter::<3_600, 0, false>(bars, offset, window, lenient)?,
        Interval::D1 if offset == 0 => {
            snap_and_filter::<86_400, 0, false>(bars, 0, window, lenient)?
        }
        Interval::D1 => snap_and_filter::<86_400, 0, true>(bars, offset, window, lenient)?,
        Interval::W1 if offset == 0 => {
            snap_and_filter::<604_800, 345_600, false>(bars, 0, window, lenient)?
        }
        Interval::W1 => snap_and_filter::<604_800, 345_600, true>(bars, offset, window, lenient)?,
    };

    if !already_clean {
        // Within a slot, bars whose original timestamp was on the grid come
        // first, so duplicates keep them (original = known_at - len).
        kept.sort_by_key(|b| (b.timestamp, b.known_at - len != b.timestamp));

        // Validate and drop duplicates in place.
        let mut out = 0;
        for i in 0..kept.len() {
            let bar = kept[i];
            let issue = if out > 0 && kept[out - 1].timestamp == bar.timestamp {
                Some(DataIssue::Duplicate)
            } else {
                bar.check().err()
            };
            match issue {
                None => {
                    kept[out] = bar;
                    out += 1;
                }
                Some(issue) if lenient => warnings.push((bar.timestamp, issue)),
                Some(issue) => return Err((bar.timestamp, issue)),
            }
        }
        kept.truncate(out);
    }

    if let Some(n) = window.warmup_bars {
        let before = kept.partition_point(|b| b.timestamp < window.start);
        kept.drain(..before.saturating_sub(n));
    }
    Ok((kept, warnings))
}

/// Bar with the given time and prices, `adjclose = close`, volume 1000.
#[cfg(test)]
pub(crate) fn test_bar(timestamp: i64, open: f64, high: f64, low: f64, close: f64) -> Bar {
    Bar {
        timestamp,
        open,
        high,
        low,
        volume: 1_000,
        close,
        adjclose: close,
        known_at: timestamp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;

    fn window(start: i64, end: i64) -> Window {
        Window {
            load_start: start,
            start,
            end,
            warmup_bars: None,
            now: i64::MAX,
        }
    }

    fn strict(bars: Vec<Bar>, w: Window) -> Result<Vec<Bar>, (i64, DataIssue)> {
        prepare(&bars, Interval::D1, 0, w, false).map(|(b, _)| b)
    }

    fn slots(bars: &[Bar]) -> Vec<i64> {
        bars.iter().map(|b| b.timestamp).collect()
    }

    #[test]
    fn slot_snaps_to_grid() {
        // 2024-01-02 14:30 UTC (US open) snaps to 2024-01-02 00:00 UTC.
        assert_eq!(Interval::D1.slot(1_704_205_800), 1_704_153_600);
        assert_eq!(Interval::M1.slot(125), 120);
        assert_eq!(Interval::H1.slot(-1), -3_600);
        // 2024-01-04 (Thursday) snaps to Monday 2024-01-01.
        assert_eq!(Interval::W1.slot(1_704_326_400), 1_704_067_200);
    }

    #[test]
    fn prepare_snaps_filters_and_sorts() {
        let bars = vec![
            test_bar(2 * DAY + 50, 1.0, 1.0, 1.0, 1.0),
            test_bar(DAY + 10, 1.0, 1.0, 1.0, 1.0),
            test_bar(9 * DAY, 1.0, 1.0, 1.0, 1.0), // outside the range
        ];
        let out = strict(bars, window(DAY, 5 * DAY)).unwrap();
        assert_eq!(slots(&out), vec![DAY, 2 * DAY]);
    }

    #[test]
    fn prepare_rejects_duplicates_after_snapping() {
        let bars = vec![
            test_bar(DAY + 1, 1.0, 1.0, 1.0, 1.0),
            test_bar(DAY + 2, 1.0, 1.0, 1.0, 1.0),
        ];
        assert_eq!(
            strict(bars, window(0, 10 * DAY)),
            Err((DAY, DataIssue::Duplicate))
        );
    }

    #[test]
    fn prepare_rejects_bad_prices() {
        let check = |b: Bar| strict(vec![b], window(0, DAY)).map(|_| ());
        assert_eq!(
            check(test_bar(0, 1.0, 2.0, f64::NAN, 1.0)),
            Err((0, DataIssue::NonFinite))
        );
        assert_eq!(
            check(test_bar(0, 0.0, 2.0, 0.0, 1.0)),
            Err((0, DataIssue::NonPositive))
        );
        assert_eq!(
            check(test_bar(0, 1.0, 1.0, 2.0, 1.0)),
            Err((0, DataIssue::HighBelowLow))
        );
        assert_eq!(
            check(test_bar(0, 3.0, 2.0, 1.0, 1.5)),
            Err((0, DataIssue::OutsideRange))
        );
    }

    #[test]
    fn lenient_drops_and_reports() {
        let bars = vec![
            test_bar(DAY + 30, 9.0, 9.0, 9.0, 9.0), // live off-grid duplicate
            test_bar(DAY, 1.0, 1.0, 1.0, 1.0),      // on grid: kept
            test_bar(2 * DAY, 0.0, 0.0, 0.0, 0.0),  // zero bar
            test_bar(3 * DAY, 1.0, 1.0, 1.0, 1.0),
        ];
        let (kept, warnings) = prepare(&bars, Interval::D1, 0, window(0, 10 * DAY), true).unwrap();
        assert_eq!(slots(&kept), vec![DAY, 3 * DAY]);
        assert_eq!(kept[0].close, 1.0);
        assert_eq!(
            warnings,
            vec![
                (DAY, DataIssue::Duplicate),
                (2 * DAY, DataIssue::NonPositive)
            ]
        );
    }

    #[test]
    fn session_offset_groups_by_local_date() {
        // Sydney opens 2024-01-01 23:00 UTC for its 2024-01-02 session.
        let sydney = 1_704_150_000; // 2024-01-01 23:00 UTC
        let new_york = 1_704_205_800; // 2024-01-02 14:30 UTC
        let day = 1_704_153_600; // 2024-01-02 00:00 UTC
        assert_eq!(Interval::D1.slot_at(sydney, 10 * 3_600), day);
        assert_eq!(Interval::D1.slot_at(new_york, -5 * 3_600), day);
        assert_eq!(Interval::D1.slot(sydney), day - DAY, "UTC date is wrong");
        // Intraday slots ignore the offset.
        assert_eq!(Interval::H1.slot_at(sydney, 10 * 3_600), sydney);
    }

    #[test]
    fn known_at_is_original_time_plus_interval() {
        let bars = vec![test_bar(DAY + 52_200, 1.0, 1.0, 1.0, 1.0)]; // 14:30
        let out = strict(bars, window(0, 10 * DAY)).unwrap();
        assert_eq!(out[0].timestamp, DAY);
        assert_eq!(out[0].known_at(), 2 * DAY + 52_200);
    }

    #[test]
    fn unfinished_bar_is_dropped() {
        let bars = vec![
            test_bar(DAY, 1.0, 1.0, 1.0, 1.0),
            test_bar(2 * DAY, 1.0, 1.0, 1.0, 1.0), // still trading at `now`
        ];
        let w = Window {
            now: 2 * DAY + 3_600,
            ..window(0, 10 * DAY)
        };
        assert_eq!(slots(&strict(bars, w).unwrap()), vec![DAY]);
    }

    #[test]
    fn warmup_keeps_last_n_bars_before_start() {
        let bars = (0..10)
            .map(|d| test_bar(d * DAY, 1.0, 1.0, 1.0, 1.0))
            .collect();
        let w = Window {
            load_start: i64::MIN,
            warmup_bars: Some(3),
            ..window(6 * DAY, 10 * DAY)
        };
        let out = strict(bars, w).unwrap();
        assert_eq!(slots(&out), (3..10).map(|d| d * DAY).collect::<Vec<_>>());
    }

    #[test]
    fn sorted_fast_path_matches_unsorted_and_handles_negative_timestamps() {
        for interval in [Interval::D1, Interval::W1, Interval::H1, Interval::M5] {
            let step = interval.seconds();
            let mut sorted: Vec<Bar> = (-5..15)
                .map(|d| test_bar(d * step + 120, 10.0, 12.0, 9.0, 11.0))
                .collect();
            // Inject one bad bar for lenient check.
            sorted[7] = test_bar(2 * step + 120, -1.0, 12.0, 9.0, 11.0);
            let mut reversed = sorted.clone();
            reversed.reverse();

            let w = Window {
                load_start: -10 * step,
                start: -10 * step,
                end: 20 * step,
                warmup_bars: None,
                now: 30 * step,
            };
            for offset in [0, 10 * 3_600, -5 * 3_600] {
                let a = prepare(&sorted, interval, offset, w, true).unwrap();
                let b = prepare(&reversed, interval, offset, w, true).unwrap();
                assert_eq!(a, b, "mismatch for {interval:?} offset {offset}");
            }
        }
    }
}

//! Rules that compare two indicators. Build them with the comparison
//! methods on [`Indicator`].

use std::sync::Arc;

use crate::backtest::config::Ticker;
use crate::backtest::ctx::View;
use crate::data::Bar;
use crate::indicator::{Indicator, Series, cached_history, memoize_signal};
use crate::rule::{Rule, State};

/// One flag per bar, packed in bits: a strategy search keeps one per
/// signal, per ticker, per strategy, so size decides how much stays in cache.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bits {
    words: Vec<u64>,
    len: usize,
}

impl Bits {
    /// Packs `flags`.
    pub fn from_flags(mut flags: impl ExactSizeIterator<Item = bool>) -> Self {
        let len = flags.len();
        let n_words = len.div_ceil(64);
        let mut words = Vec::with_capacity(n_words);
        let full = len / 64;
        for _ in 0..full {
            let mut word = 0u64;
            for bit in 0..64 {
                if let Some(true) = flags.next() {
                    word |= 1u64 << bit;
                }
            }
            words.push(word);
        }
        let rem = len % 64;
        if rem > 0 {
            let mut word = 0u64;
            for bit in 0..rem {
                if let Some(true) = flags.next() {
                    word |= 1u64 << bit;
                }
            }
            words.push(word);
        }
        Self { words, len }
    }

    /// Flag `i`, or `None` past the end.
    #[inline]
    pub fn get(&self, i: usize) -> Option<bool> {
        (i < self.len).then(|| (self.words[i >> 6] >> (i & 63)) & 1 == 1)
    }

    /// Packed 64-bit word for bars `word_idx * 64 .. (word_idx + 1) * 64`,
    /// or `None` if this word starts at or past `len`. Bits past `len` in
    /// the final partial word are `0`.
    #[inline]
    pub(crate) fn word_at(&self, word_idx: usize) -> Option<u64> {
        self.words.get(word_idx).copied()
    }

    /// Number of flags.
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether there is no flag.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Packs a stateless per-bar ordered predicate `pred(a[i], b[i])` into [`Bits`]
/// branchlessly (`None` maps to `NaN`, which makes `<` / `>` false in IEEE 754).
#[inline]
fn pack_stateless(a: &[Option<f64>], b: &[Option<f64>], pred: impl Fn(f64, f64) -> bool) -> Bits {
    let len = a.len().min(b.len());
    let n_words = len.div_ceil(64);
    let mut words = Vec::with_capacity(n_words);
    let a = &a[..len];
    let b = &b[..len];
    let full = len / 64;
    for w in 0..full {
        let base = w * 64;
        let ac = &a[base..base + 64];
        let bc = &b[base..base + 64];
        let mut word = 0u64;
        for bit in 0..64 {
            let av = ac[bit].unwrap_or(f64::NAN);
            let bv = bc[bit].unwrap_or(f64::NAN);
            word |= u64::from(pred(av, bv)) << bit;
        }
        words.push(word);
    }
    let rem = len % 64;
    if rem > 0 {
        let base = full * 64;
        let mut word = 0u64;
        for bit in 0..rem {
            let av = a[base + bit].unwrap_or(f64::NAN);
            let bv = b[base + bit].unwrap_or(f64::NAN);
            word |= u64::from(pred(av, bv)) << bit;
        }
        words.push(word);
    }
    Bits { words, len }
}

/// Packs a crossing predicate `(prev, now) -> bool` into [`Bits`] branchlessly,
/// carrying `prev` in registers (`None` maps to `NaN`, making ordered comparisons false).
#[inline]
fn pack_crossing(
    a: &[Option<f64>],
    b: &[Option<f64>],
    pred: impl Fn((f64, f64), (f64, f64)) -> bool,
) -> Bits {
    let len = a.len().min(b.len());
    let n_words = len.div_ceil(64);
    let mut words = Vec::with_capacity(n_words);
    let a = &a[..len];
    let b = &b[..len];
    let mut pa = f64::NAN;
    let mut pb = f64::NAN;
    let full = len / 64;
    for w in 0..full {
        let base = w * 64;
        let ac = &a[base..base + 64];
        let bc = &b[base..base + 64];
        let mut word = 0u64;
        for bit in 0..64 {
            let na = ac[bit].unwrap_or(f64::NAN);
            let nb = bc[bit].unwrap_or(f64::NAN);
            word |= u64::from(pred((pa, pb), (na, nb))) << bit;
            pa = na;
            pb = nb;
        }
        words.push(word);
    }
    let rem = len % 64;
    if rem > 0 {
        let base = full * 64;
        let mut word = 0u64;
        for bit in 0..rem {
            let na = a[base + bit].unwrap_or(f64::NAN);
            let nb = b[base + bit].unwrap_or(f64::NAN);
            word |= u64::from(pred((pa, pb), (na, nb))) << bit;
            pa = na;
            pb = nb;
        }
        words.push(word);
    }
    Bits { words, len }
}

/// Packs a stateless predicate `pred(a[i], c)` against a scalar constant `c`
/// into [`Bits`] branchlessly without allocating a constant history vector.
#[inline]
fn pack_stateless_const(a: &[Option<f64>], c: f64, pred: impl Fn(f64, f64) -> bool) -> Bits {
    let len = a.len();
    let n_words = len.div_ceil(64);
    let mut words = Vec::with_capacity(n_words);
    let full = len / 64;
    for w in 0..full {
        let ac = &a[w * 64..w * 64 + 64];
        let mut word = 0u64;
        for bit in 0..64 {
            let av = ac[bit].unwrap_or(f64::NAN);
            word |= u64::from(pred(av, c)) << bit;
        }
        words.push(word);
    }
    let rem = len % 64;
    if rem > 0 {
        let base = full * 64;
        let mut word = 0u64;
        for bit in 0..rem {
            let av = a[base + bit].unwrap_or(f64::NAN);
            word |= u64::from(pred(av, c)) << bit;
        }
        words.push(word);
    }
    Bits { words, len }
}

/// Packs a crossing predicate against a scalar constant `c` into [`Bits`]
/// branchlessly, without allocating a constant history vector.
#[inline]
fn pack_crossing_const(
    a: &[Option<f64>],
    c: f64,
    pred: impl Fn((f64, f64), (f64, f64)) -> bool,
) -> Bits {
    let len = a.len();
    let n_words = len.div_ceil(64);
    let mut words = Vec::with_capacity(n_words);
    let mut prev = f64::NAN;
    let full = len / 64;
    for w in 0..full {
        let ac = &a[w * 64..w * 64 + 64];
        let mut word = 0u64;
        for bit in 0..64 {
            let now = ac[bit].unwrap_or(f64::NAN);
            word |= u64::from(pred((prev, c), (now, c))) << bit;
            prev = now;
        }
        words.push(word);
    }
    let rem = len % 64;
    if rem > 0 {
        let base = full * 64;
        let mut word = 0u64;
        for bit in 0..rem {
            let now = a[base + bit].unwrap_or(f64::NAN);
            word |= u64::from(pred((prev, c), (now, c))) << bit;
            prev = now;
        }
        words.push(word);
    }
    Bits { words, len }
}

/// All-false [`Bits`] of length `len` (used when one side is a non-finite constant).
#[inline]
fn empty_bits(len: usize) -> Bits {
    Bits {
        words: vec![0u64; len.div_ceil(64)],
        len,
    }
}

/// Whether a comparison passes on each bar, precomputed by
/// [`Rule::prepare`]. Bars it does not cover are computed on the spot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignalState {
    /// Shared by every rule (and every strategy of a sweep) with the same
    /// comparison of the same indicators.
    passes: Arc<Bits>,
}

impl State for SignalState {}

macro_rules! signal {
    ($(#[$doc:meta])* $name:ident, |$now:ident, $prev:ident| $body:expr, pack: $pack:expr, pack_rc: $pack_rc:expr, pack_lc: $pack_lc:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy)]
        pub struct $name<A, B> {
            a: A,
            b: B,
        }

        impl<A, B> $name<A, B> {
            pub(crate) fn new(a: A, b: B) -> Self {
                Self { a, b }
            }

            /// The rule on one bar, from both sides now and one bar before
            /// (`None` while warming up).
            fn decide($now: Option<(f64, f64)>, $prev: Option<(f64, f64)>) -> bool {
                $body
            }
        }

        impl<A, B> $name<A, B>
        where
            A: Indicator<Output = f64>,
            B: Indicator<Output = f64>,
        {
            /// Whether the rule passes on the last bar of `series`: the
            /// precomputed flag when `prepare` covered that bar, else computed.
            #[inline]
            fn passes(&self, state: &SignalState, series: &[Bar]) -> bool {
                match state.passes.get(series.len().wrapping_sub(1)) {
                    Some(p) => p,
                    None => self.compute(series),
                }
            }

            /// The rule on the last bar of `series`, from the indicators.
            fn compute(&self, series: &[Bar]) -> bool {
                let side = |n: usize| -> Option<(f64, f64)> {
                    let bars = series.get(..n)?;
                    Some((self.a.value(bars)?, self.b.value(bars)?))
                };
                let n = series.len();
                Self::decide(side(n), n.checked_sub(1).and_then(side))
            }
        }

        impl<A, B> Rule for $name<A, B>
        where
            A: Indicator<Output = f64>,
            B: Indicator<Output = f64>,
        {
            type State = SignalState;

            #[inline]
            fn holds(&self, view: &View<'_>, state: &mut SignalState) -> bool {
                self.passes(state, view.series())
            }

            fn tickers(&self, out: &mut Vec<Ticker>) {
                self.a.tickers(out);
                self.b.tickers(out);
            }

            // Once prepared, the result of every bar is known.
            #[inline]
            fn known(&self, state: &SignalState, i: usize) -> Option<bool> {
                state.passes.get(i)
            }

            #[inline]
            fn __known_word(&self, state: &SignalState, word_idx: usize) -> Option<u64> {
                state.passes.word_at(word_idx)
            }

            fn prepare(&self, series: &Series<'_>, state: &mut SignalState) {
                let flags = || {
                    if let Some(rc) = self.b.__constant() {
                        return match rc {
                            None => empty_bits(series.len()),
                            Some(c) => {
                                let a = cached_history(&self.a, series);
                                let packer: fn(&[Option<f64>], f64) -> Bits = $pack_rc;
                                packer(&a, c)
                            }
                        };
                    }
                    if let Some(lc) = self.a.__constant() {
                        return match lc {
                            None => empty_bits(series.len()),
                            Some(c) => {
                                let b = cached_history(&self.b, series);
                                let packer: fn(f64, &[Option<f64>]) -> Bits = $pack_lc;
                                packer(c, &b)
                            }
                        };
                    }
                    let a = cached_history(&self.a, series);
                    let b = cached_history(&self.b, series);
                    let packer: fn(&[Option<f64>], &[Option<f64>]) -> Bits = $pack;
                    packer(&a, &b)
                };
                state.passes = match (self.a.__memo_key(), self.b.__memo_key()) {
                    (Some(a), Some(b)) => {
                        let mut key = String::with_capacity(a.len() + b.len() + 1);
                        key.push_str(&a);
                        key.push('|');
                        key.push_str(&b);
                        memoize_signal(
                            series,
                            stringify!($name),
                            std::any::type_name::<A>(),
                            std::any::type_name::<B>(),
                            key,
                            flags,
                        )
                    }
                    _ => Arc::new(flags()),
                };
            }
        }
    };
}

signal!(
    /// See [`Indicator::above`].
    Above,
    |now, _prev| now.is_some_and(|(a, b)| a > b),
    pack: |a, b| pack_stateless(a, b, |x, y| x > y),
    pack_rc: |a, c| pack_stateless_const(a, c, |x, y| x > y),
    pack_lc: |c, b| pack_stateless_const(b, c, |y, x| x > y)
);

signal!(
    /// See [`Indicator::below`].
    Below,
    |now, _prev| now.is_some_and(|(a, b)| a < b),
    pack: |a, b| pack_stateless(a, b, |x, y| x < y),
    pack_rc: |a, c| pack_stateless_const(a, c, |x, y| x < y),
    pack_lc: |c, b| pack_stateless_const(b, c, |y, x| x < y)
);

signal!(
    /// See [`Indicator::crosses_above`].
    CrossesAbove,
    |now, prev| matches!((prev, now), (Some((pa, pb)), Some((na, nb))) if pa <= pb && na > nb),
    pack: |a, b| pack_crossing(a, b, |(pa, pb), (na, nb)| (pa <= pb) & (na > nb)),
    pack_rc: |a, c| pack_crossing_const(a, c, |(pa, pb), (na, nb)| (pa <= pb) & (na > nb)),
    pack_lc: |c, b| pack_crossing_const(b, c, |(pb, pa), (nb, na)| (pa <= pb) & (na > nb))
);

signal!(
    /// See [`Indicator::crosses_below`].
    CrossesBelow,
    |now, prev| matches!((prev, now), (Some((pa, pb)), Some((na, nb))) if pa >= pb && na < nb),
    pack: |a, b| pack_crossing(a, b, |(pa, pb), (na, nb)| (pa >= pb) & (na < nb)),
    pack_rc: |a, c| pack_crossing_const(a, c, |(pa, pb), (na, nb)| (pa >= pb) & (na < nb)),
    pack_lc: |c, b| pack_crossing_const(b, c, |(pb, pa), (nb, na)| (pa >= pb) & (na < nb))
);

#[cfg(test)]
mod tests {
    use crate::indicator::test_util::closes;
    use crate::indicator::{Indicator, Source};

    fn above(a: f64, b: f64) -> Option<bool> {
        let s = closes(&[a]);
        Some(Source::Close.value(&s)? > b.value(&s)?)
    }

    #[test]
    fn constant_compare() {
        assert_eq!(above(2.0, 1.0), Some(true));
        assert_eq!(above(1.0, 1.0), Some(false));
    }

    /// A prepared rule and an unprepared one agree on every bar.
    #[test]
    fn cache_matches_direct_computation() {
        use super::*;
        use crate::indicator::{average::Ema, average::Sma, momentum::Macd, momentum::Rsi};
        let series: Vec<Bar> = closes(
            &(0..80)
                .map(|i| 100.0 + (i as f64 * 0.4).sin() * 8.0 + i as f64 * 0.05)
                .collect::<Vec<_>>(),
        );
        let cross = Macd::new(3, 6, 3)
            .map(|m| m.macd)
            .crosses_above(Macd::new(3, 6, 3).map(|m| m.signal));
        let above = Ema::new(5).above(Sma::new(10));
        let below = Rsi::new(5).below(50.0);
        let mut prepared = SignalState::default();
        let mut fired = 0;
        macro_rules! compare {
            ($rule:expr) => {
                $rule.prepare(&Series::new(&series), &mut prepared);
                let empty = SignalState::default();
                for i in 1..=series.len() {
                    let s = &series[..i];
                    let cached = $rule.passes(&prepared, s);
                    assert_eq!(cached, $rule.passes(&empty, s), "bar {i}");
                    fired += usize::from(cached);
                }
            };
        }
        compare!(cross);
        compare!(above);
        compare!(below);
        assert!(fired > 0, "test data never triggers a signal");
    }

    /// Two signals whose sides have the same key text but different types
    /// must not share their flags.
    #[test]
    fn shared_flags_do_not_mix_types() {
        use super::*;
        use crate::indicator::{Memo, average::Ema, average::Sma};
        // A trend then a reversal: SMA and EMA lag differently.
        let prices: Vec<f64> = (0..80)
            .map(|i| if i < 40 { 100.0 + i as f64 } else { 180.0 - i as f64 } + (i as f64).sin())
            .collect();
        let series: Vec<Bar> = closes(&prices);
        let memo = Memo::default();
        let s = Series::new(&series).with_memo(&memo);
        let (mut on_sma, mut on_ema) = (SignalState::default(), SignalState::default());
        // Same key text (`20(Close)` vs a level), different types: they
        // cross 120 on different bars.
        let sma = Sma::new(20).above(120.0);
        let ema = Ema::new(20).above(120.0);
        sma.prepare(&s, &mut on_sma);
        ema.prepare(&s, &mut on_ema);
        assert!(
            (1..=series.len()).any(|n| sma.compute(&series[..n]) != ema.compute(&series[..n])),
            "test data must separate the two"
        );
        for n in 1..=series.len() {
            assert_eq!(
                sma.passes(&on_sma, &series[..n]),
                sma.compute(&series[..n]),
                "sma bar {n}"
            );
            assert_eq!(
                ema.passes(&on_ema, &series[..n]),
                ema.compute(&series[..n]),
                "ema bar {n}"
            );
        }
    }

    #[test]
    fn prev_value_is_one_bar_back() {
        let s = closes(&[1.0, 2.0]);
        assert_eq!(Source::Close.prev_value(&s), Some(1.0));
        assert_eq!(Source::Close.prev_value(&s[..1]), None);
    }
}

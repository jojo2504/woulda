//! Rules over a condition's past: [`HeldFor`] (held on each of the last
//! `n` bars), [`Within`] (held at least once in the last `n` bars) and
//! [`Latch`] (on from a set signal until a reset signal). Build them with
//! [`Rule::held_for`], [`Rule::within`] and [`Rule::latch`].
//!
//! They read their children's precomputed results ([`Rule::known`]) in
//! `prepare`, so their children should depend on bars only (indicator
//! comparisons and their `and`/`or`/`not`). A child the engine evaluates
//! live (position or portfolio rules) is tracked on the bars where this
//! rule is evaluated only, which the engine may skip: avoid it.

use crate::backtest::config::Ticker;
use crate::backtest::ctx::View;
use crate::indicator::Series;
use crate::indicator::signal::Bits;
use crate::rule::{Rule, State};

/// Holds when `inner` held on each of the last `bars` bars, this one
/// included.
#[derive(Debug, Clone, Copy)]
pub struct HeldFor<R> {
    pub(crate) inner: R,
    pub(crate) bars: usize,
}

/// Holds when `inner` held on at least one of the last `bars` bars, this
/// one included.
#[derive(Debug, Clone, Copy)]
pub struct Within<R> {
    pub(crate) inner: R,
    pub(crate) bars: usize,
}

/// Holds from a bar where `set` holds until a bar where `reset` holds;
/// on a bar where both hold, `reset` wins (the latch is off).
#[derive(Debug, Clone, Copy)]
pub struct Latch<S, R> {
    pub(crate) set: S,
    pub(crate) reset: R,
}

/// State of [`HeldFor`] and [`Within`]: the child's state, and this rule's
/// flags when every bar of the child is known after `prepare`.
#[derive(Debug, Default)]
pub struct HistoryState<S> {
    inner: S,
    flags: Option<Bits>,
    /// Live fallback: consecutive bars held (HeldFor) or bars since the
    /// child last held (Within), counted over evaluated bars.
    run: Option<usize>,
}

impl<S: State> State for HistoryState<S> {}

/// State of [`Latch`].
#[derive(Debug, Default)]
pub struct LatchState<A, B> {
    set: A,
    reset: B,
    flags: Option<Bits>,
    /// Live fallback: whether the latch is on.
    on: bool,
}

impl<A: State, B: State> State for LatchState<A, B> {}

/// Index of the current bar of `view`.
fn bar_index(view: &View<'_>) -> usize {
    view.series().len().wrapping_sub(1)
}

/// Flag per bar: `child` held on each of the last `bars` bars, this one
/// included (false while fewer than `bars` bars have passed).
fn held_for_flags(child: &[bool], bars: usize) -> Vec<bool> {
    let mut run = 0usize;
    child
        .iter()
        .map(|&held| {
            run = if held { run.saturating_add(1) } else { 0 };
            run >= bars
        })
        .collect()
}

/// Flag per bar: `child` held on at least one of the last `bars` bars, this
/// one included.
fn within_flags(child: &[bool], bars: usize) -> Vec<bool> {
    let mut since: Option<usize> = None;
    child
        .iter()
        .map(|&held| {
            since = if held {
                Some(0)
            } else {
                since.map(|s| s.saturating_add(1))
            };
            since.is_some_and(|s| s < bars)
        })
        .collect()
}

/// Flag per bar of a latch: `on[i] = !reset[i] && (set[i] || on[i-1])`.
fn latch_flags(set: &[bool], reset: &[bool]) -> Vec<bool> {
    let mut on = false;
    set.iter()
        .zip(reset)
        .map(|(&s, &r)| {
            on = !r && (s || on);
            on
        })
        .collect()
}

impl<R: Rule> Rule for HeldFor<R> {
    type State = HistoryState<R::State>;

    fn holds(&self, view: &View<'_>, state: &mut Self::State) -> bool {
        if let Some(flags) = &state.flags {
            return flags.get(bar_index(view)).unwrap_or(false);
        }
        let held = self.inner.holds(view, &mut state.inner);
        let run = if held {
            state.run.unwrap_or(0).saturating_add(1)
        } else {
            0
        };
        state.run = Some(run);
        run >= self.bars
    }

    /// Prepares the child, then precomputes flags if the child knows every
    /// bar.
    fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
        self.inner.prepare(series, &mut state.inner);
        let child: Option<Vec<bool>> = (0..series.len())
            .map(|i| self.inner.known(&state.inner, i))
            .collect();
        match child {
            Some(child) => {
                state.flags = Some(Bits::from_flags(
                    held_for_flags(&child, self.bars).into_iter(),
                ));
            }
            None => {
                state.flags = None;
                state.run = None;
            }
        }
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.inner.tickers(out);
    }

    #[inline]
    fn known(&self, state: &Self::State, i: usize) -> Option<bool> {
        state.flags.as_ref()?.get(i)
    }

    #[inline]
    fn __known_word(&self, state: &Self::State, word_idx: usize) -> Option<u64> {
        state.flags.as_ref()?.word_at(word_idx)
    }
}

impl<R: Rule> Rule for Within<R> {
    type State = HistoryState<R::State>;

    fn holds(&self, view: &View<'_>, state: &mut Self::State) -> bool {
        if let Some(flags) = &state.flags {
            return flags.get(bar_index(view)).unwrap_or(false);
        }
        let held = self.inner.holds(view, &mut state.inner);
        // bars since the child last held; `None` if it never did
        state.run = if held {
            Some(0)
        } else {
            state.run.map(|r| r.saturating_add(1))
        };
        state.run.is_some_and(|r| r < self.bars)
    }

    fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
        self.inner.prepare(series, &mut state.inner);
        let child: Option<Vec<bool>> = (0..series.len())
            .map(|i| self.inner.known(&state.inner, i))
            .collect();
        match child {
            Some(child) => {
                state.flags = Some(Bits::from_flags(
                    within_flags(&child, self.bars).into_iter(),
                ));
            }
            None => {
                state.flags = None;
                state.run = None;
            }
        }
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.inner.tickers(out);
    }

    #[inline]
    fn known(&self, state: &Self::State, i: usize) -> Option<bool> {
        state.flags.as_ref()?.get(i)
    }

    #[inline]
    fn __known_word(&self, state: &Self::State, word_idx: usize) -> Option<u64> {
        state.flags.as_ref()?.word_at(word_idx)
    }
}

impl<A: Rule, B: Rule> Rule for Latch<A, B> {
    type State = LatchState<A::State, B::State>;

    fn holds(&self, view: &View<'_>, state: &mut Self::State) -> bool {
        if let Some(flags) = &state.flags {
            return flags.get(bar_index(view)).unwrap_or(false);
        }
        // both run on every evaluated bar, so their own state stays in step
        let set = self.set.holds(view, &mut state.set);
        let reset = self.reset.holds(view, &mut state.reset);
        state.on = !reset && (set || state.on);
        state.on
    }

    fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
        self.set.prepare(series, &mut state.set);
        self.reset.prepare(series, &mut state.reset);
        let set: Option<Vec<bool>> = (0..series.len())
            .map(|i| self.set.known(&state.set, i))
            .collect();
        let reset: Option<Vec<bool>> = (0..series.len())
            .map(|i| self.reset.known(&state.reset, i))
            .collect();
        match (set, reset) {
            (Some(set), Some(reset)) => {
                state.flags = Some(Bits::from_flags(latch_flags(&set, &reset).into_iter()));
            }
            _ => {
                state.flags = None;
                state.on = false;
            }
        }
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.set.tickers(out);
        self.reset.tickers(out);
    }

    #[inline]
    fn known(&self, state: &Self::State, i: usize) -> Option<bool> {
        state.flags.as_ref()?.get(i)
    }

    #[inline]
    fn __known_word(&self, state: &Self::State, word_idx: usize) -> Option<u64> {
        state.flags.as_ref()?.word_at(word_idx)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ops::ControlFlow;

    use time::OffsetDateTime;

    use super::*;
    use crate::backtest::Engine;
    use crate::backtest::config::{Config, DateRange, Fee, FeeKind};
    use crate::backtest::ctx::Ctx;
    use crate::data::{Bar, Interval, test_bar};
    use crate::indicator::{Indicator, Source};
    use crate::rule::{Payable, Stop};

    const DAY: i64 = 86_400;

    /// One bar per day, flat at each close.
    const CLOSES: [f64; 7] = [1.0, 3.0, 3.0, 1.0, 3.0, 3.0, 3.0];

    /// Payable from a closure, no state.
    struct FnPay<F>(F);

    impl<F: Fn(&mut Ctx) -> ControlFlow<Stop>> Payable for FnPay<F> {
        type State = ();
        fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
            (self.0)(ctx)
        }
    }

    /// Hides the child's precomputed answers (`known` stays `None`), so the
    /// rule runs its live path.
    struct Hide<R>(R);

    impl<R: Rule> Rule for Hide<R> {
        type State = R::State;

        fn holds(&self, view: &View<'_>, state: &mut Self::State) -> bool {
            self.0.holds(view, state)
        }

        fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
            self.0.prepare(series, state);
        }

        fn tickers(&self, out: &mut Vec<Ticker>) {
            self.0.tickers(out);
        }
    }

    /// Records what `holds` answered on each bar. Its `known` stays `None`,
    /// so the engine calls `holds` on every bar.
    struct Spy<'a, R> {
        rule: R,
        seen: &'a RefCell<Vec<bool>>,
    }

    impl<R: Rule> Rule for Spy<'_, R> {
        type State = R::State;

        fn holds(&self, view: &View<'_>, state: &mut Self::State) -> bool {
            let held = self.rule.holds(view, state);
            self.seen.borrow_mut().push(held);
            held
        }

        fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
            self.rule.prepare(series, state);
        }

        fn tickers(&self, out: &mut Vec<Ticker>) {
            self.rule.tickers(out);
        }
    }

    fn config(tickers: Vec<Ticker>) -> Config {
        let range = DateRange::new(
            OffsetDateTime::from_unix_timestamp(0).unwrap(),
            OffsetDateTime::from_unix_timestamp(1_000 * DAY).unwrap(),
        )
        .unwrap();
        Config::new(tickers, Fee(FeeKind::Constant(0.0)), range, Interval::D1)
    }

    fn daily(closes: &[f64]) -> Vec<Bar> {
        closes
            .iter()
            .enumerate()
            .map(|(d, &p)| test_bar(d as i64 * DAY, p, p, p, p))
            .collect()
    }

    /// Runs `rule` through the engine on one ticker and returns what its
    /// `holds` answered on each bar.
    fn run_holds<R: Rule>(rule: R, closes: &[f64]) -> Vec<bool> {
        let seen = RefCell::new(Vec::new());
        {
            let strategy =
                Spy { rule, seen: &seen }.then(FnPay(|_: &mut Ctx| ControlFlow::Continue(())));
            let mut e = Engine::new(config(vec!["A"]), strategy);
            e.add_data("A", daily(closes)).unwrap();
            e.run().unwrap();
        }
        seen.into_inner()
    }

    /// `run_holds` over the shared closes.
    fn run<R: Rule>(rule: R) -> Vec<bool> {
        run_holds(rule, &CLOSES)
    }

    /// What `known` answers on each bar after `prepare`.
    fn known_all<R: Rule>(rule: &R) -> Vec<Option<bool>> {
        let bars = daily(&CLOSES);
        let mut state = R::State::default();
        rule.prepare(&Series::new(&bars), &mut state);
        (0..bars.len()).map(|i| rule.known(&state, i)).collect()
    }

    #[test]
    fn child_is_the_expected_series() {
        assert_eq!(
            run(Source::Close.above(2.0)),
            vec![false, true, true, false, true, true, true]
        );
    }

    #[test]
    fn held_for_needs_every_bar_of_the_window() {
        let child = || Source::Close.above(2.0);
        assert_eq!(
            run(child().held_for(2)),
            vec![false, false, true, false, false, true, true]
        );
        assert_eq!(run(child().held_for(1)), run(child()));
    }

    #[test]
    fn within_needs_one_bar_of_the_window() {
        let child = || Source::Close.above(2.0);
        assert_eq!(
            run(child().within(2)),
            vec![false, true, true, true, true, true, true]
        );
        assert_eq!(run(child().within(1)), run(child()));
    }

    #[test]
    fn latch_is_on_from_set_until_reset() {
        let rule = Source::Close
            .crosses_above(2.0)
            .latch(Source::Close.below(2.0));
        assert_eq!(run(rule), vec![false, true, true, false, true, true, true]);
    }

    #[test]
    fn latch_reset_wins_ties() {
        // set holds on every bar, reset on the middle one only
        let rule = Source::Close.above(0.0).latch(Source::Close.above(2.0));
        assert_eq!(run_holds(rule, &[1.0, 3.0, 1.0]), vec![true, false, true]);
    }

    #[test]
    fn live_fallback_matches_prepared_flags() {
        let child = || Hide(Source::Close.above(2.0));
        assert_eq!(
            run(child().held_for(2)),
            vec![false, false, true, false, false, true, true]
        );
        assert_eq!(
            run(child().within(2)),
            vec![false, true, true, true, true, true, true]
        );
        let latch = Hide(Source::Close.crosses_above(2.0)).latch(Hide(Source::Close.below(2.0)));
        assert_eq!(run(latch), vec![false, true, true, false, true, true, true]);
    }

    #[test]
    fn prepare_without_known_child_sets_no_flags() {
        let bars = daily(&CLOSES);
        let series = Series::new(&bars);

        let held = Hide(Source::Close.above(2.0)).held_for(2);
        let mut state = Default::default();
        held.prepare(&series, &mut state);
        assert!(state.flags.is_none());
        assert!(state.run.is_none());

        let latch = Hide(Source::Close.above(2.0)).latch(Source::Close.below(2.0));
        let mut state = Default::default();
        latch.prepare(&series, &mut state);
        assert!(state.flags.is_none());
        assert!(!state.on);
    }

    #[test]
    fn known_matches_holds_on_every_bar() {
        let held = Source::Close.above(2.0).held_for(2);
        assert_eq!(
            known_all(&held),
            run(Source::Close.above(2.0).held_for(2))
                .into_iter()
                .map(Some)
                .collect::<Vec<_>>()
        );
        let within = Source::Close.above(2.0).within(2);
        assert_eq!(
            known_all(&within),
            run(Source::Close.above(2.0).within(2))
                .into_iter()
                .map(Some)
                .collect::<Vec<_>>()
        );
        let latch = Source::Close
            .crosses_above(2.0)
            .latch(Source::Close.below(2.0));
        assert_eq!(
            known_all(&latch),
            run(Source::Close
                .crosses_above(2.0)
                .latch(Source::Close.below(2.0)))
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>()
        );
    }

    #[test]
    #[should_panic(expected = "held_for needs at least 1 bar")]
    fn held_for_zero_bars_panics() {
        let _ = Source::Close.above(2.0).held_for(0);
    }

    #[test]
    #[should_panic(expected = "within needs at least 1 bar")]
    fn within_zero_bars_panics() {
        let _ = Source::Close.above(2.0).within(0);
    }
}

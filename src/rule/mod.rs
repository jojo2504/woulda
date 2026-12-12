//! Rules and payables: the building blocks of a strategy.
//!
//! - A [`Rule`] is a condition. It reads the market and the portfolio
//!   through a read-only [`View`] and answers `true` or `false`. It cannot
//!   place, cancel or modify orders: the type system forbids it.
//! - A [`Payable`] may open and close positions: it gets a [`Ctx`], which
//!   can trade.
//!
//! Rules combine with [`and`](Rule::and), [`or`](Rule::or) and
//! [`not`](Rule::not). [`rule.then(payable)`](Rule::then) makes a payable
//! that runs where the rule holds, and [`also`](Payable::also) runs
//! payables one after the other:
//!
//! ```ignore
//! let entry = trend.and(dip).then(Buy);
//! let exit = holding.and(trend_broken).then(ExitAll);
//! let strategy = entry.also(exit); // a Payable: what the engine runs
//! ```
//!
//! Because rules have no effects, a rule computed from bars alone (like
//! every indicator comparison) is precomputed once per ticker, and the
//! engine skips the bars where a strategy's conditions are known to fail.
//!
//! A rule cannot trade: it only gets a [`View`], which has no order methods.
//!
//! ```compile_fail
//! use woulda::backtest::View;
//! use woulda::rule::Rule;
//!
//! struct Sneaky;
//!
//! impl Rule for Sneaky {
//!     type State = ();
//!     fn holds(&self, view: &View<'_>, _: &mut ()) -> bool {
//!         view.buy(1.0); // error: `View` cannot place orders
//!         true
//!     }
//! }
//! ```

use std::ops::ControlFlow;

pub mod history;
pub mod session;

use crate::backtest::config::Ticker;
use crate::backtest::ctx::{Ctx, View};
use crate::indicator::Series;

/// How a [`Payable`] stops short of passing.
#[derive(Debug)]
pub enum Stop {
    /// It did not go through: the orders it submitted are withdrawn.
    /// [`then`](Rule::then) and [`also`](Payable::also) contain it, so the
    /// payables around it still run.
    Fail,
    /// Hard stop: every order of this ticker on this step is withdrawn,
    /// and the payables after it do not run.
    Veto,
}

/// Marker for per-ticker memory (see [`Rule::State`] and [`Payable::State`]).
///
/// The engine keeps one state per ticker, created with `Default` and
/// filled by `prepare`. Combined rules keep their children's states side
/// by side, as tuples.
pub trait State {}

/// State for rules that keep no memory.
impl State for () {}

impl<A: State, B: State> State for (A, B) {}

/// A condition, evaluated once per ticker on every slot where that ticker
/// has a bar. Non-payable: it can read everything, and change nothing but
/// its own state.
///
/// Implement [`holds`](Rule::holds); the other methods have defaults.
pub trait Rule {
    /// Per-ticker memory: `()` for rules without memory, or your own type.
    type State: State + Default;

    /// Whether the condition holds on the current bar of `view`.
    fn holds(&self, view: &View<'_>, state: &mut Self::State) -> bool;

    /// Runs once per ticker before the backtest, with every bar that ticker
    /// will have. Use it to precompute per-bar values into `state`, e.g. a
    /// [`Column`](crate::indicator::Column).
    ///
    /// `series` derefs to the ticker's bars, and carries the whole market
    /// for indicators that read other tickers ([`Indicator::of`](crate::indicator::Indicator::of)).
    ///
    /// `series` includes future bars: only store values where bar `i`
    /// depends on bars `0..=i`, as [`Indicator::history`](crate::indicator::Indicator::history)
    /// guarantees. Combinators must forward this call to their children.
    fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
        let _ = (series, state);
    }

    /// Adds the tickers this rule reads besides the current one, so a
    /// backtest can reject unknown names before it starts. Combinators and
    /// rules holding indicators must forward this call (see
    /// [`Indicator::tickers`](crate::indicator::Indicator::tickers)).
    fn tickers(&self, out: &mut Vec<Ticker>) {
        let _ = out;
    }

    /// The result on bar `i` of the ticker's series, if `prepare` already
    /// knows it and [`holds`](Rule::holds) would not change the state.
    /// `None` (the default) means "evaluate it". Indicator comparisons
    /// answer from their precomputed flags, which lets the engine skip
    /// bars where a strategy's conditions fail.
    fn known(&self, state: &Self::State, i: usize) -> Option<bool> {
        let _ = (state, i);
        None
    }

    /// Packed 64-bar word of known results for bars `word_idx * 64 .. (word_idx + 1) * 64`,
    /// when every bar in that word is precomputed and immutable after `prepare`.
    #[doc(hidden)]
    #[inline]
    fn __known_word(&self, state: &Self::State, word_idx: usize) -> Option<u64> {
        let _ = (state, word_idx);
        None
    }

    /// Holds when both hold. `next` is only evaluated if `self` holds.
    fn and<R: Rule>(self, next: R) -> And<Self, R>
    where
        Self: Sized,
    {
        And {
            first: self,
            second: next,
        }
    }

    /// Holds when either holds. `next` is only evaluated if `self` does not.
    fn or<R: Rule>(self, next: R) -> Or<Self, R>
    where
        Self: Sized,
    {
        Or {
            first: self,
            second: next,
        }
    }

    /// Holds when `self` does not. During an indicator's warm-up a
    /// comparison does not hold, so its `not` does: prefer the opposite
    /// comparison (`below` instead of `above().not()`).
    fn not(self) -> Not<Self>
    where
        Self: Sized,
    {
        Not { inner: self }
    }

    /// Holds when this rule held on each of the last `bars` bars, this one
    /// included. See [`history::HeldFor`].
    ///
    /// # Panics
    ///
    /// Panics if `bars` is 0.
    fn held_for(self, bars: usize) -> history::HeldFor<Self>
    where
        Self: Sized,
    {
        assert!(bars > 0, "held_for needs at least 1 bar");
        history::HeldFor { inner: self, bars }
    }

    /// Holds when this rule held on at least one of the last `bars` bars,
    /// this one included. See [`history::Within`].
    ///
    /// # Panics
    ///
    /// Panics if `bars` is 0.
    fn within(self, bars: usize) -> history::Within<Self>
    where
        Self: Sized,
    {
        assert!(bars > 0, "within needs at least 1 bar");
        history::Within { inner: self, bars }
    }

    /// Holds from a bar where this rule holds until a bar where `reset`
    /// holds (reset wins ties). See [`history::Latch`].
    fn latch<R: Rule>(self, reset: R) -> history::Latch<Self, R>
    where
        Self: Sized,
    {
        history::Latch { set: self, reset }
    }

    /// Runs `payable` on the bars where this rule holds; elsewhere nothing
    /// happens.
    fn then<P: Payable>(self, payable: P) -> Then<Self, P>
    where
        Self: Sized,
    {
        Then {
            rule: self,
            payable,
        }
    }
}

/// Something that may open and close positions, run once per ticker on
/// every slot where that ticker has a bar. A strategy given to the
/// [`Engine`](crate::backtest::Engine) is a `Payable`.
///
/// Implement [`execute`](Payable::execute); the other methods have defaults.
pub trait Payable {
    /// Per-ticker memory: `()` for payables without memory, or your own type.
    type State: State + Default;

    /// Acts on the current bar: submit, cancel or modify orders through
    /// `ctx`. Return `Continue(())` when done, or a [`Stop`].
    fn execute(&self, ctx: &mut Ctx<'_>, state: &mut Self::State) -> ControlFlow<Stop>;

    /// See [`Rule::prepare`].
    fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
        let _ = (series, state);
    }

    /// See [`Rule::tickers`].
    fn tickers(&self, out: &mut Vec<Ticker>) {
        let _ = out;
    }

    /// Whether, on bar `i`, this certainly does nothing: no order and no
    /// state change. Only answer `true` when sure: the default is `false`.
    /// When a strategy is idle on a bar, the engine does not call it.
    fn idle(&self, state: &Self::State, i: usize) -> bool {
        let _ = (state, i);
        false
    }

    /// Packed 64-bar bitmask of bars in `word_idx * 64 .. (word_idx + 1) * 64`
    /// that may be active (bit = 0 means certainly idle and immutable after `prepare`).
    /// `None` means fall back to per-bar [`idle`](Payable::idle).
    #[doc(hidden)]
    #[inline]
    fn __active_word(&self, state: &Self::State, word_idx: usize) -> Option<u64> {
        let _ = (state, word_idx);
        None
    }

    /// Like [`execute`](Payable::execute), called when [`__active_word`](Payable::__active_word)
    /// already proved the outer guard holds on this bar.
    #[doc(hidden)]
    #[inline]
    fn __execute_active(&self, ctx: &mut Ctx<'_>, state: &mut Self::State) -> ControlFlow<Stop> {
        self.execute(ctx, state)
    }

    /// Runs `self`, then `next`. A [`Stop::Fail`] in one withdraws only its
    /// own orders; a [`Stop::Veto`] stops both.
    fn also<P: Payable>(self, next: P) -> Also<Self, P>
    where
        Self: Sized,
    {
        Also {
            first: self,
            second: next,
        }
    }
}

/// Index of the current bar of `view`.
#[inline]
fn bar_index(view: &View<'_>) -> usize {
    view.series().len().wrapping_sub(1)
}

/// See [`Rule::and`].
#[derive(Debug, Clone, Copy)]
pub struct And<A, B> {
    first: A,
    second: B,
}

impl<A: Rule, B: Rule> Rule for And<A, B> {
    // each rule keeps its own state, stored side by side
    type State = (A::State, B::State);

    fn holds(&self, view: &View<'_>, state: &mut Self::State) -> bool {
        self.first.holds(view, &mut state.0) && self.second.holds(view, &mut state.1)
    }

    fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
        self.first.prepare(series, &mut state.0);
        self.second.prepare(series, &mut state.1);
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.first.tickers(out);
        self.second.tickers(out);
    }

    // `second` only runs when `first` holds, so a known `false` first
    // decides alone, and an unknown first must be evaluated.
    #[inline]
    fn known(&self, state: &Self::State, i: usize) -> Option<bool> {
        match self.first.known(&state.0, i)? {
            false => Some(false),
            true => self.second.known(&state.1, i),
        }
    }

    #[inline]
    fn __known_word(&self, state: &Self::State, word_idx: usize) -> Option<u64> {
        let a = self.first.__known_word(&state.0, word_idx)?;
        if a == 0 {
            return Some(0);
        }
        Some(a & self.second.__known_word(&state.1, word_idx)?)
    }
}

/// See [`Rule::or`].
#[derive(Debug, Clone, Copy)]
pub struct Or<A, B> {
    first: A,
    second: B,
}

impl<A: Rule, B: Rule> Rule for Or<A, B> {
    // each rule keeps its own state, stored side by side
    type State = (A::State, B::State);

    fn holds(&self, view: &View<'_>, state: &mut Self::State) -> bool {
        self.first.holds(view, &mut state.0) || self.second.holds(view, &mut state.1)
    }

    fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
        self.first.prepare(series, &mut state.0);
        self.second.prepare(series, &mut state.1);
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.first.tickers(out);
        self.second.tickers(out);
    }

    #[inline]
    fn known(&self, state: &Self::State, i: usize) -> Option<bool> {
        match self.first.known(&state.0, i)? {
            true => Some(true),
            false => self.second.known(&state.1, i),
        }
    }

    #[inline]
    fn __known_word(&self, state: &Self::State, word_idx: usize) -> Option<u64> {
        let a = self.first.__known_word(&state.0, word_idx)?;
        if a == u64::MAX {
            return Some(u64::MAX);
        }
        Some(a | self.second.__known_word(&state.1, word_idx)?)
    }
}

/// See [`Rule::not`].
#[derive(Debug, Clone, Copy)]
pub struct Not<A> {
    inner: A,
}

impl<A: Rule> Rule for Not<A> {
    type State = A::State;

    fn holds(&self, view: &View<'_>, state: &mut Self::State) -> bool {
        !self.inner.holds(view, state)
    }

    fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
        self.inner.prepare(series, state);
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.inner.tickers(out);
    }

    #[inline]
    fn known(&self, state: &Self::State, i: usize) -> Option<bool> {
        self.inner.known(state, i).map(|holds| !holds)
    }

    #[inline]
    fn __known_word(&self, state: &Self::State, word_idx: usize) -> Option<u64> {
        self.inner.__known_word(state, word_idx).map(|w| !w)
    }
}

/// See [`Rule::then`].
#[derive(Debug, Clone, Copy)]
pub struct Then<R, P> {
    rule: R,
    payable: P,
}

impl<R: Rule, P: Payable> Payable for Then<R, P> {
    type State = (R::State, P::State);

    fn execute(&self, ctx: &mut Ctx<'_>, state: &mut Self::State) -> ControlFlow<Stop> {
        let holds = match self.rule.known(&state.0, bar_index(ctx)) {
            Some(known) => known,
            None => self.rule.holds(ctx.view(), &mut state.0),
        };
        if !holds {
            return ControlFlow::Continue(());
        }
        contain(ctx, |ctx| self.payable.execute(ctx, &mut state.1))
    }

    fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
        self.rule.prepare(series, &mut state.0);
        self.payable.prepare(series, &mut state.1);
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.rule.tickers(out);
        self.payable.tickers(out);
    }

    #[inline]
    fn idle(&self, state: &Self::State, i: usize) -> bool {
        match self.rule.known(&state.0, i) {
            Some(false) => true,
            Some(true) => self.payable.idle(&state.1, i),
            None => false,
        }
    }

    #[inline]
    fn __active_word(&self, state: &Self::State, word_idx: usize) -> Option<u64> {
        let mask = self.rule.__known_word(&state.0, word_idx)?;
        if mask == 0 {
            return Some(0);
        }
        match self.payable.__active_word(&state.1, word_idx) {
            Some(pm) => Some(mask & pm),
            None => Some(mask),
        }
    }

    #[inline]
    fn __execute_active(&self, ctx: &mut Ctx<'_>, state: &mut Self::State) -> ControlFlow<Stop> {
        // `__active_word` only returns `Some(mask)` with this bit set when
        // `self.rule.__known_word` was `1` for this bar, so `self.rule` is
        // guaranteed to hold without re-traversing its tree.
        contain(ctx, |ctx| self.payable.__execute_active(ctx, &mut state.1))
    }
}

/// See [`Payable::also`].
#[derive(Debug, Clone, Copy)]
pub struct Also<A, B> {
    first: A,
    second: B,
}

impl<A: Payable, B: Payable> Payable for Also<A, B> {
    type State = (A::State, B::State);

    fn execute(&self, ctx: &mut Ctx<'_>, state: &mut Self::State) -> ControlFlow<Stop> {
        contain(ctx, |ctx| self.first.execute(ctx, &mut state.0))?;
        contain(ctx, |ctx| self.second.execute(ctx, &mut state.1))
    }

    fn prepare(&self, series: &Series<'_>, state: &mut Self::State) {
        self.first.prepare(series, &mut state.0);
        self.second.prepare(series, &mut state.1);
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.first.tickers(out);
        self.second.tickers(out);
    }

    #[inline]
    fn idle(&self, state: &Self::State, i: usize) -> bool {
        self.first.idle(&state.0, i) && self.second.idle(&state.1, i)
    }

    #[inline]
    fn __active_word(&self, state: &Self::State, word_idx: usize) -> Option<u64> {
        Some(
            self.first.__active_word(&state.0, word_idx)?
                | self.second.__active_word(&state.1, word_idx)?,
        )
    }
}

/// Runs `f`; on [`Stop::Fail`], withdraws what it submitted and continues.
fn contain(
    ctx: &mut Ctx<'_>,
    f: impl FnOnce(&mut Ctx<'_>) -> ControlFlow<Stop>,
) -> ControlFlow<Stop> {
    let mark = ctx.orders_len();
    match f(ctx) {
        ControlFlow::Break(Stop::Fail) => {
            ctx.truncate_orders(mark);
            ControlFlow::Continue(())
        }
        other => other,
    }
}

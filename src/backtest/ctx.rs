//! What a rule sees and can do on one bar.

use crate::backtest::config::{Config, Ticker, TickerId};
use crate::backtest::fill::{Legs, Pending};
use crate::backtest::order::{Bracket, Modify, OpenOrder, Order, OrderId, Side};
use crate::data::{Bar, BarData};
use crate::portfolio::Portfolio;

/// Slack, in seconds, when comparing [`Bar::known_at`] across tickers, so
/// data sources reporting the same bar a few seconds apart still see each
/// other.
pub const KNOWN_AT_TOLERANCE: i64 = 60;

/// What a rule asked for during one step. Applied in order once every
/// ticker has decided, and withdrawn if the rule fails.
///
/// Bracket legs are boxed out-of-line so plain `Submit` stays 80 bytes instead
/// of 120 bytes (zero heap allocation for non-bracket orders).
#[derive(Debug, PartialEq)]
pub(crate) enum Action {
    /// Add a plain order to the book.
    Submit { id: OrderId, order: Order },
    /// Add a bracket entry order with exit legs to the book.
    SubmitBracket {
        id: OrderId,
        order: Order,
        legs: Box<Legs>,
    },
    /// Remove one open order.
    Cancel(OrderId),
    /// Remove every open order of a ticker.
    CancelAll(TickerId),
    /// Change one open order.
    Modify(OrderId, Modify),
    /// Rank a ticker's entry on this slot.
    Priority(TickerId, f64),
}

/// Slot-invariant context shared across every ticker evaluated on one slot.
///
/// Kept behind a single pointer inside [`View`] so `View` shrinks from 144 bytes
/// to 40 bytes and per-ticker setup writes only 4 fields instead of 15.
pub(crate) struct SlotView<'a> {
    pub timestamp: i64,
    pub config: &'a Config,
    pub fx: &'a [Option<f64>],
    pub data: &'a [Vec<Bar>],
    pub cursors: &'a [usize],
    /// Non-zero when all tickers are aligned and none are delisted (`slot_idx + 1`).
    pub aligned_cursor: usize,
    pub portfolio: &'a Portfolio,
    pub pending: &'a [Pending],
    /// [`Portfolio`] totals, each computed on first use in the slot: the
    /// portfolio cannot change while rules run, and each total sums over
    /// every ticker, so asking per ticker would cost O(tickers²) a slot.
    pub totals: SlotTotals,
}

/// Lazily computed [`Portfolio`] totals of one slot (see [`SlotView`]).
#[derive(Debug, Default)]
pub(crate) struct SlotTotals {
    equity: std::cell::Cell<Option<f64>>,
    gross_exposure: std::cell::Cell<Option<f64>>,
    open_positions: std::cell::Cell<Option<usize>>,
}

/// `cell`'s value, computing and keeping it first if unset.
#[inline]
fn memo<T: Copy>(cell: &std::cell::Cell<Option<T>>, compute: impl FnOnce() -> T) -> T {
    match cell.get() {
        Some(v) => v,
        None => {
            let v = compute();
            cell.set(Some(v));
            v
        }
    }
}

/// What a rule sees on one bar: one ticker, one slot, read only.
///
/// Everything here is as of the close of the current slot. Every ticker's
/// rules on a slot see the same portfolio and the same open orders.
/// [`Rule`](crate::rule::Rule)s get a `View`; [`Payable`](crate::rule::Payable)s
/// get a [`Ctx`], which derefs to it and can also trade.
pub struct View<'a> {
    ticker: TickerId,
    /// Bars of the current ticker so far, computed once.
    own: &'a [Bar],
    slot: &'a SlotView<'a>,
    /// Whether `ticker` has at least one order in `pending`.
    has_pending: bool,
}

/// What a [`Payable`](crate::rule::Payable) gets: the [`View`] (through
/// `Deref`), plus orders.
///
/// What it submits, cancels or modifies is applied after every ticker has
/// decided, and orders fill from the next bar on, so the order in which
/// tickers run does not change results (the position cap ranks entries by
/// [`set_priority`](Self::set_priority), not by who asked first).
pub struct Ctx<'a> {
    view: View<'a>,
    actions: &'a mut Vec<Action>,
    base: usize,
    next_id: &'a mut OrderId,
}

impl<'a> std::ops::Deref for Ctx<'a> {
    type Target = View<'a>;

    fn deref(&self) -> &View<'a> {
        &self.view
    }
}

impl<'a> View<'a> {
    #[inline]
    pub(crate) fn new(
        slot: &'a SlotView<'a>,
        ticker: TickerId,
        own: &'a [Bar],
        has_pending: bool,
    ) -> Self {
        Self {
            ticker,
            own,
            slot,
            has_pending,
        }
    }

    /// Current slot, UTC seconds.
    #[inline]
    pub fn timestamp(&self) -> i64 {
        self.slot.timestamp
    }

    /// Ticker this call is for.
    #[inline]
    pub fn ticker(&self) -> TickerId {
        self.ticker
    }

    /// Symbol of [`ticker`](Self::ticker).
    #[inline]
    pub fn ticker_name(&self) -> Ticker {
        self.name(self.ticker).unwrap_or_default()
    }

    /// Bars of the current ticker, oldest first, warm-up included. The last
    /// one is the current bar. Only real bars: a slot where this ticker had
    /// no bar is absent, not filled in.
    #[inline]
    pub fn series(&self) -> &'a [Bar] {
        self.own
    }

    /// Current bar.
    #[inline]
    pub fn bar(&self) -> Option<&'a Bar> {
        self.own.last()
    }

    /// Bars of any ticker that were complete when the current ticker's
    /// bar was (see [`Bar::known_at`], with [`KNOWN_AT_TOLERANCE`] for
    /// timestamp jitter). For the current ticker, all its bars so far.
    ///
    /// Tickers on the same exchange see each other's current bar. A
    /// European rule does not see the same day's US bar, which closes
    /// later; a US rule sees the European one.
    pub fn series_of(&self, ticker: TickerId) -> &'a [Bar] {
        if ticker == self.ticker {
            return self.own;
        }
        let bars = self.raw_series(ticker);
        let Some(now) = self.bar().map(Bar::known_at) else {
            return bars;
        };
        let visible = bars.partition_point(|b| b.known_at() <= now + KNOWN_AT_TOLERANCE);
        bars.get(..visible).unwrap_or_default()
    }

    /// Bars of a ticker up to the current slot, regardless of when they
    /// were complete.
    fn raw_series(&self, ticker: TickerId) -> &'a [Bar] {
        let data: &'a [Vec<Bar>] = self.slot.data;
        if self.slot.aligned_cursor != 0 {
            return data
                .get(ticker.0)
                .and_then(|bars| bars.get(..self.slot.aligned_cursor))
                .unwrap_or_default();
        }
        match (data.get(ticker.0), self.slot.cursors.get(ticker.0)) {
            (Some(bars), Some(&n)) => bars.get(..n).unwrap_or_default(),
            _ => &[],
        }
    }

    /// Id of a ticker symbol, if the config lists it.
    pub fn ticker_id(&self, name: &str) -> Option<TickerId> {
        self.slot
            .config
            .ticker
            .iter()
            .position(|&n| n == name)
            .map(TickerId)
    }

    /// Symbol of a ticker id.
    pub fn name(&self, ticker: TickerId) -> Option<Ticker> {
        self.slot.config.ticker.get(ticker.0).copied()
    }

    /// Every ticker in the config, references included, in id order.
    pub fn tickers(&self) -> impl Iterator<Item = (TickerId, Ticker)> + 'a {
        let names: &'a [Ticker] = &self.slot.config.ticker;
        names.iter().enumerate().map(|(i, &n)| (TickerId(i), n))
    }

    /// Cash and positions, as of the close of the current slot.
    #[inline]
    pub fn portfolio(&self) -> &'a Portfolio {
        self.slot.portfolio
    }

    /// [`Portfolio::equity`] of [`portfolio`](Self::portfolio), computed
    /// once per slot for every ticker: prefer it in per-ticker code.
    #[inline]
    pub fn equity(&self) -> f64 {
        memo(&self.slot.totals.equity, || self.slot.portfolio.equity())
    }

    /// [`Portfolio::gross_exposure`], computed once per slot.
    #[inline]
    pub fn gross_exposure(&self) -> f64 {
        memo(&self.slot.totals.gross_exposure, || {
            self.slot.portfolio.gross_exposure()
        })
    }

    /// [`Portfolio::open_positions`], computed once per slot.
    #[inline]
    pub fn open_positions(&self) -> usize {
        memo(&self.slot.totals.open_positions, || {
            self.slot.portfolio.open_positions()
        })
    }

    /// Orders of the current ticker waiting in the book, submitted on
    /// earlier slots.
    #[inline]
    pub fn pending_orders(&self) -> impl Iterator<Item = OpenOrder> + 'a {
        let pending: &'a [Pending] = if self.has_pending {
            self.slot.pending
        } else {
            &[]
        };
        let ticker = self.ticker;
        pending
            .iter()
            .filter(move |p| p.order.ticker == ticker)
            .map(Pending::view)
    }

    /// Orders of every ticker waiting in the book.
    #[inline]
    pub fn all_pending_orders(&self) -> impl Iterator<Item = OpenOrder> + 'a {
        let pending: &'a [Pending] = self.slot.pending;
        pending.iter().map(Pending::view)
    }

    /// Price of one unit of `ticker`'s currency in the base currency, as of
    /// the current close. 1 for base-currency tickers. `None` before the
    /// first exchange rate bar.
    pub fn fx(&self, ticker: TickerId) -> Option<f64> {
        self.slot.fx.get(ticker.0).copied().flatten()
    }

    /// Units of `ticker` (shares or contracts) worth `value` of notional in
    /// the base currency at its last close, rounded toward zero to whole shares unless
    /// [`Config::with_fractional_shares`](crate::backtest::Config::with_fractional_shares).
    /// Negative for a negative value. 0 without a price or exchange rate.
    pub fn shares_for(&self, ticker: TickerId, value: f64) -> f64 {
        let price = self.series_of(ticker).last().map(|b| b.close());
        let multiplier = self.multiplier(ticker);
        match (price, self.fx(ticker)) {
            (Some(price), Some(fx)) if price > 0.0 && fx > 0.0 => {
                self.round(value / (price * multiplier * fx))
            }
            _ => 0.0,
        }
    }

    /// Price of `ticker` at which its position would be liquidated, every
    /// other price staying at its last value: where its margin pool (the
    /// cross pool, or its own when isolated) reaches maintenance. `None`
    /// when flat, not on margin, or never liquidated (a long that survives
    /// a price of 0).
    pub fn liquidation_price(&self, ticker: TickerId) -> Option<f64> {
        crate::backtest::margin::liquidation_price(self.slot.config, self.slot.portfolio, ticker.0)
    }

    /// Units to trade so that hitting a stop `stop_distance` away (in the
    /// instrument's currency, per unit of the underlying) loses `risk` in
    /// the base currency. Rounded
    /// like [`shares_for`](Self::shares_for). 0 for a distance of 0.
    pub fn risk_size(&self, risk: f64, stop_distance: f64) -> f64 {
        let multiplier = self.multiplier(self.ticker);
        match self.fx(self.ticker) {
            Some(fx) if stop_distance > 0.0 && fx > 0.0 => {
                self.round(risk / (stop_distance * multiplier * fx))
            }
            _ => 0.0,
        }
    }

    /// Units of the underlying per unit of `ticker`'s quantity: 1 for
    /// shares, the contract multiplier for futures.
    pub fn multiplier(&self, ticker: TickerId) -> f64 {
        self.slot
            .config
            .instrument
            .get(ticker.0)
            .map_or(1.0, |i| i.multiplier())
    }

    /// Rounds a quantity toward zero to whole shares, unless fractional
    /// shares are allowed.
    fn round(&self, quantity: f64) -> f64 {
        if !quantity.is_finite() {
            0.0
        } else if self.slot.config.fractional {
            quantity
        } else {
            quantity.trunc()
        }
    }
}

impl<'a> Ctx<'a> {
    #[inline]
    pub(crate) fn new(
        view: View<'a>,
        actions: &'a mut Vec<Action>,
        next_id: &'a mut OrderId,
    ) -> Self {
        let base = actions.len();
        Self {
            view,
            actions,
            base,
            next_id,
        }
    }

    /// Rebinds this [`Ctx`] to another ticker on the same slot, updating only
    /// the 4 per-ticker fields and returning the action mark for rollback.
    #[inline]
    pub(crate) fn reset_ticker(
        &mut self,
        ticker: TickerId,
        own: &'a [Bar],
        has_pending: bool,
    ) -> usize {
        self.view.ticker = ticker;
        self.view.own = own;
        self.view.has_pending = has_pending;
        let mark = self.actions.len();
        self.base = mark;
        mark
    }

    /// Rolls back actions pushed since `mark`.
    #[inline]
    pub(crate) fn truncate_to(&mut self, mark: usize) {
        self.actions.truncate(mark);
    }

    /// The read-only part, for calling [`Rule`](crate::rule::Rule)s.
    #[inline]
    pub fn view(&self) -> &View<'a> {
        &self.view
    }

    /// Submits an order and returns its id. It can fill from the next bar
    /// of its ticker on.
    ///
    /// If this rule, or a rule that contains it, ends up failing, the order
    /// is withdrawn (see [`Stop`](crate::rule::Stop)) and the id is unused.
    #[inline]
    pub fn submit(&mut self, order: Order) -> OrderId {
        let id = *self.next_id;
        *self.next_id += 1;
        self.actions.push(Action::Submit { id, order });
        id
    }

    /// Submits an entry order with exit orders attached, and returns the
    /// entry's id. See [`Bracket`].
    #[inline]
    pub fn submit_bracket(&mut self, bracket: Bracket) -> OrderId {
        let id = *self.next_id;
        *self.next_id += 1;
        let legs = Box::new(Legs {
            take_profit: bracket.take_profit,
            stop_loss: bracket.stop_loss,
        });
        self.actions.push(Action::SubmitBracket {
            id,
            order: bracket.entry,
            legs,
        });
        id
    }

    /// Market buy of the current ticker.
    #[inline]
    pub fn buy(&mut self, quantity: f64) -> OrderId {
        self.submit(Order::market(self.ticker, Side::Buy, quantity))
    }

    /// Market sell of the current ticker. Beyond the position held, it
    /// opens a short (margin accounts only).
    #[inline]
    pub fn sell(&mut self, quantity: f64) -> OrderId {
        self.submit(Order::market(self.ticker, Side::Sell, quantity))
    }

    /// Ranks the current ticker's entry on this slot against the other
    /// tickers' new entries: higher goes first, e.g. a momentum score or a
    /// signal strength. The ranking decides which entries
    /// [`Config::with_max_positions`](crate::backtest::Config::with_max_positions)
    /// admits when it cannot admit them all, and, with or without a cap, the
    /// order in which the kept entries fill, so the best-ranked entries get
    /// the cash first when it cannot cover them all. Entries without a
    /// priority (or with a NaN one) go after every entry with one; equal
    /// priorities are ordered by
    /// [`Config::with_entry_tiebreak`](crate::backtest::Config::with_entry_tiebreak).
    ///
    /// Can be called before or after submitting; the last call on a slot
    /// wins. Withdrawn with this rule's orders if it fails. No effect on a
    /// ticker already held or with an order waiting from an earlier slot,
    /// which is neither ranked nor limited.
    pub fn set_priority(&mut self, score: f64) {
        self.actions.push(Action::Priority(self.ticker, score));
    }

    /// Cancels an open order. Ignored if it already left the book.
    pub fn cancel(&mut self, id: OrderId) {
        self.actions.push(Action::Cancel(id));
    }

    /// Cancels every open order of the current ticker, including the ones
    /// submitted earlier in this call.
    pub fn cancel_all(&mut self) {
        self.actions.push(Action::CancelAll(self.ticker));
    }

    /// Changes an open order. Ignored if it already left the book; reported
    /// as [`Event::ModifyRejected`](crate::result::Event::ModifyRejected)
    /// if the change is invalid.
    pub fn modify(&mut self, id: OrderId, change: Modify) {
        self.actions.push(Action::Modify(id, change));
    }

    /// Cancels every open order of the current ticker, including bracket
    /// exits, and sends a market order that makes the position flat.
    /// Returns that order's id, or `None` if already flat.
    pub fn close_position(&mut self) -> Option<OrderId> {
        self.cancel_all();
        let quantity = self.view.portfolio().position(self.ticker).quantity();
        if quantity > 0.0 {
            Some(
                self.submit(
                    Order::market(self.ticker, Side::Sell, quantity).with_reduce_only(true),
                ),
            )
        } else if quantity < 0.0 {
            Some(
                self.submit(
                    Order::market(self.ticker, Side::Buy, -quantity).with_reduce_only(true),
                ),
            )
        } else {
            None
        }
    }

    /// Market buy of `value` (base currency) of the current ticker.
    /// `None` if that rounds to no share.
    pub fn buy_value(&mut self, value: f64) -> Option<OrderId> {
        let quantity = self.shares_for(self.ticker, value);
        (quantity > 0.0).then(|| self.buy(quantity))
    }

    /// Market buy of `fraction` of the equity in the current ticker, e.g.
    /// `0.1` for 10%. `None` if that rounds to no share.
    pub fn buy_percent(&mut self, fraction: f64) -> Option<OrderId> {
        self.buy_value(self.view.portfolio().equity() * fraction)
    }

    /// Market order that brings the current ticker to `fraction` of the
    /// equity: `0.2` for a 20% long, `-0.1` for a 10% short, `0.0` to go
    /// flat. Open orders are not counted; cancel them first if needed.
    /// `None` if already at the target, to the nearest share.
    pub fn target_percent(&mut self, fraction: f64) -> Option<OrderId> {
        let target = self.shares_for(self.ticker, self.view.portfolio().equity() * fraction);
        let delta = target - self.view.portfolio().position(self.ticker).quantity();
        let delta = self.round(delta);
        if delta > 0.0 {
            Some(self.buy(delta))
        } else if delta < 0.0 {
            Some(self.sell(-delta))
        } else {
            None
        }
    }

    /// Actions so far in this step. Save it before running a sub-rule, then
    /// pass it to [`truncate_orders`](Self::truncate_orders) to withdraw
    /// what that sub-rule asked for.
    #[inline]
    pub fn orders_len(&self) -> usize {
        self.actions.len() - self.base
    }

    /// Withdraws the actions after `mark` in this step.
    #[inline]
    pub fn truncate_orders(&mut self, mark: usize) {
        self.actions.truncate(self.base + mark);
    }
}

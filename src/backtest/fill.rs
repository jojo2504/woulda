//! Open orders and how they fill on a bar. See the fill model in
//! [`order`](crate::backtest::order).

use crate::backtest::order::{
    Modify, OpenOrder, Order, OrderId, OrderKind, Side, TimeInForce, Trail,
};
use crate::data::{Bar, BarData};

/// Exit legs to place once a bracket's entry fills.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Legs {
    pub take_profit: Option<OrderKind>,
    pub stop_loss: Option<OrderKind>,
}

/// Sentinel for no bracket legs in [`Pending::legs_idx`].
pub(crate) const NO_LEGS: u32 = u32::MAX;

/// Sentinel for no OCO sibling group in [`Pending::oco_raw`].
const NO_OCO: u64 = u64::MAX;

/// Sentinel for unset `first_day` in [`Pending`].
const NO_DAY: i64 = i64::MIN;

/// An order waiting in the book.
///
/// Compact sentinel-encoded layout (~120 bytes vs 192 bytes) keeps the order
/// book dense in L1/L2 cache while staying `Copy`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Pending {
    pub id: OrderId,
    pub order: Order,
    /// Bracket group: when one order of a group fills, the others are cancelled
    /// (`NO_OCO` when none).
    oco_raw: u64,
    /// UTC day of the first chance to fill, for `Day` orders (`NO_DAY` when unset).
    first_day: i64,
    /// Limit price of a triggered stop-limit (`NaN` when not triggered).
    triggered: f64,
    /// Best price since submission, for trailing orders.
    best: f64,
    /// Quantity filled so far.
    pub filled: f64,
    /// Index into `Run::legs_pool` for bracket exits (`NO_LEGS` when none).
    pub legs_idx: u32,
    /// Sent by a margin call: the liquidation penalty applies.
    pub liquidation: bool,
}

/// Outcome of one bar for one order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Attempt {
    /// Fills at this price. `slip` says whether slippage applies; `at_open`
    /// is `true` when the fill occurs at the bar's open (market order, or a
    /// limit/stop gapped through at the open).
    Fill {
        price: f64,
        slip: bool,
        at_open: bool,
    },
    /// Stays in the book.
    Wait,
    /// Leaves the book: its time in force ran out.
    Expire,
}

impl Pending {
    /// `reference` is the price trailing orders start from.
    #[inline]
    pub fn new(
        id: OrderId,
        order: Order,
        reference: f64,
        legs_idx: u32,
        oco: Option<OrderId>,
    ) -> Self {
        Self {
            id,
            order,
            oco_raw: oco.unwrap_or(NO_OCO),
            first_day: NO_DAY,
            triggered: f64::NAN,
            best: reference,
            filled: 0.0,
            legs_idx,
            liquidation: false,
        }
    }

    /// Bracket OCO group id, if this order belongs to one.
    #[inline]
    pub fn oco(&self) -> Option<OrderId> {
        (self.oco_raw != NO_OCO).then_some(self.oco_raw)
    }

    /// Whether bracket exits are attached to this entry.
    #[inline]
    pub fn has_legs(&self) -> bool {
        self.legs_idx != NO_LEGS
    }

    /// Quantity still to fill.
    #[inline]
    pub fn remaining(&self) -> f64 {
        self.order.quantity - self.filled
    }

    /// Records a fill of `quantity`. A stop that filled partly has
    /// triggered: its remainder becomes a market order.
    #[inline]
    pub fn record_fill(&mut self, quantity: f64) {
        self.filled += quantity;
        if matches!(
            self.order.kind,
            OrderKind::Stop { .. } | OrderKind::TrailingStop { .. }
        ) {
            self.order.kind = OrderKind::Market;
        }
    }

    /// Applies `change`, or returns `false` if the result is invalid.
    /// A new kind restarts the trigger and trailing state from `reference`.
    pub fn modify(&mut self, change: Modify, reference: f64) -> bool {
        let mut order = self.order;
        if let Some(kind) = change.kind {
            order.kind = kind;
        }
        if let Some(quantity) = change.quantity {
            order.quantity = quantity;
        }
        if let Some(tif) = change.time_in_force {
            order.time_in_force = tif;
        }
        if !order.is_valid() || order.quantity <= self.filled {
            return false;
        }
        if change.kind.is_some() {
            self.triggered = f64::NAN;
            self.best = reference;
        }
        if change.time_in_force.is_some() {
            self.first_day = NO_DAY;
        }
        self.order = order;
        true
    }

    /// Applies a split: `ratio` new shares per old share. Quantities grow,
    /// prices and price distances shrink.
    pub fn split(&mut self, ratio: f64) {
        let o = &mut self.order;
        o.quantity *= ratio;
        self.filled *= ratio;
        self.best /= ratio;
        if !self.triggered.is_nan() {
            self.triggered /= ratio;
        }
        let trail = |t: Trail| match t {
            Trail::Amount(a) => Trail::Amount(a / ratio),
            percent => percent,
        };
        o.kind = match o.kind {
            OrderKind::Market => OrderKind::Market,
            OrderKind::Limit { price } => OrderKind::Limit {
                price: price / ratio,
            },
            OrderKind::Stop { trigger } => OrderKind::Stop {
                trigger: trigger / ratio,
            },
            OrderKind::StopLimit { trigger, price } => OrderKind::StopLimit {
                trigger: trigger / ratio,
                price: price / ratio,
            },
            OrderKind::TrailingStop { offset } => OrderKind::TrailingStop {
                offset: trail(offset),
            },
            OrderKind::TrailingStopLimit {
                offset,
                limit_offset,
            } => OrderKind::TrailingStopLimit {
                offset: trail(offset),
                limit_offset: limit_offset / ratio,
            },
        };
    }

    /// Public view of this order.
    #[inline]
    pub fn view(&self) -> OpenOrder {
        OpenOrder {
            id: self.id,
            order: self.order,
            filled: self.filled,
        }
    }

    /// Tries to fill on `bar`, a bar after the one it was submitted on.
    /// `slot_t` is the bar's slot timestamp (for `GTD`), `day` computes the
    /// bar's local trading date lazily (only for `Day` orders), `penetration`
    /// is the required intrabar limit trade-through fraction,
    /// `expire_immediate` controls whether `IOC`/`FOK` expire on miss (set
    /// `false` on non-final intrabar sub-bars), and `slip_price` applies
    /// slippage to a raw price (for triggered stop-limits).
    #[inline]
    pub fn attempt(
        &mut self,
        bar: &Bar,
        slot_t: i64,
        day: impl FnOnce() -> i64,
        penetration: f64,
        expire_immediate: bool,
        slip_price: impl Fn(f64) -> f64,
    ) -> Attempt {
        match self.order.time_in_force {
            TimeInForce::Day => {
                let day = day();
                if self.first_day == NO_DAY {
                    self.first_day = day;
                } else if self.first_day != day {
                    return Attempt::Expire;
                }
            }
            TimeInForce::GTD(until) if slot_t >= until => return Attempt::Expire,
            _ => {}
        }
        match self.price_on(bar, penetration, &slip_price) {
            Some((price, slip, at_open)) => Attempt::Fill {
                price,
                slip,
                at_open,
            },
            None => match self.order.time_in_force {
                TimeInForce::IOC | TimeInForce::FOK if expire_immediate => Attempt::Expire,
                _ => Attempt::Wait,
            },
        }
    }

    /// Fill price on `bar`, whether slippage applies, and whether the fill
    /// occurred at the bar's open. Updates trigger and trailing state when
    /// the order does not fill.
    #[inline]
    fn price_on(
        &mut self,
        bar: &Bar,
        penetration: f64,
        slip_price: &impl Fn(f64) -> f64,
    ) -> Option<(f64, bool, bool)> {
        let buy = self.order.side == Side::Buy;
        let (open, high, low) = (bar.open(), bar.high(), bar.low());
        if !self.triggered.is_nan() {
            return limit(buy, self.triggered, open, high, low, penetration);
        }
        match self.order.kind {
            OrderKind::Market => Some((open, true, true)),
            OrderKind::Limit { price } => limit(buy, price, open, high, low, penetration),
            OrderKind::Stop { trigger } => {
                stop(buy, trigger, open, high, low).map(|(p, at_open)| (p, true, at_open))
            }
            OrderKind::StopLimit { trigger, price } => {
                self.stop_limit(buy, trigger, price, bar, slip_price)
            }
            OrderKind::TrailingStop { offset } => {
                let trigger = self.trail_stop(buy, offset);
                let fill = stop(buy, trigger, open, high, low);
                if fill.is_none() {
                    self.follow(buy, high, low);
                }
                fill.map(|(p, at_open)| (p, true, at_open))
            }
            OrderKind::TrailingStopLimit {
                offset,
                limit_offset,
            } => {
                let trigger = self.trail_stop(buy, offset);
                let price = if buy {
                    trigger + limit_offset
                } else {
                    trigger - limit_offset
                };
                let fill = self.stop_limit(buy, trigger, price, bar, slip_price);
                if fill.is_none() && self.triggered.is_nan() {
                    self.follow(buy, high, low);
                }
                fill
            }
        }
    }

    /// Stop-limit: once triggered, applies slippage to the trigger price and
    /// fills only if the slipped price still satisfies `price`. Otherwise it
    /// waits as a limit order at `price` from the next bar.
    fn stop_limit(
        &mut self,
        buy: bool,
        trigger: f64,
        price: f64,
        bar: &Bar,
        slip_price: &impl Fn(f64) -> f64,
    ) -> Option<(f64, bool, bool)> {
        let (hit, at_open) = stop(buy, trigger, bar.open(), bar.high(), bar.low())?;
        let slipped = slip_price(hit);
        let acceptable = if buy {
            slipped <= price
        } else {
            slipped >= price
        };
        if acceptable {
            Some((slipped, false, at_open))
        } else {
            self.triggered = price;
            None
        }
    }

    /// Current stop price of a trailing order.
    fn trail_stop(&self, buy: bool, offset: Trail) -> f64 {
        match (offset, buy) {
            (Trail::Amount(a), false) => self.best - a,
            (Trail::Amount(a), true) => self.best + a,
            (Trail::Percent(p), false) => self.best * (1.0 - p),
            (Trail::Percent(p), true) => self.best * (1.0 + p),
        }
    }

    /// Moves the trailing reference with the bar's extreme.
    fn follow(&mut self, buy: bool, high: f64, low: f64) {
        self.best = if buy {
            self.best.min(low)
        } else {
            self.best.max(high)
        };
    }
}

/// Limit fill `(price, slip, at_open)`: `open` (with slippage, `at_open = true`)
/// if the open gaps through the limit, else `price` (no slippage, `at_open = false`)
/// if the bar reaches `price` (or penetrates by `penetration` when positive).
fn limit(
    buy: bool,
    price: f64,
    open: f64,
    high: f64,
    low: f64,
    penetration: f64,
) -> Option<(f64, bool, bool)> {
    if buy {
        if open <= price {
            Some((open, true, true))
        } else {
            let threshold = if penetration == 0.0 {
                price
            } else {
                price * (1.0 - penetration)
            };
            (low <= threshold).then_some((price, false, false))
        }
    } else if open >= price {
        Some((open, true, true))
    } else {
        let threshold = if penetration == 0.0 {
            price
        } else {
            price * (1.0 + penetration)
        };
        (high >= threshold).then_some((price, false, false))
    }
}

/// Stop fill `(price, at_open)`: `open` (`at_open = true`) if it is already
/// past the trigger, else `trigger` (`at_open = false`) if the bar reaches it.
fn stop(buy: bool, trigger: f64, open: f64, high: f64, low: f64) -> Option<(f64, bool)> {
    if buy {
        if open >= trigger {
            Some((open, true))
        } else {
            (high >= trigger).then_some((trigger, false))
        }
    } else if open <= trigger {
        Some((open, true))
    } else {
        (low <= trigger).then_some((trigger, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;
    use crate::backtest::config::TickerId;
    use crate::data::test_bar;

    fn pending(side: Side, kind: OrderKind, tif: TimeInForce, reference: f64) -> Pending {
        let order = Order::new(TickerId(0), side, kind, 1.0).with_time_in_force(tif);
        Pending::new(0, order, reference, NO_LEGS, None)
    }

    fn fill(price: f64, slip: bool, at_open: bool) -> Attempt {
        Attempt::Fill {
            price,
            slip,
            at_open,
        }
    }

    fn try_bar(p: &mut Pending, bar: &Bar, day: i64) -> Attempt {
        p.attempt(bar, bar.timestamp(), || day, 0.0, true, |x| x)
    }

    #[test]
    fn market_fills_at_open() {
        let mut p = pending(Side::Buy, OrderKind::Market, TimeInForce::GTC, 0.0);
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 10.0, 12.0, 9.0, 11.0), 0),
            fill(10.0, true, true)
        );
    }

    #[test]
    fn limit_buy() {
        let kind = OrderKind::Limit { price: 9.5 };
        let mut p = pending(Side::Buy, kind, TimeInForce::GTC, 0.0);
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 10.0, 12.0, 9.8, 11.0), 0),
            Attempt::Wait
        );
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 10.0, 12.0, 9.0, 11.0), 0),
            fill(9.5, false, false)
        );
        // Gap down through the limit: fills at the open, marketable (slips).
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 9.0, 9.2, 8.0, 9.1), 0),
            fill(9.0, true, true)
        );
    }

    #[test]
    fn stop_sell() {
        let kind = OrderKind::Stop { trigger: 9.0 };
        let mut p = pending(Side::Sell, kind, TimeInForce::GTC, 0.0);
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 10.0, 12.0, 9.5, 11.0), 0),
            Attempt::Wait
        );
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 10.0, 12.0, 8.5, 11.0), 0),
            fill(9.0, true, false)
        );
        // Gap down through the stop: fills at the worse open.
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 8.0, 8.5, 7.5, 8.2), 0),
            fill(8.0, true, true)
        );
    }

    #[test]
    fn stop_limit_waits_as_limit_after_gap() {
        let kind = OrderKind::StopLimit {
            trigger: 9.0,
            price: 8.8,
        };
        let mut p = pending(Side::Sell, kind, TimeInForce::GTC, 0.0);
        // Gaps to 8.0, below the 8.8 limit: triggered, but no fill.
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 8.0, 8.5, 7.5, 8.2), 0),
            Attempt::Wait
        );
        // Now a plain sell limit at 8.8.
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 8.2, 9.0, 8.1, 8.5), 0),
            fill(8.8, false, false)
        );
    }

    #[test]
    fn trailing_stop_follows_highs() {
        let kind = OrderKind::TrailingStop {
            offset: Trail::Amount(1.0),
        };
        let mut p = pending(Side::Sell, kind, TimeInForce::GTC, 10.0);
        // Stop at 9; low 9.5 holds; the high of 12 moves the stop to 11.
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 10.0, 12.0, 9.5, 11.5), 0),
            Attempt::Wait
        );
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 11.5, 11.8, 10.5, 11.0), 0),
            fill(11.0, true, false)
        );
    }

    #[test]
    fn trailing_stop_checks_before_moving() {
        let kind = OrderKind::TrailingStop {
            offset: Trail::Percent(0.1),
        };
        let mut p = pending(Side::Sell, kind, TimeInForce::GTC, 10.0);
        // Stop at 9. The bar reaches 20 and 8.5: the stop fills at 9, it is
        // not first moved to 18.
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 10.0, 20.0, 8.5, 15.0), 0),
            fill(9.0, true, false)
        );
    }

    #[test]
    fn day_order_expires_next_day() {
        let kind = OrderKind::Limit { price: 1.0 };
        let mut p = pending(Side::Buy, kind, TimeInForce::Day, 0.0);
        assert_eq!(
            try_bar(
                &mut p,
                &test_bar(DAY + 60, 2.0, 2.0, 2.0, 2.0),
                (DAY + 60).div_euclid(DAY)
            ),
            Attempt::Wait
        );
        assert_eq!(
            try_bar(
                &mut p,
                &test_bar(DAY + 120, 2.0, 2.0, 2.0, 2.0),
                (DAY + 120).div_euclid(DAY)
            ),
            Attempt::Wait
        );
        assert_eq!(
            try_bar(
                &mut p,
                &test_bar(2 * DAY, 2.0, 2.0, 2.0, 2.0),
                (2 * DAY).div_euclid(DAY)
            ),
            Attempt::Expire
        );
    }

    #[test]
    fn ioc_expires_after_first_bar() {
        let kind = OrderKind::Limit { price: 1.0 };
        let mut p = pending(Side::Buy, kind, TimeInForce::IOC, 0.0);
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 2.0, 2.0, 2.0, 2.0), 0),
            Attempt::Expire
        );
    }

    #[test]
    fn gtd_expires_at_date() {
        let kind = OrderKind::Limit { price: 1.0 };
        let mut p = pending(Side::Buy, kind, TimeInForce::GTD(DAY), 0.0);
        assert_eq!(
            try_bar(&mut p, &test_bar(0, 2.0, 2.0, 2.0, 2.0), 0),
            Attempt::Wait
        );
        assert_eq!(
            try_bar(
                &mut p,
                &test_bar(DAY, 2.0, 2.0, 2.0, 2.0),
                (DAY).div_euclid(DAY)
            ),
            Attempt::Expire
        );
    }
}

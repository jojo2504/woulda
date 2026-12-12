//! Cash and positions.

use std::fmt;

use crate::backtest::config::TickerId;
use crate::backtest::order::Side;

/// Quantities below this are treated as zero, to absorb float rounding.
pub(crate) const DUST: f64 = 1e-9;

const FLAG_DERIVATIVE: u8 = 1 << 0;
const FLAG_HAS_PRICE: u8 = 1 << 1;
const FLAG_HAS_UPDATE: u8 = 1 << 2;

/// Holding in one ticker. Quantity is negative for a short position.
///
/// For a derivative (future, perpetual), the notional is never paid:
/// [`market_value`](Self::market_value) is the unrealized P&L plus any
/// isolated margin.
///
/// Packed to exactly 64 bytes (one cache line) so portfolio sweeps stay
/// cache-friendly.
#[derive(Clone, Copy)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(from = "PositionSerde", into = "PositionSerde")
)]
pub struct Position {
    quantity: f64,
    avg_price: f64,
    last_price: f64,
    last_update: i64,
    fx: f64,
    multiplier: f64,
    isolated: f64,
    flags: u8,
}

#[cfg(feature = "serde")]
#[derive(serde::Serialize, serde::Deserialize)]
struct PositionSerde {
    quantity: f64,
    avg_price: f64,
    last_price: Option<f64>,
    last_update: Option<i64>,
    fx: f64,
    multiplier: f64,
    derivative: bool,
    isolated: f64,
}

#[cfg(feature = "serde")]
impl From<Position> for PositionSerde {
    fn from(p: Position) -> Self {
        Self {
            quantity: p.quantity,
            avg_price: p.avg_price,
            last_price: p.last_price(),
            last_update: p.last_update(),
            fx: p.fx,
            multiplier: p.multiplier,
            derivative: p.is_derivative(),
            isolated: p.isolated,
        }
    }
}

#[cfg(feature = "serde")]
impl From<PositionSerde> for Position {
    fn from(s: PositionSerde) -> Self {
        let mut flags = 0u8;
        if s.derivative {
            flags |= FLAG_DERIVATIVE;
        }
        let last_price = match s.last_price {
            Some(p) => {
                flags |= FLAG_HAS_PRICE;
                p
            }
            None => 0.0,
        };
        let last_update = match s.last_update {
            Some(t) => {
                flags |= FLAG_HAS_UPDATE;
                t
            }
            None => 0,
        };
        Self {
            quantity: s.quantity,
            avg_price: s.avg_price,
            last_price,
            last_update,
            fx: s.fx,
            multiplier: s.multiplier,
            isolated: s.isolated,
            flags,
        }
    }
}

impl Default for Position {
    fn default() -> Self {
        Self {
            quantity: 0.0,
            avg_price: 0.0,
            last_price: 0.0,
            last_update: 0,
            fx: 0.0,
            multiplier: 0.0,
            isolated: 0.0,
            flags: 0,
        }
    }
}

impl PartialEq for Position {
    fn eq(&self, other: &Self) -> bool {
        self.quantity == other.quantity
            && self.avg_price == other.avg_price
            && self.last_price() == other.last_price()
            && self.last_update() == other.last_update()
            && self.fx == other.fx
            && self.multiplier == other.multiplier
            && self.is_derivative() == other.is_derivative()
            && self.isolated == other.isolated
    }
}

impl fmt::Debug for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Position")
            .field("quantity", &self.quantity)
            .field("avg_price", &self.avg_price)
            .field("last_price", &self.last_price())
            .field("last_update", &self.last_update())
            .field("fx", &self.fx)
            .field("multiplier", &self.multiplier)
            .field("derivative", &self.is_derivative())
            .field("isolated", &self.isolated)
            .finish()
    }
}

/// Returned for an unknown ticker.
const FLAT: Position = Position {
    quantity: 0.0,
    avg_price: 0.0,
    last_price: 0.0,
    last_update: 0,
    fx: 1.0,
    multiplier: 1.0,
    isolated: 0.0,
    flags: 0,
};

/// How a ticker's fills move cash: see [`Instrument`](crate::backtest::instrument::Instrument).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Terms {
    /// Units of the underlying per unit of quantity.
    pub multiplier: f64,
    /// Cash moves by realized P&L only.
    pub derivative: bool,
    /// Margin posted per unit of notional opened, for isolated positions.
    pub isolated_rate: Option<f64>,
}

#[cfg(test)]
impl Terms {
    /// Shares.
    pub const SPOT: Terms = Terms {
        multiplier: 1.0,
        derivative: false,
        isolated_rate: None,
    };
}

/// Cash effects of a fill on a derivative position, base currency.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct FillEffect {
    /// Realized P&L of the closed part, fees excluded.
    pub realized: f64,
    /// Isolated margin returned to cash by the closed part.
    pub released: f64,
}

impl Position {
    /// Shares held: positive long, negative short, 0 flat.
    #[inline]
    pub fn quantity(&self) -> f64 {
        self.quantity
    }

    /// Whether the position is short.
    #[inline]
    pub fn is_short(&self) -> bool {
        self.quantity < 0.0
    }

    /// Average entry price of the open position, in the instrument's
    /// currency, fees excluded. `None` when flat.
    pub fn avg_price(&self) -> Option<f64> {
        (self.quantity != 0.0).then_some(self.avg_price)
    }

    /// Last close seen while the position was open (or its opening fill
    /// price), used to value it. Not updated while flat: read the ticker's
    /// bars for its current price.
    #[inline]
    pub fn last_price(&self) -> Option<f64> {
        (self.flags & FLAG_HAS_PRICE != 0).then_some(self.last_price)
    }

    /// Slot of [`last_price`](Self::last_price). Older than the current
    /// slot when the ticker had no bar since (holiday, halt, delisting).
    #[inline]
    pub fn last_update(&self) -> Option<i64> {
        (self.flags & FLAG_HAS_UPDATE != 0).then_some(self.last_update)
    }

    /// Exchange rate used to value the position (1 in the base currency).
    #[inline]
    pub fn fx(&self) -> f64 {
        self.fx
    }

    /// Units of the underlying per unit of quantity: 1 for shares, the
    /// contract multiplier for futures.
    #[inline]
    pub fn multiplier(&self) -> f64 {
        self.multiplier
    }

    /// Whether this is a derivative (future, perpetual) position.
    #[inline]
    pub fn is_derivative(&self) -> bool {
        self.flags & FLAG_DERIVATIVE != 0
    }

    /// Margin posted to this position alone (isolated margin), base
    /// currency. 0 for cross-margined positions and shares.
    #[inline]
    pub fn isolated_margin(&self) -> f64 {
        self.isolated
    }

    /// `quantity * last_price * multiplier * fx` in the base currency:
    /// negative for a short.
    #[inline]
    pub fn notional(&self) -> f64 {
        if self.quantity == 0.0 {
            return 0.0;
        }
        let last = if self.flags & FLAG_HAS_PRICE != 0 {
            self.last_price
        } else {
            self.avg_price
        };
        self.quantity * last * self.multiplier * self.fx
    }

    /// Profit of the open position at its last price, base currency, fees
    /// excluded.
    #[inline]
    pub fn unrealized(&self) -> f64 {
        if self.quantity == 0.0 {
            return 0.0;
        }
        let last = if self.flags & FLAG_HAS_PRICE != 0 {
            self.last_price
        } else {
            self.avg_price
        };
        self.quantity * (last - self.avg_price) * self.multiplier * self.fx
    }

    /// What the position adds to the equity, base currency. For shares,
    /// [`notional`](Self::notional) (negative for a short: it is owed).
    /// For derivatives, [`unrealized`](Self::unrealized) plus the isolated
    /// margin.
    #[inline]
    pub fn market_value(&self) -> f64 {
        if self.is_derivative() {
            self.unrealized() + self.isolated
        } else {
            self.notional()
        }
    }

    /// `|notional|`.
    #[inline]
    pub fn exposure(&self) -> f64 {
        self.notional().abs()
    }

    /// This position valued at `price` instead of its last price.
    #[inline]
    pub(crate) fn at(mut self, price: f64) -> Self {
        self.last_price = price;
        self.flags |= FLAG_HAS_PRICE;
        self
    }

    /// Updates `last_price` and `last_update` in place.
    #[inline]
    pub(crate) fn set_mark(&mut self, price: f64, timestamp: i64) {
        self.last_price = price;
        self.last_update = timestamp;
        self.flags |= FLAG_HAS_PRICE | FLAG_HAS_UPDATE;
    }

    /// Applies a fill of `delta` (signed) at `price` and `fx` to the
    /// position and to `cash`, fee included.
    pub(crate) fn fill(
        &mut self,
        cash: &mut f64,
        delta: f64,
        price: f64,
        fx: f64,
        fee: f64,
        terms: Terms,
    ) -> FillEffect {
        let before = self.quantity;
        let after = before + delta;
        let quantity = delta.abs();
        self.multiplier = terms.multiplier;
        if terms.derivative {
            self.flags |= FLAG_DERIVATIVE;
        } else {
            self.flags &= !FLAG_DERIVATIVE;
        }
        let mut effect = FillEffect::default();
        if terms.derivative {
            let closing = if before != 0.0 && before.signum() != delta.signum() {
                quantity.min(before.abs())
            } else {
                0.0
            };
            let opening = quantity - closing;
            effect.realized =
                closing * (price - self.avg_price) * before.signum() * terms.multiplier * fx;
            if closing > 0.0 && self.isolated != 0.0 {
                effect.released = self.isolated * closing / before.abs();
                self.isolated -= effect.released;
            }
            *cash += effect.realized + effect.released - fee;
            if opening > DUST
                && let Some(rate) = terms.isolated_rate
            {
                let posted = opening * price * terms.multiplier * fx * rate;
                *cash -= posted;
                self.isolated += posted;
            }
        } else {
            *cash -= delta * price * terms.multiplier * fx + fee;
        }
        if before == 0.0 {
            self.avg_price = price;
        } else if before.signum() == delta.signum() {
            // Adding: average the entry price.
            self.avg_price = (self.avg_price * before.abs() + price * quantity) / after.abs();
        } else if after.abs() < DUST {
            self.avg_price = 0.0;
        } else if after.signum() != before.signum() {
            // Flipped: the rest opened at this price.
            self.avg_price = price;
        }
        self.quantity = if after.abs() < DUST { 0.0 } else { after };
        if self.quantity == 0.0 && self.isolated != 0.0 {
            // Rounding leftovers of the isolated margin go back to cash.
            *cash += self.isolated;
            effect.released += self.isolated;
            self.isolated = 0.0;
        }
        self.fx = fx;
        if before == 0.0 {
            // A new position is valued from its fill price until its next close.
            self.last_price = price;
            self.flags |= FLAG_HAS_PRICE;
        }
        effect
    }
}

/// Cash (in the base currency) and one position per ticker.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Portfolio {
    cash: f64,
    positions: Vec<Position>,
}

impl Portfolio {
    pub(crate) fn new(cash: f64, tickers: usize) -> Self {
        Self {
            cash,
            positions: vec![FLAT; tickers],
        }
    }

    /// Cash in the base currency. Negative when borrowing on margin.
    #[inline]
    pub fn cash(&self) -> f64 {
        self.cash
    }

    /// Position in `ticker`. Flat if the ticker is unknown.
    #[inline]
    pub fn position(&self, ticker: TickerId) -> &Position {
        self.positions.get(ticker.0).unwrap_or(&FLAT)
    }

    /// Whether `ticker` has a long or short position.
    #[inline]
    pub fn holds(&self, ticker: TickerId) -> bool {
        self.position(ticker).quantity != 0.0
    }

    /// Number of open positions.
    pub fn open_positions(&self) -> usize {
        self.positions.iter().filter(|p| p.quantity != 0.0).count()
    }

    /// Positions, indexed by [`TickerId::index`].
    #[inline]
    pub fn positions(&self) -> &[Position] {
        &self.positions
    }

    #[inline]
    pub(crate) fn positions_mut(&mut self) -> &mut [Position] {
        &mut self.positions
    }

    /// Cash plus every position at its last price.
    pub fn equity(&self) -> f64 {
        self.cash
            + self
                .positions
                .iter()
                .map(Position::market_value)
                .sum::<f64>()
    }

    /// [`equity`](Self::equity) and [`gross_exposure`](Self::gross_exposure)
    /// in one pass.
    pub fn totals(&self) -> (f64, f64) {
        let (mut value, mut gross) = (0.0, 0.0);
        for p in self.positions.iter().filter(|p| p.quantity != 0.0) {
            let v = p.market_value();
            value += v;
            gross += v.abs();
        }
        (self.cash + value, gross)
    }

    /// Sum of every position's [`exposure`](Position::exposure).
    pub fn gross_exposure(&self) -> f64 {
        self.positions.iter().map(Position::exposure).sum()
    }

    /// The position and cash after a trade, without changing anything.
    pub(crate) fn after_fill(
        &self,
        ticker: TickerId,
        delta: f64,
        price: f64,
        fx: f64,
        fee: f64,
        terms: Terms,
    ) -> (Position, f64) {
        let mut pos = *self.position(ticker);
        let mut cash = self.cash;
        pos.fill(&mut cash, delta, price, fx, fee, terms);
        (pos.at(price), cash)
    }

    /// Fast-path spot cash-account fill (`multiplier == 1.0`, `fx == 1.0`,
    /// `!derivative`, no margin/isolated). Returns whether the position is now
    /// non-zero.
    #[inline]
    pub(crate) fn apply_spot_cash_fill(
        &mut self,
        k: usize,
        delta: f64,
        quantity: f64,
        price: f64,
        fee: f64,
    ) -> bool {
        let pos = &mut self.positions[k];
        let before = pos.quantity;
        let after = before + delta;
        self.cash -= delta * price + fee;
        if before == 0.0 {
            pos.avg_price = price;
            pos.last_price = price;
            pos.flags |= FLAG_HAS_PRICE;
        } else if before.signum() == delta.signum() {
            pos.avg_price = (pos.avg_price * before.abs() + price * quantity) / after.abs();
        } else if after.abs() < DUST {
            pos.avg_price = 0.0;
        } else if after.signum() != before.signum() {
            pos.avg_price = price;
        }
        pos.quantity = if after.abs() < DUST { 0.0 } else { after };
        pos.fx = 1.0;
        pos.quantity != 0.0
    }

    /// Records a trade. The caller has checked cash, margin and position.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_fill(
        &mut self,
        ticker: TickerId,
        side: Side,
        quantity: f64,
        price: f64,
        fx: f64,
        fee: f64,
        terms: Terms,
    ) -> FillEffect {
        let Some(pos) = self.positions.get_mut(ticker.0) else {
            return FillEffect::default();
        };
        let delta = match side {
            Side::Buy => quantity,
            Side::Sell => -quantity,
        };
        pos.fill(&mut self.cash, delta, price, fx, fee, terms)
    }

    /// Takes `amount` (base currency) from cash: interest, borrow fees,
    /// funding.
    pub(crate) fn charge(&mut self, amount: f64) {
        self.cash -= amount;
    }

    /// Takes `amount` from `ticker`'s isolated margin (funding of an
    /// isolated position).
    #[cfg(feature = "crypto")]
    pub(crate) fn charge_isolated(&mut self, ticker: TickerId, amount: f64) {
        if let Some(pos) = self.positions.get_mut(ticker.0) {
            pos.isolated -= amount;
        }
    }

    /// Updates the price used to value `ticker`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn mark(&mut self, ticker: TickerId, price: f64, timestamp: i64) {
        if let Some(pos) = self.positions.get_mut(ticker.0) {
            pos.set_mark(price, timestamp);
        }
    }

    /// Marks `ticker` (if `price` / `fx` are given) and returns its
    /// `market_value()` in one lookup.
    #[inline]
    pub(crate) fn mark_and_value(
        &mut self,
        ticker: TickerId,
        price: Option<f64>,
        fx: Option<f64>,
        timestamp: i64,
    ) -> f64 {
        let Some(pos) = self.positions.get_mut(ticker.0) else {
            return 0.0;
        };
        if let Some(p) = price {
            pos.set_mark(p, timestamp);
        }
        if let Some(rate) = fx {
            pos.fx = rate;
        }
        pos.market_value()
    }

    /// Applies a split: `ratio` new shares per old share.
    pub(crate) fn split(&mut self, ticker: TickerId, ratio: f64) {
        if let Some(pos) = self.positions.get_mut(ticker.0) {
            pos.quantity *= ratio;
            pos.avg_price /= ratio;
            if pos.flags & FLAG_HAS_PRICE != 0 {
                pos.last_price /= ratio;
            }
        }
    }

    /// Updates the exchange rate used to value `ticker`.
    #[cfg(test)]
    pub(crate) fn mark_fx(&mut self, ticker: TickerId, fx: f64) {
        if let Some(pos) = self.positions.get_mut(ticker.0) {
            pos.fx = fx;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: TickerId = TickerId(0);
    const S: Terms = Terms::SPOT;

    #[test]
    fn derivative_moves_cash_by_pnl_only() {
        let fut = Terms {
            multiplier: 50.0,
            derivative: true,
            isolated_rate: None,
        };
        let mut p = Portfolio::new(10_000.0, 1);
        p.apply_fill(T, Side::Buy, 2.0, 100.0, 1.0, 5.0, fut);
        assert_eq!(p.cash(), 9_995.0, "only the fee");
        p.mark(T, 102.0, 0);
        // 2 contracts * 2 points * 50.
        assert_eq!(p.equity(), 9_995.0 + 200.0);
        assert_eq!(p.position(T).exposure(), 2.0 * 102.0 * 50.0);
        // Close one at 104: realizes 1 * 4 * 50 = 200.
        p.apply_fill(T, Side::Sell, 1.0, 104.0, 1.0, 0.0, fut);
        assert_eq!(p.cash(), 10_195.0);
        assert_eq!(p.position(T).avg_price(), Some(100.0));
    }

    #[test]
    fn isolated_margin_is_posted_and_released() {
        let perp = Terms {
            multiplier: 1.0,
            derivative: true,
            isolated_rate: Some(0.1),
        };
        let mut p = Portfolio::new(1_000.0, 1);
        // 10 at 50: notional 500, 10x: 50 posted.
        p.apply_fill(T, Side::Buy, 10.0, 50.0, 1.0, 0.0, perp);
        assert_eq!(p.cash(), 950.0);
        assert_eq!(p.position(T).isolated_margin(), 50.0);
        assert_eq!(p.equity(), 1_000.0);
        // Close half at 52: +10 P&L, 25 released.
        p.apply_fill(T, Side::Sell, 5.0, 52.0, 1.0, 0.0, perp);
        assert_eq!(p.cash(), 985.0);
        p.apply_fill(T, Side::Sell, 5.0, 48.0, 1.0, 0.0, perp);
        assert_eq!(p.cash(), 1_000.0);
        assert_eq!(p.position(T).isolated_margin(), 0.0);
    }

    #[test]
    fn long_round_trip() {
        let mut p = Portfolio::new(1_000.0, 1);
        p.apply_fill(T, Side::Buy, 10.0, 10.0, 1.0, 1.0, S);
        p.apply_fill(T, Side::Buy, 10.0, 20.0, 1.0, 1.0, S);
        assert_eq!(p.position(T).avg_price(), Some(15.0));
        assert_eq!(p.cash(), 1_000.0 - 300.0 - 2.0);
        p.apply_fill(T, Side::Sell, 20.0, 30.0, 1.0, 0.0, S);
        assert!(!p.holds(T));
        assert_eq!(p.cash(), 1_000.0 - 302.0 + 600.0);
    }

    #[test]
    fn short_and_flip() {
        let mut p = Portfolio::new(1_000.0, 1);
        p.apply_fill(T, Side::Sell, 10.0, 50.0, 1.0, 0.0, S);
        assert!(p.position(T).is_short());
        assert_eq!(p.cash(), 1_500.0);
        p.mark(T, 40.0, 0);
        // Short gained 10 per share.
        assert_eq!(p.equity(), 1_000.0 + 100.0);
        // Buy 15: covers 10, opens 5 long at 40.
        p.apply_fill(T, Side::Buy, 15.0, 40.0, 1.0, 0.0, S);
        assert_eq!(p.position(T).quantity(), 5.0);
        assert_eq!(p.position(T).avg_price(), Some(40.0));
    }

    #[test]
    fn foreign_position_is_valued_in_base() {
        let mut p = Portfolio::new(1_000.0, 1);
        p.apply_fill(T, Side::Buy, 10.0, 10.0, 1.1, 0.0, S);
        assert!((p.cash() - 890.0).abs() < 1e-9);
        p.mark(T, 10.0, 0);
        p.mark_fx(T, 1.2);
        assert!((p.equity() - 1_010.0).abs() < 1e-9);
    }

    #[test]
    fn position_fits_one_cache_line() {
        assert_eq!(std::mem::size_of::<Position>(), 64);
    }

    #[test]
    fn apply_spot_cash_fill_matches_apply_fill() {
        let mut fast = Portfolio::new(10_000.0, 2);
        let mut general = Portfolio::new(10_000.0, 2);
        let steps = [
            (0usize, Side::Buy, 10.0, 100.0, 1.5),
            (0, Side::Buy, 5.0, 110.0, 1.0),
            (1, Side::Buy, 20.0, 50.0, 2.0),
            (0, Side::Sell, 7.0, 120.0, 1.0),
            (0, Side::Sell, 8.0, 115.0, 1.0),
            (1, Side::Sell, 20.0, 45.0, 2.0),
        ];
        for (k, side, qty, price, fee) in steps {
            let delta = if side == Side::Buy { qty } else { -qty };
            let held = fast.apply_spot_cash_fill(k, delta, qty, price, fee);
            general.apply_fill(TickerId(k), side, qty, price, 1.0, fee, S);
            assert_eq!(held, general.holds(TickerId(k)));
            assert_eq!(fast, general);
        }
    }
}

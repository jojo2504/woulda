# woulda

A Rust backtesting library: what *would* a strategy have done on past data?

- **Composable strategies.** Conditions (rules, which cannot trade) combine with `.and`, `.or`
  and `.not`; `rule.then(payable)` attaches an action that may open and close positions, and
  `.also` chains actions. Conditions come from 43 indicators, grouped by module:
  `average` (SMA, EMA, HMA, KAMA...), `trend` (ADX, SuperTrend, Ichimoku, Aroon...),
  `momentum` (RSI, MACD, Stochastic RSI, TSI...), `volatility` (ATR, Bollinger, Keltner...),
  `volume` (OBV, VWAP, Chaikin money flow...) and `price` (pivot points, Heikin Ashi, ZigZag). Indicators compare, combine (`.minus`, `.divided_by`),
  nest (`Sma::new(10).on(Rsi::default())`) and read other tickers (`Rsi::default().of("SPY")`).
  Any indicator can be lagged (`.shift(1)`), windowed (`.highest(20)`, `.lowest(n)`, `.sum(n)`)
  or transformed (`.apply(UnaryOp::Ln)`, `.max_with(b)`); conditions look back with
  `.held_for(n)`, `.within(n)` and `.latch(reset)`.
- **Sessions and calendars.** `calendar::Session::nyse()` gives exchange-local time with daylight
  saving, regular hours, NYSE holidays and early closes. Intraday indicators read it: minutes since
  the open, session VWAP, high and low, the opening range, and any indicator on daily bars built
  from intraday ones (`Daily`); calendar indicators give the day of month and trading days to month
  end. `FlatBefore` closes positions before the close or at a time of day; `InSession` limits
  entries to regular hours or a time window.
- **Realistic engine.** Orders fill on the next bar, never on the bar they were decided on.
  - Order types: market, limit, stop, stop-limit and trailing orders, plus brackets, time in
    force, and cancel and modify.
  - Costs: fees, slippage, and volume limits with partial fills.
  - Accounts: cash, or margin with shorts, leverage, interest, borrow fees and margin calls.
    Liquidations fill at the liquidation price (or the open after a gap), with an optional
    penalty and partial liquidation; finer bars can resolve what happened inside a bar.
  - Futures (feature `futures`): multipliers, per-contract margins and fees.
  - Perpetual swaps (feature `crypto`): leverage, cross or isolated margin, maintenance tiers,
    funding, and losses capped at the margin (insurance fund).
  - Several currencies, plus dividends, splits and delistings.
  - A cap on open positions across tickers. When more tickers want in than the cap allows,
    entries are ranked by a score the strategy sets (`ctx.set_priority`), and ties are broken by
    a seeded draw rather than by the order the tickers are listed in. The same ranking sets the
    order new entries fill in, so when cash runs short the best-ranked entries get it first.
- **Clean data handling.** Timestamps are snapped to the bar grid, bars are validated, history
  before the start date warms up indicators, and today's unfinished bar is dropped. Yahoo
  Finance download is built in.
- **Fast.** Each indicator is computed once per run, and identical indicators are shared.
  Per-ticker work runs in parallel (`run_parallel`), and so do parameter sweeps (`sweep`).
- **Results.** Equity curve, fills, round-trip trades, events, and metrics (CAGR, Sharpe,
  Sortino, drawdown, win rate and more).

```rust
let strategy = Source::Close
    .above(Sma::new(200))
    .and(Rsi::default().below(30.0))
    .and(Rsi::default().of("SPY").above(45.0))
    .then(MyBuy); // a Payable: the only part allowed to trade

let config = Config::new(vec!["AAPL", "NVDA"], Fee(FeeKind::Constant(1.0)), range, Interval::D1)
    .with_references(vec!["SPY"])
    .with_warmup(Warmup::Bars(250));

let mut engine = Engine::new(config, strategy);
engine.fetch_data().await?;
let result = engine.run_parallel()?;
println!("{}", Metrics::compute(&result, 0.03));
```

The crate documentation (`cargo doc --open`) covers everything: how a run works, the fill
model, writing your own indicators and rules. `tests/user.rs` is a full example on live data
(it needs network access). `benches/engine.rs` benchmarks runs, parallel runs and sweeps on
synthetic data with criterion:

```sh
cargo bench --bench engine
```

Features: `yahoo` (download data) and `parallel` (rayon), both on by default.

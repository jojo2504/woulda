# Changelog

## 0.6.1

### Performance
- **Unaligned timelines**: `Run::advance` reads a per-slot bitmap of which tickers have a bar (built once per `PreparedData`, 1 bit per ticker) instead of loading one 64-byte `Bar` per ticker per slot; branch-free, without bounds checks.
- **Corporate actions**: one merged `(timestamp, ticker)` list consumed with a single cursor, O(actions) instead of a visit to every ticker on every slot; due actions are still applied ticker by ticker in time order.
- **Position cap**: `cap_entries` and `apply` use ticker-indexed generation-stamped sets and reused buffers instead of list scans (`contains`, `position`, reverse `find`) and per-call `partition`s, linear instead of quadratic in the slot's entries; `CancelAll` and isolated liquidations filter the book in place.
- **Cash rate**: `resolve_rate` finds the rate ticker once per run instead of by name on every slot.
- **NYSE calendar**: trading days cached as a 31-bit mask per month (1900 to 2200, filled per year on first use); `is_trading_day`, `Session::trading_day_of_month` and `trading_days_to_month_end` are a bit test and a popcount instead of a walk over the month through the holiday rules.

### Added
- `View::equity`, `View::gross_exposure`, `View::open_positions`: the portfolio totals, computed once per slot (the portfolio cannot change while rules run), instead of an O(tickers) sum per call.
- `Series::ticker` (the series' id in its market) and `Market::name`.
- `calendar::nyse::trading_days(year, month)`.

No behaviour, serde or breaking API changes: results are identical.

## 0.6.0

### Breaking Changes
- **Priority-ordered entry fills**: a slot's new entries are now ranked by `Ctx::set_priority` (higher first, none last) and then by `Config::with_entry_tiebreak` whether or not `Config::with_max_positions` is set, and the kept entries are placed in the book in that order. When cash cannot cover every entry, the best-ranked ones fill first instead of the ones listed first in the config. Because the default tiebreak is `EntryTiebreak::Seeded(0)`, multi-ticker runs with several same-slot entries and no priorities may fill in a different order than in 0.5.x. Use `EntryTiebreak::TickerOrder` to go back to config order. No public API or serde changes.

## 0.5.1

### Performance
- **Backtest engine & portfolio**: eliminated per-slot heap allocations, added 64-bar block-transposed active-ticker scheduling, implicit aligned cursors, cache-line-packed `Position` (64 B), hoisted `Ctx` (64 B) / `SlotView` (40 B), compact `Pending` (120 B) + `legs_pool`, `held_bits` + `pending_counts` fast paths, cache-tiled transposed close/open buffers for sweeps and parallel runs, dedicated spot-cash market-fill fast path with software prefetching, O(k) 4-bucket fill ordering, and `PreparedData::sweep()` borrowing `&Config` without nested Rayon oversubscription.
- **Indicators & signals**: replaced `Memo` with `RwLock<FxHashMap>` and pointer-fast signal keys, added branchless constant-signal fast paths, 4-step prefix-invariant smoothing recurrences (`Ema`, `Rsi`, `Macd`, `Adx`, `Atr`, `Keltner`, `Supertrend`), 4-way prefix-sum `Sma`, O(N) rolling `Bollinger`/`StdDev`/`Wma`/`Hma`/`Kama`, and O(N) `history()` overrides across 15+ indicators.
- **Data, calendar & metrics**: added sorted single-pass fast path and const-generic timestamp snapping in `data::prepare`, month-dispatched NYSE holiday/early-close checks with session caching, zero-alloc drawdown episodes, and O(N) `select_nth_unstable_by` tail risk (VaR/CVaR 95/99).
- **Benchmarks**: 2.2×–4.25× faster across single runs, parallel runs, and 64-param sweeps (up to 1,006 backtests/s on 100×5,000 and 366 backtests/s on 500×2,500), with zero breaking API or serde changes.

## 0.5.0

### Breaking Changes
- **4-class deterministic fill ordering**: replaced side-based ordering (`Sell` before `Buy`) with four causal classes (`at_open && reduces`, `at_open && !reduces`, `!at_open && !reduces`, `!at_open && reduces`, submission order within each class). Prevents afternoon intrabar exits from funding opening buys, fixes short-cover-before-short-open rotations on margin, and lets gap-open take-profits beat intrabar stops while preserving stop-before-TP tiebreak when both hit intrabar.
- **Entry-bar bracket exit activation**: bracket exits spawned on bar `t` are now evaluated in a second pass on bar `t` (before intrabar margin checks) using a synthetic bar starting at the entry fill price. Stop-losses run for all entry types; take-profits run only when the entry filled at the bar's open. All bracket exits are marked `reduce_only = true`.
- **Gap-through limit & triggered stop-limit slippage**: marketable gap-through limit fills (`open <= price` for buys, `open >= price` for sells) now apply slippage. Triggered `StopLimit` / `TrailingStopLimit` orders apply slippage to the trigger price and rest as passive limits if the slipped price breaches the limit.
- **Spot-short carry accounting**: `Run::carry` now computes `interest_base = cash - spot_short_market_value`, charging margin debit interest when spot-short sale proceeds mask negative free cash (derivative shorts remain excluded).
- **`Margin::short_rebate`**, **`Order::reduce_only`**, **`UnfilledReason::ReduceOnly`**, **`EquityPoint::cash_return`**, **`Metrics::excess_cagr`**: added fields/variants (all new serialized fields carry `#[serde(default)]`).

### Added
- `Order::with_reduce_only(bool)` and `UnfilledReason::ReduceOnly`: live position clamping at fill time across partial fills and same-bar exits.
- `Config::with_limit_penetration(f64)`: optional required trade-through fraction for passive intrabar limit fills (default `0.0`).
- `Rate` (`Rate::Fixed(f64)` and `Rate::Series { ticker, spread, floor }`), `Config::with_cash_rate(Rate)`, `Config::with_margin_rate(Rate)`, and `Margin::with_short_rebate(f64)`.
- `BacktestResult::excess_returns(&self)` and `Metrics::compute_excess(result)` for per-step risk-free-adjusted Sharpe, Sortino, and excess CAGR.
- `Config::with_intrabar(Interval)` now resolves order and bracket fills chronologically across finer bars inside `Run::fill` (including on cash accounts), falling back to coarse-bar semantics when finer bars are absent or incomplete.

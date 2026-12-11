# Examples

One topic per file. All run offline on synthetic data (from `common/mod.rs`)
except `quickstart`, which downloads from Yahoo Finance.

```sh
cargo run --example <name>
```

| Example | Covers |
|---|---|
| `quickstart` | A strategy on Yahoo data with costs, warm-up and a metrics report (network) |
| `custom_data` | Your own bar type (`BarData`), `add_data`, timestamp snapping |
| `indicators` | Built-in indicators by group, multi-line outputs, `history`, arithmetic, nesting (`on`), `map`, `combine`, other tickers (`of`, `Market`) |
| `custom_indicator` | Implementing `Indicator`: `value`, `history`, `key`, using it in rules |
| `rules` | `and`/`or`/`not`, `then`/`also`, a custom `Rule` with state and `known`, `Stop::Veto` |
| `custom_action` | A custom `Payable`: `prepare`, `Column`, per-ticker state, `idle`, `Stop::Fail` |
| `orders` | Market, limit, stop, stop-limit, trailing; Day/GTD/IOC/FOK/AON; modify, cancel; unfilled reasons |
| `brackets` | Entry with take profit and trailing stop loss, sibling cancellation |
| `sizing` | `target_percent` rebalancing, `shares_for`, `risk_size`, `buy_value`/`buy_percent`, fractional shares |
| `costs` | Every fee kind, slippage (fraction and pips), volume limits, fit to cash, via `sweep_with` |
| `margin` | Leverage, shorts, interest and borrow fees, liquidation price, margin calls, penalty, partial liquidation |
| `intrabar` | Finer bars resolving a margin call inside a bar (`with_intrabar`, `add_intrabar_data`) |
| `currencies` | Instrument currencies, exchange-rate tickers, FX fees, base currency |
| `corporate_actions` | Dividends, splits, delistings |
| `multi_ticker` | Reference tickers, reading other tickers, session offsets, what a rule may see, a ranked position cap |
| `data_handling` | Date range, warm-up (bars or duration), strict vs lenient data policy |
| `results` | Equity curve, fills, unfilled and open orders, trades, events, portfolio, metrics |
| `sweep` | `run_parallel`, `sweep` over a parameter grid, `sweep_with` over configs |
| `futures` | Multipliers, per-contract margins and fees, liquidation (`--features futures`) |
| `perpetual` | Leverage, cross/isolated margin, tiers, funding, insurance fund (`--features crypto`) |

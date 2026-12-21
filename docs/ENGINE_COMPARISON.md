# Trading engines compared

The backtests in this project run on [NautilusTrader](https://nautilustrader.io). This page compares it with two alternatives: LEAN, the open-source engine behind [QuantConnect](https://www.quantconnect.com), and [Deltix](https://www.deltixlab.com/quantoffice), the commercial platform from EPAM.

Checked on 20 December 2026. The star counts and QuantConnect's prices are a little older, from October and November. All of this changes, so look it up again before you decide.

## In short

| | Nautilus | LEAN / QuantConnect | Deltix |
|---|---|---|---|
| **Best for** | Fast or order-book strategies, especially in crypto, if you code well | Stocks, options and slower strategies; beginners and small funds | Firms with a budget that want speed and vendor support |
| **Skip it if** | You want something ready-made or don't want to run servers | You need order-book depth or very fast execution | You trade on your own or need a public price |

In the tables below, ✓ marks the stronger side on a point. That's a judgement, not a measurement. "Not stated" means the public pages don't say it, not that it's missing.

1. [Basics](#basics)
2. [Building strategies](#building-strategies)
3. [Markets and data](#markets-and-data)
4. [Backtesting](#backtesting)
5. [Speed and live trading](#speed-and-live-trading)
6. [Running it](#running-it)
7. [Worth knowing](#worth-knowing)
8. [Sources](#sources)

## Basics

| | Nautilus | LEAN / QuantConnect | Deltix |
|---|---|---|---|
| **What it is** | Open-source trading engine you run yourself | Open-source engine (LEAN) plus a paid hosted platform (QuantConnect) | Commercial suite: QuantOffice for strategies, Ember for execution, TimeBase for data |
| **Company** | Nautech Systems, Sydney; self-funded | QuantConnect; the engine dates from 2012 | EPAM, which acquired Deltix in 2020 |
| **Licence** | LGPL 3.0 | ✓ Apache 2.0 for the engine; separate terms for the platform | Commercial; TimeBase also has an open-source edition |
| **Cost** | ✓ Free; data and a server cost extra | Free backtesting on minute or slower data; live trading from about $34 to $84 a month alone, $168 per user in a team | Not published |
| **Known users** | None named by the company | ✓ Claims more than 300 hedge funds; a few small ones are named | None named on the pages checked |
| **GitHub stars** | About 30,700 | About 22,500 | About 120, for TimeBase's open-source edition |

## Building strategies

| | Nautilus | LEAN / QuantConnect | Deltix |
|---|---|---|---|
| **Languages** | Python or Rust, on a Rust core | Python or C#, on a C# core | C# or Python; Java for the fastest execution code |
| **Interface** | Code only; a dashboard is planned for the Pro version | ✓ Web editor, notebooks and live charts | ✓ Desktop studio, trading console and web monitors |
| **AI assistant** | None built in | ✓ Mia writes, tests and deploys strategies | Not stated |
| **Getting started** | Install and configure it in code; steep learning curve | ✓ Sign up in a browser, nothing to install | Demo and sales process |

## Markets and data

| | Nautilus | LEAN / QuantConnect | Deltix |
|---|---|---|---|
| **Markets** | Crypto, forex, stocks, futures, options, betting and prediction markets | Stocks, options, futures, forex, CFDs, crypto, indexes | Stocks, futures, options, bonds, forex, crypto |
| **Connections** | 22 built in, mostly crypto; Interactive Brokers is the only regular broker | More than 15 brokers, including Interactive Brokers, Schwab and Binance | ✓ More than 100 exchanges and brokers, according to the vendor |
| **Historical data** | Requested from exchanges and data providers, or loaded from your own files | ✓ Large library ready in the cloud; downloads cost extra | Vendor feeds or your own files, kept in TimeBase |
| **Live data** | Streams straight from exchanges and data providers | QuantConnect's feed or your broker's | Streams through its connectors into TimeBase |
| **Stock splits and delistings** | You handle them | ✓ Handled with QuantConnect's data | Not stated |
| **Choosing from a changing stock list** | You write it | ✓ Built in | Separate configuration tool included |

## Backtesting

| | Nautilus | LEAN / QuantConnect | Deltix |
|---|---|---|---|
| **Finest market detail** | ✓ Full order book, down to single orders | Trades and quotes, no order-book depth | ✓ Full order book, down to single orders |
| **Order fills** | ✓ Uses recorded order-book depth; can model queue position and delays | Fills everything at once by default; the model can be swapped | Simulators from simple bars up to order books |
| **Default slippage** | None on top-of-book data; full-depth data builds it in | None until you choose a slippage model | Not stated |
| **Parameter tuning** | No built-in optimiser; you script batch runs | ✓ Built-in grid search, paid in the cloud | ✓ Built-in brute-force and genetic search |
| **Same code for testing and live** | Yes | Yes | Yes |

## Speed and live trading

| | Nautilus | LEAN / QuantConnect | Deltix |
|---|---|---|---|
| **Published speed** | No official figure found | 5 to 40 ms for US stock data, 100 ms to 5 s for broker orders | ✓ Roughly 5 to 10 microseconds in the vendor's own tests |
| **High-frequency trading** | Fine down to milliseconds | Not intended for it | ✓ Aimed at microseconds, through Ember |
| **Risk limits** | Checks before every order, such as order rate and order size | Ready-made drawdown and exposure models, or your own in code | ✓ Strategy, asset, portfolio and system limits, plus a kill switch |

## Running it

| | Nautilus | LEAN / QuantConnect | Deltix |
|---|---|---|---|
| **Where it runs** | Your own Linux, Mac or Windows machine, or a rented server | ✓ QuantConnect's cloud, or your own machine | Windows or Linux, in-house or in the cloud |
| **Upkeep** | All yours | ✓ Little, if hosted | Yours, or hosted servers |
| **Stability** | Version 2 is still in testing; version 1 gets only critical security fixes | ✓ One main version, updated continuously | ✓ Mature product; its database dates from 2006 |
| **Support** | Community; direct help only for large live traders or by contract | Community; paid email support; chat on the top plan | From the vendor; terms not published |
| **Lock-in** | ✓ Low | Medium: the engine moves with you, the hosted data doesn't | High |

## Worth knowing

- **Slippage has to be switched on.** Nautilus (on top-of-book data) and LEAN both assume none by default, so a backtest looks too good until you set it.
- **Nautilus is between two versions.** The newest test build of version 2 is 2.0.0rc11 from 14 December 2026. These are the numbers of the Python package. This project uses the Rust crates directly, and they are numbered separately: 0.60 from June 2026 here, while the newest is 0.70 from 14 December.
- **Deltix is only that fast through Ember,** its execution server, where custom algorithms are written in Java. Don't expect microseconds from a Python strategy.
- **Most facts about Deltix come from the vendor.** Independent tests were hard to find, so treat them as claims to check in a demo.

## Sources

- **Nautilus:** [project page](https://github.com/nautechsystems/nautilus_trader), [releases](https://nautilustrader.io/open-source/), [connections](https://nautilustrader.io/docs/latest/integrations/), [fills and slippage](https://nautilustrader.io/docs/latest/concepts/backtesting/fill-models/), [Pro version](https://nautilustrader.io/pro/), [support for institutions](https://nautilustrader.io/institutional/), [company](https://nautilustrader.io/about/)
- **LEAN / QuantConnect:** [engine](https://github.com/QuantConnect/Lean), [users](https://quantconnect.com/lean), [plans](https://www.quantconnect.com/pricing), [prices in November 2026](https://kagels-trading.com/blog/quantconnect-review/), [brokers](https://www.quantconnect.com/docs/v2/cloud-platform/live-trading/brokerages.md), [slippage](https://www.quantconnect.com/docs/v2/writing-algorithms/reality-modeling/slippage/supported-models), [speed](https://quantconnect.com/docs/v2/writing-algorithms/live-trading/key-concepts), [tuning](https://www.quantconnect.com/docs/v2/cloud-platform/optimization/strategies.md), [risk models](https://quantconnect.com/docs/v2/writing-algorithms/algorithm-framework/risk-management/supported-models)
- **Deltix:** [QuantOffice](https://www.deltixlab.com/quantoffice), [its documentation](https://kb.quantoffice.cloud/about-quant-office), [Ember](https://trade.deltixlab.com/), [speed tests from 2020](https://epamsolutions.a.bigcontent.io/v1/static/Ember_Overview), [TimeBase's open-source edition](https://github.com/finos/timebase-ce)
- **Independent:** [NautilusTrader vs LEAN](https://python.financial/comparisons/nautilustrader-vs-lean/), [NautilusTrader review](https://www.backtestscore.com/tools/nautilus-trader)

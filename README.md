# ATM Microservice

ATM stands for Automatic Trading Machine. It's my research project for systematic Bitcoin trading. I take setups that traders teach and ideas of my own, turn them into exact rules, and test them on every trade in Bybit's BTCUSD contract from October 2019 to the end of 2024. It's built from small, separate programs, called microservices, so I can upgrade, extend or replace each part on its own. So far it's for research and backtesting only, not live trading.

**Where it stands (December 2026):** two rules look promising. Both were positive in every year tested, and both are now ready for a first test on prices they haven't seen:

- **Trapped traders, my best lead.** With $10,000 in each trade, a trade made $103 on average after all costs, over 202 trades. It was the best of 53 versions I tried, so new prices have to confirm it.
- **A false breakout from last week's value area, my second lead.** Price leaves the area and comes back inside. A trade made $19 on average after all costs, over 2,142 trades. I chose the rule's five signs after seeing all the years, so here too new prices have to confirm it.

| If you are | Start here |
|---|---|
| **a trader** | [From idea to edge](#from-idea-to-edge), [what I tested](#what-i-tested), [the best lead](#the-best-lead-trapped-traders), [the second lead](#the-second-lead-back-into-the-value-area), [range trading explained](docs/RANGE_TRADING.md), and [CCTR explained](docs/CCTR.md) with all slides from the video |
| **a quant** | [From idea to edge](#from-idea-to-edge), [how I test](#how-i-test), [both leads as one account](#both-leads-as-one-account), [where the data comes from](#where-the-data-comes-from), [the limits](#limits), [every tested question in one file](experiments/results.csv), and every trade of [the best lead](experiments/trades/trapped_traders.csv) and [the second lead](experiments/trades/value_area.csv) |
| **a developer** | [Why NautilusTrader](#why-nautilustrader), [what Rust brings](#what-rust-brings), [why microservices](#why-microservices), and [the technical part](docs/DEVELOPMENT.md) with the architecture, the files and the commands |

Unless it says otherwise, all amounts on this page are averages per trade with a position of $10,000, so $1 is 0.01 % or one basis point, and fees and funding are already taken off. The ± is one standard error.

## From idea to edge

An edge is a rule that still earns money after all costs, also on prices it has never seen. Most ideas don't get that far. So the best way is to find out early and cheaply which ones are no good, and to spend the long tests only on the rest. Quant teams usually work in the same stages: a quick look at past prices, a full simulation, paper trading, and only then real money ([QuantConnect describes them here](https://www.quantconnect.com/docs/v2/cloud-platform/research-pipeline.md)).

[Claude Code](https://claude.com/claude-code) does the quick part for me: within minutes it tells me whether an idea is worth a closer look. It's an AI assistant that writes and runs programs. I write down an idea in a sentence or two. Claude looks up whether it was tested before, turns it into an exact rule and a small Python program, checks it, builds a page with all the trades and tells me in plain words what came out, in dollars per trade. So one answer leads straight to the next question:

<img src="docs/images/idea_to_edge.png" width="520" alt="With Claude, minutes for every idea: 1 idea, 2 exact rule, 3 quick check, 4 the trades, and from there the next question. A candidate goes on to the steps that take hours and months: 5 break it, 6 full backtest, 7 new prices, and only then an edge.">

| Step | Who | What happens | Takes |
|---|---|---|---|
| **1. Idea** | me | I describe in plain words what I see on the chart. The best ideas also say who is forced to buy or sell, and why | minutes |
| **2. Exact rule** | Claude | Looks up whether it was tested before, writes down the question and the result it expects, and turns the idea into a small Python program | minutes |
| **3. Quick check** | Claude | Are the entries better than random ones with the same side and stop? Does one of about 200 exits earn money after costs, or a filter? The verdict is DEAD, NOT PROVEN or CANDIDATE | under a minute |
| **4. The trades** | Claude, then me | All trades on one page, with candles, stop, target and result. Claude looks for what the good ones have in common. That's often the next question | seconds |
| **5. Break it** | Claude, in a new chat | Gets every candidate and only searches for mistakes | one session |
| **6. Full backtest** | Claude and NautilusTrader | Claude writes the rule again in Rust. NautilusTrader simulates every order with delay, slippage, fees and funding | 1 to 3 hours |
| **7. New prices** | me | One test of the unchanged rule on the prices of 2026, which are kept back for this | once |

**Why Python first and Rust later:** the quick check only looks at what price does after each entry, and a small program does that in seconds. The full backtest goes through 256 million price changes and simulates every order. That takes hours, so only an idea that has passed the quick check is worth it.

How it really goes:

- **Most ideas are filtered out early, and that's the point.** In the past, we went through 25 questions in 65 versions, and four of them became leads. None has reached steps 5 to 7 yet. The full backtests so far are older than the quick check.
- **The loop is fast.** My idea to use a volume profile as the range took Claude 17 minutes from the question to the answer, and the answer was no. The next question, what its few good trades have in common, took 69 minutes and led to [the second lead](#the-second-lead-back-into-the-value-area).
- **DEAD means stop,** for every variant. That keeps the long tests for the ideas that deserve them.
- **Claude makes mistakes too.** Once it compared trades with random entries that weren't a fair yardstick, and filters looked good that weren't. So the building blocks have tests, the check refuses ideas that look into the future, and it pays to ask when something sounds odd.
- **New prices are the bottleneck, not ideas.** With every question on the same years, a lucky hit gets more likely. Both leads now need prices they haven't seen.

## Why I built this

I couldn't find one tool that does the whole job: load tick data, turn it into other candle types (as ATAS or Exocharts do), calculate indicators and strategies on those candles, backtest them and show the result on a chart. Even simple things, like using a volume profile or open interest in a strategy, are often hard or impossible in a typical algo-trading tool.

## Why NautilusTrader

[NautilusTrader](https://nautilustrader.io) covers the backtesting. It's free and open source. I compared it with two other programs, LEAN (the engine behind QuantConnect) and Deltix: [trading engines compared](docs/ENGINE_COMPARISON.md). In short, it fits this project best because

- **it goes down to the single trade and the order book,** and can simulate delays and the place in the queue. LEAN has no order-book depth and by default fills every order at once.
- **it's made for fast strategies, especially in crypto.** Its core is written in Rust, like my strategies, and Bybit is one of its more than 20 connections.
- **it runs on my own machine with my own data,** and costs nothing. Deltix is made for firms with a budget and doesn't publish its price.

It has its downsides too: it's hard to learn, comes without data, and its version 2 is still in testing. For stocks, options or a quick start, QuantConnect is the better choice.

Nautilus is also building its own terminal for backtests and live trading, but it's still in development (December 2026). So I replaced it with my own work: a chart and indicator app. With it I can change a strategy, see the result on the chart and test which settings matter most.

### What Rust brings

NautilusTrader can be used from Python or straight from Rust, the language its core is written in. I use it straight from Rust, and my strategies and indicators are written in Rust too. That brings four things:

- **Speed.** Rust is compiled to machine code, like C++. The engine replays all 256 million trades since 2019 and simulates every order within a few hours.
- **Fewer crashes.** Rust refuses to build a program with certain kinds of errors, such as a wrong memory access or two threads changing the same data at once. And it has no garbage collector that could pause a live system at the wrong moment.
- **The same result every time.** The simulation is deterministic: with the same data, settings and random seed, a backtest gives the same trades. So two versions of a strategy can be compared fairly.
- **The same code for backtests and live trading.** A strategy that passed the backtest wouldn't have to be written again for live trading, so no errors can come in through a rewrite.

### Where the data comes from

NautilusTrader has ready-made connections to exchanges and data providers, for past and live prices. Databento (stocks, futures and options) and Tardis (crypto) are among them. It's plug and play: enter the key, pay the provider if it charges, and the data arrives in Nautilus's own format, for backtests and live trading alike.

For backtests alone I didn't want to pay for data. So I wrote small programs that fetch Bitcoin data from Bybit for free: every trade from its daily files (about 1,100 lines of Rust), and open interest and funding rates from its API (about 280 and 220 lines). They store everything in Nautilus's own format and only fetch what's missing, so new days can be added at any time. The free data has two gaps: open interest only every 5 minutes, and no liquidations. Tardis sells both, and I used its free days for first tests ([what is missing](#what-is-missing)). [How to run the programs](docs/DEVELOPMENT.md#fetching-the-data) is in the technical part.

### How Nautilus makes money

The engine is free, so the money comes from elsewhere. Nautech Systems in Sydney, the company behind it, has no outside investors. According to its own pages, the money comes from three sources:

- **Broker codes.** Orders sent through its exchange connections carry Nautilus's broker code, and exchanges such as OKX can pay it a rebate for them. These deals with exchanges and data providers are made by a sister company with the same founder, Nautilus Trading Group, and can include referral fees or a share of the revenue ([disclosures](https://nautilustrader.io/legal/disclosures/)). By its own count, exchanges credited it with about $1 billion of orders in 30 days ([statistics](https://nautilustrader.io/resources/stats/), December 2026). The code is in the open, and users may remove it.
- **NautilusTrader Pro.** A server and a dashboard to watch and control live trading: one live system is free, several need a paid plan. Pro also offers a service that gives AI coding tools access to Nautilus's code and documentation, with limits by plan ([Pro](https://nautilustrader.io/pro/)).
- **Consulting and support** for firms and institutions.

## Why microservices

Instead of one big program, ATM is made of several small ones, called microservices. Each has one job and runs on its own. They only talk to each other through messages and files with a fixed form, so each part can change as long as it keeps to that form:

<img src="docs/images/microservices.png" width="520" alt="The price files feed the quick check in Python and the engine in Rust with NautilusTrader. The trading rules in Rust plug into the engine. The engine sends its messages over Redis to the chart app in Python, and Prometheus and Grafana watch it.">

That makes it easy to

- **upgrade.** A new version of NautilusTrader only touches the engine. The chart app gets the same messages as before, and the quick check doesn't use NautilusTrader at all.
- **extend.** A new part is set next to the others. When the full backtests were too slow to test ideas, the quick check came in that way. It reads the same price files and doesn't need the engine.
- **replace.** The trading rules and indicators don't know NautilusTrader. With another engine they'd stay as they are, and only the engine itself would have to be written again. The chart app can be swapped too: any program that reads the messages can draw the engine's candles, indicators and signals.
- **keep things running.** A backtest of three hours goes on while I change and restart the chart app, and if the chart app crashes, the engine doesn't.

Each part is also written in the language that suits it: Rust where speed counts, Python where it's quicker to write and change. [The technical part](docs/DEVELOPMENT.md) explains each service, the files and all commands.

## The strategies

- **Trapped traders:** my own strategy too. It looks for fast spikes in which many new positions are opened and end up under water right away, on any timeframe and without levels.
- **Range trading:** my own strategy. It waits until price breaks out of a range and closes back inside (a swing failure pattern, SFP), while CVD or open interest don't go along with the breakout. Traders who followed it are now trapped. The strategy trades against them, back to the other side of the range. [Range trading explained](docs/RANGE_TRADING.md) has the rules, one trade step by step, and the results. With a volume profile as the range it led to [the second lead](#the-second-lead-back-into-the-value-area).
- **CCTR ("CC Trend Rev", CC for Chart Champions):** waits for a candle that gets rejected and leaves a long wick, then trades in the other direction. [CCTR explained](docs/CCTR.md) shows the slides from the video and how I put them into an algorithm.

CCTR comes from the trading group Chart Champions, which Ashley from OCS endorses. The group also teaches the two ideas my own strategies are built on, the swing failure pattern and trapped traders.

## What I tested

| Idea | Usually held | Since | Trades | Per trade | Verdict |
|---|---|---|--:|--:|---|
| **Trapped traders** | up&nbsp;to&nbsp;1&nbsp;day | Aug&nbsp;2020 | 202 | **+$103**&nbsp;±&nbsp;26 | lead |
| **Back into the value area** of last week, with four of five good signs | 6&nbsp;hours | Oct&nbsp;2019 | 2,142 | **+$19**&nbsp;±&nbsp;8 | lead |
| **Sweep** of last week's or month's high or low | up&nbsp;to&nbsp;7&nbsp;days | Dec&nbsp;2021 | 318 | **+$64**&nbsp;±&nbsp;46 | lead |
| **First touch of a month's POC** (price with the most volume) | up&nbsp;to&nbsp;7&nbsp;days | Dec&nbsp;2021 | 35 | **+$167**&nbsp;±&nbsp;76 | lead |
| **CCTR** as the trader teaches it | 3&nbsp;minutes | Dec&nbsp;2021 | 62,198 | **−&#8288;$9.99** | loses&nbsp;after&nbsp;fees |
| **CCTR**, my older version | 11&nbsp;minutes | Dec&nbsp;2021 | 27,555 | **−&#8288;$8.21**&nbsp;±&nbsp;0.29 | loses&nbsp;after&nbsp;fees |
| **Zone-fib**: CCTR after a pullback into a Fibonacci zone | 13&nbsp;minutes | Jul&nbsp;2022 | 1,200 | **−&#8288;$12.74**&nbsp;±&nbsp;1.65 | loses&nbsp;after&nbsp;fees |
| **Range trading** | 13&nbsp;minutes | Oct&nbsp;2019 | 3,813 | **−&#8288;$8.50**&nbsp;±&nbsp;1.61 | loses&nbsp;after&nbsp;fees |

All of them end with 2024. CCTR starts with the day after the video, because its rules can't have been fitted to the years that followed. Where no "up to" is given, the holding time is the median.

What I learned from it:

- **Fast trades lose to the fees.** Opening and closing a trade costs $7.50 to $11. In the five minutes after a CCTR signal price moves $17.50 on average, so the direction would have to be right in 81 % of the cases. Over a whole day 52.5 % is enough.
- **So I now look for moves that take hours or days.** All four ideas that may work are of that kind. The trapped traders are the best lead, and the POC has far too few trades to say anything.
- **A high win rate alone proves nothing.** My first CCTR backtests won 65 % of their trades, but only because they charged no fees.

Two older observations:

- **First test in TradingView (Pine Script, around 2021/22):** the result was positive, but trades were executed one candle late.
- **False breakouts:** after one, price does tend to move back for 5 to 30 minutes. The effect is small, doesn't include trading costs yet, and still has to hold up on data I've kept back for that.

Every question has one line in [results.csv](experiments/results.csv), and all full backtests are in the [results overview](experiments/exports/README.md).

## The best lead: trapped traders

![One trade of the rule: long on 7 February 2022, closed after 24 hours with a gain of $274.70](docs/images/trap_rule.png)

Many traders open a position at the end of a fast move. If price turns right away, they are under water, and when they get out, they push price further. Trading with that turn at once is a coin flip. What paid is the next step: the turn fails, and now the traders who bet on it are trapped.

The rule for a long trade. The numbers are the ones in the picture:

1. **Spike:** price runs fast to a new high of the last hour, and open interest rises. New positions are being opened.
2. **Turn:** within an hour price takes back at least half of it. Sellers push, and open interest rises again, so there are new shorts.
3. **Failure:** within four hours price closes above the high after all. The shorts are trapped. Buy at market. If price falls below the start of the spike first, there is no trade.

A trap on a second timeframe (15 minutes, 30 minutes or 4 hours) must have failed in the same direction within the last four hours. The stop is 2 % away, there is no target, and the trade is closed after 24 hours. For a short it's the same upside down.

| | Trades | Won | Per trade |
|---|--:|--:|--:|
| August 2020 to June 2022 | 65 | 55 % | +$167 ± 54 |
| July 2022 to December 2024 | 137 | 53 % | +$73 ± 29 |
| **All** | **202** | **54 %** | **+$103 ± 26** |

- **Every year was positive:** +$130 in 2020, +$157 in 2021, +$138 in 2022, +$75 in 2023 and +$74 in 2024. Long (+$111) and short (+$98) both earned money.
- **The winners are twice as big as the losers,** $335 against $168. The stop was hit 64 times, and 138 trades ran for the full day.
- **With $10,000 in every trade** that makes $20,880 in a little over four years. The deepest fall on the way was $1,657, with open trades valued every minute. That's a Calmar ratio (profit per year divided by the deepest fall) of 2.9. The numbers quants look at are in [both leads as one account](#both-leads-as-one-account).

What still has to be confirmed:

- **I searched for it.** It's the best of 53 groups of entries and about 230 exits. With pure luck, the best of 53 looks this good in about 1 of 20 cases.
- **With its own exit it earns less.** [results.csv](experiments/results.csv) records the rule with the exit it comes with, a stop at the middle of the spike. That way the same entries made +$25 ± 24 per trade from July 2022 to December 2024. The 2 % stop and the close after 24 hours are the best of the about 230 exits, picked with all years in view.
- **The past alone doesn't clearly point to it.** With prices up to mid-2022 and a 2 % stop, these entries already come first. But if I also pick the exit from those years, another rule wins, and that one loses $18 ± 19 afterwards.
- **A few trades carry much of it.** Without the best ten, $52 per trade is left.
- **It takes new trades,** at least 167 that the rule hasn't seen. That's about four years.

The exact rule is in [trap_scenarios.py](research/ideas/trap_scenarios.py). All 202 trades, with their prices, fees, funding and result, are in [trapped_traders.csv](experiments/trades/trapped_traders.csv), so each one can be checked against Bybit's public trade data.

## The second lead: back into the value area

![One trade of the rule: long on 13 May 2024, closed at the POC after two hours with a gain of $246.04](docs/images/value_area_rule.png)

A week's value area is the price range with 70 % of the volume, and its POC is the price with the most. When price leaves the area and comes back, it gets to the POC about as often as random trades do. So the false breakout alone is worth nothing. But five signs tell the better ones from the rest.

The rule for a long trade. The numbers are the ones in the picture:

1. **Breakout:** price falls out of the bottom of last week's value area.
2. **Return:** a 15-minute candle closes back inside. Buy at market if at least four of the five signs are there.
3. **Target:** the POC. The stop is 0.1 % below the lowest price outside, and the trade is closed after 7 days at the latest.

| Good sign | In the picture |
|---|---|
| **Really outside:** a candle closed there, so it wasn't only a wick | 18 candles closed below the area |
| **Quiet:** less volume outside than usual in the last 7 days | $4.1 million per candle, usually $5.1 million |
| **No wick below** the candle that comes back, or less than 10 % of it | 4.5 % |
| **VWAP:** price is already above the average price since Monday | $61,449 against $61,107 |
| **Fresh target:** price hasn't been at the top of the area since that week ended | the top is at $64,310 |

For a short it's the same upside down. A week may start on any weekday here. That gives seven areas at a time, and more trades.

| | Trades | Won | Per trade |
|---|--:|--:|--:|
| October 2019 to June 2022 | 1,124 | 46 % | +$26 ± 13 |
| July 2022 to December 2024 | 1,018 | 47 % | +$11 ± 10 |
| **All** | **2,142** | **46 %** | **+$19 ± 8** |

- **The more signs, the better.** Counted one by one, returns with none or one of them lose $13 ± 4, with four they make $32 ± 11 and with all five $54 ± 30.
- **The typical SFP is the weaker one,** so a single candle with a long wick outside. A divergence in CVD or open interest makes no difference.
- **Every year was positive,** but 2023 only with $3. Long (+$24) and short (+$14) both earned money.

What still has to be confirmed:

- **I chose the signs with all years in view,** out of about 100 facts. In a fairer test they were chosen on daily areas of one period and used on weekly areas of the other. That made +$17 ± 13.
- **It isn't enough yet.** An account of $10,000, split over the seven areas, would have made about $1,120 a year, so 11 %. The deepest fall on the way was $1,432, which is a Calmar ratio of 0.8, and my goal is 2.
- **On daily areas it doesn't pay.** The signs help there too, but the way to the POC is too short for the fees.

[What each sign adds](docs/RANGE_TRADING.md#which-false-breakouts-get-there) is in the document on range trading, and the exact rule in [value_area_signs.py](research/ideas/value_area_signs.py). All 2,142 trades are in [value_area.csv](experiments/trades/value_area.csv).

## Both leads as one account

Amounts per trade don't show how often a rule trades, how long the money is tied up, or how bumpy the way is. So here each lead runs in an account of $10,000, in the numbers quants usually show. The trap rule puts $10,000 into every trade, as above. Up to three trades were open at the same time, so at times it used a leverage of 3. The value-area rule puts a seventh into every trade, because up to seven are open at once, so it never needs more than the $10,000. Open trades are valued every minute, and profits aren't reinvested.

| | Trapped traders | Back into the value area |
|---|--:|--:|
| Money per trade | $10,000 | $1,429 |
| Most trades open at once | 3 | 7 |
| Trades a year | 46 | 412 |
| Money in the market, on average | 10 % | 14 % |
| Return a year | 48 % | 11 % |
| Volatility a year | 27 % | 13 % |
| **Sharpe ratio** | **1.8** | **0.9** |
| Deepest fall | $1,657 or 17 % | $1,432 or 14 % |
| **Calmar ratio** | **2.9** | **0.8** |
| Calmar, with the fall counted only at the exits | 3.8 | 0.9 |
| The same, with the trades in random order, 9 of 10 cases | 2.2 to 4.9 | 0.8 to 1.8 |
| Correlation with Bitcoin, day by day | −0.07 | +0.13 |

- **Sharpe is the return a year divided by its volatility,** the number quants usually look at first. It's about the t-value divided by the square root of the years. So with a Sharpe of 0.9, it takes more than ten years of trades until a result is 3 standard errors above zero.
- **Calmar rests on one single fall,** so luck moves it a lot. For the value area, the real order is worse than 9 of 10 random ones, so its losses came close together. Its deepest fall lasted seven months, from the end of October 2020 to the end of May 2021. The trap rule's lasted from mid-August to mid-October 2023.
- **Neither moves much with Bitcoin,** and both earn money with longs and with shorts. The value-area rule moves a little with it, and that part made about 2 of its 11 % a year, because Bitcoin rose so much in those years. The trap rule moves a little against it.
- **On average only 10 to 14 % of the money is in the market.** With more money per trade, the return a year rises, but the volatility and the fall rise with it. Sharpe and Calmar stay the same, which is why quants compare those.

## How I test

The steps are in [From idea to edge](#from-idea-to-edge). These are the rules behind them.

**The data** is every trade in Bybit's BTCUSD (inverse perpetual), which makes 256 million price changes. Open interest every 5 minutes (since August 2020) and the funding rates come on top. All of it is public, from Bybit's [download page](https://public.bybit.com/trading/BTCUSD/) and its API.

**The costs** are Bybit's normal fees, 0.055 % for a market order and 0.02 % for a limit order, plus the real funding rates.

This is how I try not to fool myself:

- **No hindsight.** The best exit is picked in the first years and measured in the later ones. The filter is a model that only learns from earlier years.
- **No look into the future.** Every idea runs a second time on prices that end earlier. If its entries change, the check refuses it.
- **Honest errors.** They are grouped by time, because trades close together aren't independent. A candidate has to be at least 3 standard errors above zero, and more if I test several versions. [Harvey, Liu and Zhu](https://www.nber.org/papers/w20592) ask the same of new findings in finance, because so many people have searched the same data.
- **Realistic fills.** An order is filled 0.1 seconds after the signal. A target only counts when price trades beyond it.
- **Nothing gets lost.** Questions with a bad answer stay in [results.csv](experiments/results.csv) too.

```bash
python3 research/check.py                  # every question tested so far
python3 research/check.py trap_scenarios   # check one idea
python3 research/chart.py trap_scenarios   # all its trades on one page, with candles, stops and exits
python3 research/trade_list.py value_area_signs "week, 4 or 5 signs, to the POC" --out experiments/trades/value_area.csv
                                           # every trade of one variant in a CSV file, with prices and costs
```

An idea is a file with about 20 lines of Python. The [playbook](experiments/WORKFLOW.md) has an example and says when to stop.

## Limits

- **One market.** Everything here is Bybit's BTCUSD from October 2019 to December 2024.
- **Many questions, the same prices.** With every idea I test, a lucky hit gets more likely. So a good result is only a lead until it holds on prices it hasn't seen.
- **2025 and 2026 aren't used.** The trades of 2025 are recorded in far smaller pieces, and I haven't decided yet how to read them. 2026 is kept back for the test on new prices.
- **The data isn't in this repository.** It takes about 180 GB on my disk. Without it you can read all results, but not run the checks.

## What is missing

- **Delta candles:** they'd show whether buyers or sellers are more aggressive inside each candle. The program could calculate and draw them, but I left them out, because teaching an algorithm to read them is a challenge of its own. The strategies only use cumulative delta (CVD).
- **Open interest in finer steps:** Bybit's history only has it every 5 minutes, so on shorter candles I can only estimate when positions are opened or closed. That isn't accurate enough: from the trades alone, the guess is right in 53 of 100 candles. Tardis.dev sells the history in steps of seconds, and the first day of each month is free. I tested CCTR on those days, and it still loses (H034).
- **Trapped traders on short timeframes:** from the 1-hour chart on, the 5-minute open interest is good enough to find them. I compared 20 hits with the data in seconds, and about 80 % were right. Below that it takes the finer data.

## CCTR: what the tests showed

[CCTR explained](docs/CCTR.md) has the trader's video slide by slide, my way from there to the algorithm, and every version I tested. The details are in the [study](experiments/analysis/2026-12-19_cctr_video_study.md). Here is the short form, for the years since the video (9 December 2021 to the end of 2024).

### Results

The trader's rules lose **$9.99** per trade in the full backtest (62,198 trades, 24 % won). I tried 86 other targets, 72 pairs of stop and target, trades of up to 7 days, bigger candles, limit orders, higher timeframes, the trader's other rules, and a model that picks the best signals. With CCTR as the signal every version loses, and the best one still loses $5.38.

### Findings

- **The fees are bigger than what the signal is worth.** Before fees, the trades gain $1 to $2.64 with the trader's close stop.
- **The signal knows something, but little.** Five minutes after the entry it was $2.88 better than a random entry before the video, and only $0.47 better since then.
- **The trades run about as far as random ones.** 11.6 % of them reach 10 times their risk, with random entries 10.8 %. The last try before a big move looks like all the tries that got stopped.
- **It adds nothing to a slower signal.** Entries after a failed trap, with a wide stop, make $101 to $109 with CCTR and $103 without it.
- **Lower fees don't save it.** Even at Bybit's lowest fees for institutions, which need $5 billion of volume in 30 days, the best target loses $0.61.
- **It can't be traded everywhere.** Bybit EU lists only spot pairs and no perpetuals. In the UAE only Bybit's company in Abu Dhabi offers them, and it doesn't accept residents of Dubai.

### Gaps

- **What a person sees on the chart.** The rules can't show that, neither for picking trades nor for closing them by hand. A blind test would measure the picking: past signals on a chart that stops at the signal, and a person says "take" or "skip". About 50 picks are enough to see whether they're worth the missing $8.57 (H031 in the [list of hypotheses](experiments/hypotheses.md)). For the closing, I'd need a list of real trades.
- **Liquidations on more days.** They're the trader's favourite extra sign, but I could only test them on 35 sample days. Signals with a liquidation lost $8.23 there, all signals $7.92. So all rules from the video are now either built in or tested separately. [This table](docs/STRATEGY.md#implementation-status-spec-vs-code-as-of-2026-12-19) compares them with the code.

## Goal and next steps

An edge in Bitcoin that earns money after all costs: a Calmar ratio of 2 or more, stable in later years, and also with twice the slippage.

1. **The two leads:** test both rules once, unchanged, on prices they haven't seen. Before that I have to decide how to read the trades of 2025. A year of new prices can show whether a lead breaks. Confirming the trapped traders takes at least 167 new trades, about four years.
2. **Blind test:** does a person pick better CCTR trades than the rules (H031)?
3. **Sweeps of weekly and monthly levels:** do they hold on new data (H032)?

## About this copy

This repository is a public copy of the project as of 21 December 2026, without its change history. Commit numbers mentioned in the documents refer to that history. Chart Champions' CCTR video and slides aren't included, because they belong to Chart Champions. [CCTR explained](docs/CCTR.md) describes each slide in words.

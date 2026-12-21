# Playbook: testing trading ideas

Quick answers first. A quick check takes seconds, a full backtest hours. On 2026-12-19 CCTR was decided at 13:21: it gains $1.50 per $10,000 and costs about $10. Nine more questions about it and a 90-minute backtest followed until the evening, and none changed the answer. These steps are there to stop earlier.

## The steps

| | Step | Takes | Go on if |
|---|---|---|---|
| 1 | **Look it up.** `python3 research/check.py` lists everything that was tested, one line each | seconds | nobody has tested it |
| 2 | **Write the idea** as a file in [research/ideas/](../research/ideas/): the question, what you expect, and about 20 lines that find the entries | minutes | you wrote down what you expect before you saw a result |
| 3 | **Quick check:** `python3 research/check.py <name>` | 5 to 30 s | it says CANDIDATE |
| 4 | **Try to break it.** A new chat gets the idea file and looks for mistakes. It isn't told what the first one hoped for | one short chat | it finds none |
| 5 | **Backtest in Rust** over all years, in the background | 1 to 3 h | it still earns after fees, funding and slippage |
| 6 | **Final test** on the sealed data of 2026. Once, and only if Stephan agrees | | |

**Why Python first and Rust later:** the quick check is our own Python code. It only looks at what price does after each entry, so it takes seconds. Nautilus goes through every price and simulates every order, which takes hours on tick data. It can also run strategies written in Python, but on the same engine and without translating them, so that isn't faster. An idea that passes is written again in Rust, where our candles, levels and rules already are.

## When to stop

- **DEAD** goes for every variant. No other exit, filter, level or candle size for it. Only something that tells the entries more about the market makes a new idea.
- **NOT PROVEN** with more years needed than the market has: work out first how many entries other markets would add. Download only if that is enough.
- **No data for something?** Search the web before you write that down. Liquidations were "not available" until a search found them, free for one day a month.
- **A backtest that is more than 5 times off** the quick check or its twin has a bug. Stop it and look for the bug.
- **Two tests in a row that work in the first years and fail in the later ones** mean the idea is fitted to the past. Drop it, don't tune it.

## An idea in 20 lines

```python
"""H0xx: Does bitcoin keep going after a day with twice the usual range?

Predicted: less than $20 per $10,000 before costs within three days.
"""
import numpy as np

HOLD = "3 days"  # a trade is closed after this time at the latest, "1 day" if left out


def find(market):
    day = market.candles("1D")
    day["range"] = day.high - day.low
    usual = day.range.rolling(20).mean().shift(1)  # without the day itself
    day = day[day.range > 2 * usual]
    side = np.where(day.close > day.open, 1, -1)
    return day[["time"]].assign(side=side, stop=day.close - side * day.range)
```

- **First line:** the next free number, the question, and what you expect. Without them the check refuses to run.
- **Needed:** `time`, the moment when the signal is known, and `side`, 1 for long and -1 for short.
- **Own exit, all optional:** `stop`, `half` (half is closed there and the stop goes to the entry) and `target` as prices, `trail` in dollars, `until` as a time.
- **Every other column** is a fact about the entry that the filter may use.
- **Variants:** return `{"weekly": table, "monthly": table}`, and all are tested in one go. The bar for CANDIDATE rises with their number.
- **Building blocks:** `market.candles("4h")`, `market.reversal_candles(22, 13)`, `market.profiles` (POC and value area of each day), `market.volume_profiles("1W")` (the same for other periods, with `shift` from another hour or weekday), `market.open_interest`, `market.funding`, `market.price_at(times)`, and `market.at(times, table)` for what was known at that time.

The check runs every idea a second time on prices that end earlier. If its entries change, it looked into the future and is refused.

## Reading the page

- All results are in $ per $10,000, after fees ($11 with market orders, $7.50 if the target is hit) and funding. `±` is the uncertainty.
- **t** is the result divided by its uncertainty. Below 2 it can easily be luck. A candidate needs 3. The uncertainty counts at least as much as that of random entries with the same exit. Otherwise an exit that wins $2.50 each time and hasn't lost its $1,000 yet would look safe.
- **Closing times:** the exits are tried with the three longest ones that fit into `HOLD`. If the first table shows the clearest move after a shorter time, set `HOLD` to that, or run it again with `--hold "4 hours"`.
- **Random** entries have the same side and stop, at random moments of the same years. An idea has to beat them by more than its costs. Otherwise it only rode bitcoin's own rise.
- **Hindsight:** the best of about 200 exits always looks good. What counts is the exit that was best in the first part, measured in the second.

## Seeing the trades

`python3 research/chart.py <name>` puts all trades of an idea or a backtest on one page in about 10 seconds: candles, levels, VWAP, CVD, open interest, stop, targets and result of each, and all results added up. The page is a single file in `reports/charts/`.

- `--variant "two timeframes"` shows only the versions with these words in their name.
- `--exit "stop 2 %, no target, closed after 1 day"` shows another exit, in the words of the check.
- `--candles 15min` or `22x13` sets the candles. In an idea that's the line `CANDLES = "22x13"`.
- Columns that start with `line `, such as `line spike end`, are drawn as prices. The filter doesn't see them.
- For another device Claude puts the file on claude.ai, as a private artifact.

## How the money is counted

- **Quick check and chart page:** each trade on its own, always with $10,000. Nothing is compounded. Trades may overlap, and a new trade never moves the stop of an older one.
- **Backtest in Rust:** one account, and the Calmar ratio comes from its balance. `cctr_trader` gives every trade the same size, with one trade open at a time and signals ignored until it's closed. Configs with `risk_pct = 0.01`, such as those of zone-fib, risk 1 % of the current balance per trade, so gains and losses compound.
- **One growing balance** wouldn't save a losing idea: it loses on one balance too. Gains grow faster there, and so do the falls.

## Faster with Claude

Measured on 2026-12-20: a chat with eleven questions took Claude 111 minutes, 75 for thinking and writing and 35 for running things. Two chart pages built by hand took half of it. They are now one command.

- **One chat per topic.** Claude reads the whole chat again at every step, and a long one gets slow and expensive. The one above mixed several topics, had to be summarised four times, and files were read again each time.
- **Several questions in one message.** They are tested in one go.
- **Several chats at once** are fine for quick checks. Full backtests of CCTR and zone-fib need 11 GB, so only one at a time.
- **The answer first, documents at the end.** Every check adds its line to [results.csv](results.csv). Anything longer is written once, when the topic is closed.
- **Speed switches:** a lower effort level in the model picker (or `/effort`) for questions and quick checks. Two thirds of the time is thinking and writing, so this helps most. `/fast` answers up to 2.5 times as fast with the same model, but is paid with usage credits on top of the plan.

## Rules for backtests in Rust

- **Periods:** 2019-10-01 to 2024-12-31. With open interest from 2020-08-03 on. The trades of 2025 are void until it is decided how to read them, 2026 stays sealed.
- **Walk-forward:** first part to the end of 2022, second part 2023 and 2024. The Calmar ratio of the second should reach 70 % of the first. Below 50 % the idea is overfitted.
- **Commit before you build.** The program carries the commit of the strategy code, and `-dirty` versions can't be restored.
- **Always** `scripts/bt/bt.sh run <config>` and then `finalize <run_id>`. That copies the config, writes `runs/<run_id>.json` and stores the trades in [exports/](exports/README.md), each with strategy and version. Run numbers are never used twice.
- **Not comparable:** runs up to run018 had no fees. Runs up to run025 had no open interest, and their OBV was one bar late.
- **Before real money:** the same run with `prob_no_slip = 0.20`, `prob_1_tick = 0.50`, `prob_2_tick = 0.20` and `prob_3_tick = 0.10` under `[slippage]`, and `submit_to_ack_ms = 150`. It still has to earn.

## Numbers and states

Ideas are numbered H001, H002 and so on, `check.py` shows the next free number. The idea file holds question, expectation and code, and [results.csv](results.csv) the answer. Its version is git's name for exactly that code, so `git show <version>` brings it back. [hypotheses.md](hypotheses.md) has the long story of the older questions and the open decisions.

# Does CCTR earn money when it is traded as in the video?

2026-12-19. Covers H019 to H030 in [hypotheses.md](../hypotheses.md). The rules themselves are in
[STRATEGY.md](../../docs/STRATEGY.md).

Results are given in **dollars per trade of $10,000**. $1 is 0.01 % of the position.

## In short

- **No.** Traded as explained, a position of $10,000 gains $1.45 on average before fees and pays about
  $10 in fees. That is **−$8.54 per trade**, about 55 times a day (2021-12-09 to 2024-12-31).
- **The 65 % winning trades came from backtests without trading fees.** With fees the same trades win
  57.6 %, and they would need 69.7 %.
- **The big winners come about as often as by chance.** 11.6 % of the trades reach 10 times their risk.
  Random entries with the same stop do that in 10.8 %. To pay for all the small losers it would have to
  be 22 %.
- **The entry does know something, but too little.** It was worth $2.88 more than a random entry before
  the video and $0.47 after it. One round trip costs $7.50 to $11.
- **The near targets are not the reason.** Since the video, CCTR trades that may run for up to 7 days, to 100 times
  the risk, to a weekly level or until the chart turns gain at most $2.64 before fees. After fees they still lose
  more than $8.
- **No other place for the target pays either.** 86 placements, near and far, lose $8.51 to $9.48 since the video. Closing
  every trade at its very best price would bring $51.77, but random entries have $49.76 in them too.
- **A higher timeframe doesn't save CCTR either.** It does decide how far a trade runs. But the close stop ends the
  average trade after about 4 hours, long before a trend of days can help. With a wide stop, CCTR adds at most $2 to a
  random entry in the same direction.
- **Many CCTR entries for one bigger plan lose more, not less.** One in 100 keeps running for a week. The 66 that are
  stopped early cost more than twice as much as all the others bring.
- Other levels, candle sizes, limit orders and retests don't change the result either.
- **The trader's other rules don't help:** session opens, volume, open interest, order book, targets at the next level
  and a stop that follows change the average trade by $0.34 at best. It would have to be $8.57.
- **Trapped traders and liquidations don't help either.** The trades alone can't show trapped traders reliably. With open
  interest in seconds, signals with really trapped traders lose $8.40 and all signals on the same days $7.92. With
  liquidations it is $8.23.
- **Taking only the best signals isn't enough either.** The best sixth loses $8.30 when it is picked by the number of
  confirmations, and $7.97 when a model picks it.
- **Lower fees don't save it.** Even at Bybit's lowest fees for institutions the best target loses $0.61.
- **The other strategies in this repo have the same problem.** They hold a trade for about 10 minutes and
  gain at most $1.63 per trade before fees.

## 1. What the video teaches and what our code did

| | In the video | Our `cctr` until now |
|---|---|---|
| Candles | $22 / $13 (44 and 26 ticks of $0.5) | $44 / $26 |
| Entry | market order the moment the signal candle closes | one candle later, with a limit order that waits |
| Stop | a few dollars behind the tail, about 0.07 % away | at least 1.5 average 5-minute ranges away |
| First target | one 5-minute range, several times the risk | one 5-minute range, smaller than the risk |
| Level | needed, or else a CVD divergence or a sweep | almost every price counts as a level, and none is needed |
| CVD divergence | one side pushes harder, price goes no further | the opposite: price goes further, with less push |
| Retest after a sweep, at the 66 % level ("CC") | the example trade of 2021-12-04 | missing |

So none of the runs before today tested the strategy of the video. `cctr_trader` does, and it takes the
trader's own example trade at the same second. What it leaves out is listed at the bottom of
[STRATEGY.md](../../docs/STRATEGY.md#implementation-status-spec-vs-code-as-of-2026-12-19).

## 2. What was wrong in our backtests

| Problem | Effect | Now |
|---|---|---|
| **No trading fees** in all runs up to 2026-06-06 (both fees were left empty, which means zero) | run011: +$595,186 on paper. It moved positions of $6.0 billion, the fees would have been about $6.6M | fixed in June, since today guarded by a test |
| Entry orders stayed in the book after the trade was over and filled later | 182 of 615 CCTR trades in two weeks. 17 of 76 zone-fib trades, which made 70 % of its profit | fixed, tested |
| Funding was always $0 | small for trades of a few minutes | charged with Bybit's real rates since 2019-10-01 |
| The whole position was closed at the second target | the part meant to run never ran | fixed, tested |

run021 is the check on the first row: the same strategy and period as run011, with fees. Its account was
empty on 2021-01-10.

## 3. How it was tested

- **Data:** every trade on Bybit's BTCUSD from 2019-10-01 to 2024-12-31. 2025 is left out because its
  trades are recorded differently, and 2026 stays sealed for a final test.
- **Two periods**, before and after the video of 2021-12-08. The rules were fixed by then, so the second
  period is the honest test.
- **Random entries as the yardstick:** for every signal one entry on the same side with the same stop
  distance, 1 to 30 minutes later.
- **Errors** (±) are grouped by day, because trades on the same day are not independent.
- **Fees** of today: 0.055 % for market orders, 0.02 % for limit orders. A loser pays $11, a winner with a
  limit order at the target $7.50. The market order fills at the next trade 0.1 seconds after the signal.
- **Written down first:** the question, the prediction and the pass mark of each test were in
  [hypotheses.md](../hypotheses.md) before its results.
- **Checked:** a second, slow version of the calculation gives the same result for 7,500 of 7,500 trades.
  Coin flips earn nothing before fees. Charts started at five different prices give the same answer. In
  December 2021 the real engine took 746 trades and the study 99 % of them, with the same results
  (correlation 0.9994).

## 4. Results

### The entry alone

Price move in the direction of the trade in the 5 minutes after the entry, minus that of random entries:

| 2019 (Q4) | 2020 | 2021 | 2022 | 2023 | 2024 |
|--:|--:|--:|--:|--:|--:|
| $2.86 ± 0.70 | $3.22 ± 0.33 | $2.80 ± 0.11 | $0.71 ± 0.13 | $0.52 ± 0.11 | $0.33 ± 0.04 |

The candle really says something about the next minutes, and the trader was right to notice it in 2021.
Since then five sixths of it are gone. Even in 2021 it was worth less than half of the fees, and only to
those who were fast: an entry one second late kept $1.82 of $2.75, three seconds late $1.09.

### The trader's full rules (H019)

Level plus divergence or sweep, half off at the 5-minute range, stop to entry, rest at the 10-minute range:

| | Trades | Won | Before fees | After fees | With the fees of 2021 |
|---|--:|--:|--:|--:|--:|
| Before the video | 18,298 | 34 % | +$1.46 ± 1.60 | **−$8.36** | −$10.19 |
| After the video | 61,801 | 27 % | +$1.45 ± 0.08 | **−$8.54** | −$10.65 |

Whoever risks 1 % of the account per trade has lost half of it after about 53 trades, which is one day.
Even with the best VIP fees (0.03 % for market orders, limit orders free) the average trade after the video
loses 0.55 times its risk.

### Let the winners run (H020)

CCTR only explains the entry, so the exit could still make the difference. Share of trades that reach a
multiple of their risk before the stop, after the video:

| | 2 × | 5 × | 10 × | 20 × |
|---|--:|--:|--:|--:|
| CCTR entries (H019) | 38.4 % | 20.6 % | 11.6 % | 6.0 % |
| Random entries | 35.9 % | 19.2 % | 10.8 % | 5.7 % |
| Needed to pay the fees | 72 % | 38 % | 22 % | 12 % |

"Every tenth trade is a very big winner" is true. But with a stop this close it is true for random entries
too: a coin flip reaches 10 times its risk in one of 11 cases. Result per trade after fees:

| Exit | Before the video | After the video |
|---|--:|--:|
| The trader's targets | −$8.36 | −$8.54 |
| (a) half off, the rest trails 2 ranges | −$9.02 | −$8.86 |
| (b) nothing off early, trails 3 ranges | −$10.13 | −$9.08 |
| (c) everything at 10 times the risk | −$8.73 | −$8.72 |
| (d) half off, the stop stays, the rest trails 3 ranges | −$9.12 | −$8.79 |

### Long trades, closed by hand (H025)

Both targets of the trader are near. The second half of a trade may run longer, and the chart or the order book
decides when to close it. So maybe the near targets keep the profit small? The trader's own short of 2021-12-04
looks like it: half came off after $173, and price ran $692 before it came back to the stop, 17 times the risk.

In this test nothing is taken off early, the stop stays behind the tail, and a trade may run for 7 days. The H019
entries after the video:

| Closed | Before fees | After fees |
|---|--:|--:|
| At the trader's two near targets | +$1.45 ± 0.08 | **−$8.54** |
| At 10 times the risk | +$1.89 ± 0.19 | −$8.70 |
| At 50 times the risk | +$2.29 ± 0.50 | −$8.60 |
| At 100 times the risk | +$2.28 ± 0.79 | −$8.69 |
| After 7 days | +$2.56 ± 1.38 | −$8.53 |
| At the next weekly or monthly level, at least 1 % away | +$2.64 ± 0.53 | −$8.24 |
| At a CCTR signal against the trade | +$1.74 ± 0.18 | −$9.25 |
| When the chart with candles 8 times as big turns | +$1.70 ± 0.18 | −$9.30 |
| By a stop that trails one average daily range | +$1.90 ± 0.73 | −$9.11 |
| *At the very best price before the stop, which nobody can do* | *+$52.80* | *+$45.21* |

- **The near targets do cost something, but little:** farther ones gain up to $1.20 more per trade, and the fees
  are $7.50 to $11.
- **A target twice as far is reached about half as often.** 7.1 % of the trades run as far as the trader's example,
  and 1.22 % reach 100 times the risk. With random entries it is 6.7 % and 1.21 %. To pay the fees it would have to
  be 13 % and 2.5 %.
- The test has 65 combinations: 13 exits and 5 kinds of entries, run011's among them. None is above zero after
  fees, neither before nor after the video.
- With half off at the near target and only the rest running for days, as the trader does it, the result is the
  same: −$8.37 to −$8.87 after fees in eight versions.
- **Closing by hand would have to be very good.** It must take $7.50 to $11 out of the average trade, with all
  the stopped ones included. That is 14 to 21 % of the best possible profit. The best rule in the table takes 5 %.
- **And then CCTR would not be the reason for the profit.** With perfect closing, random entries make $50.67, almost
  the same.

### In the direction of a higher timeframe (H026)

CCTR only looks at the next minutes, and how far a trade runs is decided on the higher timeframe. So maybe the two
belong together: the direction from there, the exact entry from CCTR? Five directions were tested: price higher or
lower than 1, 7 or 28 days ago, and the 24 hours after a sweep. A sweep is a 4-hour candle that went through the high
or low of the previous day, or of the previous week or month, and closed back inside.

H019 entries after the video that go in this direction and may run for 7 days, after fees:

| Direction | Stop behind the tail | Stop one average daily range away (4.4 %) | What CCTR adds there to random entries |
|---|--:|--:|--:|
| Trend of 1 day | −$7.33 | +$5 ± 34 | +$0.74 ± 0.72 |
| Trend of 7 days | −$8.24 | −$10 ± 48 | +$0.48 ± 0.88 |
| Trend of 28 days | −$8.74 | +$21 ± 53 | +$0.10 ± 0.81 |
| Sweep of the previous day | −$11.68 | −$7 ± 22 | −$0.75 ± 1.08 |
| Sweep of the previous week or month | −$5.81 | **+$83 ± 47** | +$0.71 ± 1.62 |

- **The higher timeframe does decide how far a trade runs.** After a sweep of a weekly or monthly level 2.7 % of the
  trades reach 50 times their risk in its direction, and 1.9 % against it. To pay the fees it would have to be 4.8 %.
- **CCTR's close stop doesn't let it work.** All 60 versions with that stop lose, before and after the video. The
  average trade is over after about 4 hours, even if it may run for 7 days. To earn the fees in that time, the
  direction would have to bring 0.6 % per day. With the wide stop a trade stays open for almost 5 days, and 0.02 % per
  day is enough.
- **With the wide stop CCTR is not needed.** It adds −$0.75 to +$1.97 to a random entry in the same direction.
- **The sweeps of weekly and monthly levels are a lead, not a proof.** +$83 ± 47 after the video and +$58 ± 120 before
  it is the best of five directions. There are about 100 such sweeps a year, and trades held for a week overlap.

### Many entries for one plan (H027)

The higher timeframe gives the plan, and CCTR gives many entries for it. Most of them only take the two quick targets,
and a few stay open and ride the plan. Do the quick targets pay for the failed tries, so that the few runners are the
profit? This is what happens to 100 H019 entries of $10,000 each in the direction of a weekly or monthly sweep, after the
video. Half comes off at the first target, a quarter at the second, and a quarter rides for up to 7 days:

| | Of 100 | Each, after fees | Together |
|---|--:|--:|--:|
| Stopped before the first target | 66.5 | −$19 | −$1,272 |
| First target, then stopped at the entry | 9.5 | +$1 | +$10 |
| Both targets, then the runner is stopped at the entry | 23 | +$10 | +$224 |
| Both targets, and the runner stays for 7 days | 1 | +$247 | +$246 |
| **Sum** | **100** | **−$8** | **−$793** |

- **About 60 entries in three years did ride the plan,** so a few dozen is the right picture. But a failed try costs
  about $8 at the stop and $11 in fees, and there are 66 of them for every runner. It would take four runners, not one.
- **More entries make it worse.** One plan has 19.5 of them on average, and together they lose $154 ± 21. One single
  trade per plan, with a stop of one average daily range and without CCTR, makes $65 ± 46.
- That single trade isn't proven either. It lost $114 per trade in 2022 and made $62 in 2023 and $173 in 2024. Before the
  video it was +$47 ± 88.

### The same question for our own trades (run011)

The 65.2 % winners come from 45,343 trades of the older `cctr`, with its wide stop. Each of them was followed
again on the raw trades, with the same five exits:

| | Entries of run011 | Random entries |
|---|--:|--:|
| Reach 2 times the risk | 34.6 % | 34.2 % |
| Reach 5 times the risk | 16.7 % | 16.3 % |
| Reach 10 times the risk | 7.3 % | 7.1 % |
| Reach 20 times the risk | 1.8 % | 1.8 % |
| Five exits, before fees | +$0.93 to +$1.88 | −$0.12 to +$0.60 |
| Five exits, after fees | **−$8.14 to −$9.49** | |

Most of the high share of winners comes from the distances. With the stop 1.5 ranges away and the first
target one range away, even coin flips reach the target first in 58.6 % of the cases. The few losers are
then bigger than the many winners. Followed again with the run's own targets, the entries win 57 % and
random ones 55 %. (The run itself counted more winners because its old code closed trades differently. The
average result is the same: +$1.27 against +$1.31.)

### Levels, divergence and sweeps (H021)

Gain 5 minutes after the entry, minus random entries:

| | Before the video | After the video |
|---|--:|--:|
| Every CCTR candle | $2.88 | $0.47 |
| At one of the trader's levels | $3.07 | $0.41 |
| Without a level | $2.82 | $0.49 |
| CVD divergence as in the video | $3.43 ± 0.72 | $0.93 ± 0.20 |
| CVD divergence as in our older code | $1.98 ± 0.72 | −$0.20 ± 0.22 |
| Sweep of the last swing | $2.64 ± 0.42 | $0.33 ± 0.19 |
| Level plus divergence or sweep | $2.98 ± 0.50 | $0.34 ± 0.15 |

The levels add nothing. The divergence as the trader reads it is the only condition that may help a
little, and $0.93 is still less than a tenth of the costs. None of the 21 kinds of level stands out in
both periods.

### Bigger candles, limit orders, retests (H022 to H024)

| | Best result after fees, before the video | after the video |
|---|--:|--:|
| Candles 1, 2, 4, 8 and 16 times as big, five exits each | −$5.02 | −$7.82 |
| Limit order at the entry instead of a market order | −$7.77 | −$7.21 |
| Retest after a sweep, four versions, five exits each | −$4.59 | −$8.12 |

- **Bigger candles** make the fees smaller compared with the risk, but the gain per trade doesn't grow.
- **Limit orders** are filled in 49 to 72 % of the cases, and those are the bad ones. The trades that run away
  without us would have gained $6 to $14.
- **Choosing the best signals** with everything visible at that moment (a model trained only on earlier
  years) leaves the best tenth at −$5.70 to −$8.40. Only its best 0.2 % were above zero in 2022 and 2023,
  mostly on crash days such as 8 November 2022. In 2024 they lost again.

### The trader's other rules (H028)

`cctr_trader` leaves some of the trader's rules out. Each of them was tested on its signals, with every signal counted on
its own (91 a day since the video). Result per trade after fees:

| Rule | Before the video | After the video |
|---|--:|--:|
| **None of them** | **−$6.72** | **−$8.57** |
| No trade when the next level is less than $100 ahead | −$4.94 | −$8.57 |
| Only in the first hour of a session (Asia, London, New York) | −$6.80 | −$8.40 |
| Volume dried up | −$7.12 | −$8.42 |
| High volume | −$5.94 | −$8.53 |
| Absorption: orders push against the trade, price holds | −$8.27 | −$8.32 |
| Trapped traders: open interest rises, price stands still | −$5.54 | −$8.23 |
| Weak move into the level: open interest falls | −$3.89 | −$8.62 |
| More levels: round numbers, 66 % of bigger moves, POC of the week and month | −$6.56 | −$8.47 |
| Fib levels of bigger moves (61.8, 70.2 and 78.6 %) | −$6.90 | −$8.55 |
| Targets at the next levels, none of them closer than $100 | −$4.59 | −$8.57 |
| Stop follows behind every further CCTR candle | −$6.72 | −$8.69 |
| The same, and the second half runs until it is stopped, for up to 7 days | −$6.65 | −$8.83 |
| Second half closed when the CVD turns | −$7.31 | −$8.98 |
| Room, more levels, level targets and moving stop together | −$4.47 | −$8.65 |

- **Since the video no rule makes the average trade better by more than $0.34.** Before it, some did by up to $2.83,
  which was still far from paying the fees.
- **The order book doesn't help either.** Its data starts in February 2023. Trades with the order book on their side lose
  $8.45 in 2023 and $8.89 in 2024, all trades $8.69 and $8.88. Closing the second half when the order book turns makes
  it $9.03 and $9.10.

### Only the best signals (H029)

The trader takes 16 to 20 trades a day, and the rules find 91 signals. Does it help to take only the best ones?

| Since the video, per trade after fees | Trades a day | Result |
|---|--:|--:|
| All signals | 91 | −$8.57 |
| Three or more of the trader's confirmations at the same time | 69 | −$8.50 |
| Five or more | 15 | −$8.30 |
| Seven or more | 0.8 | −$7.82 ± 0.66 |
| The best sixth, picked by a model that learned from earlier years (2022 to 2024) | 16 | −$7.97 ± 0.21 |

- **A confirmation is worth about $0.10 to $0.20.** The confirmations are those of H019, H024 and H028: a weekly or monthly
  level, two levels at once, divergence, sweep, retest, absorption, volume, open interest, session, room, order book.
- **What picking would have to achieve:** 49 of 100 trades must win, not 25. And the signals that are left out would have
  to make less than nothing before fees ($0.22 below zero), so the pick must contain the whole gain of all signals.
- **The trader probably leaves out less than it seems.** The 91 signals are those of 24 hours. One trade at a time, as in
  the official backtest, it is 56 trades in 24 hours. In the two months around the video it was 14 to 18 trades in 8 hours and
  17 to 22 in 10 hours, about as many as the trader takes.
- **On paper this can look like a good strategy.** In a simulation 60 % of the days with 16 random signals end with a
  profit when fees are not counted, and 5 % when they are.

### How far the trades run, and where a target would pay (H030)

**How far they run.** The best price before the stop is touched, for trades that may run for up to 7 days. Every one of the
102,185 signals since the video counts on its own:

| Best price before the stop | CCTR | Random entries |
|---|--:|--:|
| under 0.05 % | 38.3 % | 42.5 % |
| 0.05 to 0.1 % | 14.1 % | 13.4 % |
| 0.1 to 0.2 % | 14.7 % | 13.7 % |
| 0.2 to 0.5 % | 15.8 % | 14.6 % |
| 0.5 to 1 % | 7.6 % | 7.0 % |
| 1 to 2 % | 4.4 % | 4.0 % |
| 2 to 5 % | 3.0 % | 2.8 % |
| 5 to 10 % | 1.2 % | 1.2 % |
| over 10 % | 0.8 % | 0.8 % |
| **Half of the trades run less than** | **$8.90** | **$7.40** |
| **Average** | **$51.77** | **$49.76** |

- **46 % of the trades never run the $7.50** that a winner pays in fees.
- **Few trades hold most of it.** The best tenth has 74 % of all run-up, the best hundredth 30 %.
- **$51.77 per trade is the most that could be taken out,** by closing every trade at its very best price. Random entries have
  almost the same in them, so it comes from the movement of the market and not from the signal.

**Where a target would pay.** One target for all trades, with the trader's stop, since the video:

| Target | Reached | Random entries | Needed to pay the fees | Before fees | After fees |
|---|--:|--:|--:|--:|--:|
| 0.1 % | 47.5 % | 44.0 % | 88.2 % | +$0.71 | −$8.62 |
| 0.2 % | 32.9 % | 30.4 % | 60.2 % | +$1.28 | −$8.57 |
| 0.5 % | 17.1 % | 15.8 % | 31.0 % | +$1.82 | −$8.58 |
| 1 % | 9.4 % | 8.8 % | 17.2 % | +$2.01 | −$8.66 |
| 3 % | 3.4 % | 3.3 % | 6.2 % | +$2.34 | −$8.53 |
| 5 % | 2.0 % | 2.0 % | 3.8 % | +$2.18 | −$8.75 |
| 10 % | 0.8 % | 0.8 % | 1.7 % | +$1.68 | −$9.31 |
| The trader's two targets | | | | +$1.50 | −$8.57 |

- **Nowhere.** 86 placements were tested: as a multiple of the risk, as a share of the price and as a multiple of the 5-minute
  range. They lose $8.51 to $9.48 since the video and $5.42 to $10.00 before it. The best one since the video, half a
  5-minute range, is 6 cents better than the trader's two targets. Half off at one target and half at another gives the
  average of the two.
- **Why the place hardly matters:** from 0.5 % on, a target twice as far away is hit about half as often, so the gain before
  fees stays at about $2. Nearer targets are hit more often but gain even less.
- **Moving the stop as well doesn't help.** Of 72 combinations none is above zero in both periods. The best one since the video
  (stop 2 %, target 5 %) makes −$5.38 ± 3.92, and −$23.88 before it.
- **A target picked for each trade doesn't help.** A model that learned from earlier years makes −$8.79 ± 0.26 in 2022 to 2024.
  Only where it expects a profit, it makes −$8.26 ± 0.93.

### Trapped traders, finer open interest and liquidations (H033, H034)

Trapped traders opened a position near the top or the bottom and were in the red right away. Bybit's history has open
interest only every 5 minutes, but half of the signal candles last less than 24 seconds. Can the trades alone show
trapped traders?

**Only half of it.** The trades show every market order that is under water by now. They don't show whether it opened a
position or closed one, and only who opened one is trapped. When positions are opened, open interest rises. A model that
sees nothing but the trades should guess that:

| | Right | Always naming the more frequent direction |
|---|--:|--:|
| 5-minute windows, 2022, 2023 and 2024 | 60, 60 and 57 % | 54, 54 and 52 % |
| Reversal candles since the video, open interest in seconds | 53 % | 50 % |

- **In the 5-minute windows with the most orders under water, open interest rises less often than usual:** in 44 % of them
  instead of 55 %. So many of these orders are exits, for example stops.
- **In CCTR's signal candles it is close to a coin flip.** With many orders under water in the tail open interest rises in
  57 % of them, otherwise in 51 %.

**And knowing it doesn't help CCTR.** Since the video, per trade after fees:

| Signals | Number | Result |
|---|--:|--:|
| **All** | **102,185** | **−$8.57** |
| Many orders under water in the tail | 14,485 | −$8.19 ± 0.13 |
| **Right after one of the 5-minute values** | **12,692** | **−$9.08 ± 0.17** |
| Many orders under water, open interest rose | 920 | −$8.50 ± 0.53 |
| Many orders under water, open interest fell | 879 | −$9.02 ± 0.51 |
| **On the days with open interest in seconds** | **2,905** | **−$7.92 ± 0.37** |
| Many orders under water, open interest rose during the candle: really trapped | 263 | −$8.40 ± 0.84 |
| The fifth with the strongest rise | 562 | −$7.03 ± 0.83 |
| **On the days with liquidations** | **2,879** | **−$7.92 ± 0.37** |
| A liquidation against the trade in the last 60 seconds | 223 | −$8.23 ± 1.29 |

- **Without CCTR it doesn't pay either.** A trade against the side that is under water gains $2.70 ± 5.87 before fees at
  best, held for 5 minutes, 30 minutes or 4 hours.
- **Where the finer data comes from:** Tardis.dev has recorded Bybit's BTCUSD, open interest since November 2019 and
  liquidations since November 2020. The first day of each month is free. 60 of these days were used for open interest and 47
  for liquidations, 36 and 35 of them since the video. That is a small sample, but a lead of $8.57 would clearly show in it.
- **Use the exchange's time for the liquidations** (`timestamp`, not `local_timestamp`) and remove duplicates. From May to
  September 2021 they were recorded 4 to 9 hours late. The first version of this table used the recording time and had −$8.49.

### The official backtest (run034)

The rules of H019 and the retest of H024 in the real engine, with delays, slippage and funding. It takes one trade at a
time, $100 each, so that the account lasts for all of them. Again per $10,000:

| | Trades | Won | Before fees | After fees |
|---|--:|--:|--:|--:|
| Before the video | 24,252 | 31 % | +$4.27 ± 0.26 | **−$6.73** |
| After the video | 62,198 | 24 % | +$1.01 ± 0.08 | **−$9.99** |

It loses in every single year, between $6.15 per trade in 2021 and $11.67 in 2019. All 86,450 trades of $100 together end
at −$7,844, and funding is less than $1 of that. The strategy closes both targets with market orders. With limit orders,
as the trader does it, the same entries would lose $5.18 before and $8.76 after the video. Their big winners are as rare
as in the study: since the video 11.5 % reach 10 times their risk, random entries 11.0 %, and 23.7 % would be needed.

## 5. Why no exit can repair this

The stop is about 0.07 % away. A losing trade pays 0.11 % in fees, so it loses 2.5 times what the chart
shows. An exit only decides how the moves after the entry are cut into winners and losers. It can't add
any: if price goes nowhere on average after the entry, every exit earns nothing on average, minus fees.
What all these exits have to work with is the $1.45 to $2.64 that the entries gain before fees, against
$7.50 to $11 in costs. That is also why a farther target doesn't help: the winners get bigger, but there are
fewer of them, and every trade still pays the same fees.

The trades in the video are made with paper money. The trader says that the fees are covered because
limit orders at the target get a rebate, and gives no win rate when asked. That rebate (0.025 % in 2021,
gone today) is included in the column "fees of 2021" above. It doesn't cover the market orders at 0.075 %.

### Would lower fees help?

The fees in this study are those of a normal account. Bigger accounts pay less. The table shows Bybit's rates for
BTCUSD on 2026-12-19, and the best of the 86 targets of H030 since the video, calculated again with these rates and without
funding:

| Fee level | Market order | Limit order | What it takes in 30 days | Best target, after fees |
|---|--:|--:|---|--:|
| Normal account | 0.055 % | 0.02 % | nothing | −$8.52 |
| VIP 1 | 0.04 % | 0.018 % | $10M volume, or $100,000 in the account | −$5.58 |
| Supreme VIP | 0.03 % | 0 % | $500M volume | −$3.55 |
| Institutions, Pro 1 | 0.025 % | 0 % | $100M volume, more than 20 % of it through the API | −$2.57 |
| Institutions, Pro 6 | 0.015 % | 0 % | $5 billion volume, more than 20 % of it through the API | −$0.61 |

- **No level is enough.** With CCTR's 56 trades a day, $5 billion in 30 days would mean about $1.5 million per trade.
- BTCUSD is in Bybit's fee group "Altcoin". BTCUSDT is a "Major Coin" and costs 0.0125 % at Pro 6. If CCTR worked there as
  it does on BTCUSD, the best target would lose $0.11.
- Sources: Bybit's [fee table](https://www.bybit.com/en/help-center/article/Trading-Fee-Structure), its
  [new rates for institutions](https://announcements.bybit.com/en/article/new-fee-structure-rpi-phase-out-passive-liquidity-protection-plan--arta469efa4263c/)
  of December 2026 and the [live rates per contract](https://api.bybit.com/v5/market/fee-group-info?productType=contract).

### Where could it be traded?

- **Bybit EU:** not there. On 2026-12-19 it lists 128 spot pairs and [no perpetuals](https://api.bybit.eu/v5/market/instruments-info?category=linear).
  Its [spot fee](https://www.bybit.eu/en-EU/help-center/article/Trading-Fee-Structure) is 0.25 % for a normal account.
- **Bybit UAE:** the company in Abu Dhabi offers perpetuals to private people and institutions, but
  [not to residents of Dubai](https://www.bybit.com/common-static/compliance/legal/BYBIT/865a7c292f3e8f9ef497ea2b75e119bf.pdf).
  It has no price list of its own that I could find. The company in Dubai is
  [licensed for spot only](https://www.financemagnates.com/cryptocurrency/exchange/bybit-secures-full-dubai-licence-for-spot-trading-but-derivatives-remain-out-of-reach/).

## 6. What this study can't say

- What a person sees. If the trader or Stephan sees something on the chart that isn't in the rules, the picked trades
  would have to be $8.57 better than the average signal. The model's best sixth is $0.63 better. About 50 trades picked
  by hand are enough to see a lead that big. [H031](../hypotheses.md) is the plan for such a test.
- How well a person closes trades. Rules can only stand in for that, and closing when the CVD or the order book turns
  doesn't help (H028). It can be measured with a list of real trades,
  see section 8.
- Liquidations are the trader's favourite extra sign, but they could only be tested on 47 days (H034). That is enough to
  rule out the missing $8.57, not a small help. A stand-in for all years (a move of 2 % with falling open interest, 855
  cases) shows nothing reliable either.
- It is about Bybit's BTCUSD only, as in the video, and ends with 2024.

## 7. The other strategies have the same problem

Average result per trade before fees, 2019-10 to 2024-12, from the runs that already exist:

| Strategy | Run | Trades | Before fees | Costs |
|---|---|--:|--:|--:|
| CCTR, older version | [run011](../exports/run011/) | 45,404 | +$1.32 ± 0.26 | $7.50 to $11 |
| CCTR as in the video | [run034](../exports/run034/) | 86,450 | +$1.93 ± 0.10 | $7.50 to $11 |
| Zone-fib | [May 2026](../exports/adhoc-20260520-165055-cctr_zone_fib_tr44x26/) | 3,179 | +$1.63 ± 1.41 | $7.50 to $11 |
| Range fade | [run022](../exports/run022/) | 2,027 | −$0.11 ± 2.54 | $7.50 to $11 |

The quick check looked for a way out for all four: another stop, target or closing time (about 200 combinations), or a
filter that picks the best tenth. It found none ([results](../results.csv)).

The older three hold a trade for 10 to 12 minutes, and the typical trade moves 0.3 %. A third of that goes to fees.
CCTR as in the video holds it for 3 minutes, and the price moves 0.1 %, as much as the fees. This is the share of
trades that must win when stop and target are equally far away:

| Distance to stop and target | 0.07 % (the trader's stop) | 0.3 % | 1 % | 3 % |
|---|--:|--:|--:|--:|
| Must win | impossible | 65 % | 55 % | 52 % |

## 8. What I suggest

1. **Stop working on CCTR.** More filters or parameters would only fit it to the past.
2. **Look for bigger moves**, 1 % and more within hours or days. There the fees hardly count, and letting
   the winners run can pay.
3. **Test an entry before building a strategy around it**, as here: does price go further than after random
   entries, and by more than the fees? That takes minutes, not hours of backtest. Two first candidates, both
   leads and no proof:
   - Sweeps of the previous week's or month's high or low on the 4-hour chart, held for days with a stop of one
     average daily range. One trade per sweep made $65 ± 46 after fees since the video (H027), as the best of five
     directions. The next test is the same sweep with unchanged rules on data it hasn't seen. Hourly candles are enough for
     that, so other coins and the years before October 2019 can be used (H032).
   - Trading against a move of 3 % in one hour while open interest falls (forced selling or buying). One
     hour later such trades were $16 ± 10.50 above zero after fees, 356 of them since August 2020. That was the
     best of 15 variants.
4. **If you closed trades like these by hand, test that part on its own.** A list from the exchange with entry and exit
   times is enough. Then we can see whether your closing beats the 13 exits above. If it does, that is the part worth
   building on, with better entries than CCTR.
5. **Decide about the trades of 2025** (merge them or leave the year out). Every new idea needs fresh data
   for its final test.

## 9. How to repeat it

```bash
# the official backtest of the trader's rules
scripts/bt/bt.sh run services/nautilus_service/config/backtest_cctr_trader.toml --id run0XX --note "..."

# entries against random entries and seven fixed exits, for any finished run
python3 scripts/bt/exits.py run034 --from 2021-12-09
python3 scripts/bt/exits.py run011
python3 scripts/bt/exits.py run011 --days 7     # trades may run for a week
```

The scripts and tables of this study were written for this one question and are not part of the repo. They are
on the SSD in `/Volumes/ATM_project/atm-from-old-laptop-2026-12-19/cctr-video-study/`.

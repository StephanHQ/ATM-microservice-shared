# Range trading explained

Range trading is my own strategy. It trades against breakouts that fail. Two of the ideas in it are taught by the trading group [Chart Champions](https://chartchampions.com): the swing failure pattern (SFP) and trapped traders.

**In short:** price leaves a range, can't stay outside, and closes back inside. Then I trade towards the other side of the range. From October 2019 to the end of 2024 that makes 3,813 trades, and they lose **$8.50 ± 1.61 per trade of $10,000**. Before costs they gain $1.54 ± 1.58, and getting in and out costs $7.50 to $11. With smaller ranges, with ranges that are renewed after a breakout, and with the value area of a volume profile as the range, it loses as well.

1. [The idea](#the-idea)
2. [The rules](#the-rules)
3. [One trade from start to finish](#one-trade-from-start-to-finish)
4. [What came out](#what-came-out)
5. [Smaller ranges, renewed after a breakout](#smaller-ranges-renewed-after-a-breakout)
6. [A volume profile as the range](#a-volume-profile-as-the-range)
7. [Which false breakouts get there](#which-false-breakouts-get-there)
8. [What the test leaves open](#what-the-test-leaves-open)

## The idea

Price often breaks out of a range once or twice before the real move comes, and these first attempts fail. Traders who followed them are under water as soon as price is back inside. When they get out, they push price further into the range.

That doesn't make every failed breakout a good trade. I only want those with little behind them. Price makes a new high, but since the last high traders have sold more than they bought at market (CVD), or closed more positions than they opened (open interest). That is a divergence.

I first tried the strategy in TradingView (Pine Script, around 2021/22). The result was positive, but trades were executed one candle late, so it proves nothing.

## The rules

These are the rules for a short at the top of the range. A long at the bottom is the same upside down.

| | Rule |
|---|---|
| **Candles** | 1 minute |
| **Swing** | A high or low after a move of at least 1 %. It has to be the highest or lowest of 11 candles, with 5 on each side |
| **Range** | The top is a swing high, the bottom a swing low. When a swing goes beyond one end, that end moves there |
| **New range** | If a new swing starts beyond one end, the next swing sets the other end. That happens about once a day. Until then a range only gets wider |
| **False breakout (SFP)** | A candle reaches the top or goes above it, and closes back below it |
| **Divergence** | The high of that candle is above the last swing high, but CVD or open interest is lower than it was there |
| **Entry** | Sell at market when the candle closes |
| **Stop** | 0.1 % above the high of the candle |
| **Targets** | A part of the position at every swing inside the range, the rest at the bottom. Without a swing in between, half at the middle of the range |
| **After the first target** | The stop moves to the entry |
| **One trade at a time** | New signals don't count until the trade is closed |

The code is in [range_trading.rs](../shared/strategy_core/src/strategies/range_trading.rs), and the part that finds the range in [zigzag_range.rs](../shared/indicators_core/src/zigzag_range.rs).

## One trade from start to finish

![Short on 10 November 2022: the range, the false breakout, and the way to the other side](images/range_example.png)

10 November 2022, all times in UTC:

1. **07:34, the top.** Price turns at $16,834.50.
2. **08:26, the bottom.** It has fallen 2.6 % and turns at $16,400.
3. **08:56, the false breakout.** A candle rises to $16,888 and closes at $16,821.50, back inside the range. CVD is $1.9 million lower than at the top (1), open interest $3.6 million. Short at $16,821.50, with the stop at $16,904.90.
4. **09:31, the first target.** There is no swing in between, so half is closed at the middle of the range, $16,617.25. The stop moves to the entry.
5. **10:32, the other side.** The rest is closed at $16,400. After fees the trade made $178.50.

This is one of the good ones. Only one trade in ten gets to the other side.

## What came out

All amounts are per trade of $10,000, after fees and funding:

| | Trades | Won | Per trade |
|---|--:|--:|--:|
| October 2019 to June 2022 | 2,470 | 27 % | −$6.51 ± 2.13 |
| July 2022 to December 2024 | 1,343 | 22 % | −$12.15 ± 2.29 |
| **All** | **3,813** | **25 %** | **−$8.50 ± 1.61** |

It loses in every single year. The reasons:

- **Price does turn, but only a little.** It moves $2.29 ± 0.90 in the right direction in five minutes, $4.77 ± 2.51 in an hour and $9.85 ± 5.16 in four hours. After a day nothing is left. At its best that is about what a trade costs, $7.50 to $11.
- **Most trades are stopped.** 70 % hit the stop, which is about 0.3 % away. 20 % reach the first target and then fall back to the entry. 10 % get to the other side.
- **The winners are twice as big as the losers,** $92 against $42. With these sizes 31 % would have to win. It's 25 %.
- **Another exit doesn't save it.** I tried 232 combinations of stop, target and closing time. The one that was best up to mid-2022 lost $42.80 ± 16.00 afterwards.
- **A filter doesn't save it either.** The tenth of the trades that a model likes best makes $0.33 ± 5.82, which is nothing.

The numbers come from the quick check, `python3 research/check.py range_trading`. `python3 research/chart.py range_trading` shows the trades on a chart with the range drawn in.

## Smaller ranges, renewed after a breakout

The range in this test is the program's. It knows only one at a time, and mostly that one just gets wider. Half of the time it's wider than 6 %, and the longest lasted 100 days. That isn't how I trade. I typically trade smaller ranges as well, and a wide one only if it gets renewed at some point. So I tested it again with renewed ranges. The picture shows the same week three times, with the old range on top and two sizes of renewed ones below:

![The same week in January 2023: one range that mostly gets wider, and ranges that are renewed after a breakout](images/range_sizes.png)

**How a range is renewed:** a close more than 0.2 % beyond one end breaks it. The swing that broke out and the next swing on the other side are the new range. Until that one is complete there is no trade. All other rules stay the same.

| Swings from | Trades | My&nbsp;rules | Closed after 4&nbsp;hours, to&nbsp;June&nbsp;2022 | Closed after 4&nbsp;hours, since&nbsp;July&nbsp;2022 |
|---|--:|--:|--:|--:|
| 0.5&nbsp;% | 10,358 | −&#8288;$8.82&nbsp;±&nbsp;0.42 | −&#8288;$9&nbsp;±&nbsp;3 | −&#8288;$7&nbsp;±&nbsp;3 |
| 1&nbsp;% | 3,749 | −&#8288;$8.06&nbsp;±&nbsp;0.93 | +$3&nbsp;±&nbsp;5 | −&#8288;$4&nbsp;±&nbsp;5 |
| 2&nbsp;% | 953 | −&#8288;$8.64&nbsp;±&nbsp;2.59 | +$38&nbsp;±&nbsp;13 | −&#8288;$9&nbsp;±&nbsp;12 |
| 4&nbsp;% | 165 | −&#8288;$25.50&nbsp;±&nbsp;6.90 | +$87&nbsp;±&nbsp;44 | +$37&nbsp;±&nbsp;27 |

- **It loses in every size.** Up to swings of 2 % a trade gains $1 to $2 before costs, no matter how large the range is. With 4 % it loses even before costs.
- **In small ranges price turns too little.** With swings of 0.5 % it moves $2.49 ± 1.26 in the right direction within an hour. A trade costs at least $7.50.
- **In large ranges it does turn, but the stop comes first.** With swings of 2 % price moves $28.90 ± 9.10 in four hours. But the stop is only 0.3 % away, and three of four trades are stopped.
- **Without the stop it worked until mid-2022, and then no more.** The last two columns close every trade after four hours, without stop and target. Only the largest size still earns after that, with 74 trades. It's the best of eight versions, so it may be luck.
- **Another way to renew the range changes nothing.** If it always consists of the last two swings, the four sizes lose $7.23 to $8.72 per trade, and closing after four hours stops working at the same time.

The numbers come from `python3 research/check.py range_sizes`. A trade is closed there after a day at the latest, which changes fewer than 7 % of them.

## A volume profile as the range

A volume profile renews the range by itself. The range is now the value area of the last finished day, week or month, so the prices around the POC that hold 70 % of the volume. On smaller candles price leaves it and closes back inside, while CVD or open interest don't go along with the breakout. The stop is 0.1 % behind the furthest price outside, and the target is the other side of the value area.

That side is 1.5 to 14 % away, so what a trade costs hardly matters. But price doesn't get there more often than by chance:

| Value area of the last | Trades | Per trade | Reaches the other side | Random entries do |
|---|--:|--:|--:|--:|
| day | 1,872 | −&#8288;$7.99&nbsp;±&nbsp;3.60 | 32&nbsp;% | 32&nbsp;% |
| week | 506 | −&#8288;$17.51&nbsp;±&nbsp;12.39 | 16&nbsp;% | 18&nbsp;% |
| month | 196 | −&#8288;$6.01&nbsp;±&nbsp;33.39 | 6&nbsp;% | 7&nbsp;% |

This is with candles of 5 minutes. The random entries have the same side, stop and target, at other moments of the same years.

- **Other candles show the same.** With 1, 5 and 15 minutes and 1 hour, eleven of twelve versions lose. The twelfth makes $2.45 ± 36.75 on 119 trades, which is nothing.
- **The divergence doesn't help.** Without it there are more trades, and they end the same way.
- **The POC isn't a better target.** It's nearer, but price hardly gets there more often than by chance either.
- **Price rather goes on with the breakout.** With the value area of a week or month it was $14 to $106 further against the trade after three days. That isn't proven, but it fits [my best lead](../README.md#the-best-lead-trapped-traders), which goes with a fast move once its turn has failed.

So it isn't the way the range is drawn. I have tried swings, renewed swings and volume profiles now, and with none of them does a false breakout with a divergence earn what it costs.

The numbers come from `python3 research/check.py value_area`, and `python3 research/chart.py value_area` shows the trades. The profiles are worked out from all trades. The older ones stored with the market data can't be used, because their value area only holds the middle 40 % of the volume.

## Which false breakouts get there

Some of these returns do reach the POC or the other side. Mostly that's a matter of distance. On daily areas the POC was half as far away as the stop where price got there, and 1.5 times as far where the trade was stopped. On weekly areas it was 0.8 and 2.3 times. That's worth nothing, because a near target is hit more often but pays less.

So each return is compared with random entries around the same time, with a stop and a target just as far away. To have more examples, the candles have 5 minutes, 15 minutes or 1 hour here, days also start at other hours, and weeks on any weekday. Of about 100 things that were known at the entry, five still make a difference, on daily and weekly areas, before and after July 2022. Each one is a yes-or-no question at the moment when the candle closes back inside, and a yes is a good sign. The numbers say how many more trades in 100 reach the POC with the sign than without it, once chance is taken away:

| Good sign | Day | Week |
|---|--:|--:|
| **No outer wick:** the candle that closes back inside has almost no wick on the side where price was, so below for a long and above for a short. It's less than 10&nbsp;% of the candle | +3.3&nbsp;±&nbsp;0.6 | +4.1&nbsp;±&nbsp;1.1 |
| **Right side of the VWAP:** price is already above the VWAP since Monday for a long, or below it for a short | +2.9&nbsp;±&nbsp;0.9 | +4.6&nbsp;±&nbsp;1.9 |
| **Fresh target:** price hasn't been at the other side of the area since the profile was finished | +2.4&nbsp;±&nbsp;1.0 | +6.7&nbsp;±&nbsp;2.0 |
| **Really outside:** at least one candle closed outside, so it wasn't only a wick | +2.4&nbsp;±&nbsp;0.7 | +2.0&nbsp;±&nbsp;1.6 |
| **Quiet breakout:** less volume outside than usual | +1.3&nbsp;±&nbsp;0.9 | +2.9&nbsp;±&nbsp;2.5 |

The first and the fourth say the same thing: the typical SFP, one candle with a long wick outside, is the weaker one. A strong close of the candle doesn't help, it's even slightly worse. A divergence in CVD or open interest makes no difference. Neither do trapped traders at the furthest price, a swing that was taken out, funding, or whether it's a long or a short.

![Long on 13 May 2024: price falls out of the value area, comes back inside and reaches the POC](images/value_area_rule.png)

This long has all five signs. The area belongs to the week before, 6 to 12 May 2024:

1. **The breakout.** 18 candles close below the area, which ends at $61,300. They trade $4.1 million each, when $5.1 million is usual.
2. **The return.** The candle opens at $61,178 and closes at $61,449. Its wick below is only $14. Price is above the VWAP of $61,107, and it hasn't been at the top of the area, $64,310, since the week ended. Long at $61,442, with the stop at $60,657.30.
3. **The POC.** Price is at $63,005 two hours later. After fees the trade made $246.04.

The more of the five are a yes, the better. In brackets is what random entries reach:

| Signs, out of 5 | Day: reaches the POC | Per trade | Week: reaches the POC | Per trade |
|---|--:|--:|--:|--:|
| 0 or 1 | 45&nbsp;% (48&nbsp;%) | −&#8288;$12&nbsp;±&nbsp;1 | 31&nbsp;% (33&nbsp;%) | −&#8288;$13&nbsp;±&nbsp;4 |
| 2 | 52&nbsp;% (52&nbsp;%) | −&#8288;$8&nbsp;±&nbsp;1 | 40&nbsp;% (41&nbsp;%) | −&#8288;$13&nbsp;±&nbsp;9 |
| 3 | 58&nbsp;% (57&nbsp;%) | −&#8288;$8&nbsp;±&nbsp;2 | 49&nbsp;% (47&nbsp;%) | +&#8288;$3&nbsp;±&nbsp;8 |
| 4 | 63&nbsp;% (60&nbsp;%) | −&#8288;$3&nbsp;±&nbsp;2 | 60&nbsp;% (54&nbsp;%) | +&#8288;$32&nbsp;±&nbsp;11 |
| 5 | 67&nbsp;% (62&nbsp;%) | $0&nbsp;±&nbsp;4 | 60&nbsp;% (55&nbsp;%) | +&#8288;$54&nbsp;±&nbsp;30 |

- **Daily areas don't pay.** The POC is only 0.6&nbsp;% away, so a few more hits don't quite pay for the costs.
- **Weekly areas might.** Stop and target are further away, and the same few hits are worth more. Taking only returns with at least four signs and closing them at the POC made **+$19 ± 8 per trade** on 2,142 trades, +$26 ± 13 before July 2022 and +$11 ± 10 after it.
- **It isn't proven.** The signs were chosen with all years in view, so this result is too good. In a fairer test they were chosen on daily areas of one period and used on weekly areas of the other. That made +$17 ± 13 with most signs, and −$12 ± 5 with the fewest.
- **It wouldn't be enough yet.** One account of $10,000, split over the seven weekly areas, would have made 11 to 13 % a year with 5-minute to 1-hour candles, with a deepest fall of 9 to 17 % of the $10,000, counted at the exits. That's a Calmar ratio of 0.7 to 1.2, and my goal is 2. With open trades valued every minute it's a little worse: 0.8 instead of 0.9 for the rule with 15-minute candles.

The numbers come from `python3 research/check.py value_area_signs`, and `python3 research/chart.py value_area_signs --variant week` shows the trades with their signs.

## What the test leaves open

- **The five signs need prices they haven't seen.** One more year has an uncertainty of about ±$17 per trade, so a single year won't settle it.
- **The ranges are drawn by fixed rules.** Someone who draws them by hand may choose others. Whether that's better isn't tested.
- **Open interest only comes every 5 minutes.** On candles of one minute it's a rough sign. Before August 2020 there is none, so CVD decides alone.
- **The quick check simplifies the targets.** It closes half at the first swing inside the range, and counts the targets as limit orders. The full program closes a part at every swing, with market orders that cost a little more.
- **The only full backtest had two gaps.** [run022](../experiments/exports/run022/) lost $11.34 per trade on 2,026 trades. It had no open interest yet, and because of a bug it never closed a part at the targets inside the range. The bug was fixed on 20 December 2026. I didn't repeat the run, because the quick check has both and still says no.

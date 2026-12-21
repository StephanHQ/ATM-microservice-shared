# CCTR explained: from the video to the algorithm

CCTR is a Bitcoin scalping strategy from the trading group [Chart Champions](https://chartchampions.com). One of their traders explained it in a one-hour video in December 2021. This page goes through that video slide by slide. After that it shows how I turned the strategy into an algorithm, and what came out.

**In short:** my program takes the trader's own example trade, at exactly the same price. But over the 62,198 trades since the video it loses **$9.99 per trade of $10,000**. Before fees the trades gain $1 to $2.64, and getting in and out costs $7.50 to $11.

1. [The video](#the-video)
2. [The slides](#the-slides): [before you start](#before-you-start), [the rules](#the-rules), [the signal](#the-signal), [one trade from start to finish](#one-trade-from-start-to-finish), [13 more examples](#13-more-examples), [questions from the audience](#questions-from-the-audience)
3. [How I put it into the algorithm](#how-i-put-it-into-the-algorithm)
4. [What came out](#what-came-out)
5. [What a program can't copy](#what-a-program-cant-copy)

## The video

"Contenders Stream 127: CCTR, CC Trend Rev Setup", 8 December 2021, 64 minutes. All trades in it are paper trades, and the trader gives no win rate. The video belongs to Chart Champions, so it isn't part of this repository.

| Starts at | What it's about |
|--:|---|
| 0:59 | Disclaimer and warning |
| 2:52 | What you need |
| 5:41 | The rules |
| 13:17 | The signal |
| 17:18 | Four examples |
| 23:34 | One trade from start to finish |
| 29:40 | Nine more examples |
| 39:29 | The trader's screens |
| 41:43 | Questions from the audience |
| 53:58 | Summary |
| 55:17 | Live chart |

## The slides

Here is what the slides show, in the order of the video, with the minute in which each one starts. Video, slides and strategy belong to Chart Champions, so the slides themselves aren't included here.

These words come up on the slides again and again:

| On the slides | Meaning |
|---|---|
| CCTR, trend rev | "CC Trend Rev", the reversal signal that this page is about. CC stands for Chart Champions |
| cc | Also a price: the point where 66 % of the last move is taken back |
| TR candle | Trend-reversal candle. It ends after a fixed move in price, not after a fixed time |
| Delta, CVD | Market buys minus market sells, in one candle (delta) and added up over time (CVD) |
| OI | Open interest, the value of all open positions |
| ACR | Average candle range, here of 5-minute or 10-minute candles |
| dOpen, pdHigh, pdLow, pdEq | Today's open, and the high, low and middle of the previous day. The same with w for week and m for month |
| POC, nspoc, VAH | The price with the most volume, a POC that price hasn't come back to yet, and the upper end of the area with 70 % of the volume |
| SP, single print | Prices that only one half hour of a day traded through |
| SFP | Swing failure pattern: price goes beyond the last high or low and closes back inside |
| MS | Market structure. A break means that price goes beyond the last small high or low |
| IS2, IS3 | Start of the European and of the American session |
| TP, SL, BE | Take profit, stop loss, break even |

### Before you start

| Disclaimer (0:59) | Warning (1:15) |
|---|---|
| Education only, no financial advice. Over 95 % of traders lose money, says the slide. | For scalpers only. Follow all rules, be in the zone, be very quick, and only trade on paper. |

**What you need (2:52)**

The important line is the third one. The candles are set to 44 and 26 ticks, which is $22 in the direction of the trend and $13 for a reversal. The order book is helpful but not needed.

### The rules

From minute 5:41 on. This is the slide that matters most.

In my words:

1. Trade only at levels that are on the chart before price gets there. The favourites are the open of the day and the high, low and middle of the day before.
2. Enter only when the signal candle prints at that level.
3. Without a level, there has to be a CVD divergence or an SFP.
4. Large liquidations at the level are a good extra sign.
5. Take half off after about one average 5-minute range ($100 to $150). Close the rest after one average 10-minute range ($200 to $300). A level nearby can be the target as well.
6. After the first target the stop goes to the entry. Always.
7. At a level of a bigger timeframe the trade may run longer. The stop stays where it is.
8. Many trades will be stopped. That is "cost of doing business".

### The signal

From minute 13:17 on.

A candle turns the direction and leaves a tail on the side where it opened. Price tried to go on and was pushed back. The trader buys or sells with a market order when the next candle opens, and puts the stop right behind the tail.

| Trend-reversal charts are clean (14:53) | Tail on the wrong side (16:03) |
|---|---|
| A range is easy to see on these candles. "Trade the range until it breaks." | The same moment in Exocharts (left) and ATAS (right). Exocharts draws a tail where there can't be one, so the trader prefers ATAS. |

### One trade from start to finish

The trader's own short of 4 December 2021. It's the best example of how the parts work together, and my program has to find the same trade.

**Entry and why (23:34)**

Price takes out the last high with a lot of buying and large liquidations, but it goes no further. That is a bearish divergence. Then it falls below the last lows. The trader doesn't chase it but waits for the way back into the cc, where 66 % of the drop is taken back. There the signal prints: sold at $48,510, stop at $48,550.

**Take profit 1 (25:11)**

The average 5-minute range is $180, so the first target is about that far away. Half comes off at $48,337 after about 4 minutes, and the stop moves to the entry.

| The order book turns (26:20) | Price bounces (27:09) |
|---|---|
| Price falls further but doesn't reach the low. Buy orders pile up in the order book and sell orders disappear, so the trader wants to move the target closer. | Price is faster than the note. It jumps up, and the old target stays. |

| Staying in (27:53) | Trade completed (28:46) |
|---|---|
| On the way up the CVD diverges again. So the trade stays open, and the stop moves behind the second CCTR candle. | The rest is closed at $48,146.50, $364 below the entry. The 75.04 % on the slide is the gain with 100 times leverage. Price moved 0.75 %. |

### 13 more examples

**Bearish CCTR, short (17:18)**

Price rises to yesterday's POC and the open of the month. On the second try there is a lot of buying and open interest goes up, but price hardly moves: the new longs are trapped. The signal comes at the start of the European session. I also tested [trapped traders](../README.md#the-best-lead-trapped-traders) on their own, without CCTR, and they are my best lead so far.

| Bullish CCTR, long (19:37) | Long entry forming (20:33) |
|---|---|
| At the start of the American session price sweeps the last low. Later it falls from the VWAP into an nspoc. Sellers push harder than before, but price stays higher. | The first signal at the support is too small, so the trader waits. Price breaks out, comes back and prints a cleaner one. It's a bigger level, so the second half may run longer. |

| Quick short (22:34) | Yesterday's low, long (29:40) |
|---|---|
| A lot of buying at $48,600, but price doesn't move. Large liquidations, then little volume. Both targets are hit. | Price sweeps yesterday's low with a lot of selling and comes back above it. The long is the signal on the retest. |

| Open of the day, short (30:51) | From bullish to bearish CVD (32:06) |
|---|---|
| The trader misses the first drop and sells the retest, which fails at the open. Targets: the upper end of yesterday's value area, then below the low. | Limit orders absorb all the selling. The drop before has no signal, so there's no trade. The last drop has one. Soon after, the picture turns bearish. |

| VWAP, quick long (33:33) | Yesterday's high, quick long (33:55) |
|---|---|
| A bullish divergence right at the VWAP, then the signal. | A lot of selling and new shorts at yesterday's high, but price comes back above it. |

| The power of single prints, short (34:21) | Open of the day, short again (35:33) |
|---|---|
| Price reaches the top of the single prints with little volume, spikes out of its range, falls back and breaks the last low. | Price leaves a range at the top, falls to the VWAP and comes back to the open of the day. There the signal prints. |

| Single print scalp, long (36:24) | Where that level comes from (37:17) |
|---|---|
| Price falls exactly to the level and turns. A scalp of $195. | The single print at $49,270 on the 5-minute chart with the volume profiles of the sessions. |

| Being patient, part 1 (37:30) | Being patient, part 2 (39:01) |
|---|---|
| Price is stuck below a bigger cc. The trader waits for the American session and sells only when the CVD diverges. | What happened next. "CVD is very powerful." |

**The trader's screens, and the summary**

| Left screen (39:29) | Main screen (40:42) |
|---|---|
| Higher timeframes with all levels, volume candles and CVD. | Trend-reversal candles, order book and large orders. Two hotkeys buy and sell at market. |

The last slide sums it up: choose your level, make your plan, trade the plan.

### Questions from the audience

From 41:43 on, in short:

- **How many trades a day?** 16, 20 or more. "You will get tired, though."
- **How far away is the stop?** Very close, about the $13 of a reversal candle.
- **Don't the fees eat up the gains?** "Yes, no." Not if enough trades work: the entry is a market order, limit orders at the targets get a rebate, and with moves of $200 to $300 "clearly you're going to make some money". This is the point where my backtest says something else.
- **Does it need a high delta?** No. If the rules are met, the trade is taken.
- **Does it work on other coins?** Not tried. The size of the candles would have to be adjusted.
- **And on BTCUSDT?** Not tried. Its wicks are different, so use the chart of the contract you trade.
- **Can a template set the targets?** Better by hand, with limit orders.

## How I put it into the algorithm

### My approach

1. **Write down every rule** from the slides and the video. That's the [rule book](STRATEGY.md).
2. **Turn every word into a number,** because a program can't know what "near a level" means. The table [below](#from-words-to-numbers) has all of them. I fixed these numbers before I saw any result, and the strategy has no settings to tune.
3. **Build candles and levels from every single trade** on Bybit's BTCUSD since October 2019.
4. **Check it against the trader's own trade.** The program has to find the same candle.
5. **Run it over all years,** with fees and funding, and compare it with random entries.

It took me several tries to get there:

| When | What I did |
|---|---|
| 2021/22 | First test in TradingView (Pine Script). The result was positive, but trades were executed one candle late |
| From April 2025 | My own programs: load Bybit's trades, build trend-reversal candles, CVD and volume profiles, draw charts, run backtests |
| April 2026 | The first simple CCTR in Rust |
| May 2026 | Moved to [NautilusTrader](https://nautilustrader.io), wrote the rules down from pictures of the slides, and added many filters of my own. 65 % of the trades won, but these backtests charged no fees |
| June 2026 | The same strategy with fees: the account was used up by January 2021, after 15 months |
| December 2026 | Compared the whole video with my code, found seven differences, and wrote the strategy again with the trader's rules and nothing else |

### What my first version got wrong

| | In the video | My first version |
|---|---|---|
| Candles | $22 and $13, which are 44 and 26 ticks of $0.50 | $44 and $26 |
| Entry | Market order the moment the signal candle closes | One candle later, with a limit order that waits |
| Stop | A few dollars behind the tail, about 0.07 % away | At least 1.5 average 5-minute ranges away |
| First target | Several times the risk | Smaller than the risk |
| Level | Needed, or else a divergence or a sweep | Almost every price counted as a level |
| CVD divergence | One side pushes harder, but price goes no further | The opposite: price goes further with less push |
| Retest after a sweep | The example trade above | Missing |

### From words to numbers

| The trader says | The program does |
|---|---|
| Trend-reversal candles | A candle ends $22 further in its direction or $13 back |
| A tail at the open | The candle turns the direction, and its tail is at least 30 % of tail plus body. It took at least one second, because nobody can act faster |
| Only at levels | The candle comes within 0.05 % of a level. Levels are the opens of day, week and month, the high, low and middle of the ones before, yesterday's value area and POC, untouched POCs of the last 60 days, the VWAP and the single prints of the last 5 days |
| CVD divergence | Long: sellers push harder than at the last low, but price stays above it. Short: the same mirrored |
| SFP | Price goes beyond the last swing, and the candle closes back inside |
| The next retrace into the cc | After such a turn, 50 to 79 % of the move is taken back (the cc itself is 66 %) |
| Market order at the open of the second candle | Market order when the signal candle closes, which is the same moment |
| Stop behind the tail | 0.01 % of the price behind it |
| Half off at the 5-minute ACR, the rest at the 10-minute ACR | The average of the last 14 candles. After the first target the stop moves to the entry |

The code is in [cctr_trader.rs](../shared/strategy_core/src/strategies/cctr_trader.rs), the levels are in [key_levels.rs](../shared/strategy_core/src/modules/key_levels.rs).

- **It's a little stricter than the trader.** It wants a level and a divergence or sweep, or else the retest. I tested the looser reading too, and the result is the same.
- **Not built in, but tested on their own:** session starts, volume, open interest, order book, liquidations, more levels, targets at the next level, a stop that follows, and closing when the CVD or the order book turns. Since the video, none of them makes the average trade better by more than $0.34. It would take $8.57. Liquidations didn't help either, but I could only test them on sample days.

### The same trade, by the trader and by my program

![The trader's short of 4 December 2021, as my program takes it](images/cctr_example.png)

(1) Price takes out the last high. (2) It falls below the last low. (3) It comes back 66 % and prints the signal.

| | The trader | My program |
|---|--:|--:|
| Entry | $48,510.50 | $48,510.50 |
| Stop | $48,550 | $48,548.85 |
| Half closed | $48,337, after about 4 minutes | $48,251, after 5 minutes |
| Rest closed | $48,146.50, after about 27 minutes | $48,208.50, after 5½ minutes |
| Price move, average of both halves | 0.55 % | 0.58 % |

The entry is the same to the cent. The targets differ, because my program measures an average 5-minute range of $247 here and the trader's chart shows $180. The trader also kept the second half longer, for a target at the last low.

### How I checked it

- The trade above is one of the program's own tests. If a change breaks it, the test fails.
- I calculated December 2021 in two ways, with the full backtest and with a much simpler program. 99 % of the 746 trades are the same, with the same results.
- Around the time of the video it takes 14 to 22 trades in 8 to 10 hours, about as many as the trader.

## What came out

The full backtest, with fees, funding, delays and slippage. All amounts are per trade of $10,000:

| | Trades | Won | Before fees | After fees |
|---|--:|--:|--:|--:|
| Before the video, from October 2019 | 24,252 | 31 % | +$4.27 | −$6.73 |
| **Since the video, to the end of 2024** | **62,198** | **24 %** | **+$1.01** | **−$9.99** |

It loses in every single year. The reasons:

- **The signal knows something, but little.** Five minutes after the entry, the trade was $2.88 better than a random one before the video, and only $0.47 better since then.
- **The move is too small for the fees.** Price moves $17.50 on average in those five minutes. To pay for a round trip of $11, the direction would have to be right in 81 % of the cases. CCTR is right in 51 %.
- **The fees are bigger than the risk.** The stop is about 0.07 % away, and one round trip costs 0.075 to 0.11 %.
- **Big winners come about as often as by chance.** 11.6 % of the trades reach 10 times their risk, with random entries 10.8 %. It would take 22 %.
- **The last try before a big move looks like all the others.** 9.7 % of the signals run 1 % before they hit the stop, random entries 9.2 %, and it would take 17 %. Nothing at the entry tells them apart well enough.
- **The rebate doesn't save it.** With the fees of 2021 (0.075 % for market orders, 0.025 % back for limit orders) the average trade loses $10.65.

I also tried to repair it. This is the best version of each attempt, picked afterwards, since the video and after fees:

| What I tested | Best result per trade |
|---|--:|
| **The trader's rules in the full backtest** | **−$9.99** |
| The same trades, closed with limit orders as the trader does it | −$8.76 |
| 86 other places for the target | −$8.51 |
| 72 pairs of another stop and another target | −$5.38 |
| Letting the winners run, up to 7 days or 100 times the risk | −$8.24 |
| The trader's other rules: sessions, volume, open interest, order book, more levels | −$8.23 |
| Trapped traders, found in the trades alone | −$8.19 |
| Open interest in seconds and liquidations, on 36 sample days (all signals there: −$7.92) | −$7.03 |
| Only the best sixth of the signals, picked by confirmations or by a model (2022 to 2024) | −$7.97 |
| Bigger candles, up to 16 times | −$7.82 |
| A limit order for the entry | −$7.21 |
| The retest after a sweep (price breaks a level and closes back inside) | −$8.12 |
| Only trades in the direction of a higher timeframe, with CCTR's close stop | −$5.81 |
| Many entries for one bigger plan | −$7.51 |

The −$5.38 is a rough number (± $3.92), and the same pair lost $23.88 before the video. CCTR doesn't improve a slower signal either: entries after a [failed trap](../README.md#the-best-lead-trapped-traders) with a wide stop make $101 to $109 with CCTR and $103 without it.

## What a program can't copy

The trader looks at the chart and decides which signals to take, and when to close the second half. My rules can't copy that eye. To pay the fees, the picked trades would have to be $8.57 better than the average signal.

A blind test could show whether a person can do that: past signals on a chart that stops at the signal, and the person says "take" or "skip". About 50 picks are enough. It's planned but not done yet (H031 in the [list of hypotheses](../experiments/hypotheses.md)).

## Read on

- [The study](../experiments/analysis/2026-12-19_cctr_video_study.md): every test with its numbers
- [The rule book](STRATEGY.md): all rules in detail, and [which of them the program follows](STRATEGY.md#implementation-status-spec-vs-code-as-of-2026-12-19)
- [The full backtest](../experiments/exports/run034/): all 86,450 trades since October 2019

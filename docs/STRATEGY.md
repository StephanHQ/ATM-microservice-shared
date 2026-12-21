# CCTR Strategy — Complete Trading Plan

> What the trader teaches, from the slides in [cctr/](../cctr/) and the trader's one-hour video of
> 2021-12-08. This is the **intended** logic. On 2026-12-19 it was checked against the video, which
> corrected the meaning of CCTR and CC, the candle size, the direction of the CVD divergence, the
> stop, and the order of events before an entry.
>
> Two strategies build on it. "Implementation Status" at the bottom compares them:
> - [cctr_trader.rs](../shared/strategy_core/src/strategies/cctr_trader.rs) follows these rules and adds nothing.
> - [cctr.rs](../shared/strategy_core/src/strategies/cctr.rs) is older and much larger, and differs from them in many points.
>
> [CCTR explained](CCTR.md) shows all slides of the video and how the rules became a program.
>
> **These rules do not earn money after fees.** See
> [the study](../experiments/analysis/2026-12-19_cctr_video_study.md).

---

## What CCTR Is

**CCTR = "CC Trend Rev"**, the trend-reversal signal of Chart Champions (CC), the group that teaches it.

It is a discretionary scalping strategy built around:
1. Trading **only at predefined high-confluence levels**.
2. Requiring a **CCTR candle signal** as the trigger.
3. Using **orderflow confluence** (CVD, Delta, OI, Volume, Liquidations) as confirmation.

The trader is a scalper: a trade often lasts four or five minutes, and 16 to 20 or more trades a day are normal.
The trader takes it on Bybit's BTCUSD only, on paper (no real money), and gives no win rate when asked for it.

---

## 1. The CCTR Signal (Entry Trigger)

The CCTR signal is the **core entry trigger**.

### The candles
The signal is read on **trend-reversal (TR) candles "44-26"**, which know no time. A candle closes after 44 ticks in the
direction of the candle before it, or after 26 ticks against it. One tick is $0.5, so that is **$22 and $13**. The older
configs of this repo read the two numbers as dollars, so their candles are twice as big.

### Bullish CCTR Signal (for LONGS)
- After falling candles, a candle closes upward with a **tail (wick) below its open**: price was pushed down, got rejected and closed above the open.
- **Entry**: Market order at the **OPEN of the 2nd candle**. On TR candles that is the moment the signal candle closes.
- **Stop Loss**: A few dollars below the tail of the signal candle.

### Bearish CCTR Signal (for SHORTS)
- After rising candles, a candle closes downward with a **tail (wick) above its open**: price was pushed up, got rejected and closed below the open.
- **Entry**: Market order at the **OPEN of the 2nd candle**, the moment the signal candle closes.
- **Stop Loss**: A few dollars above the tail of the signal candle.

**Key principle**: The CCTR signal is the exhaustion + reversal print. There is no waiting for a further candle: by then price is another $22 away, and the small stop with it.

---

## 2. Where to Trade — Levels Only

> "I will ONLY scalp at mrk's/levels, vwap, pocs, sp's, nspocs and fibs."

A CCTR signal **alone is not enough**. It must occur AT one of these levels:

### Approved Levels (the only places trades are taken)
- **mrk's** — the marker levels of the chart program: open, high, low and middle (EQ) of the day, week and month
- **VWAP** — Volume Weighted Average Price
- **POCs** — Point of Control (volume profile)
- **SPs** — Single Prints (low-volume areas on profile)
- **nSPOCs** — naked Single Print / POC (untested)
- **Fibs** — Fibonacci retracements (61.8%, 70.2%, 78.6% emphasized)
- **CC** — the group's own retracement level, **66 %** of the last move. In the video: 50,847 for a move from 51,282.5 to 50,001.5
- **Round numbers** — steps of $500 and $1,000
- **dOpen** — daily open (favorite)
- **pdEq** — previous day equilibrium (favorite)
- **pdHigh / pdLow** — previous day high/low (favorite)
- **pdVAH / pdVAL** — previous day value area high/low
- **mOpen** — monthly open
- **wPOC / pdPOC** — weekly POC / previous day POC
- **Weekly & Monthly levels** — same rules apply

**Rule**: No level = no trade. Levels are HTF (higher timeframe) anchors — the trader uses 30-minute chart ACR with alerts to ensure they're at the PC when price approaches.

---

## 3. Confluence Stack (in order of priority)

Before entering, look for as many of these confirmations as possible:

### Primary Confluence Signals
1. **CVD Divergence** (Cumulative Volume Delta): one side pushes harder than at the last swing, but price goes no further, because limit orders absorb it
   - Bullish: CVD makes a **lower** low while price holds a **higher** (or equal) low. In the video: low at 56,087 with a CVD of −120M, then 56,150 with −132M
   - Bearish: CVD makes a higher high while price stays at a lower (or equal) high
   - This is the opposite of the textbook divergence, which `modules/divergence.rs` looks for
2. **Bearish/Bullish CVD formation** at the level
3. **SFP** (Swing Failure Pattern) — wick beyond a key high/low followed by a close back inside
4. **Liquidations** — large liq events at the level (best confluence)
5. **Open Interest (OI) behavior**:
   - OI Up + price hardly moves = trapped traders (e.g., trapped longs at top → short)
   - OI Up + price down = new shorts entering (bearish confirmation)
   - OI declining into a level = weak conviction
6. **High Delta with no price movement** = absorption / trapped traders
7. **Volume** — high volume at level with rejection
8. **Break in local Market Structure (MS)** after the level is hit
9. **Single Print Respect** — price respects SP zones
10. **Time** — wait for the open of a session (Asia, London, New York); many of the examples start there
11. **Volume dries up** in a tight range at the level, then price breaks away from it

### Rule when there is NO level confluence
> "If no confluence, ie no level etc, then I will only take the trade I see either bullish or bearish CVD Divergence, or an SFP followed by a close below/above."

So the **minimum standalone setups** (no level) are:
- CVD Divergence + CCTR
- SFP + close back through + CCTR

---

## 4. Entry Mechanics — Step by Step

1. **Wait** for price to approach a predefined level (alert set on 30-min ACR chart).
2. **Observe orderflow** as price hits the level:
   - Look for high delta with stalling price
   - Look for liquidations
   - Look for CVD divergence forming
   - Look for OI behavior (trapped traders)
3. **Wait for the CCTR signal candle** (rejection candle with wick beyond open).
4. **Enter with a market order the moment it closes**, which is the open of the 2nd candle.
5. Place the **Stop Loss** a few dollars beyond the wick of the signal candle (tight risk). Never widen it.

### The retest, step by step (from "CCTR Entry and Why" slide)
The signal is often not at the high or low itself, but on the way back to it:
- Highs/lows taken? ✅
- Bearish/Bullish CVD? ✅
- Break in local market structure? ✅
- Next retrace into the CC (about 66 % of that drop or rise)? → prepare entry
- Market order on CCTR signal
- Stop Loss above/below the trend reversal candle (tiny risk)

The trader's own example is a short of 2021-12-04, 15:41 UTC: entry 48,510, stop 48,550, first half off at 48,337 about
four minutes later. `cctr_trader` takes the same trade, and one of its unit tests is made of these candles.

---

## 5. Take Profit (TP) Rules

### TP1 — 50% off at ~5-minute ACR
- **ACR** = Average Candle Range (5-minute)
- Typical 5-min ACR = **$100–$150** on BTC
- Sometimes shown as ~$170–$180 in examples
- TP1 = approximately one 5-min candle's worth of movement

### TP2 — Collapse remainder at 10-minute ACR or $200–$300 total move
- "10minute ACR or $200-$300 (give or take)"

### Alternative TPs (when levels are nearby)
> "If there are mrk's/levels nearby, I will use those as TP, ie a weekly level, nspoc, dOpen etc."

If the nearest level leaves less than about $100, there is no trade.

So priority for TP is:
1. **Nearby market structure levels** (preferred) — pdVAH, pdLow, nSPOC, dOpen, weekly level
2. **5-min ACR** for TP1 if no level closer
3. **10-min ACR / $200–$300** for TP2

### Larger Timeframe Trades
> "If there is a bigger TF Level being hit, I will allow for the trade to run longer ie. a day trade, however the risk (SL) stays the same."

- A CC (66 %) of a bigger move = let trade run for bigger TPs.
- 50 % still comes off at TP1. The rest runs, and its stop stays beyond the wick of the signal candle.
- Risk (SL distance) does **not** increase — only the target.

### Closing the second half by hand
- The first half and the stop follow strict rules. The second half is the flexible part.
- Stay in while the CVD keeps confirming the trade. Move the target when the order book or the CVD turns.
- No code does this, because it is a person's decision. 13 rules that let trades run for up to 7 days were tested instead
  ([H025](../experiments/hypotheses.md)), and so was closing it when the CVD or the order book turns (H028). None of them
  pays the fees.

---

## 6. Stop Loss & Trade Management

### Initial Stop Loss
- **Bullish entry**: Below the wick of the CCTR signal candle
- **Bearish entry**: Above the wick of the CCTR signal candle
- A few dollars beyond it, never widened. In the trader's own short it was $40 away from the entry.
- Risk is **tiny** — this is meant to be the strategy's edge (small SL, decent TP). It is also its problem: at this distance one round trip costs more in fees than the stop risks.
- When a second CCTR candle prints in the direction of the trade, the stop may follow behind it.

### After TP1 Hits — MOVE STOP TO BREAK EVEN
> "When TP1 hits the SL is moved to entry (ALWAYS)."

This is a **hard rule**. After 50% taken at TP1:
- Move SL to entry price
- Remaining 50% runs to TP2 risk-free

---

## 7. Specific Setup Playbooks (from slides)

### Setup A — "Good example of being patient" (Short)
- Price tries to get above the CC (66 % level)
- OI keeps declining going into IS3 (session 3) open → weakening longs
- No CVD confirmation until IS3 drop
- Bearish CVD forms
- **Short CCTR signal** at level
- After TP1, price tries to come back → CVD even more bearish → stay with trade

### Setup B — "Single Print Scalp" (Long)
- SP (Single Print) level waiting for a buy
- Great respect of the SP (price reacts to it)
- **Long CCTR signal**
- Result: ~$195 scalp

### Setup C — "dOpen Short"
- Price enters consolidation at top of range
- Followed by move down to VWAP
- Break in local MS
- Back-test the dOpen level
- **Short CCTR signal** on dOpen retest
- TP1 = pdVAH, TP2 = below low

### Setup D — "Power of Single Prints" (Short)
- Price hits top of SP's with low volume
- Quick spike above consolidation range
- Followed by quick move back below
- Break in local MS
- **Short CCTR signal**

### Setup E — "pdHigh Quick Long"
- High volume + negative delta at pdHigh
- OI Up = new shorts entering
- Bullish CVD (absorption)
- Reclaim pdHigh
- **Long CCTR signal**

### Setup F — "VWAP Quick Long"
- Bullish CVD clearly visible on the TR charts upon hitting VWAP
- **Long CCTR signal**

### Setup G — "Bullish CVD to Bearish CVD"
- High negative delta absorbed by limit longs (bullish CVD divergence)
- Long upon CCTR signal on the drop (no CCTR signal = no entry on 3rd drop)
- Targets: above near highs, last TP at pdLow
- Trade can flip from bullish to bearish quickly — watch CVD

### Setup H — "pdLow Long"
- CCV (confluence) setup completed at level
- Price reacts to pdLow
- Sweeps below the low on high volume + negative delta (stop run)
- Quick reclaim back above pdLow → slight bullish CVD divergence
- **Entry at CCTR signal**

### Setup I — "Bearish CCTR" (Detailed Orderflow)
- Price rises to pdPOC + mOpen (level confluence)
- Aggressive longs on 2nd attempt to break mOpen but fails
- Bearish CVD divergence
- OI up + price hardly moves = trapped longs
- High positive delta (4.7M Vol) with no price movement = absorption
- CCTR signal at IS2 (session 2) start with follow-through
- OI Up + price down after entry = new shorts confirming
- TP below the low, SL at BE after TP1

### Setup J — "Quick Short Example"
- $48,600 level hit with high delta but PA (price action) not moving
- Big liquidations followed by low volume
- Rejection on negative delta
- **Entry short at CCTR signal**
- Both TPs hit

### Setup K — "Long Entry forming/preparing"
- Price dropping into the 46,800 area (the CC)
- Support found at 78.6% fib
- Makes small range but fails to print significant CCTR signal → no trade
- Breaks to upside, retest gives a much cleaner CCTR → take trade
- Bigger CC = allow longer run for TPs

---

## 8. Key Concepts / Glossary

| Term | Meaning |
|---|---|
| **CCTR** | CC Trend Rev (the signal). CC = Chart Champions |
| **CC** (a level) | 66 % retracement of the last move |
| **CVD** | Cumulative Volume Delta |
| **OI** | Open Interest |
| **Delta** | Buy volume minus sell volume per candle |
| **ACR** | Average Candle Range |
| **SP** | Single Print (volume profile gap) |
| **nSPOC** | Naked Single Print / untested POC |
| **POC** | Point of Control (highest volume price) |
| **wPOC / mPOC** | Weekly POC / Monthly POC |
| **VWAP** | Volume Weighted Average Price |
| **dOpen** | Daily Open |
| **pdHigh/pdLow** | Previous Day High/Low |
| **pdVAH/pdVAL** | Previous Day Value Area High/Low |
| **pdEq** | Previous Day Equilibrium |
| **mOpen** | Monthly Open |
| **MS** | Market Structure |
| **SFP** | Swing Failure Pattern |
| **IS2/IS3** | Trading sessions (Asia/Europe/US session opens) |
| **TR Candles** | Trend-reversal candles, 44 ticks on / 26 ticks back = $22 / $13 (used for low-TF entry sniping) |
| **PA** | Price Action |
| **BE** | Break Even |
| **TP / SL** | Take Profit / Stop Loss |

---

## 9. Hard Rules Summary

1. ✅ **Only trade at levels** (mrk's, VWAP, POCs, SPs, nSPOCs, fibs, dOpen, pdEq, pdHigh/pdLow, weekly/monthly levels).
2. ✅ **Only enter on a CCTR signal** at the level.
3. ✅ If no level, only trade CVD Divergence + CCTR, or SFP + close + CCTR.
4. ✅ **Entry = market order at the open of the 2nd trending candle** after the CCTR signal candle.
5. ✅ **SL = a few dollars beyond the wick** of the signal candle (tight), never widened.
6. ✅ **Always know TP before entering** (CCTR strict rule).
7. ✅ **TP1 = 50% off at ~5-min ACR** ($100–$150), or nearest level.
8. ✅ **TP2 = 10-min ACR or $200–$300**, or further level. No trade if a level is closer than about $100.
9. ✅ **When TP1 hits → SL to BE (ALWAYS)**.
10. ✅ Bigger TF level = let trade run longer, but **SL distance stays the same**.
11. ✅ Use **TR candles 44-26 ($22 / $13)** for sniping low-TF entries (scalpers only).
12. ✅ Set alerts using **30-min ACR** further away from the level so you have time to get to PC.
13. ✅ Look for **liquidations** at level for extra confluence (high success rate).
14. ✅ Accept that **stops will happen often** — it's cost of doing business.

---

## 10. Workflow / Execution Sequence

```
1. Pre-market: Mark all levels on chart (HTF — daily, weekly, monthly).
   - dOpen, pdHigh, pdLow, pdVAH, pdVAL, pdEq, wPOC, mOpen
   - Fib retracements from key swings, and the CC (66 %)
   - Single Print zones, nSPOCs
   - VWAP

2. Set alerts on 30-min ACR distance from each level.

3. When alert fires:
   a. Get to PC.
   b. Watch price approach the level on entry chart (TR / low TF).
   c. Watch orderflow: CVD, Delta, OI, Volume, Liquidations.

4. Check confluence at the level:
   - Is delta high but price stalling? (absorption)
   - Is there CVD divergence?
   - Is OI behavior confirming (trapped traders)?
   - Are there liquidations printing?
   - Has local market structure broken?

5. Wait for CCTR signal candle (wick beyond open, close back through).

6. ENTRY: Market order the moment it closes (= open of the 2nd candle).
   - Place SL a few dollars beyond wick of signal candle.
   - Pre-define TP1 (5-min ACR or nearest level).
   - Pre-define TP2 (10-min ACR or further level).

7. Manage trade:
   - At TP1: take 50% off, move SL to BE.
   - Let TP2 run.
   - If trade collapses through BE → flat, no loss.

8. Log the trade (screenshot in sequence with annotations).
```

---

## 11. Edge Cases & Notes

- **Missed first entry**: No problem. Wait for retest. If retest fails to break the level and prints another CCTR → take the second entry.
- **No CCTR after level hit**: Do not force a trade. "Makes a small range but fails to print significant CCTR signal" → skip.
- **Trade flipping direction**: Watch CVD live. A bullish trade can flip bearish ("From Bullish CVD to Bearish CVD") — be willing to take opposite trade if a new CCTR fires.
- **Multiple drops at a level**: Only enter on CCTR signal. If a 3rd drop has no CCTR → no entry.
- **Trapped traders concept**: When OI rises but price doesn't move in the direction OI rose, those positions are trapped → high-probability fade.

---

## Implementation Status (Spec vs Code, as of 2026-12-19)

| Spec rule | [`cctr_trader`](../shared/strategy_core/src/strategies/cctr_trader.rs) | [`cctr`](../shared/strategy_core/src/strategies/cctr.rs), older |
|---|---|---|
| TR candles of $22 / $13 | ✅ | ❌ $44 / $26, twice as big |
| Signal: change of direction with a tail at the open | ✅ tail at least 30 % of tail plus body, candle took at least 1 s | ✅ similar |
| Market order the moment the signal candle closes | ✅ | ❌ waits for one more candle in the same direction, then a limit order at the price where that one opened (a market order up to May 2026) |
| Stop a few dollars beyond the tail | ✅ 0.01 % of price | ❌ at least 1.5 five-minute ranges away (`sl_atr_mult`), further than TP1 |
| TP1: 50 % at the 5-min range, then stop to entry | ✅ closes both targets with market orders. The trader uses limit orders, which cost 0.035 % less | ✅ targets 1.2 to 2 times as far at daily to monthly levels |
| TP2: rest at the 10-min range | ✅ | ✅ |
| Nearby level as target, no trade below about $100 | ❌ not built. Tested (H028), does not help | ⚠ a target moves to a level within $75, but no trade is skipped for it |
| Bigger level: let the rest run | ❌ not built. Tested apart from the strategy (H020, H025), does not help | ✅ 25 to 40 % run on at daily or bigger levels. Until 2026-12-19 the wrapper closed them at TP2 |
| Second half closed by hand | ❌ a person's decision. Stand-ins were tested (H025, H028), also closing when the CVD or the order book turns. None helps | ❌ |
| Stop follows behind a second CCTR candle | ❌ not built. Tested (H028), does not help | ⚠ only for the part that runs on after TP2, behind the last swings |
| Only at levels | ✅ within 0.05 % of price. Left out: round numbers, fibs and the CC of bigger moves, POC of the week and month. Tested (H028), does not help | ❌ levels only label the trade. With $50 tolerance and every single print counted, almost every price is "at a level" |
| Without a level: only with divergence or sweep (SFP) | ⚠ stricter: asks for a level **and** one of the two, or the retest. The looser reading was tested too (H024), same result | ❌ trades without any reason are taken |
| CVD divergence: one side pushes harder, price holds | ✅ | ❌ looks for the opposite |
| Retest at the CC after a sweep | ✅ 50 to 79 % back | ❌ |
| Session opens, high volume, volume drying up, absorption | ❌ not built. Tested (H028), does not help | ⚠ session opens and absorption only label the trade |
| Open interest, trapped traders | ❌ not used. Tested (H028, H033), on 60 days also in steps of seconds (H034), does not help | ⚠ backtests only, 5-minute history from 2020-08-03 on. Live has none: the NautilusTrader Bybit adapter only passes it on for options. Runs up to run025 had none either |
| Liquidations (extra confluence) | ❌ not built. Tested on 47 days (H034), does not help | ❌ the catalog has none. Tardis.dev sells the history, the first day of each month is free |
| Order book reading | ❌ not built. Tested from 2023-02 on (H028), does not help | ⚠ can use it for absorption, but no run has loaded it |
| 30-min ACR alerts | ➖ only for trading by hand | ➖ |

Filling the open rows does not turn the result around. Since the video the average trade is about 0.09 % of the position
short of break-even, as much as the whole distance to the stop, and the best of these rules adds 0.004 %
([the study](../experiments/analysis/2026-12-19_cctr_video_study.md#the-traders-other-rules-h028)). All rules in this
document are tested now, liquidations only on 47 days.

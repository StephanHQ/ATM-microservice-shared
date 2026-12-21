"""
fib_zigzag.py — Detect CCTR 2-bar reversal signals at Fibonacci retracement
levels derived from zigzag swing pivots in TR bar data, plus standalone
divergence markers at zigzag pivots.

Zigzag algorithm:
  Percent-reversal: a pivot is confirmed only when price reverses >= deviation_pct%
  from the running extreme. Guarantees every swing in the zigzag is >= deviation_pct
  large and naturally handles bar-0 pivots.

CCTR signal (compute_fib_zigzag_signals):
  On each bar: if 2 consecutive same-direction bars (bear→bull→bull or bull→bear→bear)
  AND the bar overlaps the 61.8–71.68% fib retracement of the current swing → signal.

DIV pivot markers (compute_divergence_pivots):
  At each zigzag pivot, compare the indicator values (CVD/OBV/OI) at that pivot vs
  the prior same-type pivot. If price made a new extreme but the indicator did not →
  divergence. Returns the pivot bar, side, and which indicators diverged.
"""
from __future__ import annotations

import numpy as np
import pandas as pd
from typing import Dict, List, Optional, Tuple

ZIGZAG_N        = 3      # retained for label output ("N{n}" in chart)
DEVIATION_PCT   = 0.5   # default single-level deviation
DEVIATION_LEVELS = [0.5, 1.0, 2.0, 3.0, 7.0, 10.0, 15.0, 20.0, 25.0, 30.0]
# Four Fibonacci retracement levels (shallowest → deepest).
# Each tuple: (label, lo_retrace_pct, hi_retrace_pct)
# lo/hi expressed as fraction of swing span retraced FROM the reaction extreme.
# e.g. L618_66: price must retrace 61.8–66 % from the reaction extreme back toward anchor.
FIB_LEVELS = [
    ("0.382",      0.340, 0.382),   # 34–38.2 % retrace (shallowest)
    ("0.5",        0.490, 0.510),   # ~50 % retrace
    ("0.618-0.66", 0.618, 0.660),   # 61.8–66 % retrace
    ("0.786",      0.770, 0.800),   # ~78.6 % retrace (deepest)
]

# Keep old names as aliases for any callers that pass them explicitly.
FIB_LO_PCT = FIB_LEVELS[2][1]   # 0.618
FIB_HI_PCT = FIB_LEVELS[2][2]   # 0.660

FIB50_PCT       = 0.50
FIB50_BAND      = 0.05    # ±5% of swing span around 50% → [45%, 55%] window
SR_TOUCH_TOL    = 0.005   # prior pivot within 0.5% of fib50 price counts as an SR touch
SR_MIN_TOUCHES  = 2       # require ≥2 prior touches to qualify as "respected SR"


def _sr_strength(sr_count: int) -> str:
    if sr_count >= 5: return "SR++"
    if sr_count >= 3: return "SR+"
    return "SR"

_EMPTY = pd.DataFrame(
    columns=["bar_idx", "side", "fib_lo", "fib_hi",
             "pivot_low", "pivot_high", "pivot_low_bar", "pivot_high_bar",
             "zigzag_n", "deviation_pct", "divergence",
             "hh_ll_count", "hh_ll_type", "hh_ll_prior_pivots",
             "fib_level_label", "level_lines", "eon_sl"]
)

_EMPTY_DIV = pd.DataFrame(
    columns=["bar_idx", "confirm_bar", "prev_pivot_bar",
             "side", "price", "zigzag_n", "deviation_pct", "divergence"]
)

_EMPTY_FIB50 = pd.DataFrame(
    columns=["bar_idx", "side", "fib_50", "fib_lo", "fib_hi",
             "pivot_low", "pivot_high", "pivot_low_bar", "pivot_high_bar",
             "zigzag_n", "deviation_pct", "sr_count", "sr_strength", "sr_flip",
             "divergence"]
)


def _fmt_dev(d: float) -> str:
    """Compact deviation-% formatting: 1.0→'1', 0.5→'0.5', 10.0→'10'."""
    return f"{d:g}"


def _check_divergence(
    pivot_bar: int,
    prev_pivot_bar: Optional[int],
    pivot_price: float,
    prev_pivot_price: Optional[float],
    is_long: bool,
    indicators: Dict[str, np.ndarray],
) -> str:
    """Return comma-separated names of indicators that diverge. Empty string if none.

    is_long=True  → compare two L pivots: lower low + indicator higher = bullish div
    is_long=False → compare two H pivots: higher high + indicator lower = bearish div
    """
    if prev_pivot_bar is None or prev_pivot_price is None or not indicators:
        return ""
    n = len(next(iter(indicators.values())))
    if pivot_bar >= n or prev_pivot_bar >= n:
        return ""
    if is_long:
        price_new_extreme = pivot_price < prev_pivot_price
    else:
        price_new_extreme = pivot_price > prev_pivot_price
    if not price_new_extreme:
        return ""
    divs = []
    for name, arr in indicators.items():
        pv  = arr[pivot_bar]
        ppv = arr[prev_pivot_bar]
        if np.isnan(pv) or np.isnan(ppv):
            continue
        if is_long and pv > ppv:
            divs.append(name.upper())
        elif not is_long and pv < ppv:
            divs.append(name.upper())
    return ",".join(divs)


def _pivot_type_and_streak(
    pivots: List[Tuple[int, float]], is_ll: bool, cap: int = 6
) -> Tuple[str, int]:
    """Return (type_str, count) for the current streak ending at pivots[-1].

    type_str: 'LL'/'HL' when is_ll=True, 'HH'/'LH' when is_ll=False.
    count: consecutive pivots of that type, capped at cap.
    """
    if len(pivots) < 2:
        return ("LL" if is_ll else "HH", 1)

    def _type(c: float, p: float) -> str:
        if is_ll:
            return "LL" if c < p else "HL"
        return "HH" if c > p else "LH"

    current_type = _type(pivots[-1][1], pivots[-2][1])
    count = 1
    for k in range(len(pivots) - 1, 1, -1):
        if _type(pivots[k][1], pivots[k - 1][1]) == current_type:
            count += 1
        else:
            break
        if count >= cap:
            break
    return (current_type, min(count, cap))


def _build_zigzag(highs, lows, n, deviation_pct):
    """Build percent-reversal zigzag.

    Returns list of (bar_idx, price, 'H'|'L', confirm_bar) where confirm_bar
    is the bar at which the reversal condition first fired to confirm the pivot.
    confirm_bar >= bar_idx always; the gap is the pivot confirmation lag.
    """
    zigzag: List[Tuple[int, float, str, int]] = []
    direction = 1
    run_high = highs[0]; run_high_idx = 0
    run_low  = lows[0];  run_low_idx  = 0
    for i in range(1, n):
        if direction == 1:
            if highs[i] > run_high:
                run_high = highs[i]; run_high_idx = i
            if run_high > 0 and (run_high - lows[i]) / run_high * 100.0 >= deviation_pct:
                zigzag.append((run_high_idx, run_high, "H", i))
                direction = -1
                run_low = lows[i]; run_low_idx = i
        else:
            if lows[i] < run_low:
                run_low = lows[i]; run_low_idx = i
            if run_low > 0 and (highs[i] - run_low) / run_low * 100.0 >= deviation_pct:
                zigzag.append((run_low_idx, run_low, "L", i))
                direction = 1
                run_high = highs[i]; run_high_idx = i
    return zigzag


def compute_fib_zigzag_signals(
    candles: pd.DataFrame,
    zigzag_n: int = ZIGZAG_N,
    deviation_pct: float = DEVIATION_PCT,
    fib_lo_pct: float = FIB_LO_PCT,
    fib_hi_pct: float = FIB_HI_PCT,
    indicators: Optional[Dict[str, np.ndarray]] = None,
) -> pd.DataFrame:
    """Compute fib-zigzag CCTR signals from TR bar OHLC data.

    Parameters
    ----------
    candles    : DataFrame with open, high, low, close columns.
    zigzag_n   : retained for label output only.
    deviation_pct : minimum swing reversal % to confirm a zigzag pivot.
    fib_lo_pct / fib_hi_pct : fib band boundaries (default 0.618 / 0.7168).
    indicators : optional dict name→per-bar np.ndarray for divergence detection.

    Returns
    -------
    DataFrame: bar_idx, side, fib_lo, fib_hi, pivot_low, pivot_high,
               pivot_low_bar, pivot_high_bar, zigzag_n, deviation_pct, divergence.
    """
    if candles is None or len(candles) < 4:
        return _EMPTY.copy()

    highs  = candles["high"].values.astype(np.float64)
    lows   = candles["low"].values.astype(np.float64)
    closes = candles["close"].values.astype(np.float64)
    opens  = candles["open"].values.astype(np.float64)
    n      = len(candles)
    bull   = closes > opens
    bear   = closes < opens

    zigzag = _build_zigzag(highs, lows, n, deviation_pct)
    if len(zigzag) < 2:
        return _EMPTY.copy()

    signals: List[dict] = []
    zz_n      = len(zigzag)
    zz_cursor = 0
    last_h: Optional[Tuple[int, float]] = None
    last_l: Optional[Tuple[int, float]] = None
    prev_h: Optional[Tuple[int, float]] = None
    prev_l: Optional[Tuple[int, float]] = None
    all_h_pivots: List[Tuple[int, float]] = []
    all_l_pivots: List[Tuple[int, float]] = []
    # Active swing anchors for each direction (pl, ph, l_bar, h_bar).
    current_long_swing:  Optional[Tuple] = None
    current_short_swing: Optional[Tuple] = None
    # Index into FIB_LEVELS of the deepest level price has committed to (-1 = none).
    long_committed_idx:  int = -1
    short_committed_idx: int = -1
    # Dedup key: (h_bar, committed_idx) — prevents double-fire on same swing+level.
    last_long_signal_key:  Optional[Tuple] = None
    last_short_signal_key: Optional[Tuple] = None

    for i in range(2, n):
        while zz_cursor < zz_n and zigzag[zz_cursor][0] < i:
            ev_idx, ev_price, ev_type, _confirm = zigzag[zz_cursor]
            if ev_type == "H":
                if last_l is not None:
                    span = ev_price - last_l[1]
                    if span >= last_l[1] * deviation_pct / 100.0:
                        current_long_swing  = (last_l[1], ev_price, last_l[0], ev_idx)
                        long_committed_idx  = -1
                prev_h = last_h
                last_h = (ev_idx, ev_price)
                all_h_pivots.append((ev_idx, ev_price))
            else:  # "L"
                if last_h is not None:
                    span = last_h[1] - ev_price
                    if span >= ev_price * deviation_pct / 100.0:
                        current_short_swing  = (ev_price, last_h[1], ev_idx, last_h[0])
                        short_committed_idx  = -1
                prev_l = last_l
                last_l = (ev_idx, ev_price)
                all_l_pivots.append((ev_idx, ev_price))
            zz_cursor += 1

        bh = highs[i]; bl = lows[i]

        # ── Cascade update: promote committed level as price moves deeper ──
        if current_long_swing is not None:
            pl, ph, l_bar, h_bar = current_long_swing
            span = ph - pl
            if bl <= pl:          # 100 % retrace → full invalidation
                current_long_swing = None
                long_committed_idx = -1
            else:
                for j in range(len(FIB_LEVELS) - 1, -1, -1):   # deepest first
                    _, lo_j, _ = FIB_LEVELS[j]
                    if bl <= ph - lo_j * span:                   # bar entered level j
                        if j > long_committed_idx:
                            long_committed_idx = j
                        break

        if current_short_swing is not None:
            pl, ph, l_bar, h_bar = current_short_swing
            span = ph - pl
            if bh >= ph:          # 100 % retrace → full invalidation
                current_short_swing = None
                short_committed_idx = -1
            else:
                for j in range(len(FIB_LEVELS) - 1, -1, -1):   # deepest first
                    _, lo_j, _ = FIB_LEVELS[j]
                    if bh >= pl + lo_j * span:                   # bar entered level j
                        if j > short_committed_idx:
                            short_committed_idx = j
                        break

        # ── Long signal: bear → bull → bull ──
        if (bull[i] and bull[i - 1] and bear[i - 2]
                and current_long_swing is not None
                and long_committed_idx >= 0):
            pl, ph, l_bar, h_bar = current_long_swing
            span = ph - pl
            lbl, lo_pct, hi_pct = FIB_LEVELS[long_committed_idx]
            flo = ph - hi_pct * span    # lower price bound (deeper retrace)
            fhi = ph - lo_pct * span    # upper price bound (shallower retrace)
            sig_key = (h_bar, long_committed_idx)
            if bl <= fhi and bh >= flo and sig_key != last_long_signal_key:
                div = _check_divergence(
                    l_bar, prev_l[0] if prev_l else None,
                    pl,    prev_l[1] if prev_l else None,
                    True, indicators,
                ) if indicators else ""
                _ll_type, _ll_cnt = _pivot_type_and_streak(all_l_pivots, is_ll=True)
                _ll_prior = list(all_l_pivots[max(0, len(all_l_pivots) - _ll_cnt): len(all_l_pivots) - 1])
                signals.append({
                    "bar_idx":            i,
                    "side":               "long",
                    "fib_lo":             flo,
                    "fib_hi":             fhi,
                    "pivot_low":          pl,
                    "pivot_high":         ph,
                    "pivot_low_bar":      l_bar,
                    "pivot_high_bar":     h_bar,
                    "zigzag_n":           zigzag_n,
                    "deviation_pct":      deviation_pct,
                    "divergence":         div,
                    "hh_ll_count":        _ll_cnt,
                    "hh_ll_type":         _ll_type,
                    "hh_ll_prior_pivots": _ll_prior,
                    "fib_level_label":    lbl,
                    "level_lines":        [],
                    "eon_sl":             False,
                })
                last_long_signal_key = sig_key

        # ── Short signal: bull → bear → bear ──
        if (bear[i] and bear[i - 1] and bull[i - 2]
                and current_short_swing is not None
                and short_committed_idx >= 0):
            pl, ph, l_bar, h_bar = current_short_swing
            span = ph - pl
            lbl, lo_pct, hi_pct = FIB_LEVELS[short_committed_idx]
            flo = pl + lo_pct * span    # lower price bound (shallower retrace for short)
            fhi = pl + hi_pct * span    # upper price bound (deeper retrace for short)
            sig_key = (l_bar, short_committed_idx)
            if bl <= fhi and bh >= flo and sig_key != last_short_signal_key:
                div = _check_divergence(
                    h_bar, prev_h[0] if prev_h else None,
                    ph,    prev_h[1] if prev_h else None,
                    False, indicators,
                ) if indicators else ""
                _hh_type, _hh_cnt = _pivot_type_and_streak(all_h_pivots, is_ll=False)
                _hh_prior = list(all_h_pivots[max(0, len(all_h_pivots) - _hh_cnt): len(all_h_pivots) - 1])
                signals.append({
                    "bar_idx":            i,
                    "side":               "short",
                    "fib_lo":             flo,
                    "fib_hi":             fhi,
                    "pivot_low":          pl,
                    "pivot_high":         ph,
                    "pivot_low_bar":      l_bar,
                    "pivot_high_bar":     h_bar,
                    "zigzag_n":           zigzag_n,
                    "deviation_pct":      deviation_pct,
                    "divergence":         div,
                    "hh_ll_count":        _hh_cnt,
                    "hh_ll_type":         _hh_type,
                    "hh_ll_prior_pivots": _hh_prior,
                    "fib_level_label":    lbl,
                    "level_lines":        [],
                    "eon_sl":             False,
                })
                last_short_signal_key = sig_key

    if not signals:
        return _EMPTY.copy()
    return pd.DataFrame(signals)


def compute_fib_zigzag_signals_multi(
    candles: pd.DataFrame,
    zigzag_n: int = ZIGZAG_N,
    deviation_levels: List[float] = None,
    fib_lo_pct: float = FIB_LO_PCT,
    fib_hi_pct: float = FIB_HI_PCT,
    indicators: Optional[Dict[str, np.ndarray]] = None,
) -> pd.DataFrame:
    """Run compute_fib_zigzag_signals for each deviation level; keep highest
    deviation_pct per (bar_idx, side)."""
    if deviation_levels is None:
        deviation_levels = DEVIATION_LEVELS
    frames = []
    for dev in deviation_levels:
        df = compute_fib_zigzag_signals(
            candles, zigzag_n=zigzag_n, deviation_pct=dev,
            fib_lo_pct=fib_lo_pct, fib_hi_pct=fib_hi_pct,
            indicators=indicators,
        )
        if not df.empty:
            frames.append(df)
    if not frames:
        return _EMPTY.copy()
    all_sigs = pd.concat(frames, ignore_index=True)

    # Build level_lines map: for each (bar_idx, side), one label line per deviation level
    level_map: Dict[Tuple[int, str], List[Tuple[float, str]]] = {}
    for _, row in all_sigs.iterrows():
        key = (int(row["bar_idx"]), str(row["side"]))
        ptype = str(row.get("hh_ll_type") or ("LL" if row["side"] == "long" else "HH"))
        cnt   = min(int(row["hh_ll_count"]), 6)
        level_map.setdefault(key, []).append(
            (row["deviation_pct"], f"{row['deviation_pct']:.1f}% {ptype}×{cnt}")
        )
    level_lines_map = {k: [ln for _, ln in sorted(v)] for k, v in level_map.items()}

    # Dedup: keep highest deviation per (bar_idx, side)
    all_sigs = all_sigs.sort_values("deviation_pct", ascending=False)
    best = all_sigs.drop_duplicates(subset=["bar_idx", "side"], keep="first")
    best = best.sort_values("bar_idx").reset_index(drop=True)

    # Attach level_lines from the map
    best["level_lines"] = best.apply(
        lambda r: level_lines_map.get((int(r["bar_idx"]), str(r["side"])), []),
        axis=1,
    )

    # Mark Eon SL: two same-side signals ≤2 bars apart where second entry is deeper
    eon_sl = [False] * len(best)
    for side in ("long", "short"):
        idxs = best.index[best["side"] == side].tolist()
        for k in range(1, len(idxs)):
            ia, ib = idxs[k - 1], idxs[k]
            a, b = best.loc[ia], best.loc[ib]
            if b["bar_idx"] - a["bar_idx"] <= 2:
                if side == "long" and b["pivot_low"] < a["pivot_low"]:
                    eon_sl[ib] = True
                elif side == "short" and b["pivot_high"] > a["pivot_high"]:
                    eon_sl[ib] = True
    best["eon_sl"] = eon_sl

    return best


def compute_divergence_pivots(
    candles: pd.DataFrame,
    zigzag_n: int = ZIGZAG_N,
    deviation_pct: float = DEVIATION_PCT,
    indicators: Optional[Dict[str, np.ndarray]] = None,
) -> pd.DataFrame:
    """Return zigzag pivots where at least one indicator diverges from the prior
    same-type pivot — independent of the CCTR fib pattern.

    side='long'  → bullish div at L pivot (lower low in price, higher in indicator)
    side='short' → bearish div at H pivot (higher high in price, lower in indicator)

    Returns columns: bar_idx, side, price, zigzag_n, deviation_pct, divergence.
    """
    if candles is None or len(candles) < 4 or not indicators:
        return _EMPTY_DIV.copy()

    highs  = candles["high"].values.astype(np.float64)
    lows   = candles["low"].values.astype(np.float64)
    n      = len(candles)

    zigzag = _build_zigzag(highs, lows, n, deviation_pct)
    if len(zigzag) < 2:
        return _EMPTY_DIV.copy()

    results: List[dict] = []
    # Compare each pivot against the IMMEDIATELY preceding same-type pivot
    # (last_h / last_l). (Previously this used a two-pivot-lagged `prev_*`, which
    # skipped the adjacent pivot and dropped the first pair entirely.)
    last_h: Optional[Tuple[int, float]] = None
    last_l: Optional[Tuple[int, float]] = None

    for ev_idx, ev_price, ev_type, confirm_bar in zigzag:
        if ev_type == "H":
            div = _check_divergence(
                ev_idx, last_h[0] if last_h else None,
                ev_price, last_h[1] if last_h else None,
                False, indicators,
            )
            if div:
                results.append({
                    "bar_idx":        ev_idx,
                    "confirm_bar":    confirm_bar,
                    "prev_pivot_bar": last_h[0] if last_h else ev_idx,
                    "side":           "short",
                    "price":          ev_price,
                    "zigzag_n":       zigzag_n,
                    "deviation_pct":  deviation_pct,
                    "divergence":     div,
                })
            last_h = (ev_idx, ev_price)
        else:  # "L"
            div = _check_divergence(
                ev_idx, last_l[0] if last_l else None,
                ev_price, last_l[1] if last_l else None,
                True, indicators,
            )
            if div:
                results.append({
                    "bar_idx":        ev_idx,
                    "confirm_bar":    confirm_bar,
                    "prev_pivot_bar": last_l[0] if last_l else ev_idx,
                    "side":           "long",
                    "price":          ev_price,
                    "zigzag_n":       zigzag_n,
                    "deviation_pct":  deviation_pct,
                    "divergence":     div,
                })
            last_l = (ev_idx, ev_price)

    if not results:
        return _EMPTY_DIV.copy()
    return pd.DataFrame(results)


def compute_fib50_sr_signals(
    candles: pd.DataFrame,
    zigzag_n: int = ZIGZAG_N,
    deviation_pct: float = DEVIATION_PCT,
    indicators: Optional[Dict[str, np.ndarray]] = None,
) -> pd.DataFrame:
    """CCTR 2-bar reversal at the 50% fib level, gated on historical SR confluence.

    Fires when:
      - Same bear→bull→bull (long) or bull→bear→bear (short) pattern as standard CCTR
      - The bar overlaps the 50% retracement ± FIB50_BAND * swing span
      - At least SR_MIN_TOUCHES prior zigzag pivots (H or L) lie within SR_TOUCH_TOL
        of the 50% price, confirming the level was previously respected as S/R

    Returns columns matching _EMPTY_FIB50: bar_idx, side, fib_50, fib_lo, fib_hi,
    pivot_low, pivot_high, pivot_low_bar, pivot_high_bar, zigzag_n, deviation_pct,
    sr_count, divergence.
    """
    if candles is None or len(candles) < 4:
        return _EMPTY_FIB50.copy()

    highs  = candles["high"].values.astype(np.float64)
    lows   = candles["low"].values.astype(np.float64)
    closes = candles["close"].values.astype(np.float64)
    opens  = candles["open"].values.astype(np.float64)
    n      = len(candles)
    bull   = closes > opens
    bear   = closes < opens

    zigzag = _build_zigzag(highs, lows, n, deviation_pct)
    if len(zigzag) < 2:
        return _EMPTY_FIB50.copy()

    signals: List[dict] = []
    zz_n      = len(zigzag)
    zz_cursor = 0
    last_h: Optional[Tuple[int, float]] = None
    last_l: Optional[Tuple[int, float]] = None
    prev_h: Optional[Tuple[int, float]] = None
    prev_l: Optional[Tuple[int, float]] = None
    # 8-tuple: (fib50, fib50_lo, fib50_hi, pivot_low, pivot_high, l_bar, h_bar, sr_count)
    current_long_fib50:  Optional[Tuple] = None
    current_short_fib50: Optional[Tuple] = None
    last_long_50_fired:  Optional[Tuple] = None
    last_short_50_fired: Optional[Tuple] = None
    long_min_low:   float = float("inf")
    short_max_high: float = 0.0

    all_prior_h_pivots: List[float] = []   # H-pivot prices (former resistance candidates)
    all_prior_l_pivots: List[float] = []   # L-pivot prices (former support candidates)

    for i in range(2, n):
        while zz_cursor < zz_n and zigzag[zz_cursor][0] < i:
            ev_idx, ev_price, ev_type, _confirm = zigzag[zz_cursor]
            if ev_type == "H":
                if last_l is not None:
                    span = ev_price - last_l[1]
                    if span >= last_l[1] * deviation_pct / 100.0:
                        fib50    = ev_price - FIB50_PCT * span
                        fib50_lo = fib50 - FIB50_BAND * span
                        fib50_hi = fib50 + FIB50_BAND * span
                        all_prior = all_prior_h_pivots + all_prior_l_pivots
                        sr_count = sum(
                            1 for p in all_prior
                            if fib50 > 0 and abs(p - fib50) / fib50 <= SR_TOUCH_TOL
                        )
                        # Flip: former resistance (H pivots) now becoming support
                        sr_flip = any(
                            fib50 > 0 and abs(p - fib50) / fib50 <= SR_TOUCH_TOL
                            for p in all_prior_h_pivots
                        )
                        current_long_fib50 = (
                            fib50, fib50_lo, fib50_hi,
                            last_l[1], ev_price, last_l[0], ev_idx, sr_count, sr_flip,
                        )
                        long_min_low = float("inf")
                all_prior_h_pivots.append(ev_price)
                prev_h = last_h
                last_h = (ev_idx, ev_price)
            else:  # "L"
                if last_h is not None:
                    span = last_h[1] - ev_price
                    if span >= ev_price * deviation_pct / 100.0:
                        fib50    = ev_price + FIB50_PCT * span
                        fib50_lo = fib50 - FIB50_BAND * span
                        fib50_hi = fib50 + FIB50_BAND * span
                        all_prior = all_prior_h_pivots + all_prior_l_pivots
                        sr_count = sum(
                            1 for p in all_prior
                            if fib50 > 0 and abs(p - fib50) / fib50 <= SR_TOUCH_TOL
                        )
                        # Flip: former support (L pivots) now becoming resistance
                        sr_flip = any(
                            fib50 > 0 and abs(p - fib50) / fib50 <= SR_TOUCH_TOL
                            for p in all_prior_l_pivots
                        )
                        current_short_fib50 = (
                            fib50, fib50_lo, fib50_hi,
                            ev_price, last_h[1], ev_idx, last_h[0], sr_count, sr_flip,
                        )
                        short_max_high = 0.0
                all_prior_l_pivots.append(ev_price)
                prev_l = last_l
                last_l = (ev_idx, ev_price)
            zz_cursor += 1

        bh = highs[i]; bl = lows[i]

        if current_long_fib50 is not None:
            if bl < long_min_low:
                long_min_low = bl
        if current_short_fib50 is not None:
            if bh > short_max_high:
                short_max_high = bh

        # Long: bear → bull → bull at 50% SR
        if (bull[i] and bull[i - 1] and bear[i - 2]
                and current_long_fib50 is not None
                and current_long_fib50 != last_long_50_fired):
            fib50, flo, fhi, pl, ph, l_bar, h_bar, sr_count, sr_flip = current_long_fib50
            swing_span = ph - pl
            if (bl <= fhi and bh >= flo
                    and sr_count >= SR_MIN_TOUCHES
                    and long_min_low >= ph - 0.90 * swing_span):
                div = _check_divergence(
                    l_bar, prev_l[0] if prev_l else None,
                    pl,    prev_l[1] if prev_l else None,
                    True, indicators,
                ) if indicators else ""
                signals.append({
                    "bar_idx":        i,
                    "side":           "long",
                    "fib_50":         fib50,
                    "fib_lo":         flo,
                    "fib_hi":         fhi,
                    "pivot_low":      pl,
                    "pivot_high":     ph,
                    "pivot_low_bar":  l_bar,
                    "pivot_high_bar": h_bar,
                    "zigzag_n":       zigzag_n,
                    "deviation_pct":  deviation_pct,
                    "sr_count":       sr_count,
                    "sr_strength":    _sr_strength(sr_count),
                    "sr_flip":        sr_flip,
                    "divergence":     div,
                })
                last_long_50_fired = current_long_fib50

        # Short: bull → bear → bear at 50% SR
        if (bear[i] and bear[i - 1] and bull[i - 2]
                and current_short_fib50 is not None
                and current_short_fib50 != last_short_50_fired):
            fib50, flo, fhi, pl, ph, l_bar, h_bar, sr_count, sr_flip = current_short_fib50
            swing_span = ph - pl
            if (bl <= fhi and bh >= flo
                    and sr_count >= SR_MIN_TOUCHES
                    and short_max_high <= pl + 0.90 * swing_span):
                div = _check_divergence(
                    h_bar, prev_h[0] if prev_h else None,
                    ph,    prev_h[1] if prev_h else None,
                    False, indicators,
                ) if indicators else ""
                signals.append({
                    "bar_idx":        i,
                    "side":           "short",
                    "fib_50":         fib50,
                    "fib_lo":         flo,
                    "fib_hi":         fhi,
                    "pivot_low":      pl,
                    "pivot_high":     ph,
                    "pivot_low_bar":  l_bar,
                    "pivot_high_bar": h_bar,
                    "zigzag_n":       zigzag_n,
                    "deviation_pct":  deviation_pct,
                    "sr_count":       sr_count,
                    "sr_strength":    _sr_strength(sr_count),
                    "sr_flip":        sr_flip,
                    "divergence":     div,
                })
                last_short_50_fired = current_short_fib50

    if not signals:
        return _EMPTY_FIB50.copy()
    return pd.DataFrame(signals)


def compute_fib50_sr_signals_multi(
    candles: pd.DataFrame,
    zigzag_n: int = ZIGZAG_N,
    deviation_levels: List[float] = None,
    indicators: Optional[Dict[str, np.ndarray]] = None,
) -> pd.DataFrame:
    """Run compute_fib50_sr_signals for each deviation level; keep highest
    deviation_pct per (bar_idx, side)."""
    if deviation_levels is None:
        deviation_levels = DEVIATION_LEVELS
    frames = []
    for dev in deviation_levels:
        df = compute_fib50_sr_signals(
            candles, zigzag_n=zigzag_n, deviation_pct=dev,
            indicators=indicators,
        )
        if not df.empty:
            frames.append(df)
    if not frames:
        return _EMPTY_FIB50.copy()
    all_sigs = pd.concat(frames, ignore_index=True)
    all_sigs = all_sigs.sort_values("deviation_pct", ascending=False)
    best = all_sigs.drop_duplicates(subset=["bar_idx", "side"], keep="first")
    return best.sort_values("bar_idx").reset_index(drop=True)


def compute_divergence_pivots_multi(
    candles: pd.DataFrame,
    zigzag_n: int = ZIGZAG_N,
    deviation_levels: List[float] = None,
    indicators: Optional[Dict[str, np.ndarray]] = None,
) -> pd.DataFrame:
    """Run compute_divergence_pivots for each deviation level; keep highest
    deviation_pct per (bar_idx, side)."""
    if deviation_levels is None:
        deviation_levels = DEVIATION_LEVELS
    if not indicators:
        return _EMPTY_DIV.copy()
    frames = []
    for dev in deviation_levels:
        df = compute_divergence_pivots(
            candles, zigzag_n=zigzag_n, deviation_pct=dev,
            indicators=indicators,
        )
        if not df.empty:
            frames.append(df)
    if not frames:
        return _EMPTY_DIV.copy()
    all_divs = pd.concat(frames, ignore_index=True)
    # Aggregate per (bar_idx, side): keep ONE triangle per pivot but record every
    # zigzag scale at which it diverged ("1/3/10") and the union of channels.
    grp = all_divs.groupby(["bar_idx", "side"])
    dev_list = grp["deviation_pct"].apply(
        lambda s: "/".join(_fmt_dev(d) for d in sorted(s.unique()))
    )
    chan_union = grp["divergence"].apply(
        lambda s: ",".join(sorted({c for x in s for c in str(x).split(",") if c}))
    )
    # Representative row (highest deviation) carries price / confirm_bar / prev pivot.
    best = (all_divs.sort_values("deviation_pct", ascending=False)
            .drop_duplicates(subset=["bar_idx", "side"], keep="first")
            .set_index(["bar_idx", "side"]))
    best["deviation_pcts"] = dev_list
    best["divergence"]     = chan_union
    return best.reset_index().sort_values("bar_idx").reset_index(drop=True)

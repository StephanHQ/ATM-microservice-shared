# services/finplot_service/common/stats.py
#
# REWRITE: Polars-based stats engine (replaces pandas implementation).
#
# WHY POLARS:
#   - 5-30x faster groupby/aggregation vs pandas (columnar + SIMD)
#   - Zero-copy conversion from pandas (both use Arrow under the hood)
#   - Expressive API: .group_by().agg() chains replace verbose pandas
#   - Lazy evaluation: .lazy().collect() fuses operations
#
# INTERFACE: All public functions accept pandas DataFrames (from data.py)
# and return pandas DataFrames (for Qt table widgets). Conversion at
# boundary is near-free thanks to Arrow.
#
# NEW STATS (2025-04-15):
#   - price_range_stats:    market context (high/low/% move during test)
#   - profile_win_rates:    per-profile (scalp/daytrade/htf_runner) breakdown
#   - r_multiple_stats:     actual reward captured vs risk taken
#   - entry_to_mfe_timing:  how quickly does price reach MFE
#
# REFACTOR (2025-04-16):
#   - trade_level_stats: accepts summary_row dict from backtester DB,
#     returns immediately if present (O(1) vs O(n) polars groupby).
#   - tp_decomposition: accepts completed_trades and uses pre-computed
#     tp1_pnl/tp2_pnl/sl_pnl columns when available.
#
# FIXES (2025-04-16):
#   - (A) return_pct: inverse-aware formula matching Rust.
#   - (B) Explicit contract_type parameter replaces price heuristic.
#   - (C) per_label_stats PF uses dollar PnL.
#   - (D) Breakeven (pnl == 0) is neutral, not a loss.
#
# FIXES (2025-04-17):
#   - (I) _is_tp_signal: catch "take_profit" exit reason strings.
#   - (J) _aggregate_to_round_trips: inverse return_pct uses entry/exit
#         prices instead of pnl/qty*100 (which equals pnl when qty=100).
#   - (K) per_label_stats: fast path from completed_trades uses Rust's
#         pre-computed return_pct and tp1_hit, fixing both pct==usd and
#         tp1==0 bugs.

from __future__ import annotations

import polars as pl
import numpy as np
import pandas as pd
from typing import List, Dict, Any, Optional

# ══════════════════════════════════════════════════════════════════════
# Conversion helpers
# ══════════════════════════════════════════════════════════════════════

def _to_pl(df: pd.DataFrame) -> pl.DataFrame:
    if df is None or df.empty:
        return pl.DataFrame()
    try:
        return pl.from_pandas(df)
    except Exception:
        return pl.from_pandas(df.astype({c: str for c in df.select_dtypes(include=["object"]).columns}))

def _to_pd(df: pl.DataFrame) -> pd.DataFrame:
    if df is None or df.is_empty():
        return pd.DataFrame()
    return df.to_pandas()

# ══════════════════════════════════════════════════════════════════════
# Internal helpers
# ══════════════════════════════════════════════════════════════════════

def _has_col(df: pl.DataFrame, col: str) -> bool:
    return col in df.columns and not df.is_empty()

def _safe_f64(df: pl.DataFrame, col: str) -> pl.Expr:
    return pl.col(col).cast(pl.Float64, strict=False).fill_null(0.0)

def _extract_entry_label(label: str) -> str:
    if not label:
        return "(unlabeled)"
    label = label.strip()
    if not label:
        return "(unlabeled)"
    return label.split(" | ", 1)[1] if " | " in label else label

def _is_exit_signal(s: str) -> bool:
    s = s.lower().strip()
    return any(k in s for k in ("exit", "_tp", "_sl", "stop_loss", "auto_close"))

# FIX (I): Added "take_profit" matching.  The backtester produces
# signal="long_exit_take_profit" for generic TP exits (side contains
# "tp" but not "tp1"/"tp2"/"tp3").  The old check for "_exit_tp"
# failed because the string is "_exit_take_profit".
def _is_tp_signal(s: str) -> bool:
    s = s.lower().strip()
    return "_exit_tp" in s or "exit_tp" in s or "take_profit" in s

def _is_sl_signal(s: str) -> bool:
    s = s.lower().strip()
    return "stop_loss" in s or "_exit_sl" in s or "exit_sl" in s

def _is_entry_signal(s: str) -> bool:
    s = s.lower().strip()
    return s == "entry" or "enter" in s

def _detect_contract_type(df: pl.DataFrame, contract_type: Optional[str] = None) -> str:
    if contract_type and contract_type.lower() in ("inverse", "linear"):
        return contract_type.lower()
    if "contract_type" in df.columns:
        vals = df.select(pl.col("contract_type").drop_nulls().first())
        if not vals.is_empty():
            v = vals.item()
            if v and str(v).lower() in ("inverse", "linear"):
                return str(v).lower()
    return "inverse"


def completed_trades_from_signals(
    signals: pd.DataFrame,
    contract_type: str = "inverse",
    qty: float = 100.0,
) -> pd.DataFrame:
    """Reconstruct per-trade completed_trades from an entry/exit signal stream.

    Pairs long_enter↔long_exit_* and short_enter↔short_exit_* signals
    sequentially (valid for single-position strategies like CCTR).
    Returns a DataFrame with columns expected by per_label_stats fast path:
      realized_pnl, return_pct, signal_label, tp1_hit
    """
    if signals is None or signals.empty:
        return pd.DataFrame()
    required = {"ts", "side", "price", "signal_label"}
    if not required.issubset(signals.columns):
        return pd.DataFrame()

    df = signals.copy()
    df = df.sort_values("ts").reset_index(drop=True)

    entries = df[df["side"].isin(["long_enter", "short_enter"])].reset_index(drop=True)
    exits   = df[df["side"].str.contains("exit", case=False, na=False)].reset_index(drop=True)

    n = min(len(entries), len(exits))
    if n == 0:
        return pd.DataFrame()

    rows = []
    for i in range(n):
        entry = entries.iloc[i]
        exit_ = exits.iloc[i]
        ep = float(entry["price"])
        xp = float(exit_["price"])
        if ep <= 0 or xp <= 0:
            continue
        is_long = entry["side"] == "long_enter"
        if contract_type == "inverse":
            if is_long:
                pnl_btc = qty * (1.0 / ep - 1.0 / xp)
                ret_pct = (1.0 - ep / xp) * 100.0
            else:
                pnl_btc = qty * (1.0 / xp - 1.0 / ep)
                ret_pct = (ep / xp - 1.0) * 100.0
            pnl_usd = pnl_btc * xp
        else:
            # linear: pnl = qty * (exit - entry) * (1 if long else -1)
            pnl_usd = qty * (xp - ep) * (1.0 if is_long else -1.0)
            entry_cost = qty * ep
            ret_pct = (pnl_usd / entry_cost * 100.0) if entry_cost > 0 else 0.0
        # Extract MAE from the exit signal's extra JSON — the backtest writes
        # {"mae": <usd>, "mfe": <usd>, ...} on exits, giving a real risk unit for R-multiples.
        try:
            import json as _json
            exit_extra = _json.loads(str(exit_.get("extra", "{}")))
        except Exception:
            exit_extra = {}
        rows.append({
            "realized_pnl": pnl_usd,
            "return_pct":   ret_pct,
            "signal_label": str(entry.get("signal_label", "")),
            "tp1_hit":      bool(_is_tp_signal(str(exit_["side"]))),
            "entry_price":  ep,
            "qty":          qty,
            "mae_abs":      abs(float(exit_extra.get("mae", 0.0))),
        })

    return pd.DataFrame(rows)


# ══════════════════════════════════════════════════════════════════════
# Round-trip grouping: collapse legs → 1 row per trade
# ══════════════════════════════════════════════════════════════════════

def _get_rt_col(df: pl.DataFrame) -> str:
    if _has_col(df, "round_trip_id"):
        non_null = df.select(pl.col("round_trip_id").is_not_null().sum()).item()
        if non_null > 0:
            return "round_trip_id"
    if _has_col(df, "trade_id"):
        return "_rt_derived"
    return ""

def _add_rt_col(df: pl.DataFrame) -> pl.DataFrame:
    rt = _get_rt_col(df)
    if rt == "_rt_derived" and "_rt_derived" not in df.columns:
        df = df.with_columns(
            pl.col("trade_id").str.replace(r"_\d+$", "").alias("_rt_derived")
        )
    return df

def _aggregate_to_round_trips(
    lf: pl.LazyFrame,
    rt_col: str,
    contract_type: str = "inverse",
) -> pl.LazyFrame:
    schema_names = lf.collect_schema().names()
    pnl_col = "net_pnl" if "net_pnl" in schema_names else "realized_pnl"
    is_inverse = (contract_type == "inverse")

    agg_exprs = [
        pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).sum().alias("pnl"),
        pl.col("ts").max().alias("ts"),
        pl.col("entry_price").cast(pl.Float64, strict=False).fill_null(0.0).first().alias("entry_price"),
        pl.col("qty").cast(pl.Float64, strict=False).fill_null(0.0).first().alias("qty"),
    ]
    if "signal_label" in schema_names:
        agg_exprs.append(pl.col("signal_label").first().alias("signal_label"))
    else:
        agg_exprs.append(pl.lit("").alias("signal_label"))

    if "price" in schema_names:
        agg_exprs.append(
            pl.col("price").cast(pl.Float64, strict=False).fill_null(0.0).last().alias("exit_price")
        )

    result = lf.group_by(rt_col).agg(agg_exprs)

    if is_inverse:
        result = result.with_columns(
            pl.col("qty").clip(lower_bound=1e-12).alias("notional")
        )
    else:
        result = result.with_columns(
            (pl.col("entry_price") * pl.col("qty")).clip(lower_bound=1e-12).alias("notional")
        )

    collected_schema = result.collect_schema().names()
    result = result.with_columns(
        (pl.col("pnl") / pl.col("notional") * 100.0).alias("return_pct")
    )

    # FIX (J): For inverse contracts with default qty=100, the formula
    # pnl_usd / 100 * 100 = pnl_usd (the 100s cancel), making
    # return_pct numerically equal to pnl_usd.
    # Use entry/exit price ratio instead (matches Rust's return_pct):
    #   inverse long:  return = (1 − entry/exit) × 100
    #   inverse short: return = (entry/exit − 1) × 100
    # We don't track side in the aggregate, so we use sign(pnl) to
    # determine direction.
    if is_inverse and "exit_price" in collected_schema and "entry_price" in collected_schema:
        result = result.with_columns(
            pl.when(
                (pl.col("entry_price") > 0) & (pl.col("exit_price") > 0)
            )
            .then(
                (1.0 - pl.col("entry_price") / pl.col("exit_price")) * 100.0
                * pl.when(pl.col("pnl") >= 0).then(1.0).otherwise(-1.0)
            )
            .otherwise(pl.col("return_pct"))
            .alias("return_pct")
        )

    return result

# ══════════════════════════════════════════════════════════════════════
# 1. equity_from_trades — uses ALL legs for correct cash flow
# ══════════════════════════════════════════════════════════════════════

def equity_from_trades(
    trades: pd.DataFrame,
    initial_equity: float = 10_000.0,
    start_ts=None,
    end_ts=None,
) -> pd.DataFrame:
    if trades is None or trades.empty:
        if start_ts is not None and end_ts is not None:
            return pd.DataFrame([
                {"ts": pd.to_datetime(start_ts), "equity": initial_equity, "drawdown": 0.0},
                {"ts": pd.to_datetime(end_ts), "equity": initial_equity, "drawdown": 0.0},
            ])
        return pd.DataFrame(columns=["ts", "equity", "drawdown"])

    if "net_pnl" in trades.columns:
        pnl_col = "net_pnl"
    elif "realized_pnl" in trades.columns:
        pnl_col = "realized_pnl"
    else:
        if start_ts is not None and end_ts is not None:
            return pd.DataFrame([
                {"ts": pd.to_datetime(start_ts), "equity": initial_equity, "drawdown": 0.0},
                {"ts": pd.to_datetime(end_ts), "equity": initial_equity, "drawdown": 0.0},
            ])
        return pd.DataFrame(columns=["ts", "equity", "drawdown"])

    lf = _to_pl(trades).lazy()

    eq = (
        lf.select([
            pl.col("ts"),
            pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).alias("rpnl"),
        ])
        .sort("ts")
        .with_columns(
            (pl.col("rpnl").cum_sum() + initial_equity).alias("equity"),
        )
        .with_columns(
            (pl.col("equity").cum_max() - pl.col("equity")).alias("drawdown"),
        )
        .select(["ts", "equity", "drawdown"])
        .collect()
    )

    result = _to_pd(eq)

    if start_ts is not None and not result.empty:
        start_dt = pd.to_datetime(start_ts)
        if start_dt < result["ts"].min():
            pad = pd.DataFrame([{"ts": start_dt, "equity": initial_equity, "drawdown": 0.0}])
            result = pd.concat([pad, result], ignore_index=True)
    if end_ts is not None and not result.empty:
        end_dt = pd.to_datetime(end_ts)
        if end_dt > result["ts"].max():
            pad = pd.DataFrame([{
                "ts": end_dt,
                "equity": result.iloc[-1]["equity"],
                "drawdown": result.iloc[-1]["drawdown"],
            }])
            result = pd.concat([result, pad], ignore_index=True)

    return result


def _compute_sortino(completed_trades: Optional[pd.DataFrame]) -> float:
    if completed_trades is None or completed_trades.empty:
        return 0.0
    if "return_pct" not in completed_trades.columns:
        return 0.0
    ct = _to_pl(completed_trades).select(
        pl.col("return_pct").cast(pl.Float64, strict=False).fill_null(0.0).alias("ret")
    )
    mean_ret = ct.select(pl.col("ret").mean()).item() or 0.0
    downside_df = ct.filter(pl.col("ret") < 0)
    if downside_df.is_empty():
        return 0.0
    downside = downside_df.select(pl.col("ret").std()).item() or 0.0
    return float(mean_ret / downside) if downside > 0.0 else 0.0


def _compute_r_squared(trades: Optional[pd.DataFrame]) -> float:
    eq = equity_from_trades(trades)
    if eq.empty or "equity" not in eq.columns or len(eq) < 3:
        return 0.0
    y = eq["equity"].to_numpy(dtype=float)
    x = np.arange(len(y), dtype=float)
    coeffs = np.polyfit(x, y, 1)
    predicted = np.polyval(coeffs, x)
    ss_res = float(np.sum((y - predicted) ** 2))
    ss_tot = float(np.sum((y - y.mean()) ** 2))
    if ss_tot == 0.0:
        return 0.0
    return float(np.clip(1.0 - ss_res / ss_tot, 0.0, 1.0))


# ══════════════════════════════════════════════════════════════════════
# 2. trade_level_stats — prefers backtester summary, then completed_trades
#
# REFACTOR: Accepts summary_row dict. When present, returns it
# directly (O(1)) instead of recomputing from trades (O(n)).
# ══════════════════════════════════════════════════════════════════════

def trade_level_stats(
    trades: pd.DataFrame,
    completed_trades: pd.DataFrame = None,
    contract_type: Optional[str] = None,
    summary_row: Optional[dict] = None,
) -> dict:
    zero = dict(
        n_trades=0, win_rate=0.0, profit_factor=0.0, pnl_total=0.0,
        max_dd=0.0, avg_win=0.0, avg_loss=0.0, avg_win_pct=0.0, avg_loss_pct=0.0,
        sortino=0.0, r_squared=0.0,
    )

    # ── Fast path: use pre-computed backtester summary ──────────────
    # Only use when completed_trades is unavailable. The summary covers the
    # full backtest lifetime, while completed_trades is date-range filtered
    # to match what the user is currently viewing; if both are present,
    # computing from completed_trades gives consistent, in-view stats.
    _ct_available = completed_trades is not None and not completed_trades.empty
    if summary_row and summary_row.get("n_trades", 0) > 0 and not _ct_available:
        s = summary_row
        n = int(s["n_trades"])
        wr = float(s.get("hit_rate", 0))
        # hit_rate from backtester is already 0-100 range
        if wr > 1.0:
            wr = wr / 100.0
        return dict(
            n_trades=n,
            win_rate=wr,
            profit_factor=min(float(s.get("profit_factor", 0) or 0), 999.0),
            pnl_total=float(s.get("pnl_total", 0)),
            max_dd=float(s.get("max_dd", 0)),
            max_dd_pct=float(s.get("max_dd_pct", 0)),
            avg_win=float(s.get("avg_win", 0)),
            avg_loss=float(s.get("avg_loss", 0)),
            avg_win_pct=0.0,  # not stored in summary table
            avg_loss_pct=0.0,
            total_fees=float(s.get("total_fees", 0)),
            avg_bars_held=float(s.get("avg_hold_bars", 0)),
            avg_mfe_pct=float(s.get("avg_mfe_pct", 0)),
            avg_mae_pct=float(s.get("avg_mae_pct", 0)),
            n_scalp=int(s.get("n_scalp", 0)),
            n_daytrade=int(s.get("n_daytrade", 0)),
            n_htf_runner=int(s.get("n_htf_runner", 0)),
            contract_type=str(s.get("contract_type", "")),
            conflict_rule=str(s.get("conflict_rule", "")),
            sortino=_compute_sortino(completed_trades),
            r_squared=_compute_r_squared(trades),
        )

    # ── Prefer completed_trades ──────────────────────────────────────
    if completed_trades is not None and not completed_trades.empty:
        ct = _to_pl(completed_trades).lazy()
        pnl_col = "realized_pnl" if "realized_pnl" in completed_trades.columns else "net_pnl"

        ct = ct.with_columns([
            pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).alias("pnl"),
        ])

        if "return_pct" in completed_trades.columns:
            ct = ct.with_columns(
                pl.col("return_pct").cast(pl.Float64, strict=False).fill_null(0.0)
            )
        else:
            ct = ct.with_columns(pl.lit(0.0).alias("return_pct"))

        stats = (
            ct.select([
                pl.len().alias("n"),
                (pl.col("pnl") > 0).sum().alias("nw"),
                (pl.col("pnl") < 0).sum().alias("nl"),
                pl.col("pnl").sum().alias("total_pnl"),
                pl.col("pnl").filter(pl.col("pnl") > 0).sum().alias("gross_profit"),
                pl.col("pnl").filter(pl.col("pnl") < 0).abs().sum().alias("gross_loss"),
                pl.col("pnl").filter(pl.col("pnl") > 0).mean().alias("avg_win"),
                pl.col("pnl").filter(pl.col("pnl") < 0).mean().alias("avg_loss"),
                pl.col("return_pct").filter(pl.col("pnl") > 0).mean().alias("avg_win_pct"),
                pl.col("return_pct").filter(pl.col("pnl") < 0).mean().alias("avg_loss_pct"),
            ])
            .collect()
        )

        r = stats.row(0, named=True)
        n = r["n"]
        if n == 0:
            return zero

        gp = r["gross_profit"] or 0.0
        gl = r["gross_loss"] or 0.0
        pf = (gp / gl) if gl > 0 else (999.0 if gp > 0 else 0.0)

        eq = equity_from_trades(trades) if trades is not None and not trades.empty else pd.DataFrame(columns=["drawdown"])
        max_dd = float(eq["drawdown"].max()) if not eq.empty and "drawdown" in eq.columns else 0.0

        return dict(
            n_trades=int(n),
            win_rate=float((r["nw"] or 0) / n),
            profit_factor=float(pf),
            pnl_total=float(r["total_pnl"] or 0),
            max_dd=max_dd,
            avg_win=float(r["avg_win"] or 0),
            avg_loss=float(r["avg_loss"] or 0),
            avg_win_pct=float(r["avg_win_pct"] or 0),
            avg_loss_pct=float(r["avg_loss_pct"] or 0),
            sortino=_compute_sortino(completed_trades),
            r_squared=_compute_r_squared(trades),
        )

    # ── Fallback: aggregate legs into round trips ────────────────────
    if trades is None or trades.empty:
        return zero

    pldf = _to_pl(trades)
    pldf = _add_rt_col(pldf)
    rt_col = _get_rt_col(pldf)
    if not rt_col:
        return zero

    ct_type = _detect_contract_type(pldf, contract_type)

    rt = _aggregate_to_round_trips(pldf.lazy(), rt_col, contract_type=ct_type).collect()
    if rt.is_empty():
        return zero

    n = rt.height
    stats = rt.select([
        (pl.col("pnl") > 0).sum().alias("nw"),
        pl.col("pnl").sum().alias("total_pnl"),
        pl.col("pnl").filter(pl.col("pnl") > 0).sum().alias("gp"),
        pl.col("pnl").filter(pl.col("pnl") < 0).abs().sum().alias("gl"),
        pl.col("pnl").filter(pl.col("pnl") > 0).mean().alias("avg_win"),
        pl.col("pnl").filter(pl.col("pnl") < 0).mean().alias("avg_loss"),
        pl.col("return_pct").filter(pl.col("pnl") > 0).mean().alias("avg_win_pct"),
        pl.col("return_pct").filter(pl.col("pnl") < 0).mean().alias("avg_loss_pct"),
    ]).row(0, named=True)

    gp = stats["gp"] or 0.0
    gl = stats["gl"] or 0.0
    pf = (gp / gl) if gl > 0 else (999.0 if gp > 0 else 0.0)

    eq = equity_from_trades(trades)
    max_dd = float(eq["drawdown"].max()) if not eq.empty else 0.0

    return dict(
        n_trades=int(n),
        win_rate=float((stats["nw"] or 0) / n),
        profit_factor=float(pf),
        pnl_total=float(stats["total_pnl"] or 0),
        max_dd=max_dd,
        avg_win=float(stats["avg_win"] or 0),
        avg_loss=float(stats["avg_loss"] or 0),
        avg_win_pct=float(stats["avg_win_pct"] or 0),
        avg_loss_pct=float(stats["avg_loss_pct"] or 0),
        sortino=_compute_sortino(completed_trades),
        r_squared=_compute_r_squared(trades),
    )

# ══════════════════════════════════════════════════════════════════════
# 3. per_label_stats — full attribution by entry reason
#
# FIX (K): Fast path from completed_trades.  When the Rust backtester
# has written completed_trades with return_pct and tp1_hit, we use
# those directly instead of re-aggregating from legs.  This fixes:
#   - total_pnl_pct == total_pnl_usd (inverse qty=100 cancellation)
#   - tp1_hit always 0 (signal string detection missed "take_profit")
# ══════════════════════════════════════════════════════════════════════

def per_label_stats(
    trades: pd.DataFrame,
    completed_trades: pd.DataFrame = None,
    contract_type: Optional[str] = None,
) -> pd.DataFrame:
    empty = pd.DataFrame(columns=[
        "label", "trades", "wins", "win_pct", "tp1_pct", "avg_tp1_pct",
        "pf", "avg_win_pct", "avg_loss_pct", "avg_runup_pct",
        "total_pnl_pct", "total_pnl_usd",
    ])

    # ── Fast path: use completed_trades (has correct return_pct + tp1_hit) ──
    # The Rust backtester computes inverse-aware return_pct via
    #   (1 − entry/exit) × 100   (different from pnl_usd/qty×100)
    # and catches both "tp1" and "take_profit" in tp1_hit via
    #   is_tp1(reason) = reason == "tp1" || reason == "take_profit"
    if completed_trades is not None and not completed_trades.empty:
        ct = _to_pl(completed_trades)
        pnl_col = "realized_pnl" if "realized_pnl" in ct.columns else "net_pnl"
        has_essentials = pnl_col in ct.columns and "return_pct" in ct.columns

        if has_essentials:
            ct = ct.with_columns([
                pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).alias("pnl"),
                pl.col("return_pct").cast(pl.Float64, strict=False).fill_null(0.0),
            ])

            if "signal_label" in ct.columns:
                ct = ct.with_columns(
                    pl.col("signal_label").fill_null("").map_elements(
                        _extract_entry_label, return_dtype=pl.Utf8
                    ).alias("label")
                )
            else:
                ct = ct.with_columns(pl.lit("(unlabeled)").alias("label"))

            if "tp1_hit" in ct.columns:
                ct = ct.with_columns(
                    pl.col("tp1_hit").cast(pl.Boolean, strict=False).fill_null(False)
                )
            else:
                ct = ct.with_columns(pl.lit(False).alias("tp1_hit"))

            if "mfe_pct" in ct.columns:
                ct = ct.with_columns(
                    pl.col("mfe_pct").cast(pl.Float64, strict=False).fill_null(0.0)
                    .alias("mfe_scaled")
                )
            else:
                ct = ct.with_columns(pl.lit(0.0).alias("mfe_scaled"))

            fast_rows = []
            for label_val, grp in ct.group_by("label"):
                label_str = label_val[0] if isinstance(label_val, tuple) else str(label_val)
                n = grp.height
                if n == 0:
                    continue

                w_mask = grp["pnl"] > 0
                l_mask = grp["pnl"] < 0
                nw = int(w_mask.sum())
                nl = int(l_mask.sum())
                n_tp1 = int(grp["tp1_hit"].sum())

                total_pnl_usd = float(grp["pnl"].sum())
                gp_usd = float(grp.filter(w_mask)["pnl"].sum()) if nw else 0.0
                gl_usd = float(grp.filter(l_mask)["pnl"].abs().sum()) if nl else 0.0
                pf = (gp_usd / gl_usd) if gl_usd > 0 else (999.0 if gp_usd > 0 else 0.0)

                avg_win_pct = float(grp.filter(w_mask)["return_pct"].mean()) if nw else 0.0
                avg_loss_pct = float(grp.filter(l_mask)["return_pct"].mean()) if nl else 0.0

                # Total PnL %: mean return per trade for this label
                # (using Rust's inverse-correct return_pct, not pnl/qty*100)
                total_pnl_pct = float(grp["return_pct"].mean()) if n > 0 else 0.0

                fast_rows.append({
                    "label": label_str,
                    "trades": n,
                    "wins": nw,
                    "win_pct": (nw / n * 100) if n else 0.0,
                    "tp1_pct": (n_tp1 / n * 100) if n else 0.0,
                    "avg_tp1_pct": float(grp.filter(pl.col("tp1_hit"))["return_pct"].mean()) if n_tp1 > 0 else 0.0,
                    "pf": pf,
                    "avg_win_pct": avg_win_pct,
                    "avg_loss_pct": avg_loss_pct,
                    "avg_runup_pct": float(grp["mfe_scaled"].mean()),
                    "total_pnl_pct": total_pnl_pct,
                    "total_pnl_usd": total_pnl_usd,
                })

            if fast_rows:
                return (
                    pl.DataFrame(fast_rows)
                    .sort("total_pnl_pct", descending=True)
                    .to_pandas()
                )

    # ── Fallback: aggregate from legs (original code) ────────────────
    if trades is None or trades.empty:
        return empty

    pldf = _to_pl(trades)
    if "realized_pnl" not in pldf.columns:
        return empty

    pldf = _add_rt_col(pldf)
    rt_col = _get_rt_col(pldf)
    if not rt_col:
        return empty

    ct_type = _detect_contract_type(pldf, contract_type)

    pnl_col = "net_pnl" if "net_pnl" in pldf.columns else "realized_pnl"

    # ── TP1 detection per round trip ──
    has_signal = "signal" in pldf.columns
    if has_signal:
        tp1_by_rt = (
            pldf.lazy()
            .with_columns(
                pl.col("signal").fill_null("").map_elements(_is_tp_signal, return_dtype=pl.Boolean).alias("_is_tp")
            )
            .group_by(rt_col)
            .agg(pl.col("_is_tp").any().alias("hit_tp1"))
            .collect()
        )
    else:
        tp1_by_rt = pl.DataFrame({rt_col: pldf[rt_col].unique(), "hit_tp1": [False] * pldf[rt_col].n_unique()})

    # ── MFE from completed_trades ──
    mfe_by_label: Dict[str, float] = {}
    if completed_trades is not None and not completed_trades.empty:
        ct = _to_pl(completed_trades)
        if "signal_label" in ct.columns and "mfe_pct" in ct.columns:
            mfe_agg = (
                ct.lazy()
                .with_columns([
                    pl.col("mfe_pct").cast(pl.Float64, strict=False).fill_null(0.0),
                    pl.col("signal_label").fill_null("").map_elements(_extract_entry_label, return_dtype=pl.Utf8).alias("_label"),
                ])
                .group_by("_label")
                .agg(pl.col("mfe_pct").mean().alias("avg_mfe"))
                .collect()
            )
            for row in mfe_agg.iter_rows(named=True):
                mfe_by_label[row["_label"]] = row["avg_mfe"]

    # ── Aggregate legs into round trips ──
    rt = _aggregate_to_round_trips(pldf.lazy(), rt_col, contract_type=ct_type).collect()
    if rt.is_empty():
        return empty

    rt = rt.with_columns(
        pl.col("signal_label").fill_null("").map_elements(_extract_entry_label, return_dtype=pl.Utf8).alias("label")
    )

    rt = rt.join(tp1_by_rt, on=rt_col, how="left").with_columns(
        pl.col("hit_tp1").fill_null(False)
    )

    # ── Group by label ──
    result_rows = []
    for label, grp in rt.group_by("label"):
        label_str = label[0] if isinstance(label, tuple) else str(label)
        n = grp.height
        if n == 0:
            continue

        w_mask = grp["pnl"] > 0
        l_mask = grp["pnl"] < 0
        nw = int(w_mask.sum())
        nl = int(l_mask.sum())
        n_tp1 = int(grp["hit_tp1"].sum())

        total_pnl_usd = float(grp["pnl"].sum())

        # FIX (J cont.): Use mean of per-trade return_pct (which is now
        # inverse-correct from _aggregate_to_round_trips) instead of
        # pnl/notional*100 (which equals pnl when inverse qty=100).
        total_pnl_pct = float(grp["return_pct"].mean()) if n > 0 else 0.0

        gp_usd = float(grp.filter(w_mask)["pnl"].sum()) if nw else 0.0
        gl_usd = float(grp.filter(l_mask)["pnl"].abs().sum()) if nl else 0.0
        pf = (gp_usd / gl_usd) if gl_usd > 0 else (999.0 if gp_usd > 0 else 0.0)

        avg_win_pct = float(grp.filter(w_mask)["return_pct"].mean()) if nw else 0.0
        avg_loss_pct = float(grp.filter(l_mask)["return_pct"].mean()) if nl else 0.0

        result_rows.append({
            "label": label_str,
            "trades": n,
            "wins": nw,
            "win_pct": (nw / n * 100) if n else 0.0,
            "tp1_pct": (n_tp1 / n * 100) if n else 0.0,
            "avg_tp1_pct": float(grp.filter(pl.col("hit_tp1"))["return_pct"].mean()) if n_tp1 > 0 else 0.0,
            "pf": pf,
            "avg_win_pct": avg_win_pct,
            "avg_loss_pct": avg_loss_pct,
            "avg_runup_pct": mfe_by_label.get(label_str, 0.0),
            "total_pnl_pct": total_pnl_pct,
            "total_pnl_usd": total_pnl_usd,
        })

    if not result_rows:
        return empty

    return (
        pl.DataFrame(result_rows)
        .sort("total_pnl_pct", descending=True)
        .to_pandas()
    )

# ══════════════════════════════════════════════════════════════════════
# 4. compute_loss_streaks — on round trips
# ══════════════════════════════════════════════════════════════════════

def compute_loss_streaks(
    trades: pd.DataFrame,
    contract_type: Optional[str] = None,
) -> List[Dict[str, Any]]:
    if trades is None or trades.empty:
        return []

    pldf = _to_pl(trades)
    pldf = _add_rt_col(pldf)
    rt_col = _get_rt_col(pldf)
    if not rt_col:
        return []

    pnl_col = "net_pnl" if "net_pnl" in pldf.columns else "realized_pnl"
    rt = (
        pldf.lazy()
        .group_by(rt_col)
        .agg([
            pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).sum().alias("pnl"),
            pl.col("ts").max().alias("ts"),
        ])
        .sort("ts")
        .collect()
    )

    if rt.is_empty():
        return []

    pnl_vals = rt["pnl"].to_numpy()
    ts_vals = rt["ts"].cast(pl.Datetime("ms")).to_numpy().astype("datetime64[s]").astype(np.float64)

    streaks = []
    s_len = 0
    s_loss = 0.0
    s_start = 0.0
    s_end = 0.0
    s_idx = 0

    for i in range(len(pnl_vals)):
        pnl = float(pnl_vals[i])
        ts_e = float(ts_vals[i])
        if pnl < 0:
            if s_len == 0:
                s_start = ts_e
            s_len += 1
            s_loss += pnl
            s_end = ts_e
        else:
            if s_len > 0:
                s_idx += 1
                streaks.append({
                    "streak_idx": s_idx,
                    "length": s_len,
                    "cum_loss": s_loss,
                    "start_epoch": s_start,
                    "end_epoch": s_end,
                })
            s_len = 0
            s_loss = 0.0

    if s_len > 0:
        s_idx += 1
        streaks.append({
            "streak_idx": s_idx,
            "length": s_len,
            "cum_loss": s_loss,
            "start_epoch": s_start,
            "end_epoch": s_end,
        })

    return streaks

# ══════════════════════════════════════════════════════════════════════
# 5. time_of_day_stats — on round trips
# ══════════════════════════════════════════════════════════════════════

def time_of_day_stats(
    trades: pd.DataFrame,
    contract_type: Optional[str] = None,
) -> pd.DataFrame:
    empty = pd.DataFrame(columns=["hour", "trades", "wins", "win_pct", "avg_pnl", "total_pnl"])
    if trades is None or trades.empty:
        return empty

    pldf = _to_pl(trades)
    pldf = _add_rt_col(pldf)
    rt_col = _get_rt_col(pldf)
    if not rt_col:
        return empty

    pnl_col = "net_pnl" if "net_pnl" in pldf.columns else "realized_pnl"
    rt = (
        pldf.lazy()
        .group_by(rt_col)
        .agg([
            pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).sum().alias("pnl"),
            pl.col("ts").max().alias("ts"),
        ])
        .with_columns(pl.col("ts").cast(pl.Datetime("ms")).dt.hour().alias("hour"))
        .collect()
    )

    if rt.is_empty():
        return empty

    rows = []
    for hour in range(24):
        grp = rt.filter(pl.col("hour") == hour)
        n = grp.height
        if n == 0:
            rows.append({"hour": hour, "trades": 0, "wins": 0, "win_pct": 0.0, "avg_pnl": 0.0, "total_pnl": 0.0})
            continue
        nw = int((grp["pnl"] > 0).sum())
        rows.append({
            "hour": hour,
            "trades": n,
            "wins": nw,
            "win_pct": (nw / n * 100) if n else 0.0,
            "avg_pnl": float(grp["pnl"].mean()),
            "total_pnl": float(grp["pnl"].sum()),
        })

    return pd.DataFrame(rows)

# ══════════════════════════════════════════════════════════════════════
# 6. holding_time_stats — from completed_trades
# ══════════════════════════════════════════════════════════════════════

def holding_time_stats(completed_trades: pd.DataFrame) -> pd.DataFrame:
    empty = pd.DataFrame(columns=["label", "p25_s", "p50_s", "p75_s", "p95_s", "mean_s", "count"])
    if completed_trades is None or completed_trades.empty:
        return empty

    ct = _to_pl(completed_trades)
    for col in ("entry_ts", "exit_ts"):
        if col not in ct.columns:
            return empty

    ct = ct.with_columns([
        pl.col("entry_ts").cast(pl.Datetime("ms"), strict=False),
        pl.col("exit_ts").cast(pl.Datetime("ms"), strict=False),
    ])

    ct = ct.with_columns(
        ((pl.col("exit_ts") - pl.col("entry_ts")).dt.total_milliseconds() / 1000.0).alias("dur_s")
    ).filter(pl.col("dur_s") > 0)

    if ct.is_empty():
        return empty

    if "signal_label" not in ct.columns:
        ct = ct.with_columns(pl.lit("").alias("signal_label"))

    ct = ct.with_columns(
        pl.col("signal_label").fill_null("").map_elements(_extract_entry_label, return_dtype=pl.Utf8).alias("_label")
    )

    def _pcts(s: pl.Series):
        arr = s.to_numpy()
        if len(arr) < 2:
            v = float(arr.mean()) if len(arr) == 1 else 0.0
            return v, v, v, v
        return tuple(float(np.percentile(arr, p)) for p in (25, 50, 75, 95))

    rows = []
    d = ct["dur_s"]
    p = _pcts(d)
    rows.append({"label": "(all)", "count": d.len(), "p25_s": p[0], "p50_s": p[1], "p75_s": p[2], "p95_s": p[3], "mean_s": float(d.mean())})

    for (label,), grp in ct.group_by("_label"):
        d = grp["dur_s"]
        if d.len() < 2:
            continue
        p = _pcts(d)
        rows.append({"label": label, "count": d.len(), "p25_s": p[0], "p50_s": p[1], "p75_s": p[2], "p95_s": p[3], "mean_s": float(d.mean())})

    return pl.DataFrame(rows).sort("count", descending=True).to_pandas()

# ══════════════════════════════════════════════════════════════════════
# 7. mfe_mae_percentiles — from completed_trades
# ══════════════════════════════════════════════════════════════════════

def mfe_mae_percentiles(completed_trades: pd.DataFrame) -> pd.DataFrame:
    cols = ["label", "count", "mfe_p25", "mfe_p50", "mfe_p75", "mfe_p95",
            "mae_p25", "mae_p50", "mae_p75", "mae_p95"]
    empty = pd.DataFrame(columns=cols)
    if completed_trades is None or completed_trades.empty:
        return empty

    ct = _to_pl(completed_trades)
    for c in ("mfe_pct", "mae_pct"):
        if c not in ct.columns:
            return empty

    ct = ct.with_columns([
        (pl.col("mfe_pct").cast(pl.Float64, strict=False).fill_null(0.0) * 100.0).alias("mfe"),
        (pl.col("mae_pct").cast(pl.Float64, strict=False).fill_null(0.0) * 100.0).alias("mae"),
    ])

    if "signal_label" not in ct.columns:
        ct = ct.with_columns(pl.lit("").alias("signal_label"))

    ct = ct.with_columns(
        pl.col("signal_label").fill_null("").map_elements(_extract_entry_label, return_dtype=pl.Utf8).alias("_label")
    )

    def _pcts(s):
        arr = s.to_numpy()
        if len(arr) < 2:
            v = float(arr.mean()) if len(arr) == 1 else 0.0
            return v, v, v, v
        return tuple(float(np.percentile(arr, p)) for p in (25, 50, 75, 95))

    rows = []
    mp = _pcts(ct["mfe"])
    ap = _pcts(ct["mae"])
    rows.append({
        "label": "(all)", "count": ct.height,
        "mfe_p25": mp[0], "mfe_p50": mp[1], "mfe_p75": mp[2], "mfe_p95": mp[3],
        "mae_p25": ap[0], "mae_p50": ap[1], "mae_p75": ap[2], "mae_p95": ap[3],
    })

    for (label,), grp in ct.group_by("_label"):
        if grp.height < 2:
            continue
        mp = _pcts(grp["mfe"])
        ap = _pcts(grp["mae"])
        rows.append({
            "label": label, "count": grp.height,
            "mfe_p25": mp[0], "mfe_p50": mp[1], "mfe_p75": mp[2], "mfe_p95": mp[3],
            "mae_p25": ap[0], "mae_p50": ap[1], "mae_p75": ap[2], "mae_p95": ap[3],
        })

    return pl.DataFrame(rows).sort("count", descending=True).to_pandas()

# ══════════════════════════════════════════════════════════════════════
# 8. zone_reentry_stats
# ══════════════════════════════════════════════════════════════════════

def zone_reentry_stats(
    trades: pd.DataFrame,
    zone_pct: float = 0.05,
    lookback_minutes: int = 30,
    contract_type: Optional[str] = None,
) -> pd.DataFrame:
    empty = pd.DataFrame(columns=["zone_entries_prior", "count", "avg_pnl", "total_pnl", "win_pct"])
    if trades is None or trades.empty:
        return empty

    pldf = _to_pl(trades)
    pldf = _add_rt_col(pldf)
    rt_col = _get_rt_col(pldf)
    if not rt_col:
        return empty

    if "reason" in pldf.columns:
        entries = pldf.filter(
            pl.col("reason").fill_null("").map_elements(_is_entry_signal, return_dtype=pl.Boolean)
        )
    else:
        entries = pldf

    if entries.is_empty():
        return empty

    entries = entries.sort("ts")
    price_col = "price" if "price" in entries.columns else "entry_price"
    if price_col not in entries.columns:
        return empty
    entries = entries.with_columns([
        pl.col(price_col).cast(pl.Float64, strict=False).fill_null(0.0).alias("_price"),
    ])

    pnl_col = "net_pnl" if "net_pnl" in pldf.columns else "realized_pnl"
    rt_pnl = (
        pldf.lazy()
        .group_by(rt_col)
        .agg(pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).sum().alias("_pnl"))
        .collect()
    )

    prices = entries["_price"].to_numpy()
    ts_ns = entries["ts"].cast(pl.Datetime("ms")).to_numpy().astype("datetime64[ns]").astype(np.int64)
    lookback_ns = lookback_minutes * 60 * 1_000_000_000

    zone_counts = np.zeros(len(entries), dtype=np.int32)
    for i in range(len(entries)):
        p = prices[i]
        t = ts_ns[i]
        tol = p * (zone_pct / 100.0)
        j = i - 1
        while j >= 0 and (t - ts_ns[j]) <= lookback_ns:
            if abs(prices[j] - p) <= tol:
                zone_counts[i] += 1
            j -= 1

    entries = entries.with_columns(pl.Series("_zone_prior", zone_counts))

    entries = entries.join(rt_pnl, on=rt_col, how="left").with_columns(
        pl.col("_pnl").fill_null(0.0)
    )

    rows = []
    for (zc,), grp in entries.group_by("_zone_prior"):
        n = grp.height
        nw = int((grp["_pnl"] > 0).sum())
        rows.append({
            "zone_entries_prior": int(zc),
            "count": n,
            "avg_pnl": float(grp["_pnl"].mean()),
            "total_pnl": float(grp["_pnl"].sum()),
            "win_pct": (nw / n * 100) if n > 0 else 0.0,
        })

    return pl.DataFrame(rows).sort("zone_entries_prior").to_pandas()

# ══════════════════════════════════════════════════════════════════════
# 9. per_label_loss_streaks
# ══════════════════════════════════════════════════════════════════════

def per_label_loss_streaks(trades: pd.DataFrame) -> pd.DataFrame:
    empty = pd.DataFrame(columns=["label", "max_streak", "avg_streak", "n_streaks", "trades"])
    if trades is None or trades.empty:
        return empty

    pldf = _to_pl(trades)
    pldf = _add_rt_col(pldf)
    rt_col = _get_rt_col(pldf)
    if not rt_col:
        return empty

    pnl_col = "net_pnl" if "net_pnl" in pldf.columns else "realized_pnl"
    rt = (
        pldf.lazy()
        .group_by(rt_col)
        .agg([
            pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).sum().alias("pnl"),
            pl.col("ts").max().alias("ts"),
            pl.col("signal_label").first().alias("signal_label") if "signal_label" in pldf.columns else pl.lit("").alias("signal_label"),
        ])
        .with_columns(
            pl.col("signal_label").fill_null("").map_elements(_extract_entry_label, return_dtype=pl.Utf8).alias("_label")
        )
        .sort("ts")
        .collect()
    )

    if rt.is_empty():
        return empty

    rows = []
    for (label,), grp in rt.group_by("_label"):
        pnl_vals = grp["pnl"].to_numpy()
        streaks = []
        cur = 0
        for v in pnl_vals:
            if v < 0:
                cur += 1
            else:
                if cur > 0:
                    streaks.append(cur)
                cur = 0
        if cur > 0:
            streaks.append(cur)

        rows.append({
            "label": label,
            "max_streak": max(streaks) if streaks else 0,
            "avg_streak": round(float(np.mean(streaks)), 1) if streaks else 0.0,
            "n_streaks": len(streaks),
            "trades": grp.height,
        })

    return pl.DataFrame(rows).sort("max_streak", descending=True).to_pandas()

# ══════════════════════════════════════════════════════════════════════
# 10. tp_decomposition — prefers completed_trades columns, falls back to legs
# ══════════════════════════════════════════════════════════════════════

def tp_decomposition(
    trades: pd.DataFrame,
    completed_trades: pd.DataFrame = None,
) -> pd.DataFrame:
    cols = ["label", "tp1_pnl", "tp2_pnl", "sl_pnl", "other_pnl",
            "tp1_count", "tp2_count", "sl_count", "other_count", "total_pnl"]
    empty = pd.DataFrame(columns=cols)

    # ── Fast path: use pre-computed columns from completed_trades ────
    if completed_trades is not None and not completed_trades.empty:
        ct = _to_pl(completed_trades)
        has_decomp = all(c in ct.columns for c in ("tp1_pnl", "tp2_pnl", "sl_pnl"))

        if has_decomp:
            pnl_col = "realized_pnl" if "realized_pnl" in ct.columns else "net_pnl"
            ct = ct.with_columns([
                pl.col("tp1_pnl").cast(pl.Float64, strict=False).fill_null(0.0),
                pl.col("tp2_pnl").cast(pl.Float64, strict=False).fill_null(0.0),
                pl.col("sl_pnl").cast(pl.Float64, strict=False).fill_null(0.0),
                pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).alias("_pnl"),
            ])

            if "tp1_hit" in ct.columns:
                ct = ct.with_columns(
                    pl.col("tp1_hit").cast(pl.Boolean, strict=False).fill_null(False),
                )
            else:
                ct = ct.with_columns(
                    (pl.col("tp1_pnl").abs() > 0.0).alias("tp1_hit"),
                )

            if "signal_label" not in ct.columns:
                ct = ct.with_columns(pl.lit("").alias("signal_label"))

            ct = ct.with_columns(
                pl.col("signal_label").fill_null("").map_elements(
                    _extract_entry_label, return_dtype=pl.Utf8
                ).alias("_label")
            )

            ct = ct.with_columns(
                (pl.col("_pnl") - pl.col("tp1_pnl") - pl.col("tp2_pnl") - pl.col("sl_pnl")).alias("other_pnl"),
            )

            def _row_from_ct(grp: pl.DataFrame, label: str) -> dict:
                return {
                    "label": label,
                    "tp1_pnl": float(grp["tp1_pnl"].sum()),
                    "tp2_pnl": float(grp["tp2_pnl"].sum()),
                    "sl_pnl": float(grp["sl_pnl"].sum()),
                    "other_pnl": float(grp["other_pnl"].sum()),
                    "tp1_count": int(grp["tp1_hit"].sum()),
                    "tp2_count": int((grp["tp2_pnl"].abs() > 0).sum()),
                    "sl_count": int((grp["sl_pnl"].abs() > 0).sum()),
                    "other_count": int((grp["other_pnl"].abs() > 0).sum()),
                    "total_pnl": float(grp["_pnl"].sum()),
                }

            rows = [_row_from_ct(ct, "(all)")]
            for (label,), grp in ct.group_by("_label"):
                rows.append(_row_from_ct(grp, label))

            if not rows:
                return empty

            return pl.DataFrame(rows).sort("total_pnl", descending=True).to_pandas()

    # ── Fallback: scan leg-level signal strings ──────────────────────
    if trades is None or trades.empty:
        return empty

    pldf = _to_pl(trades)
    pldf = _add_rt_col(pldf)
    rt_col = _get_rt_col(pldf)

    pnl_col = "net_pnl" if "net_pnl" in pldf.columns else "realized_pnl"
    sig_col = "signal" if "signal" in pldf.columns else "reason"

    pldf = pldf.with_columns([
        pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).alias("_pnl"),
        pl.col(sig_col).fill_null("").str.to_lowercase().str.strip_chars().alias("_sig"),
    ])

    if "signal_label" not in pldf.columns:
        pldf = pldf.with_columns(pl.lit("").alias("signal_label"))

    pldf = pldf.with_columns(
        pl.col("signal_label").fill_null("").map_elements(_extract_entry_label, return_dtype=pl.Utf8).alias("_label")
    )

    pldf = pldf.with_columns([
        pl.col("_sig").map_elements(_is_tp_signal, return_dtype=pl.Boolean).alias("_is_tp"),
        pl.col("_sig").map_elements(_is_sl_signal, return_dtype=pl.Boolean).alias("_is_sl"),
    ])

    if rt_col:
        pldf = pldf.with_columns(
            pl.col("_is_tp").cast(pl.Int32).cum_sum().over(rt_col).alias("_tp_rank")
        )
        pldf = pldf.with_columns([
            (pl.col("_is_tp") & (pl.col("_tp_rank") == 1)).alias("_is_tp1"),
            (pl.col("_is_tp") & (pl.col("_tp_rank") > 1)).alias("_is_tp2"),
        ])
    else:
        pldf = pldf.with_columns([
            pl.col("_is_tp").alias("_is_tp1"),
            pl.lit(False).alias("_is_tp2"),
        ])

    pldf = pldf.with_columns(
        (~(pl.col("_is_tp") | pl.col("_is_sl"))).alias("_is_other")
    )

    def _row(grp: pl.DataFrame, label: str) -> dict:
        return {
            "label": label,
            "tp1_pnl": float(grp.filter(pl.col("_is_tp1"))["_pnl"].sum()),
            "tp2_pnl": float(grp.filter(pl.col("_is_tp2"))["_pnl"].sum()),
            "sl_pnl": float(grp.filter(pl.col("_is_sl"))["_pnl"].sum()),
            "other_pnl": float(grp.filter(pl.col("_is_other"))["_pnl"].sum()),
            "tp1_count": int(grp.filter(pl.col("_is_tp1")).height),
            "tp2_count": int(grp.filter(pl.col("_is_tp2")).height),
            "sl_count": int(grp.filter(pl.col("_is_sl")).height),
            "other_count": int(grp.filter(pl.col("_is_other")).height),
            "total_pnl": float(grp["_pnl"].sum()),
        }

    rows = [_row(pldf, "(all)")]
    for (label,), grp in pldf.group_by("_label"):
        rows.append(_row(grp, label))

    return pl.DataFrame(rows).sort("total_pnl", descending=True).to_pandas()

# ══════════════════════════════════════════════════════════════════════
# NEW: price_range_stats
# ══════════════════════════════════════════════════════════════════════

def price_range_stats(candles: pd.DataFrame) -> Dict[str, Any]:
    empty = {
        "high": 0.0, "low": 0.0, "range_pct": 0.0,
        "open_price": 0.0, "close_price": 0.0, "direction": "flat",
        "avg_bar_range_pct": 0.0, "max_bar_range_pct": 0.0,
    }

    if candles is None or candles.empty:
        return empty

    c = _to_pl(candles)
    for col in ("open", "high", "low", "close"):
        if col not in c.columns:
            return empty

    c = c.with_columns([
        pl.col("high").cast(pl.Float64, strict=False).fill_null(0.0),
        pl.col("low").cast(pl.Float64, strict=False).fill_null(0.0),
        pl.col("open").cast(pl.Float64, strict=False).fill_null(0.0),
        pl.col("close").cast(pl.Float64, strict=False).fill_null(0.0),
    ]).filter(pl.col("high") > 0)

    if c.is_empty():
        return empty

    hi = float(c["high"].max())
    lo = float(c["low"].min())
    open_p = float(c["open"][0])
    close_p = float(c["close"][-1])

    range_pct = ((hi - lo) / lo * 100.0) if lo > 0 else 0.0
    move_pct = ((close_p - open_p) / open_p * 100.0) if open_p > 0 else 0.0

    bar_ranges = c.with_columns(
        ((pl.col("high") - pl.col("low")) / pl.col("low") * 100.0).alias("bar_range_pct")
    )
    avg_br = float(bar_ranges["bar_range_pct"].mean())
    max_br = float(bar_ranges["bar_range_pct"].max())

    direction = "bullish" if move_pct > 2 else ("bearish" if move_pct < -2 else "sideways")

    return {
        "high": hi, "low": lo, "range_pct": range_pct,
        "open_price": open_p, "close_price": close_p,
        "move_pct": move_pct, "direction": direction,
        "avg_bar_range_pct": avg_br, "max_bar_range_pct": max_br,
    }

# ══════════════════════════════════════════════════════════════════════
# NEW: profile_win_rates
# ══════════════════════════════════════════════════════════════════════

def profile_win_rates(completed_trades: pd.DataFrame) -> pd.DataFrame:
    cols = ["profile", "trades", "wins", "win_pct", "pf", "avg_pnl", "total_pnl", "avg_bars_held"]
    empty = pd.DataFrame(columns=cols)

    if completed_trades is None or completed_trades.empty:
        return empty

    ct = _to_pl(completed_trades)
    if "profile" not in ct.columns:
        return empty

    pnl_col = "realized_pnl" if "realized_pnl" in ct.columns else "net_pnl"
    ct = ct.with_columns([
        pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).alias("pnl"),
        pl.col("profile").fill_null("unknown"),
    ])

    if "bars_held" in ct.columns:
        ct = ct.with_columns(pl.col("bars_held").cast(pl.Float64, strict=False).fill_null(0.0))
    else:
        ct = ct.with_columns(pl.lit(0.0).alias("bars_held"))

    rows = []
    for (profile,), grp in ct.group_by("profile"):
        n = grp.height
        if n == 0:
            continue
        nw = int((grp["pnl"] > 0).sum())
        gp = float(grp.filter(pl.col("pnl") > 0)["pnl"].sum())
        gl = float(grp.filter(pl.col("pnl") < 0)["pnl"].abs().sum())
        pf = (gp / gl) if gl > 0 else (999.0 if gp > 0 else 0.0)

        rows.append({
            "profile": profile, "trades": n, "wins": nw,
            "win_pct": (nw / n * 100) if n else 0.0,
            "pf": pf, "avg_pnl": float(grp["pnl"].mean()),
            "total_pnl": float(grp["pnl"].sum()),
            "avg_bars_held": float(grp["bars_held"].mean()),
        })

    if not rows:
        return empty

    return pl.DataFrame(rows).sort("total_pnl", descending=True).to_pandas()

# ══════════════════════════════════════════════════════════════════════
# NEW: r_multiple_stats
# ══════════════════════════════════════════════════════════════════════

def r_multiple_stats(
    completed_trades: pd.DataFrame,
    signals: pd.DataFrame = None,
) -> Dict[str, Any]:
    empty = {
        "avg_r": 0.0, "median_r": 0.0, "best_r": 0.0, "worst_r": 0.0,
        "pct_above_1r": 0.0, "pct_above_2r": 0.0,
        "avg_r_winners": 0.0, "avg_r_losers": 0.0,
    }

    if completed_trades is None or completed_trades.empty:
        return empty

    ct = _to_pl(completed_trades)
    pnl_col = "realized_pnl" if "realized_pnl" in ct.columns else "net_pnl"

    if pnl_col not in ct.columns:
        return empty
    if "entry_price" not in ct.columns:
        ct = ct.with_columns(pl.lit(0.0).alias("entry_price"))
    if "qty" not in ct.columns:
        ct = ct.with_columns(pl.lit(0.0).alias("qty"))

    ct = ct.with_columns([
        pl.col(pnl_col).cast(pl.Float64, strict=False).fill_null(0.0).alias("pnl"),
        pl.col("entry_price").cast(pl.Float64, strict=False).fill_null(0.0),
        pl.col("qty").cast(pl.Float64, strict=False).fill_null(0.0),
    ])

    if "mae_abs" in ct.columns:
        ct = ct.with_columns(
            pl.col("mae_abs").cast(pl.Float64, strict=False).fill_null(0.0).abs().alias("risk")
        )
    elif "mae_pct" in ct.columns and "entry_price" in ct.columns:
        ct = ct.with_columns(
            (pl.col("mae_pct").cast(pl.Float64, strict=False).fill_null(0.0).abs()
             * pl.col("entry_price") * pl.col("qty") / 100.0).alias("risk")
        )
    else:
        return empty

    ct = ct.filter(pl.col("risk") > 0.01)
    if ct.is_empty():
        return empty

    ct = ct.with_columns(
        (pl.col("pnl") / pl.col("risk")).alias("r_mult")
    )

    r_vals = ct["r_mult"]
    r_np = r_vals.to_numpy()
    n = len(r_np)

    return {
        "avg_r": float(r_vals.mean()),
        "median_r": float(np.median(r_np)),
        "best_r": float(r_vals.max()),
        "worst_r": float(r_vals.min()),
        "pct_above_1r": float((r_vals > 1.0).sum() / n * 100) if n > 0 else 0.0,
        "pct_above_2r": float((r_vals > 2.0).sum() / n * 100) if n > 0 else 0.0,
        "avg_r_winners": float(ct.filter(pl.col("pnl") > 0)["r_mult"].mean() or 0.0),
        "avg_r_losers": float(ct.filter(pl.col("pnl") < 0)["r_mult"].mean() or 0.0),
    }

# ══════════════════════════════════════════════════════════════════════
# NEW: entry_to_mfe_timing
# ══════════════════════════════════════════════════════════════════════

def entry_to_mfe_timing(completed_trades: pd.DataFrame) -> Dict[str, Any]:
    empty = {
        "avg_bars_held": 0.0, "median_bars_held": 0.0,
        "avg_mfe_per_bar_pct": 0.0, "pct_mfe_gt_mae": 0.0,
        "avg_mfe_pct": 0.0, "avg_mae_pct": 0.0,
        "exit_efficiency_pct": 0.0,
    }

    if completed_trades is None or completed_trades.empty:
        return empty

    ct = _to_pl(completed_trades)
    required = {"bars_held", "mfe_pct", "mae_pct"}
    if not required.issubset(set(ct.columns)):
        return empty

    ct = ct.with_columns([
        pl.col("bars_held").cast(pl.Float64, strict=False).fill_null(0.0),
        pl.col("mfe_pct").cast(pl.Float64, strict=False).fill_null(0.0).abs().alias("mfe"),
        pl.col("mae_pct").cast(pl.Float64, strict=False).fill_null(0.0).abs().alias("mae"),
        pl.col("return_pct").cast(pl.Float64, strict=False).fill_null(0.0) if "return_pct" in ct.columns else pl.lit(0.0).alias("return_pct"),
    ]).filter(pl.col("bars_held") > 0)

    if ct.is_empty():
        return empty

    bars = ct["bars_held"]
    mfe = ct["mfe"]
    mae = ct["mae"]

    ct = ct.with_columns(
        (pl.col("mfe") / pl.col("bars_held")).alias("mfe_per_bar")
    )

    avg_mfe = float(mfe.mean())
    avg_return = float(ct["return_pct"].abs().mean())
    efficiency = (avg_return / avg_mfe * 100.0) if avg_mfe > 0 else 0.0
    efficiency = min(efficiency, 100.0)

    return {
        "avg_bars_held": float(bars.mean()),
        "median_bars_held": float(np.median(bars.to_numpy())),
        "avg_mfe_per_bar_pct": float(ct["mfe_per_bar"].mean()),
        "pct_mfe_gt_mae": float((mfe > mae).sum() / ct.height * 100),
        "avg_mfe_pct": avg_mfe,
        "avg_mae_pct": float(mae.mean()),
        "exit_efficiency_pct": efficiency,
    }
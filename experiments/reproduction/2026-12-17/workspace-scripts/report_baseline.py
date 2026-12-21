import csv
import json
import math
import statistics
import sys
from collections import defaultdict
from datetime import UTC, date, datetime
from pathlib import Path


def mean_t_stat(values):
    if len(values) < 2:
        return None
    deviation = statistics.stdev(values)
    if deviation == 0:
        return None
    return statistics.mean(values) * math.sqrt(len(values)) / deviation


def daily_hac_t_stat(values, bandwidth=7):
    if len(values) <= bandwidth:
        return None
    mean = statistics.mean(values)
    centered = [value - mean for value in values]
    variance = sum(value**2 for value in centered)
    for lag in range(1, bandwidth + 1):
        weight = 1 - lag / (bandwidth + 1)
        variance += 2 * weight * sum(
            current * prior for current, prior in zip(centered[lag:], centered)
        )
    if variance <= 0:
        return None
    return len(values) * mean / math.sqrt(variance)


def half_year(day):
    return f"{day.year}-H{1 if day.month <= 6 else 2}"


def annualized_growth(ending_btc, years):
    return ending_btc ** (1 / years) - 1 if ending_btc >= 0 else None


def main(directory):
    equity_path, = directory.glob("equity_*.csv")
    run_path, = directory.glob("cctr_tr*.csv")
    with run_path.open(newline="") as file:
        stats, = csv.DictReader(file)
    period_start = date.fromisoformat(stats["start_date"])
    exclusive_end = date.fromisoformat(stats["end_date"])
    trades = defaultdict(list)
    daily_returns = {}
    trading_pnl = 0.0
    peak = 1.0
    max_drawdown = 0.0
    previous_ts = None
    equity_depletion = None

    with equity_path.open(newline="") as file:
        for trade_count, row in enumerate(csv.DictReader(file), start=1):
            timestamp = int(row["ts_ms"])
            if previous_ts is not None:
                assert timestamp >= previous_ts
            previous_ts = timestamp
            day = datetime.fromtimestamp(timestamp / 1000, UTC).date()
            assert period_start <= day < exclusive_end, day
            next_pnl = float(row["cum_pnl_btc"])
            pnl = next_pnl - trading_pnl
            trades[half_year(day)].append(pnl)
            opening_pnl, _ = daily_returns.get(day, (trading_pnl, trading_pnl))
            daily_returns[day] = (opening_pnl, next_pnl)
            trading_pnl = next_pnl
            peak = max(peak, 1.0 + trading_pnl)
            max_drawdown = max(max_drawdown, (peak - 1.0 - trading_pnl) / peak)
            if equity_depletion is None and 1.0 + trading_pnl <= 0:
                equity_depletion = {
                    "first_nonpositive_equity_utc": datetime.fromtimestamp(timestamp / 1000, UTC).isoformat(),
                    "realized_equity_btc_at_crossing": 1.0 + trading_pnl,
                    "closed_trades_through_crossing": trade_count,
                }

    days = (exclusive_end - period_start).days
    elapsed_years = days / 365.25
    funding_cost = float(stats["cumulative_funding_btc"])
    costs_adjusted_pnl = trading_pnl - funding_cost
    all_trades = [pnl for period in trades.values() for pnl in period]
    winners = sum(value > 0 for value in all_trades)
    flat = sum(value == 0 for value in all_trades)
    if equity_depletion is not None:
        equity_depletion["closed_trades_after_crossing"] = len(all_trades) - equity_depletion["closed_trades_through_crossing"]
    losses = [value for value in all_trades if value < 0]
    average_loss = -statistics.mean(losses) if losses else None
    grouped_daily_returns = defaultdict(list)
    for ordinal in range(period_start.toordinal(), exclusive_end.toordinal()):
        day = date.fromordinal(ordinal)
        daily = daily_returns.get(day)
        compounded_return = 0.0
        if daily is not None:
            opening_equity = 1.0 + daily[0]
            compounded_return = (daily[1] - daily[0]) / opening_equity if opening_equity > 0 else None
        grouped_daily_returns[half_year(day)].append(compounded_return)

    period_results = []
    for period, daily in grouped_daily_returns.items():
        values = trades[period]
        period_results.append({
            "half_year": period,
            "trades": len(values),
            "pnl_btc": sum(values),
            "mean_trade_r": statistics.mean(values) / average_loss if values and average_loss else None,
            "naive_trade_t_stat": mean_t_stat(values),
            "seven_day_hac_t_stat_daily_returns": daily_hac_t_stat(daily) if None not in daily else None,
        })

    cagr_before_funding = annualized_growth(1.0 + trading_pnl, elapsed_years)
    all_days = [value for period in grouped_daily_returns.values() for value in period]
    summary = {
        "start_date_utc": period_start.isoformat(),
        "last_date_utc": date.fromordinal(exclusive_end.toordinal() - 1).isoformat(),
        "observed_days": days,
        "round_trips_in_equity": len(all_trades),
        "winning_trades": winners,
        "flat_trades": flat,
        "win_rate_including_flat_trades": winners / len(all_trades) if all_trades else None,
        "start_btc": 1.0,
        "realized_equity_depletion_before_funding": equity_depletion,
        "trading_pnl_btc": trading_pnl,
        "funding_cost_btc": funding_cost,
        "end_btc_after_funding_cash_adjustment": 1.0 + costs_adjusted_pnl,
        "cagr_after_funding_cash_adjustment": annualized_growth(1.0 + costs_adjusted_pnl, elapsed_years),
        "cagr_before_funding": cagr_before_funding,
        "max_realized_equity_drawdown_before_funding": max_drawdown,
        "calmar_before_funding": cagr_before_funding / max_drawdown if max_drawdown and cagr_before_funding is not None else None,
        "mean_trade_r_before_funding": statistics.mean(all_trades) / average_loss if average_loss else None,
        "r_btc_average_losing_trade": average_loss,
        "naive_trade_t_stat_before_funding": mean_t_stat(all_trades),
        "seven_day_hac_t_stat_daily_returns_before_funding": daily_hac_t_stat(all_days) if None not in all_days else None,
        "periods_before_funding": period_results,
    }
    path = directory / "baseline-summary.json"
    path.write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main(Path(sys.argv[1]))

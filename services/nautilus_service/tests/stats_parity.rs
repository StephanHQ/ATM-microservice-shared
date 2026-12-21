/// Parity tests for the nautilus-analysis 0.56 migration in portfolio_stats.rs.
///
/// For metrics where the crate formula is identical, legacy vs. crate must agree
/// within 1e-9.  For Sortino (accepted formula change), the test documents the
/// *new* expected value — it does NOT compare against the old formula.
///
/// Legacy helper functions at the bottom of this file are preserved until a full
/// backtest run confirms the migration is stable, at which point they can be deleted.

use nautilus_analysis::Returns;
use nautilus_analysis::statistic::PortfolioStatistic;
use nautilus_analysis::statistics::loser_avg::AvgLoser;
use nautilus_analysis::statistics::sortino_ratio::SortinoRatio;
use nautilus_analysis::statistics::win_rate::WinRate;
use nautilus_analysis::statistics::winner_avg::AvgWinner;
use nautilus_core::UnixNanos;

// ── Deterministic test fixtures ──────────────────────────────────────────────

/// 5 round-trip PnLs: 3 wins, 2 losses.
const PNLS: [f64; 5] = [10.0, -5.0, 20.0, -3.0, 15.0];

/// Per-trade return percentages matching PNLS (used for Sortino).
const RETS: [f64; 5] = [0.10, -0.05, 0.20, -0.03, 0.15];

/// Build a Returns BTreeMap with one entry per day (crate's test pattern).
fn daily_returns(values: &[f64]) -> Returns {
    let nanos_per_day: u64 = 86_400_000_000_000;
    let start: u64 = 1_600_000_000_000_000_000; // 2020-09-13 (round day boundary)
    values.iter().enumerate()
        .map(|(i, &v)| (UnixNanos::from(start + i as u64 * nanos_per_day), v))
        .collect()
}

// ── Parity tests (crate formula == legacy formula, tolerance 1e-9) ───────────

#[test]
fn parity_win_rate() {
    let crate_val = WinRate {}.calculate_from_realized_pnls(&PNLS).unwrap();
    let legacy    = legacy_win_rate(&PNLS);
    assert!(!crate_val.is_nan(), "crate WinRate returned NaN");
    assert!((crate_val - legacy).abs() < 1e-9,
        "win_rate mismatch: crate={crate_val}, legacy={legacy}");
}

#[test]
fn parity_avg_winner() {
    let crate_val = AvgWinner {}.calculate_from_realized_pnls(&PNLS).unwrap();
    let legacy    = legacy_avg_winner(&PNLS);
    assert!(!crate_val.is_nan(), "crate AvgWinner returned NaN");
    assert!((crate_val - legacy).abs() < 1e-9,
        "avg_win mismatch: crate={crate_val}, legacy={legacy}");
}

#[test]
fn parity_avg_loser() {
    // Crate returns a negative value; callers use .abs() to get the magnitude.
    let crate_val = AvgLoser {}.calculate_from_realized_pnls(&PNLS).unwrap().abs();
    let legacy    = legacy_avg_loser(&PNLS);
    assert!(!crate_val.is_nan(), "crate AvgLoser returned NaN");
    assert!((crate_val - legacy).abs() < 1e-9,
        "avg_loss mismatch: crate={crate_val} (abs), legacy={legacy}");
}

/// Profit factor is NOT delegated (crate lacks calculate_from_realized_pnls).
/// This test confirms the manual formula produces the expected value.
#[test]
fn manual_profit_factor() {
    let pf     = legacy_profit_factor(&PNLS);
    // gross_win=45, gross_loss=8 → 45/8 = 5.625
    assert!((pf - 5.625).abs() < 1e-9, "profit_factor={pf}, expected 5.625");
}

// ── Sortino: documents new crate-based expected value (formula changed) ───────
//
// Old formula: mean(return_pct) / sqrt(sum(neg²) / count_neg)
// New formula: mean(daily_binned_returns) / sqrt(sum(neg²) / total_n) * sqrt(period)
//              with period=1 — annualisation removed but denominator still uses total_n.

#[test]
fn sortino_known_value() {
    let returns = daily_returns(&RETS);
    let result  = SortinoRatio::new(Some(1))
        .calculate_from_returns(&returns)
        .unwrap();
    // Analytical expected: mean=0.074, downside=sqrt(0.0034/5)=sqrt(0.00068)
    // sortino = 0.074 / sqrt(0.00068) = 7.4 * sqrt(5/34)
    let expected = 7.4_f64 * (5.0_f64 / 34.0_f64).sqrt();
    assert!(!result.is_nan(), "Sortino returned NaN");
    assert!((result - expected).abs() < 1e-9,
        "sortino={result}, expected={expected}");
}

/// Confirms that the OLD Sortino formula produces a different value (formula DID change).
#[test]
fn sortino_formula_changed() {
    let returns = daily_returns(&RETS);
    let new_val = SortinoRatio::new(Some(1))
        .calculate_from_returns(&returns)
        .unwrap();
    let old_val = legacy_sortino(&RETS);
    // They must differ — the old denominator divides by count_neg (2), new by total_n (5).
    assert!((new_val - old_val).abs() > 1e-3,
        "expected Sortino formula to have changed but values are too close: new={new_val}, old={old_val}");
}

// ── Manual metric regression tests ───────────────────────────────────────────

#[test]
fn manual_max_dd_unchanged() {
    // equity: 0 → 10 → 5 → 25 → 22 → 37
    // peaks:  0    10   10   25   25   37
    // dds:    0    0    5    0    3    0
    let max_dd = legacy_max_dd_absolute(&PNLS);
    assert!((max_dd - 5.0).abs() < 1e-9, "max_dd={max_dd}, expected 5.0");
}

#[test]
fn manual_r_squared_unchanged() {
    // Perfect linear equity curve: pnls=[1,1,1,1,1] → curve=[0,1,2,3,4,5]
    let perfect = [1.0_f64; 5];
    let r2 = legacy_r_squared_from_pnls(&perfect);
    assert!((r2 - 1.0).abs() < 1e-9, "perfect linear r²={r2}, expected 1.0");

    // Non-trivial case: two known values pre-computed by hand.
    // pnls=[1,2,1,1] → equity=[0,1,3,4,5]
    // R² = 1 - 0.30/17.20 ≈ 0.982558139...
    let mixed = [1.0_f64, 2.0, 1.0, 1.0];
    let r2_mixed = legacy_r_squared_from_pnls(&mixed);
    let expected_mixed = 1.0 - 0.30_f64 / 17.20_f64;
    assert!((r2_mixed - expected_mixed).abs() < 1e-9,
        "mixed r²={r2_mixed}, expected≈{expected_mixed}");
}

// ── Legacy helper functions ──────────────────────────────────────────────────
//
// These replicate the pre-migration formulas from portfolio_stats.rs publish().
// Keep until a full backtest run passes, then delete.

fn legacy_win_rate(pnls: &[f64]) -> f64 {
    let n_wins = pnls.iter().filter(|&&p| p > 0.0).count() as f64;
    n_wins / pnls.len() as f64
}

fn legacy_avg_winner(pnls: &[f64]) -> f64 {
    let wins: Vec<f64> = pnls.iter().filter(|&&p| p > 0.0).copied().collect();
    if wins.is_empty() { 0.0 } else { wins.iter().sum::<f64>() / wins.len() as f64 }
}

fn legacy_avg_loser(pnls: &[f64]) -> f64 {
    let losses: Vec<f64> = pnls.iter().filter(|&&p| p <= 0.0).map(|p| p.abs()).collect();
    if losses.is_empty() { 0.0 } else { losses.iter().sum::<f64>() / losses.len() as f64 }
}

fn legacy_profit_factor(pnls: &[f64]) -> f64 {
    let gross_win:  f64 = pnls.iter().filter(|&&p| p > 0.0).sum();
    let gross_loss: f64 = pnls.iter().filter(|&&p| p <= 0.0).map(|p| p.abs()).sum();
    if gross_loss > 0.0 { gross_win / gross_loss } else { f64::MAX }
}

fn legacy_sortino(rets: &[f64]) -> f64 {
    let n = rets.len() as f64;
    let mean_ret = rets.iter().sum::<f64>() / n;
    let downside: Vec<f64> = rets.iter().filter(|&&r| r < 0.0).copied().collect();
    if downside.is_empty() {
        return 0.0;
    }
    let var = downside.iter().map(|r| r * r).sum::<f64>() / downside.len() as f64;
    let std = var.sqrt();
    if std > 1e-12 { mean_ret / std } else { 0.0 }
}

fn legacy_max_dd_absolute(pnls: &[f64]) -> f64 {
    let mut equity = 0.0_f64;
    let mut peak   = 0.0_f64;
    let mut max_dd = 0.0_f64;
    for &p in pnls {
        equity += p;
        if equity > peak { peak = equity; }
        let dd = peak - equity;
        if dd > max_dd { max_dd = dd; }
    }
    max_dd
}

fn legacy_r_squared_from_pnls(pnls: &[f64]) -> f64 {
    // Build equity curve starting at 0
    let mut equity_curve = vec![0.0_f64];
    let mut e = 0.0_f64;
    for &p in pnls {
        e += p;
        equity_curve.push(e);
    }
    let nc = equity_curve.len() as f64;
    if nc < 3.0 { return 0.0; }
    let x_mean = (nc - 1.0) / 2.0;
    let y_mean = equity_curve.iter().sum::<f64>() / nc;
    let sxy: f64 = equity_curve.iter().enumerate()
        .map(|(i, &y)| (i as f64 - x_mean) * (y - y_mean)).sum();
    let sxx: f64 = equity_curve.iter().enumerate()
        .map(|(i, _)| { let d = i as f64 - x_mean; d * d }).sum();
    let ss_tot: f64 = equity_curve.iter()
        .map(|&y| { let d = y - y_mean; d * d }).sum();
    if ss_tot < 1e-20 || sxx < 1e-20 { return 0.0; }
    let slope     = sxy / sxx;
    let intercept = y_mean - slope * x_mean;
    let ss_res: f64 = equity_curve.iter().enumerate()
        .map(|(i, &y)| { let d = y - (slope * i as f64 + intercept); d * d }).sum();
    (1.0 - ss_res / ss_tot).max(0.0)
}

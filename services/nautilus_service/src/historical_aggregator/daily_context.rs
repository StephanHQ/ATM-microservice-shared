//! Daily Volume-Profile context scorecard — pure logic, no I/O.
//!
//! Operates purely on already-computed completed-day profile summaries
//! (POC/VAH/VAL + single prints). Emitted once per DAILY session close as an
//! end-of-day context reading; finplot displays the resulting score/label.
//!
//! The score is the sum of five components in the design scorecard, clamped to
//! −5..+5:
//!   1. Open location vs prior day's value area      (±1)
//!   2. Close acceptance vs prior day's value area   (±2)
//!   3. DPOC migration (today POC vs prior POC)       (±1)
//!   4. Single-print posture (buying vs selling tail) (±1)
//!   5. Multi-day value migration                     (±1)

use std::collections::VecDeque;

/// Completed-day profile summary fed into the scorecard.
#[derive(Clone, Debug)]
pub struct DailySummary {
    pub open: f64,
    pub close: f64,
    pub poc: f64,
    pub vah: f64,
    pub val: f64,
    pub single_prints_above: Vec<f64>,
    pub single_prints_below: Vec<f64>,
}

/// How many trailing days the value-migration component looks back over.
const MIGRATION_LOOKBACK: usize = 3;
/// Relative thresholds (fraction of price) for migration / DPOC drift.
const DPOC_MIGRATION_THRESH: f64 = 0.005; // 0.5%
const VALUE_MIGRATION_THRESH: f64 = 0.01; // 1%

/// Split single-print prices into those above the value area (above VAH) and
/// those below it (below VAL). Levels inside the value area are dropped — they
/// are not structural tails.
pub fn split_single_prints(sps: &[f64], vah: f64, val: f64) -> (Vec<f64>, Vec<f64>) {
    let mut above = Vec::new();
    let mut below = Vec::new();
    for &p in sps {
        if p > vah {
            above.push(p);
        } else if p < val {
            below.push(p);
        }
    }
    (above, below)
}

/// Classify the profile shape from volume-at-price (prices ascending).
/// "D" balanced bell, "P" fat-top (buying climax/initiative), "b" fat-bottom
/// (selling), "B" double distribution.
pub fn classify_shape(prices: &[f64], volumes: &[f64]) -> &'static str {
    let n = prices.len();
    if n < 3 || volumes.len() != n {
        return "D";
    }
    let max_vol = volumes.iter().cloned().fold(0.0_f64, f64::max);
    if max_vol <= 0.0 {
        return "D";
    }
    let poc_idx = volumes
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(i, _)| i)
        .unwrap_or(0);

    // Double-distribution detection: a peak in each half separated by a valley.
    let mid = n / 2;
    let lo_peak = volumes[..mid].iter().cloned().fold(0.0_f64, f64::max);
    let hi_peak = volumes[mid..].iter().cloned().fold(0.0_f64, f64::max);
    let valley = volumes[mid.saturating_sub(1)..(mid + 1).min(n)]
        .iter()
        .cloned()
        .fold(f64::INFINITY, f64::min);
    if lo_peak >= 0.6 * max_vol && hi_peak >= 0.6 * max_vol && valley <= 0.35 * max_vol {
        return "B";
    }

    let pos = poc_idx as f64 / (n - 1) as f64;
    if pos >= 0.66 {
        "P"
    } else if pos <= 0.33 {
        "b"
    } else {
        "D"
    }
}

/// Compute the context scorecard for `today` against the prior completed days
/// (`history`, most-recent-last). Returns (score, label, "; "-joined reasons).
pub fn score_context(
    today: &DailySummary,
    history: &VecDeque<DailySummary>,
) -> (i32, String, String) {
    let mut score: i32 = 0;
    let mut reasons: Vec<String> = Vec::new();

    if let Some(prior) = history.back() {
        // 1. Open location vs prior value area.
        if today.open > prior.vah {
            score += 1;
            reasons.push("Open above prior VAH".into());
        } else if today.open < prior.val {
            score -= 1;
            reasons.push("Open below prior VAL".into());
        } else {
            reasons.push("Open inside prior value".into());
        }

        // 2. Close acceptance vs prior value area.
        if today.close > prior.vah {
            score += 2;
            reasons.push("Close accepted above VAH".into());
        } else if today.close < prior.val {
            score -= 2;
            reasons.push("Close accepted below VAL".into());
        }

        // 3. DPOC migration.
        if prior.poc > 0.0 {
            if today.poc > prior.poc * (1.0 + DPOC_MIGRATION_THRESH) {
                score += 1;
                reasons.push("POC migrating higher".into());
            } else if today.poc < prior.poc * (1.0 - DPOC_MIGRATION_THRESH) {
                score -= 1;
                reasons.push("POC migrating lower".into());
            }
        }
    } else {
        reasons.push("No prior day".into());
    }

    // 4. Single-print posture: buying tail (below value) is bullish, selling
    //    tail (above value) is bearish.
    let below = today.single_prints_below.len();
    let above = today.single_prints_above.len();
    if below > above {
        score += 1;
        reasons.push("Single-print buying tail".into());
    } else if above > below {
        score -= 1;
        reasons.push("Single-print selling tail".into());
    }

    // 5. Multi-day value migration (eq midpoint vs ~3 days ago).
    if history.len() >= MIGRATION_LOOKBACK {
        let oldest = &history[history.len() - MIGRATION_LOOKBACK];
        let old_eq = (oldest.vah + oldest.val) / 2.0;
        let today_eq = (today.vah + today.val) / 2.0;
        if old_eq > 0.0 {
            let drift = (today_eq - old_eq) / old_eq;
            if drift > VALUE_MIGRATION_THRESH {
                score += 1;
                reasons.push("Value migrating up".into());
            } else if drift < -VALUE_MIGRATION_THRESH {
                score -= 1;
                reasons.push("Value migrating down".into());
            }
        }
    }

    let score = score.clamp(-5, 5);
    let label = label_for(score);
    (score, label.to_string(), reasons.join("; "))
}

fn label_for(score: i32) -> &'static str {
    if score >= 4 {
        "Strong Bullish"
    } else if score >= 1 {
        "Moderate Bullish"
    } else if score <= -4 {
        "Strong Bearish"
    } else if score <= -1 {
        "Moderate Bearish"
    } else {
        "Neutral/Balanced"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(open: f64, close: f64, poc: f64, vah: f64, val: f64) -> DailySummary {
        DailySummary {
            open,
            close,
            poc,
            vah,
            val,
            single_prints_above: vec![],
            single_prints_below: vec![],
        }
    }

    #[test]
    fn strong_bullish_sequence() {
        // Three rising days, today opens & closes above prior value, POC up,
        // value migrated up, buying tail below.
        let mut hist: VecDeque<DailySummary> = VecDeque::new();
        hist.push_back(day(100.0, 101.0, 100.0, 102.0, 98.0));
        hist.push_back(day(101.0, 103.0, 102.0, 104.0, 100.0));
        hist.push_back(day(103.0, 106.0, 105.0, 107.0, 103.0)); // prior day

        let mut today = day(108.0, 111.0, 110.0, 112.0, 108.0);
        today.single_prints_below = vec![107.5];

        let (score, label, reasons) = score_context(&today, &hist);
        assert!(score >= 4, "expected strong bullish, got {score} ({reasons})");
        assert_eq!(label, "Strong Bullish");
    }

    #[test]
    fn strong_bearish_sequence() {
        let mut hist: VecDeque<DailySummary> = VecDeque::new();
        hist.push_back(day(110.0, 109.0, 110.0, 112.0, 108.0));
        hist.push_back(day(109.0, 106.0, 108.0, 110.0, 106.0));
        hist.push_back(day(106.0, 103.0, 105.0, 107.0, 103.0)); // prior day

        let mut today = day(102.0, 99.0, 100.0, 102.0, 98.0);
        today.single_prints_above = vec![102.5];

        let (score, label, reasons) = score_context(&today, &hist);
        assert!(score <= -4, "expected strong bearish, got {score} ({reasons})");
        assert_eq!(label, "Strong Bearish");
    }

    #[test]
    fn shape_classification() {
        // Fat top → P.
        let prices = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        let p_vols = vec![1.0, 1.0, 2.0, 3.0, 9.0];
        assert_eq!(classify_shape(&prices, &p_vols), "P");
        // Fat bottom → b.
        let b_vols = vec![9.0, 3.0, 2.0, 1.0, 1.0];
        assert_eq!(classify_shape(&prices, &b_vols), "b");
        // Bell → D.
        let d_vols = vec![1.0, 3.0, 9.0, 3.0, 1.0];
        assert_eq!(classify_shape(&prices, &d_vols), "D");
    }

    #[test]
    fn split_single_prints_basic() {
        let (above, below) = split_single_prints(&[90.0, 95.0, 105.0, 110.0], 104.0, 96.0);
        assert_eq!(above, vec![105.0, 110.0]);
        assert_eq!(below, vec![90.0, 95.0]);
    }
}

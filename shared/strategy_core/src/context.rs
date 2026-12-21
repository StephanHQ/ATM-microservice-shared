// shared/strategy_core/src/context.rs
use crate::runtime::Token;
use indicators_core::prelude::{CandleView, PivotEmission};

/// A view into the history of a specific data series (indicator values).
pub struct SeriesWindow<'a> {
    data: &'a [f64],
    current_idx: usize,
}

impl<'a> SeriesWindow<'a> {
    /// Get value at `lookback` bars ago.
    /// 0 = current bar, 1 = previous bar.
    pub fn get(&self, lookback: usize) -> Option<f64> {
        if lookback > self.current_idx { return None; }
        let idx = self.current_idx - lookback;
        if idx >= self.data.len() { return None; }
        let val = self.data[idx];
        if val.is_nan() { None } else { Some(val) }
    }

    /// Syntactic sugar for `get(0)`.
    pub fn current(&self) -> f64 {
        self.get(0).unwrap_or(f64::NAN)
    }
}

/// A view into the history of raw candles.
pub struct CandleWindow<'a> {
    data: &'a [CandleView],
    current_idx: usize,
}

impl<'a> CandleWindow<'a> {
    /// Get candle at `lookback` bars ago. 0 = current bar.
    pub fn get(&self, lookback: usize) -> Option<&'a CandleView> {
        if lookback > self.current_idx { return None; }
        self.data.get(self.current_idx - lookback)
    }
}

/// A single HTF Fibonacci level fetched from pre-computed analytics data.
/// Sourced from raw_candles at various timeframes (1h, 4h, 1d, 1W, 1M).
#[derive(Clone, Debug)]
pub struct HtfFibLevel {
    /// Timeframe label (e.g. "1h", "4h", "1d", "1W", "1M")
    pub timeframe: String,
    /// Fibonacci ratio this level represents (e.g. 0.618, 0.786)
    pub fib_ratio: f64,
    /// The computed price level
    pub price: f64,
}

/// A pre-computed higher-timeframe reference level (e.g. pdHigh, pwLow, pmEq).
/// Sourced from raw_candles via standalone prev_day_levels indicator jobs.
#[derive(Clone, Debug)]
pub struct HtfLevel {
    /// Which field: "high", "low", "open", "close", "eq"
    pub field: String,
    /// Which period: "D", "W", "M"
    pub period: String,
    /// The computed price level
    pub price: f64,
}

/// An untouched open level from the untouched_open indicator.
/// Multi-timeframe: 2h, 4h, 8h, D, W, M, 3M, Y.
#[derive(Clone, Debug)]
pub struct UntouchedLevel {
    /// The price of the untouched open
    pub price: f64,
    /// Timeframe label: "2h", "4h", "8h", "D", "W", "M", "3M", "Y"
    pub timeframe: String,
}

/// A POC (Point of Control) level from market profiles at a specific timeframe.
/// Sourced from charting.market_profiles computed by convert_trades_service.
#[derive(Clone, Debug)]
pub struct PocLevel {
    /// The POC price level
    pub price: f64,
    /// Timeframe of the profile: "1d", "1W", "1M"
    pub timeframe: String,
}

/// An anchored VWAP level from the anchored_vwap indicator.
/// Each level originates from a recent zigzag pivot.
#[derive(Clone, Debug)]
pub struct AnchoredVwapLevel {
    /// Current VWAP price
    pub price: f64,
    /// Whether the anchor originated from a swing high (true) or low (false)
    pub from_high: bool,
}

/// A TPO single-print level emitted at session close.
/// "Naked" by virtue of being in the active list — once a later trade
/// touches the price, the strategy removes the entry.
#[derive(Clone, Debug)]
pub struct SinglePrintLevel {
    /// The single-print price level
    pub price: f64,
    /// Session kind that produced the level (e.g. "DAILY", "4H", "RTH", "GLOBEX")
    pub session_kind: String,
    /// Bracket length (ms) used to detect the single print
    pub bracket_ms: i64,
}

/// A snapshot of the current 5-minute session template — bundle of state the
/// `SessionTemplateActor` aggregates from ticks and bars and publishes per
/// 5-min bar close. The strategy reads one snapshot per bar instead of
/// reconstructing this state internally.
#[derive(Clone, Debug, Default)]
pub struct SessionTemplate {
    pub ts_ms: i64,
    /// Average Candle Range over the 5-min bucket window.
    pub acr_5m: f64,
    /// Average Candle Range over the 10-min bucket window.
    pub acr_10m: f64,
    /// First-tick price of the current session window.
    pub session_open: f64,
    /// Highest trade price seen in the current session window.
    pub session_high: f64,
    /// Lowest trade price seen in the current session window.
    pub session_low: f64,
    /// UTC ms of the session window's start.
    pub session_start_ms: i64,
    /// Length of the session window in ms (e.g. 24 × 3_600_000 for DAILY).
    pub session_length_ms: i64,
}

/// The Execution Context passed to `strategy.update()`.
pub struct Context<'a> {
    history_buffers: &'a [Vec<f64>],
    candle_buffer: &'a [CandleView],
    current_idx: usize,
    pivots_buffer: &'a [Vec<PivotEmission>],

    /// Currently active (untouched) naked POC price levels.
    /// Populated by the strategy processor from `charting.market_profiles`.
    npoc_levels: &'a [f64],

    /// HTF Fibonacci retracement levels from raw_candles at multiple timeframes.
    /// Pre-computed by standalone fib_levels indicator jobs, fetched from
    /// analytics.analytics_indicators by the strategy processor.
    htf_fibs: &'a [HtfFibLevel],

    /// HTF prev_day_levels from raw_candles (daily/weekly/monthly).
    /// Pre-computed by standalone prev_day_levels indicator jobs.
    htf_levels: &'a [HtfLevel],

    /// Untouched open levels from the untouched_open indicator.
    /// Multi-timeframe: 2h/4h/8h/D/W/M/3M/Y.
    /// Pre-computed by standalone untouched_open indicator jobs.
    untouched_open_levels: &'a [UntouchedLevel],

    /// Multi-timeframe POC levels from market profiles (daily/weekly/monthly).
    /// Sourced from charting.market_profiles via the strategy processor.
    poc_levels: &'a [PocLevel],

    /// Anchored VWAP levels from recent zigzag pivots.
    /// Dynamic support/resistance lines originating from swing points.
    anchored_vwap_levels: &'a [AnchoredVwapLevel],

    /// TPO single-print levels emitted at session close. Each is "naked"
    /// (unrevisited) while present — the strategy processor removes
    /// entries inline as prices touch them.
    single_print_levels: &'a [SinglePrintLevel],

    /// Latest 5-min session-template snapshot published by
    /// `SessionTemplateActor`. `None` while the actor is warming up or
    /// not configured.
    session_template: Option<&'a SessionTemplate>,
}

impl<'a> Context<'a> {
    pub fn new(
        history_buffers: &'a [Vec<f64>],
        candle_buffer: &'a [CandleView],
        current_idx: usize,
        pivots_buffer: &'a [Vec<PivotEmission>],
        npoc_levels: &'a [f64],
    ) -> Self {
        Self {
            history_buffers,
            candle_buffer,
            current_idx,
            pivots_buffer,
            npoc_levels,
            htf_fibs: &[],
            htf_levels: &[],
            untouched_open_levels: &[],
            poc_levels: &[],
            anchored_vwap_levels: &[],
            single_print_levels: &[],
            session_template: None,
        }
    }

    /// Constructor with HTF fib levels (backward compat).
    pub fn with_htf_fibs(
        history_buffers: &'a [Vec<f64>],
        candle_buffer: &'a [CandleView],
        current_idx: usize,
        pivots_buffer: &'a [Vec<PivotEmission>],
        npoc_levels: &'a [f64],
        htf_fibs: &'a [HtfFibLevel],
    ) -> Self {
        Self {
            history_buffers,
            candle_buffer,
            current_idx,
            pivots_buffer,
            npoc_levels,
            htf_fibs,
            htf_levels: &[],
            untouched_open_levels: &[],
            poc_levels: &[],
            anchored_vwap_levels: &[],
            single_print_levels: &[],
            session_template: None,
        }
    }

    /// Full constructor with HTF fib levels AND HTF reference levels.
    pub fn with_htf_data(
        history_buffers: &'a [Vec<f64>],
        candle_buffer: &'a [CandleView],
        current_idx: usize,
        pivots_buffer: &'a [Vec<PivotEmission>],
        npoc_levels: &'a [f64],
        htf_fibs: &'a [HtfFibLevel],
        htf_levels: &'a [HtfLevel],
    ) -> Self {
        Self {
            history_buffers,
            candle_buffer,
            current_idx,
            pivots_buffer,
            npoc_levels,
            htf_fibs,
            htf_levels,
            untouched_open_levels: &[],
            poc_levels: &[],
            anchored_vwap_levels: &[],
            single_print_levels: &[],
            session_template: None,
        }
    }

    /// Full constructor with all data sources including untouched opens.
    pub fn with_all_data(
        history_buffers: &'a [Vec<f64>],
        candle_buffer: &'a [CandleView],
        current_idx: usize,
        pivots_buffer: &'a [Vec<PivotEmission>],
        npoc_levels: &'a [f64],
        htf_fibs: &'a [HtfFibLevel],
        htf_levels: &'a [HtfLevel],
        untouched_open_levels: &'a [UntouchedLevel],
    ) -> Self {
        Self {
            history_buffers,
            candle_buffer,
            current_idx,
            pivots_buffer,
            npoc_levels,
            htf_fibs,
            htf_levels,
            untouched_open_levels,
            poc_levels: &[],
            anchored_vwap_levels: &[],
            single_print_levels: &[],
            session_template: None,
        }
    }

    /// Full constructor with all data sources including POC levels and anchored VWAPs.
    pub fn with_full_data(
        history_buffers: &'a [Vec<f64>],
        candle_buffer: &'a [CandleView],
        current_idx: usize,
        pivots_buffer: &'a [Vec<PivotEmission>],
        npoc_levels: &'a [f64],
        htf_fibs: &'a [HtfFibLevel],
        htf_levels: &'a [HtfLevel],
        untouched_open_levels: &'a [UntouchedLevel],
        poc_levels: &'a [PocLevel],
        anchored_vwap_levels: &'a [AnchoredVwapLevel],
    ) -> Self {
        Self {
            history_buffers,
            candle_buffer,
            current_idx,
            pivots_buffer,
            npoc_levels,
            htf_fibs,
            htf_levels,
            untouched_open_levels,
            poc_levels,
            anchored_vwap_levels,
            single_print_levels: &[],
            session_template: None,
        }
    }

    /// Chainable setter: attach TPO single-print levels.
    pub fn with_single_prints(mut self, sps: &'a [SinglePrintLevel]) -> Self {
        self.single_print_levels = sps;
        self
    }

    /// Chainable setter: attach a SessionTemplate snapshot.
    pub fn with_session_template(mut self, st: &'a SessionTemplate) -> Self {
        self.session_template = Some(st);
        self
    }

    /// Access a calculated series (indicator) history.
    pub fn series(&self, token: Token<f64>) -> SeriesWindow<'a> {
        SeriesWindow {
            data: &self.history_buffers[token.idx],
            current_idx: self.current_idx,
        }
    }

    /// Access the raw candle history.
    pub fn candles(&self) -> CandleWindow<'a> {
        CandleWindow {
            data: self.candle_buffer,
            current_idx: self.current_idx,
        }
    }

    /// Retrieve events for a Pivot dependency (current bar only).
    pub fn get_pivots(&self, token: Token<Vec<PivotEmission>>) -> &[PivotEmission] {
        self.pivots_buffer
            .get(token.idx)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Currently active (untouched) naked POC price levels.
    pub fn npoc_levels(&self) -> &[f64] {
        self.npoc_levels
    }

    /// HTF Fibonacci levels from raw_candles at multiple timeframes.
    /// Returns all pre-computed fib levels (both 0.618 and 0.786 across all TFs).
    /// Use `htf_fib_prices()` for a flat slice of just the price values.
    pub fn htf_fibs(&self) -> &[HtfFibLevel] {
        self.htf_fibs
    }

    /// Convenience: flat list of all HTF fib price levels for proximity checks.
    /// Allocates a Vec — call sparingly (e.g., once per bar, not per-level).
    pub fn htf_fib_prices(&self) -> Vec<f64> {
        self.htf_fibs
            .iter()
            .filter(|f| f.price > 0.0 && f.price.is_finite())
            .map(|f| f.price)
            .collect()
    }

    /// HTF reference levels (prev day/week/month high/low/open/close/eq).
    /// Pre-computed from raw_candles by standalone prev_day_levels jobs.
    pub fn htf_levels(&self) -> &[HtfLevel] {
        self.htf_levels
    }

    /// Look up a specific HTF level by field + period.
    /// e.g. `htf_level("high", "D")` → previous daily high.
    /// Returns 0.0 if not found.
    pub fn htf_level(&self, field: &str, period: &str) -> f64 {
        self.htf_levels
            .iter()
            .find(|l| l.field == field && l.period == period)
            .map(|l| l.price)
            .unwrap_or(0.0)
    }

    /// Untouched open levels across all timeframes.
    pub fn untouched_open_levels(&self) -> &[UntouchedLevel] {
        self.untouched_open_levels
    }

    /// Convenience: flat list of untouched open prices for proximity checks.
    pub fn untouched_open_prices(&self) -> Vec<f64> {
        self.untouched_open_levels
            .iter()
            .filter(|l| l.price > 0.0 && l.price.is_finite())
            .map(|l| l.price)
            .collect()
    }

    /// Multi-timeframe POC levels from market profiles.
    pub fn poc_levels(&self) -> &[PocLevel] {
        self.poc_levels
    }

    /// Convenience: flat list of POC prices for proximity checks.
    pub fn poc_prices(&self) -> Vec<f64> {
        self.poc_levels
            .iter()
            .filter(|l| l.price > 0.0 && l.price.is_finite())
            .map(|l| l.price)
            .collect()
    }

    /// Anchored VWAP levels from recent zigzag pivots.
    pub fn anchored_vwap_levels(&self) -> &[AnchoredVwapLevel] {
        self.anchored_vwap_levels
    }

    /// Active TPO single-print (naked) levels.
    pub fn single_print_levels(&self) -> &[SinglePrintLevel] {
        self.single_print_levels
    }

    /// Latest 5-minute session-template snapshot, if any.
    pub fn session_template(&self) -> Option<&SessionTemplate> {
        self.session_template
    }

    /// Convenience: flat list of anchored VWAP prices for proximity checks.
    pub fn anchored_vwap_prices(&self) -> Vec<f64> {
        self.anchored_vwap_levels
            .iter()
            .filter(|l| l.price > 0.0 && l.price.is_finite())
            .map(|l| l.price)
            .collect()
    }

    /// Collect ALL significant levels into a flat list of (price, tier) tuples.
    /// Used by snap_tp_to_level and next_level_beyond.
    pub fn all_levels_with_tier(&self) -> Vec<(f64, &'a str)> {
        let mut levels = Vec::new();

        // HTF levels (daily/weekly/monthly)
        for l in self.htf_levels {
            if l.price > 0.0 && l.price.is_finite() {
                levels.push((l.price, l.period.as_str()));
            }
        }

        // Naked POCs
        for &lv in self.npoc_levels {
            if lv > 0.0 && lv.is_finite() {
                levels.push((lv, "D"));
            }
        }

        // Multi-TF POCs
        for l in self.poc_levels {
            if l.price > 0.0 && l.price.is_finite() {
                let tier = match l.timeframe.as_str() {
                    "1W" | "W" => "W",
                    "1M" | "M" => "M",
                    _ => "D",
                };
                levels.push((l.price, tier));
            }
        }

        // Untouched opens
        for l in self.untouched_open_levels {
            if l.price > 0.0 && l.price.is_finite() {
                levels.push((l.price, l.timeframe.as_str()));
            }
        }

        // HTF fibs
        for f in self.htf_fibs {
            if f.price > 0.0 && f.price.is_finite() {
                levels.push((f.price, f.timeframe.as_str()));
            }
        }

        // Anchored VWAPs (intraday tier)
        for a in self.anchored_vwap_levels {
            if a.price > 0.0 && a.price.is_finite() {
                levels.push((a.price, "intraday"));
            }
        }

        // TPO single prints — tier mirrors the session kind that produced them.
        // DAILY → D, 4H → intraday, RTH/GLOBEX → intraday, anything else → Micro.
        for sp in self.single_print_levels {
            if sp.price > 0.0 && sp.price.is_finite() {
                let tier = match sp.session_kind.as_str() {
                    "DAILY" | "D" | "1d" => "D",
                    "W" | "1W"           => "W",
                    "M" | "1M"           => "M",
                    "4H" | "RTH" | "GLOBEX" | "intraday" => "intraday",
                    _                     => "micro",
                };
                levels.push((sp.price, tier));
            }
        }

        // Session template structural levels (open/high/low).
        if let Some(st) = self.session_template {
            for p in [st.session_open, st.session_high, st.session_low] {
                if p > 0.0 && p.is_finite() {
                    levels.push((p, "intraday"));
                }
            }
        }

        levels
    }
}
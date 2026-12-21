//! # nautilus-analysis 0.56 — available statistics
//!
//! | Statistic      | Method                           | Used here |
//! |----------------|----------------------------------|-----------|
//! | WinRate {}     | calculate_from_realized_pnls     | ✓         |
//! | AvgWinner {}   | calculate_from_realized_pnls     | ✓         |
//! | AvgLoser {}    | calculate_from_realized_pnls     | ✓ (.abs())|
//! | SortinoRatio   | calculate_from_returns (BTreeMap)| ✓ period=1|
//! | ProfitFactor   | calculate_from_returns only      | ✗ kept manual (no realized_pnls variant) |
//! | MaxDrawdown {} | calculate_from_returns → pct     | ✗ kept manual (field is absolute BTC)    |
//! | SharpeRatio    | calculate_from_returns           | ✗ not published                          |
//! | CalmarRatio    | calculate_from_returns           | ✗ not published                          |
//! | CAGR           | calculate_from_returns           | ✗ not published                          |
//! | R² (lin.regr.) | NOT IN CRATE                     | ✗ kept manual                            |
//!
//! # Position tracking
//!
//! Subscribes to `PositionEvent` (Opened / Changed / Closed) via the NT MessageBus rather than
//! reconstructing net position from raw `OrderFilled` events.  This eliminates the position-flip
//! double-count bug that existed in the previous `process_fill` implementation: when a long was
//! flipped to short in a single fill the old code counted two round trips.  `PositionClosed` fires
//! exactly once per completed round trip.
//!
//! PnL is computed from `avg_px_open` / `avg_px_close` on `PositionClosed` using the inverse-
//! perpetual formula (BTC-settled):  pnl = qty × (1/entry − 1/exit) for longs.
//! This avoids relying on `realized_pnl: Option<Money>` whose currency may be USD for inverse perps.
//!
//! # Per-label stats
//!
//! Each round trip stores the strategy label extracted from the closing event's `strategy_id`
//! (`StrategyId::get_tag()` returns the suffix after the last '-', e.g. "cctr_tr44x26").
//! Aggregate stats are published to `portfolio:stats:{instrument_id}`.
//! Per-label stats are published to `portfolio:stats:{instrument_id}:{label}`.

use std::collections::HashMap;
use std::fmt;

use metrics::{gauge, histogram};
use nautilus_analysis::Returns;
use nautilus_analysis::statistic::PortfolioStatistic;
use nautilus_analysis::statistics::loser_avg::AvgLoser;
use nautilus_analysis::statistics::sortino_ratio::SortinoRatio;
use nautilus_analysis::statistics::win_rate::WinRate;
use nautilus_analysis::statistics::winner_avg::AvgWinner;
use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::actor::registry::get_actor_unchecked;
use nautilus_common::msgbus;
use nautilus_common::msgbus::mstr::{MStr, Pattern};
use nautilus_common::msgbus::switchboard::get_event_position_topic;
use nautilus_common::msgbus::typed_handler::TypedHandler;
use nautilus_common::nautilus_actor;
use nautilus_core::UnixNanos;
use nautilus_model::enums::PositionSide;
use nautilus_model::events::position::PositionEvent;
use nautilus_model::identifiers::{ActorId, InstrumentId, StrategyId};
use tokio::sync::mpsc::UnboundedSender;

use crate::config::PortfolioStatsActorConfig;
use crate::redis_publisher::RedisMsg;

struct RoundTrip {
    pnl: f64,
    return_pct: f64, // pnl / BTC entry cost = pnl * avg_entry / close_qty
    ts_ns: u64,      // fill timestamp; used to build Returns BTreeMap for Sortino
    label: String,   // StrategyId::get_tag() — last '-'-delimited component
}

struct StatsSnapshot {
    n_trades: u64,
    win_rate: f64,
    total_pnl: f64,
    profit_factor: f64,
    max_dd: f64,
    peak_equity: f64,
    avg_win: f64,
    avg_loss: f64,
    sortino: f64,
    r_squared: f64,
}

/// Compute portfolio statistics for an arbitrary slice of round trips.
/// Returns `None` if the slice is empty.
fn compute_stats<'a>(trips: impl Iterator<Item = &'a RoundTrip>) -> Option<StatsSnapshot> {
    let trips: Vec<&RoundTrip> = trips.collect();
    if trips.is_empty() {
        return None;
    }

    let pnls: Vec<f64> = trips.iter().map(|r| r.pnl).collect();

    let win_rate  = WinRate {}.calculate_from_realized_pnls(&pnls).unwrap_or(0.0);
    let avg_win   = AvgWinner {}.calculate_from_realized_pnls(&pnls).unwrap_or(0.0);
    let avg_loss  = AvgLoser {}.calculate_from_realized_pnls(&pnls).unwrap_or(0.0).abs();

    let gross_win:  f64 = pnls.iter().filter(|&&p| p > 0.0).sum();
    let gross_loss: f64 = pnls.iter().filter(|&&p| p <= 0.0).map(|p| p.abs()).sum();
    let profit_factor = if gross_loss > 0.0 { gross_win / gross_loss } else { f64::MAX };

    let total_pnl: f64 = pnls.iter().sum();

    let mut equity_curve: Vec<f64> = Vec::with_capacity(trips.len() + 1);
    equity_curve.push(0.0);
    let mut equity = 0.0f64;
    let mut peak   = 0.0f64;
    let mut max_dd = 0.0f64;
    for rt in &trips {
        equity += rt.pnl;
        equity_curve.push(equity);
        if equity > peak { peak = equity; }
        let dd = peak - equity;
        if dd > max_dd { max_dd = dd; }
    }

    let returns: Returns = trips.iter()
        .map(|rt| (UnixNanos::from(rt.ts_ns), rt.return_pct))
        .collect();
    let sortino = SortinoRatio::new(Some(1))
        .calculate_from_returns(&returns)
        .unwrap_or(0.0);

    let nc = equity_curve.len() as f64;
    let r_squared = if nc < 3.0 {
        0.0
    } else {
        let x_mean = (nc - 1.0) / 2.0;
        let y_mean = equity_curve.iter().sum::<f64>() / nc;
        let sxy: f64 = equity_curve.iter().enumerate()
            .map(|(i, &y)| (i as f64 - x_mean) * (y - y_mean))
            .sum();
        let sxx: f64 = equity_curve.iter().enumerate()
            .map(|(i, _)| { let d = i as f64 - x_mean; d * d })
            .sum();
        let ss_tot: f64 = equity_curve.iter()
            .map(|&y| { let d = y - y_mean; d * d })
            .sum();
        if ss_tot < 1e-20 || sxx < 1e-20 {
            0.0
        } else {
            let slope     = sxy / sxx;
            let intercept = y_mean - slope * x_mean;
            let ss_res: f64 = equity_curve.iter().enumerate()
                .map(|(i, &y)| { let d = y - (slope * i as f64 + intercept); d * d })
                .sum();
            (1.0 - ss_res / ss_tot).max(0.0)
        }
    };

    Some(StatsSnapshot { n_trades: trips.len() as u64, win_rate, total_pnl, profit_factor, max_dd, peak_equity: peak, avg_win, avg_loss, sortino, r_squared })
}

pub struct PortfolioStatsActor {
    core: DataActorCore,
    instrument_id: InstrumentId,
    strategy_id: Option<StrategyId>,
    // Aggregate open position (updated from position events)
    net_qty: f64,   // positive = long, negative = short (in contracts)
    avg_entry: f64, // average entry price
    // Per-label open position: label → (net_qty, avg_entry)
    label_positions: HashMap<String, (f64, f64)>,
    // Completed round trips
    round_trips: Vec<RoundTrip>,
    // Redis
    stream_key: String,
    tx: UnboundedSender<RedisMsg>,
    // Timer
    publish_interval_s: u64,
    last_publish_ns: i64,
    // Fill latency: timestamp (ns) when the position was last opened.
    entry_fill_ns: Option<i64>,
}

nautilus_actor!(PortfolioStatsActor);

impl fmt::Debug for PortfolioStatsActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PortfolioStatsActor({})", self.instrument_id)
    }
}

impl PortfolioStatsActor {
    pub fn new(cfg: &PortfolioStatsActorConfig, tx: UnboundedSender<RedisMsg>) -> anyhow::Result<Self> {
        let instrument_id = InstrumentId::from(cfg.instrument_id.as_str());
        let strategy_id = match &cfg.strategy_id {
            Some(s) => {
                if !s.contains('-') {
                    anyhow::bail!(
                        "PortfolioStatsActor: strategy_id '{}' must contain a dash. \
                         Provide the full StrategyId (e.g. 'CctrStrategy-BTCUSD-INVERSE.BYBIT-44x26-cctr_tr44x26') \
                         or omit the field to subscribe to all position events.",
                        s
                    );
                }
                Some(StrategyId::from(s.as_str()))
            }
            None => None,
        };
        let stream_key    = format!("portfolio:stats:{}", cfg.instrument_id);
        let actor_id      = format!("PortfolioStatsActor-{}", cfg.instrument_id);

        Ok(Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            instrument_id,
            strategy_id,
            net_qty: 0.0,
            avg_entry: 0.0,
            label_positions: HashMap::new(),
            round_trips: Vec::new(),
            stream_key,
            tx,
            publish_interval_s: cfg.publish_interval_s,
            last_publish_ns: 0,
            entry_fill_ns: None,
        })
    }

    fn handle_position_event(&mut self, event: &PositionEvent) {
        match event {
            PositionEvent::PositionOpened(e) => {
                if e.instrument_id != self.instrument_id { return; }
                let qty = e.quantity.as_f64();
                let net = if e.side == PositionSide::Long { qty } else { -qty };
                self.net_qty   = net;
                self.avg_entry = e.avg_px_open;
                self.entry_fill_ns = Some(e.ts_event.as_u64() as i64);
                let label = e.strategy_id.get_tag().to_owned();
                self.label_positions.insert(label, (net, e.avg_px_open));
            }
            PositionEvent::PositionChanged(e) => {
                if e.instrument_id != self.instrument_id { return; }
                let qty = e.quantity.as_f64();
                let net = if e.side == PositionSide::Long { qty } else { -qty };
                self.net_qty   = net;
                self.avg_entry = e.avg_px_open;
                let label = e.strategy_id.get_tag().to_owned();
                self.label_positions.insert(label, (net, e.avg_px_open));
            }
            PositionEvent::PositionClosed(e) => {
                if e.instrument_id != self.instrument_id { return; }
                let close_qty    = e.quantity.as_f64();
                let avg_px_open  = e.avg_px_open;
                let avg_px_close = e.avg_px_close.unwrap_or(avg_px_open);
                let strat        = self.stream_key.clone();
                let label        = e.strategy_id.get_tag().to_owned();

                let pnl = if e.side == PositionSide::Long {
                    close_qty * (1.0 / avg_px_open - 1.0 / avg_px_close)
                } else {
                    close_qty * (1.0 / avg_px_close - 1.0 / avg_px_open)
                };

                let entry_cost_btc = close_qty / avg_px_open;
                let return_pct = if entry_cost_btc > 1e-12 { pnl / entry_cost_btc } else { 0.0 };
                let ts_ns = e.ts_event.as_u64();
                self.round_trips.push(RoundTrip { pnl, return_pct, ts_ns, label: label.clone() });
                self.label_positions.remove(&label);

                if let Some(entry_ns) = self.entry_fill_ns.take() {
                    let latency_ms = (e.ts_event.as_u64() as i64 - entry_ns).max(0) as f64 / 1e6;
                    histogram!(crate::metrics::FILL_LATENCY_MS, "strategy" => strat)
                        .record(latency_ms);
                }

                self.net_qty   = 0.0;
                self.avg_entry = 0.0;

                self.publish(e.ts_event.as_u64() as i64 / 1_000_000);
                self.last_publish_ns = e.ts_event.as_u64() as i64;
            }
            _ => {}
        }
    }

    fn send_stats(
        &self,
        snap: &StatsSnapshot,
        stream_key: &str,
        net_qty: f64,
        avg_entry: f64,
        ts_ms: i64,
    ) {
        let pos_side = if net_qty > 1e-10 {
            "long"
        } else if net_qty < -1e-10 {
            "short"
        } else {
            "flat"
        };
        let _ = self.tx.send(RedisMsg::PortfolioStats {
            stream_key: stream_key.to_owned(),
            ts_ms,
            n_trades: snap.n_trades,
            win_rate: snap.win_rate,
            total_pnl: snap.total_pnl,
            profit_factor: snap.profit_factor,
            max_dd: snap.max_dd,
            avg_win: snap.avg_win,
            avg_loss: snap.avg_loss,
            net_qty,
            avg_entry,
            pos_side: pos_side.to_string(),
            sortino: snap.sortino,
            r_squared: snap.r_squared,
        });
    }

    fn publish(&self, ts_ms: i64) {
        if self.round_trips.is_empty() {
            return;
        }

        // ── aggregate ─────────────────────────────────────────────────────────
        if let Some(snap) = compute_stats(self.round_trips.iter()) {
            let strat = self.stream_key.clone();
            // Prometheus gauges (aggregate only)
            gauge!(crate::metrics::EQUITY_BTC, "strategy" => strat.clone())
                .set(snap.total_pnl); // total_pnl is cumulative equity in BTC
            let dd_pct = if snap.peak_equity > 1e-12 { snap.max_dd / snap.peak_equity } else { 0.0 };
            gauge!(crate::metrics::DRAWDOWN_PCT, "strategy" => strat.clone()).set(dd_pct);
            let open = if self.net_qty.abs() > 1e-10 { 1.0 } else { 0.0 };
            gauge!(crate::metrics::POSITIONS_OPEN, "strategy" => strat).set(open);

            self.send_stats(&snap, &self.stream_key, self.net_qty, self.avg_entry, ts_ms);
        }

        // ── per-label ─────────────────────────────────────────────────────────
        let mut labels: Vec<&str> = self.round_trips.iter().map(|r| r.label.as_str()).collect();
        labels.sort_unstable();
        labels.dedup();

        for label in labels {
            if let Some(snap) = compute_stats(self.round_trips.iter().filter(|r| r.label == label)) {
                let key = format!("{}:{}", self.stream_key, label);
                let (net_qty, avg_entry) = self.label_positions
                    .get(label)
                    .copied()
                    .unwrap_or((0.0, 0.0));
                self.send_stats(&snap, &key, net_qty, avg_entry, ts_ms);
            }
        }
    }
}

impl DataActor for PortfolioStatsActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        let actor_id = self.actor_id().inner();
        let pattern: MStr<Pattern> = match self.strategy_id {
            Some(sid) => get_event_position_topic(sid).into(),
            None      => "events.position.*".into(),
        };
        let handler = TypedHandler::from(move |event: &PositionEvent| {
            get_actor_unchecked::<Self>(&actor_id).handle_position_event(event);
        });
        msgbus::subscribe_position_events(pattern, handler, None);
        Ok(())
    }
}

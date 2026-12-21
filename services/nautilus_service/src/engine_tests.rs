//! Runs the orders of `CctrStrategy` and `BarOrderStrategy` and the funding payments through the
//! real backtest engine, on one made-up trade per second. A scripted strategy makes the decisions.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use historical_events::FundingRateEvent;
use indicators_core::candle_view::CandleView;
use indicators_core::prelude::TradeView;
use nautilus_backtest::config::{BacktestEngineConfig, SimulatedVenueConfig};
use nautilus_backtest::engine::BacktestEngine;
use nautilus_common::logging::logger::LoggerConfig;
use nautilus_core::UnixNanos;
use nautilus_execution::models::latency::StaticLatencyModel;
use nautilus_model::data::{CustomData, Data, DataType, TradeTick};
use nautilus_model::enums::{AccountType, AggressorSide, BookType, OmsType};
use nautilus_model::events::OrderEventAny;
use nautilus_model::identifiers::{InstrumentId, TradeId, Venue};
use nautilus_model::orders::Order;
use nautilus_model::types::{Money, Price, Quantity};
use serde_json::json;
use strategy_core::context::Context;
use strategy_core::runtime::{DynStrategy, StrategyFactory};
use strategy_core::types::{Decision, Side, TraceLog};

use crate::actors::funding_rate::{FundingPayment, FundingRateActor};
use crate::actors::tick_fanout::TickFanoutActor;
use crate::config::{BarOrderStrategyConfig, CctrStrategyConfig, TickFanoutActorConfig};
use crate::strategies::bar_strategy::BarOrderStrategy;
use crate::strategies::cctr::CctrStrategy;

const INSTRUMENT: &str = "BTCUSD-INVERSE.BYBIT";
const SECOND: u64 = 1_000_000_000;
const START: u64 = 1_700_006_400 * SECOND; // 2023-11-15 00:00 UTC

// ─── Scripted strategy ───────────────────────────────────────────────────────

/// Makes each decision at the given second.
#[derive(Default)]
struct Script {
    on_ticks: bool,
    /// Trades candles of one second through `BarOrderStrategy`, as range trading does with minutes.
    on_bars: bool,
    keeps_runner: bool,
    decisions: VecDeque<(u64, Decision)>,
}

thread_local! {
    /// The script of the running test. Every test has its own thread.
    static SCRIPT: RefCell<Script> = RefCell::default();
    /// What the script was told about its entry orders.
    static REPORTS: RefCell<Vec<String>> = RefCell::default();
}

inventory::submit! {
    StrategyFactory { id: "script", ctor: |_, _| Ok((Box::new(SCRIPT.take()), Vec::new())) }
}

impl Script {
    fn due(&mut self, ts_ms: i64) -> Option<Decision> {
        let second = (ts_ms as u64 * 1_000_000 - START) / SECOND;
        self.decisions.pop_front_if(|(at, _)| *at <= second).map(|(_, decision)| decision)
    }
}

impl DynStrategy for Script {
    fn id(&self) -> &'static str {
        "script"
    }
    fn update(&mut self, c: &CandleView, _: &Context, _: &mut TraceLog) -> Option<Decision> {
        if self.on_ticks { None } else { self.due(c.ts_ms) }
    }
    fn update_trade(&mut self, t: &TradeView, _: &Context, _: &mut TraceLog) -> Option<Decision> {
        self.due(t.ts_ms)
    }
    fn trades_on_ticks(&self) -> bool {
        self.on_ticks
    }
    fn keeps_runner(&self) -> bool {
        self.keeps_runner
    }
    fn on_entry_filled(&mut self, price: f64) {
        REPORTS.with_borrow_mut(|reports| reports.push(format!("filled at {price}")));
    }
    fn on_entry_missed(&mut self) {
        REPORTS.with_borrow_mut(|reports| reports.push("missed".to_string()));
    }
}

fn decision(side: Side, entry: f64, stop: f64, target: f64, part: f64) -> Decision {
    Decision {
        side,
        entry,
        stop_loss: Some(stop),
        take_profit: Some(target),
        exit_size_pct: Some(part),
        label: None,
        ts_override: None,
        extra: None,
    }
}

// ─── Engine ──────────────────────────────────────────────────────────────────

#[derive(Debug, Default)]
struct Outcome {
    /// Fills and cancels, with the second they happened.
    orders: Vec<String>,
    /// What each fill cost, in the same order.
    fees: Vec<String>,
    reports: Vec<String>,
    funding: Vec<FundingPayment>,
}

/// Runs `script` over one trade per second: sells on the way down, otherwise buys. Orders and
/// cancels reach the exchange after `order_ms` and `cancel_ms`. `funding` holds the second and
/// rate of a settlement.
fn run(
    script: Script,
    prices: &[f64],
    (order_ms, cancel_ms): (u64, u64),
    funding: Option<(u64, f64)>,
) -> Outcome {
    let iid = InstrumentId::from(INSTRUMENT);
    let ms = |ms: u64| UnixNanos::from(ms * 1_000_000);
    let at = |second: u64| UnixNanos::from(START + second * SECOND);

    let quiet = LoggerConfig { bypass_logging: true, ..Default::default() };
    let mut engine =
        BacktestEngine::new(BacktestEngineConfig { logging: quiet, ..Default::default() }).unwrap();
    let venue = SimulatedVenueConfig::builder()
        .venue(Venue::from("BYBIT"))
        .oms_type(OmsType::Hedging)
        .account_type(AccountType::Margin)
        .book_type(BookType::L1_MBP)
        .starting_balances(vec![Money::from("1 BTC")])
        .latency_model(Box::new(StaticLatencyModel::new(ms(0), ms(order_ms), ms(0), ms(cancel_ms))))
        .build()
        .unwrap();
    engine.add_venue(venue).unwrap();
    // A config that says nothing about fees.
    let settings: crate::InstrumentCfg =
        serde_json::from_value(json!({ "instrument_id": INSTRUMENT, "product_type": "inverse" }))
            .unwrap();
    let (taker, maker) = (settings.taker_fee_pct, settings.maker_fee_pct);
    let instrument =
        crate::build_instrument(INSTRUMENT, &settings.product_type, 0.5, 0, taker, maker).unwrap();
    engine.add_instrument(&instrument).unwrap();

    let on_bars = script.on_bars;
    SCRIPT.set(script);
    // One-dollar candles: every price change closes one.
    let config: CctrStrategyConfig = serde_json::from_value(json!({
        "instrument_id": INSTRUMENT, "strategy_id": "script",
        "tick_trend": 1.0, "tick_reversal": 1.0, "trade_size": "100", "price_precision": 1,
    }))
    .unwrap();
    let bar_config: BarOrderStrategyConfig = serde_json::from_value(json!({
        "instrument_id": INSTRUMENT, "strategy_id": "script",
        "bar_step": 1, "bar_aggregation": "SECOND", "trade_size": "100", "price_precision": 1,
    }))
    .unwrap();
    let fanout = TickFanoutActorConfig { instrument_id: INSTRUMENT.to_string() };
    let payments = Arc::new(Mutex::new(Vec::new()));
    engine.add_actor(TickFanoutActor::new(&fanout)).unwrap();
    if on_bars {
        engine.add_strategy(BarOrderStrategy::new_backtest(&bar_config, None).unwrap()).unwrap();
    } else {
        engine.add_strategy(CctrStrategy::new_backtest(&config).unwrap()).unwrap();
    }
    engine
        .add_strategy(FundingRateActor::new(vec![iid], Arc::clone(&payments), None).unwrap())
        .unwrap();

    let mut data: Vec<Data> = (0..prices.len())
        .map(|i| {
            let falling = i > 0 && prices[i] < prices[i - 1];
            Data::Trade(TradeTick {
                instrument_id: iid,
                price: Price::new(prices[i], 1),
                size: Quantity::from("1000"),
                aggressor_side: if falling { AggressorSide::Seller } else { AggressorSide::Buyer },
                trade_id: TradeId::new(i.to_string()),
                ts_event: at(i as u64),
                ts_init: at(i as u64),
            })
        })
        .collect();
    if let Some((second, rate)) = funding {
        let (ts_event, ts_init) = (at(second), at(second));
        let event = FundingRateEvent { instrument_id: iid, rate, mark_price: 0.0, ts_event, ts_init };
        data.push(Data::Custom(CustomData::new(
            Arc::new(event),
            DataType::new("FundingRateEvent", None, None),
        )));
    }
    engine.add_data(data, None, false, true).unwrap();
    engine.run(None, None, None, false).unwrap();

    let mut orders: Vec<(u64, String)> = Vec::new();
    let mut fees: Vec<(u64, String)> = Vec::new();
    let cache = engine.kernel().cache();
    for order in cache.borrow().orders(None, None, None, None, None) {
        for event in order.events() {
            match event {
                OrderEventAny::Filled(fill) => {
                    let ts = fill.ts_event.as_u64();
                    let text = format!("{} {} at {}", fill.order_side, fill.last_qty, fill.last_px);
                    orders.push((ts, text));
                    fees.push((ts, fill.commission.map_or("none".into(), |fee| fee.to_string())));
                }
                OrderEventAny::Canceled(cancel) => {
                    orders.push((cancel.ts_event.as_u64(), "cancelled".to_string()));
                }
                _ => {}
            }
        }
    }
    orders.sort();
    fees.sort();
    Outcome {
        orders: orders
            .into_iter()
            .map(|(ts, text)| format!("{}s: {text}", (ts - START) / SECOND))
            .collect(),
        fees: fees.into_iter().map(|(_, fee)| fee).collect(),
        reports: REPORTS.take(),
        funding: payments.lock().unwrap().clone(),
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

/// Waits at 49,990 for a long with its stop at 49,980 and its target at 50,010.
fn waiting_long() -> Script {
    let entry = decision(Side::LongEnter, 49_990.0, 49_980.0, 50_010.0, 0.0);
    Script { decisions: [(1, entry)].into(), ..Default::default() }
}

/// Target first, then back through the entry.
const TARGET_THEN_ENTRY: [f64; 9] = [
    50_000.0, 50_002.0, 50_005.0, 50_012.0, 50_005.0, 49_995.0, 49_985.0, 49_992.0, 49_995.0,
];

/// Down through the entry, then up through the target.
const ENTRY_THEN_TARGET: [f64; 7] =
    [50_000.0, 49_995.0, 49_985.0, 49_995.0, 50_012.0, 50_020.0, 50_015.0];

#[test]
fn takes_back_an_entry_whose_target_is_already_reached() {
    let outcome = run(waiting_long(), &TARGET_THEN_ENTRY, (0, 0), None);
    assert_eq!(outcome.orders, ["4s: cancelled"]);
    assert_eq!(outcome.reports, ["missed"]);
}

#[test]
fn repeats_a_cancel_that_overtakes_its_order() {
    // The order arrives 3.5 seconds after it was sent, the first cancel at once.
    let outcome = run(waiting_long(), &TARGET_THEN_ENTRY, (3_500, 0), None);
    assert_eq!(outcome.orders, ["5s: cancelled"]);
    assert_eq!(outcome.reports, ["missed"]);
}

#[test]
fn closes_an_entry_that_fills_before_the_cancel_arrives() {
    let outcome = run(waiting_long(), &TARGET_THEN_ENTRY, (0, 2_500), None);
    assert_eq!(outcome.orders, ["6s: BUY 100 at 49990.0", "6s: SELL 100 at 49985.0"]);
    assert_eq!(outcome.reports, ["filled at 49990"]);
}

#[test]
fn closes_at_the_target_unless_a_runner_is_kept() {
    let all = run(waiting_long(), &ENTRY_THEN_TARGET, (0, 0), None);
    assert_eq!(all.orders, ["2s: BUY 100 at 49990.0", "4s: SELL 100 at 50012.0"]);

    let script = Script { keeps_runner: true, ..waiting_long() };
    let runner = run(script, &ENTRY_THEN_TARGET, (0, 0), None);
    assert_eq!(runner.orders, ["2s: BUY 100 at 49990.0"]);
}

/// Enters at once, takes half off at second 3 and the rest at second 5.
fn tick_trade(enter: Side, exit: Side) -> Script {
    Script {
        on_ticks: true,
        decisions: [
            (1, decision(enter, 50_000.0, 49_980.0, 50_010.0, 0.0)),
            (3, decision(exit, 50_010.0, 0.0, 0.0, 0.5)),
            (5, decision(exit, 50_020.0, 0.0, 0.0, 1.0)),
        ]
        .into(),
        ..Default::default()
    }
}

const RISING: [f64; 7] =
    [50_000.0, 50_001.0, 50_002.0, 50_010.0, 50_015.0, 50_020.0, 50_021.0];

#[test]
fn tick_strategies_enter_at_the_market_and_close_in_parts() {
    let outcome = run(tick_trade(Side::LongEnter, Side::LongExitTp), &RISING, (0, 0), None);
    assert_eq!(
        outcome.orders,
        ["1s: BUY 100 at 50001.0", "3s: SELL 50 at 50010.0", "5s: SELL 50 at 50020.0"]
    );
    assert_eq!(outcome.reports, ["filled at 50001"]);
}

/// Range trading takes parts off at the swings inside its range. Until December 2026 the exchange
/// refused these orders, because they didn't name their position, and the whole position stayed open.
#[test]
fn bar_strategies_close_in_parts() {
    let orders = |enter, exit| {
        let script = Script { on_ticks: false, on_bars: true, ..tick_trade(enter, exit) };
        run(script, &RISING, (0, 0), None).orders
    };
    assert_eq!(
        orders(Side::LongEnter, Side::LongExitTp),
        ["1s: BUY 100 at 50001.0", "3s: SELL 50 at 50010.0", "5s: SELL 50 at 50020.0"]
    );
    assert_eq!(
        orders(Side::ShortEnter, Side::ShortExitTp),
        ["1s: SELL 100 at 50001.0", "3s: BUY 50 at 50010.0", "5s: BUY 50 at 50020.0"]
    );
}

/// Bybit takes 0.055 % of a market order and 0.02 % of one that waited in the book. All backtests
/// before June 2026 ran without fees, and that alone made CCTR look profitable.
#[test]
fn every_fill_pays_its_fee() {
    let market = run(tick_trade(Side::LongEnter, Side::LongExitTp), &RISING, (0, 0), None);
    assert_eq!(market.fees, ["0.00000110 BTC", "0.00000055 BTC", "0.00000055 BTC"]);

    let waited = run(waiting_long(), &ENTRY_THEN_TARGET, (0, 0), None);
    assert_eq!(waited.fees, ["0.00000040 BTC", "0.00000110 BTC"]);
}

#[test]
fn longs_pay_a_positive_funding_rate_and_shorts_receive_it() {
    // At second 4 half of the position, 50 dollars, is left.
    let pays = |enter, exit| {
        let outcome = run(tick_trade(enter, exit), &RISING, (0, 0), Some((4, 0.001)));
        let [payment] = outcome.funding[..] else { panic!("{outcome:?}") };
        assert_eq!(payment.ts_ns, START + 4 * SECOND);
        assert!((payment.btc * 50_015.0 - payment.usd).abs() < 1e-9, "{payment:?}");
        payment.usd
    };
    assert!((pays(Side::LongEnter, Side::LongExitTp) - 0.05).abs() < 1e-9);
    assert!((pays(Side::ShortEnter, Side::ShortExitTp) + 0.05).abs() < 1e-9);
}

use tokio::sync::mpsc::{self, UnboundedSender};

use crate::actors::fsm::cvd_obv::CvdObvSnapshot;
use crate::actors::fsm::market_profile::MarketProfileSnapshot;
use crate::actors::fsm::trend_reversal::TrendReversalBar;

pub enum RedisMsg {
    CvdObv {
        stream_key: String,
        snap: CvdObvSnapshot,
    },
    MarketProfile {
        stream_key: String,
        snap: MarketProfileSnapshot,
    },
    TrendReversal {
        stream_key: String,
        bar: TrendReversalBar,
    },
    Indicator {
        stream_key: String,
        ts_ms: i64,
        value: f64,
    },
    Pivot {
        stream_key: String,
        ts_ms: i64,
        price: f64,
        is_high: bool,
        pivot_kind: String,
        cum_volume: f64,
        label_text: String,
    },
    Signal {
        stream_key: String,
        ts_ms: i64,
        side: String,
        entry: f64,
        stop_loss: f64,
        take_profit: f64,
        exit_size_pct: f64,
        label: String,
        extra: String,
    },
    /// State-machine transition for a cctr_zone_fib armed zone.
    /// Only emitted for zones that progressed past `Armed`. Each progressed
    /// zone produces ~3 events (advanced → fib → terminated) joined by `zone_id`.
    ZoneEvent {
        stream_key: String,
        ts_ms: i64,
        zone_id: u64,
        event: String,            // "advanced" | "fib" | "terminated"
        side: String,             // "long" | "short"
        zone_price: f64,
        level_desc: String,
        ts_armed: i64,            // 0 if not yet populated
        reaction_extreme: f64,    // 0.0 if not yet populated
        fib_lo: f64,              // 0.0 until "fib" event
        fib_hi: f64,
        fib_level: String,        // e.g. "0.786" — populated on "fib" event, "" otherwise
        zp_flags: String,         // e.g. "sfp+abs+wall"
        outcome: String,          // "" until "terminated"
        /// Sweep arm — range_trading only, "" for cctr_zone_fib events.
        ///
        /// Partitions every poke (`high >= top` / `low <= bot`) into exactly one of:
        ///   "reclaimed" — closed back inside the range (the classic SFP)
        ///   "limbo"     — closed beyond the level but inside the break threshold
        ///   "broke"     — closed decisively beyond the level (range break)
        /// Only "reclaimed" was ever sampled before; limbo and broke were both
        /// dropped at the same `close < top` predicate, so the two controls the
        /// event study needs never existed. See experiments/design/sfp_research_plan.md.
        arm: String,
        // ── Episode-identity ingredients (range_trading only; 0 for cctr_zone_fib) ──
        //
        // NOT an episode id — the ingredients to derive one offline. fib_lo/fib_hi
        // cannot serve as episode identity because the range boundaries ratchet, so
        // one economic range mints many distinct tuples. Counting distinct tuples
        // overcounts episodes, which would make the Phase-2 kill gate fail open and
        // under-cluster Phase 3's standard errors.
        /// Bumped when a boundary narrows or first appears (candidate rule v1).
        episode_seq: u64,
        /// Ratchet count within the current episode.
        range_widen_seq: u64,
        /// When each boundary was last set.
        top_set_ts: i64,
        bot_set_ts: i64,
    },
    Bar {
        stream_key: String,
        ts_ms: i64,
        open: f64,
        high: f64,
        low: f64,
        close: f64,
        volume: f64,
    },
    PortfolioStats {
        stream_key: String,
        ts_ms: i64,
        n_trades: u64,
        win_rate: f64,
        total_pnl: f64,
        profit_factor: f64,
        max_dd: f64,
        avg_win: f64,
        avg_loss: f64,
        net_qty: f64,
        avg_entry: f64,
        pos_side: String,
        sortino: f64,
        r_squared: f64,
    },
    KillSwitch {
        stream_key: String,
        ts_ms: i64,
        reason: String,
    },
    FundingAccrued {
        instrument_id: String,
        cost_btc: f64,
        cost_usd: f64,
        cum_btc: f64,
        cum_usd: f64,
        ts_ms: i64,
    },
    BracketWatchdogAlert {
        stream_key: String,
        ts_ms: i64,
        instrument_id: String,
        position_side: String,
        position_qty: f64,
        avg_entry: f64,
        reduce_only_count: usize,
    },
    BracketWatchdogMetrics {
        stream_key: String,
        ts_ms: i64,
        instrument_id: String,
        latency_ms: i64,
    },
    /// Emitted by `ws_watchdog` when a subscribed instrument has not
    /// produced a tick for longer than the configured silence threshold.
    WsSilenceAlert {
        stream_key:    String,
        ts_ms:         i64,
        instrument_id: String,
        silent_secs:   u64,
        severity:      String, // "warn" or "reconnect"
    },
    /// Emitted by `position_reconciler` when cached strategy state and
    /// the broker-side position quantity differ by more than the alarm
    /// threshold. Trips the kill switch.
    ReconcileMismatch {
        stream_key:    String,
        ts_ms:         i64,
        instrument_id: String,
        cache_qty:     f64,
        broker_qty:    f64,
        mismatch_pct:  f64,
    },
    /// Emitted by `cold_wallet_sweeper` whenever a withdraw is attempted.
    ColdSweepEvent {
        stream_key:    String,
        ts_ms:         i64,
        balance_btc:   f64,
        excess_btc:    f64,
        withdraw_btc:  f64,
        cold_address:  String,
        result:        String, // "ok", "skipped", "error: <detail>"
    },
    /// Emitted by `RiskGuardActor` when the margin auto-check force-closes
    /// part of a position because equity / initial_margin dropped below
    /// the configured threshold.
    MarginForceClose {
        stream_key:    String,
        ts_ms:         i64,
        instrument_id: String,
        equity_btc:    f64,
        margin_btc:    f64,
        margin_ratio:  f64,
        closed_qty:    f64,
    },
    BookSnapshot {
        stream_key: String,
        ts_ms:      i64,
        best_bid:   f64,
        best_ask:   f64,
        spread:     f64,
        mid:        f64,
        bid_vol:    f64,
        ask_vol:    f64,
        imbalance:  f64,
    },
}

/// Drains `RedisMsg` from `rx` and writes them to Redis Streams via XADD.
/// Runs until the last sender is dropped.  Can be used with any executor —
/// call via `block_on` or `tokio::spawn`.
pub async fn run_publisher_loop(url: String, mut rx: mpsc::UnboundedReceiver<RedisMsg>) {
    let client = match redis::Client::open(url.as_str()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[redis_publisher] failed to create client: {e}");
            return;
        }
    };
    let mut con = match client.get_multiplexed_async_connection().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[redis_publisher] failed to connect: {e}");
            return;
        }
    };

    while let Some(msg) = rx.recv().await {
            let result: redis::RedisResult<()> = match msg {
                RedisMsg::CvdObv { stream_key, snap } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(50_000u64).arg("*")
                        .arg("ts_ns").arg(snap.ts_ns)
                        .arg("cvd").arg(snap.cvd)
                        .arg("obv").arg(snap.obv)
                        .arg("delta").arg(snap.delta)
                        .arg("buy_vol").arg(snap.buy_vol)
                        .arg("sell_vol").arg(snap.sell_vol)
                        .query_async(&mut con).await
                }
                RedisMsg::MarketProfile { stream_key, snap } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(5_000u64).arg("*")
                        .arg("ts_ns").arg(snap.ts_ns)
                        .arg("interval_ms").arg(snap.interval_ms)
                        .arg("type").arg(&snap.profile_type)
                        .arg("poc").arg(snap.poc)
                        .arg("vah").arg(snap.vah)
                        .arg("val").arg(snap.val)
                        .arg("eq").arg(snap.eq)
                        .arg("prices").arg(&snap.prices_json)
                        .arg("vols").arg(&snap.vols_json)
                        .query_async(&mut con).await
                }
                RedisMsg::TrendReversal { stream_key, bar } => {
                    // Bumped 100k → 2M so a full 6.5y backtest (~1.5M TR bars at 44x26)
                    // fits in the stream without trimming mid-run. Live mode is well under.
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(2_000_000u64).arg("*")
                        .arg("ts_open_ns").arg(bar.ts_open_ns)
                        .arg("ts_close_ns").arg(bar.ts_close_ns)
                        .arg("open").arg(bar.open)
                        .arg("high").arg(bar.high)
                        .arg("low").arg(bar.low)
                        .arg("close").arg(bar.close)
                        .arg("volume").arg(bar.volume)
                        .arg("direction").arg(bar.direction)
                        .arg("buy_vol").arg(bar.buy_vol)
                        .arg("sell_vol").arg(bar.sell_vol)
                        .arg("delta").arg(bar.delta)
                        .arg("cum_delta").arg(bar.cum_delta)
                        .arg("obv").arg(bar.obv)
                        .query_async(&mut con).await
                }
                RedisMsg::Indicator { stream_key, ts_ms, value } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(100_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("value").arg(value)
                        .query_async(&mut con).await
                }
                RedisMsg::Pivot { stream_key, ts_ms, price, is_high, pivot_kind, cum_volume, label_text } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(10_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("price").arg(price)
                        .arg("is_high").arg(is_high as u8)
                        .arg("pivot_kind").arg(&pivot_kind)
                        .arg("cum_volume").arg(cum_volume)
                        .arg("label").arg(&label_text)
                        .query_async(&mut con).await
                }
                RedisMsg::Signal { stream_key, ts_ms, side, entry, stop_loss, take_profit, exit_size_pct, label, extra } => {
                    // 10M cap so 6.5-year backtests (~150k+ signals) aren't trimmed
                    // before the post-run CSV writer can match positions ↔ signals.
                    // Live trading was fine at 50k but backtests need the full history.
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(10_000_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("side").arg(&side)
                        .arg("entry").arg(entry)
                        .arg("stop_loss").arg(stop_loss)
                        .arg("take_profit").arg(take_profit)
                        .arg("exit_size_pct").arg(exit_size_pct)
                        .arg("label").arg(&label)
                        .arg("extra").arg(&extra)
                        .query_async(&mut con).await
                }
                RedisMsg::ZoneEvent {
                    stream_key, ts_ms, zone_id, event, side, zone_price,
                    level_desc, ts_armed, reaction_extreme,
                    fib_lo, fib_hi, fib_level, zp_flags, outcome, arm,
                    episode_seq, range_widen_seq, top_set_ts, bot_set_ts,
                } => {
                    // ≤ 10 k events per 6.5y backtest at default gates — fits in 1 M MAXLEN comfortably.
                    // NOTE: that estimate predates the Phase-2 census hoist, which emits
                    // every poke rather than only tradeable reclaims. Redis is no longer
                    // the system of record for sweeps — the Parquet census is.
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(1_000_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("zone_id").arg(zone_id)
                        .arg("event").arg(&event)
                        .arg("side").arg(&side)
                        .arg("zone_price").arg(zone_price)
                        .arg("level_desc").arg(&level_desc)
                        .arg("ts_armed").arg(ts_armed)
                        .arg("reaction_extreme").arg(reaction_extreme)
                        .arg("fib_lo").arg(fib_lo)
                        .arg("fib_hi").arg(fib_hi)
                        .arg("fib_level").arg(&fib_level)
                        .arg("zp_flags").arg(&zp_flags)
                        .arg("outcome").arg(&outcome)
                        .arg("arm").arg(&arm)
                        .arg("episode_seq").arg(episode_seq)
                        .arg("range_widen_seq").arg(range_widen_seq)
                        .arg("top_set_ts").arg(top_set_ts)
                        .arg("bot_set_ts").arg(bot_set_ts)
                        .query_async(&mut con).await
                }
                RedisMsg::Bar { stream_key, ts_ms, open, high, low, close, volume } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(50_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("open").arg(open)
                        .arg("high").arg(high)
                        .arg("low").arg(low)
                        .arg("close").arg(close)
                        .arg("volume").arg(volume)
                        .query_async(&mut con).await
                }
                RedisMsg::PortfolioStats {
                    stream_key, ts_ms, n_trades, win_rate, total_pnl,
                    profit_factor, max_dd, avg_win, avg_loss, net_qty, avg_entry, pos_side,
                    sortino, r_squared,
                } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(1_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("n_trades").arg(n_trades)
                        .arg("win_rate").arg(win_rate)
                        .arg("total_pnl").arg(total_pnl)
                        .arg("profit_factor").arg(profit_factor)
                        .arg("max_dd").arg(max_dd)
                        .arg("avg_win").arg(avg_win)
                        .arg("avg_loss").arg(avg_loss)
                        .arg("net_qty").arg(net_qty)
                        .arg("avg_entry").arg(avg_entry)
                        .arg("pos_side").arg(&pos_side)
                        .arg("sortino").arg(sortino)
                        .arg("r_squared").arg(r_squared)
                        .query_async(&mut con).await
                }
                RedisMsg::KillSwitch { stream_key, ts_ms, reason } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(1_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("reason").arg(&reason)
                        .query_async(&mut con).await
                }
                RedisMsg::FundingAccrued { instrument_id, cost_btc, cost_usd, cum_btc, cum_usd, ts_ms } => {
                    redis::cmd("XADD")
                        .arg(format!("funding:accrued:{instrument_id}"))
                        .arg("MAXLEN").arg("~").arg(10_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("cost_btc").arg(cost_btc)
                        .arg("cost_usd").arg(cost_usd)
                        .arg("cum_btc").arg(cum_btc)
                        .arg("cum_usd").arg(cum_usd)
                        .query_async(&mut con).await
                }
                RedisMsg::BracketWatchdogAlert {
                    stream_key, ts_ms, instrument_id, position_side, position_qty, avg_entry, reduce_only_count,
                } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(5_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("instrument_id").arg(&instrument_id)
                        .arg("position_side").arg(&position_side)
                        .arg("position_qty").arg(position_qty)
                        .arg("avg_entry").arg(avg_entry)
                        .arg("reduce_only_count").arg(reduce_only_count)
                        .query_async(&mut con).await
                }
                RedisMsg::BracketWatchdogMetrics {
                    stream_key, ts_ms, instrument_id, latency_ms,
                } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(50_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("instrument_id").arg(&instrument_id)
                        .arg("latency_ms").arg(latency_ms)
                        .query_async(&mut con).await
                }
                RedisMsg::WsSilenceAlert {
                    stream_key, ts_ms, instrument_id, silent_secs, severity,
                } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(5_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("instrument_id").arg(&instrument_id)
                        .arg("silent_secs").arg(silent_secs)
                        .arg("severity").arg(&severity)
                        .query_async(&mut con).await
                }
                RedisMsg::ReconcileMismatch {
                    stream_key, ts_ms, instrument_id, cache_qty, broker_qty, mismatch_pct,
                } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(5_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("instrument_id").arg(&instrument_id)
                        .arg("cache_qty").arg(cache_qty)
                        .arg("broker_qty").arg(broker_qty)
                        .arg("mismatch_pct").arg(mismatch_pct)
                        .query_async(&mut con).await
                }
                RedisMsg::ColdSweepEvent {
                    stream_key, ts_ms, balance_btc, excess_btc, withdraw_btc, cold_address, result,
                } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(1_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("balance_btc").arg(balance_btc)
                        .arg("excess_btc").arg(excess_btc)
                        .arg("withdraw_btc").arg(withdraw_btc)
                        .arg("cold_address").arg(&cold_address)
                        .arg("result").arg(&result)
                        .query_async(&mut con).await
                }
                RedisMsg::MarginForceClose {
                    stream_key, ts_ms, instrument_id, equity_btc, margin_btc, margin_ratio, closed_qty,
                } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(5_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("instrument_id").arg(&instrument_id)
                        .arg("equity_btc").arg(equity_btc)
                        .arg("margin_btc").arg(margin_btc)
                        .arg("margin_ratio").arg(margin_ratio)
                        .arg("closed_qty").arg(closed_qty)
                        .query_async(&mut con).await
                }
                RedisMsg::BookSnapshot {
                    stream_key, ts_ms, best_bid, best_ask, spread, mid, bid_vol, ask_vol, imbalance,
                } => {
                    redis::cmd("XADD")
                        .arg(&stream_key).arg("MAXLEN").arg("~").arg(5_000u64).arg("*")
                        .arg("ts_ms").arg(ts_ms)
                        .arg("best_bid").arg(best_bid)
                        .arg("best_ask").arg(best_ask)
                        .arg("spread").arg(spread)
                        .arg("mid").arg(mid)
                        .arg("bid_vol").arg(bid_vol)
                        .arg("ask_vol").arg(ask_vol)
                        .arg("imbalance").arg(imbalance)
                        .query_async(&mut con).await
                }
            };
            if let Err(e) = result {
                eprintln!("[redis_publisher] XADD error: {e}");
            }
        }
}

/// Spawns a background tokio task that drains `RedisMsg` from the channel
/// and writes them to Redis Streams via XADD. Returns the sender half.
///
/// Must be called from within an active tokio runtime. For contexts without
/// a runtime (e.g. backtest_runner), use `run_publisher_loop` directly.
pub fn spawn_redis_publisher(url: String) -> anyhow::Result<UnboundedSender<RedisMsg>> {
    let (tx, rx) = mpsc::unbounded_channel::<RedisMsg>();
    tokio::spawn(run_publisher_loop(url, rx));
    Ok(tx)
}

use std::fmt;
use std::num::NonZeroUsize;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_model::enums::BookType;
use nautilus_model::identifiers::{ActorId, InstrumentId};
use nautilus_model::orderbook::OrderBook;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use strategy_core::BookSnapshot;

use crate::config::OrderBookActorConfig;
use crate::redis_publisher::RedisMsg;

pub type BookSnapshotSender   = watch::Sender<Option<BookSnapshot>>;
pub type BookSnapshotReceiver = watch::Receiver<Option<BookSnapshot>>;

/// Subscribes to L2_MBP order book snapshots at 100ms intervals and:
/// - Publishes top-N level metrics to a watch channel (consumed in-process by CctrStrategy)
/// - Publishes to Redis stream `book:snapshot:{instrument_id}` at configurable rate
///
/// **Registration order**: must be registered via `node.add_actor()` before CctrStrategy /
/// BarOrderStrategy so that the first snapshot is available when strategies start.
pub struct OrderBookSnapshotActor {
    core:            DataActorCore,
    iid:             InstrumentId,
    depth:           usize,
    book_tx:         BookSnapshotSender,
    tx:              UnboundedSender<RedisMsg>,
    last_pub_ns:     i64,
    min_interval_ns: i64,
    stream_key:      String,
}

nautilus_actor!(OrderBookSnapshotActor);

impl fmt::Debug for OrderBookSnapshotActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OrderBookSnapshotActor({})", self.iid)
    }
}

impl OrderBookSnapshotActor {
    pub fn new(
        cfg:     &OrderBookActorConfig,
        tx:      UnboundedSender<RedisMsg>,
        book_tx: BookSnapshotSender,
    ) -> Self {
        let actor_id = format!("OrderBookSnapshotActor-{}", cfg.instrument_id);
        let stream_key = format!("book:snapshot:{}", cfg.instrument_id);
        let min_interval_ns = if cfg.max_publish_hz > 0 {
            1_000_000_000i64 / cfg.max_publish_hz as i64
        } else {
            i64::MAX
        };
        Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            iid: InstrumentId::from(cfg.instrument_id.as_str()),
            depth: cfg.depth,
            book_tx,
            tx,
            last_pub_ns: 0,
            min_interval_ns,
            stream_key,
        }
    }
}

impl DataActor for OrderBookSnapshotActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        // Subscribe at depth 50 — the minimum valid Bybit depth that covers top-10 levels.
        // The data engine translates SubscribeBookSnapshots → SubscribeBookDeltas(depth=50)
        // for the Bybit client. Valid Bybit depths: 1, 50, 200, 500.
        self.subscribe_book_at_interval(
            self.iid,
            BookType::L2_MBP,
            Some(NonZeroUsize::new(50).unwrap()),
            NonZeroUsize::new(100).unwrap(),
            None,
            None,
        );
        Ok(())
    }

    fn on_book(&mut self, book: &OrderBook) -> anyhow::Result<()> {
        let ts_ns = book.ts_last.as_u64() as i64;

        let best_bid = book.best_bid_price().map(f64::from).unwrap_or(0.0);
        let best_ask = book.best_ask_price().map(f64::from).unwrap_or(0.0);

        let bid_vol: f64 = book.bids(Some(self.depth)).map(|lvl| lvl.size()).sum();
        let ask_vol: f64 = book.asks(Some(self.depth)).map(|lvl| lvl.size()).sum();

        let spread  = best_ask - best_bid;
        let total   = bid_vol + ask_vol;
        let imbalance = if total > 0.0 { (bid_vol - ask_vol) / total } else { 0.0 };
        let mid = depth_weighted_mid(book, self.depth);

        let snap = BookSnapshot { ts_ns, best_bid, best_ask, spread, mid, bid_vol, ask_vol, imbalance };

        let _ = self.book_tx.send(Some(snap.clone()));

        let publish_redis = ts_ns - self.last_pub_ns >= self.min_interval_ns;
        if publish_redis {
            self.last_pub_ns = ts_ns;
            let _ = self.tx.send(RedisMsg::BookSnapshot {
                stream_key: self.stream_key.clone(),
                ts_ms: ts_ns / 1_000_000,
                best_bid,
                best_ask,
                spread,
                mid,
                bid_vol,
                ask_vol,
                imbalance,
            });
        }

        Ok(())
    }
}

fn depth_weighted_mid(book: &OrderBook, depth: usize) -> f64 {
    let mut bid_sum = 0.0_f64;
    let mut bid_wt  = 0.0_f64;
    for lvl in book.bids(Some(depth)) {
        let p = f64::from(lvl.price.value);
        let s = lvl.size();
        bid_sum += p * s;
        bid_wt  += s;
    }
    let mut ask_sum = 0.0_f64;
    let mut ask_wt  = 0.0_f64;
    for lvl in book.asks(Some(depth)) {
        let p = f64::from(lvl.price.value);
        let s = lvl.size();
        ask_sum += p * s;
        ask_wt  += s;
    }
    let total_wt = bid_wt + ask_wt;
    if total_wt > 0.0 {
        (bid_sum + ask_sum) / total_wt
    } else {
        // fallback to simple mid
        let bid = book.best_bid_price().map(f64::from).unwrap_or(0.0);
        let ask = book.best_ask_price().map(f64::from).unwrap_or(0.0);
        (bid + ask) / 2.0
    }
}

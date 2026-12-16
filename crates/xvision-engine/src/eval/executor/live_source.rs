//! `LiveStream` — Live [`BarSource`] impl. Composes the Alpaca crypto
//! websocket client + polling fallback with a synchronous warmup
//! buffer.
//!
//! Sub-track 3 of the 2026-05-21 Alpaca-Live executor refactor
//! (see `team/contracts/live-bar-source-alpaca.md`). Companion to the
//! Backtest `BarSource` ([`crate::eval::executor::InjectedBars`]); the
//! Live counterpart retains a warmup buffer for decision history, then
//! yields only live bars from the websocket subscription, and falls back
//! to REST polling on websocket budget exhaustion.
//!
//! ## Construction
//!
//! Production callers use [`LiveStream::new_with_warmup`], which
//! synchronously loads the most-recent `warmup_bars` bars directly
//! from Alpaca and fills gaps through
//! [`crate::eval::bars::load_warmup_window_with_fetcher`].
//! Unit tests use the `_for_test` variant which accepts a pre-built warmup buffer +
//! injected websocket/poll handles so the test doesn't need a
//! running `ApiContext`.

//! ## Lifecycle
//!
//! The stream transitions through four states:
//!
//! 1. `Warmup` — retained historical bars are drained into the live
//!    executor's per-asset history before the first tradable bar.
//! 2. `WebsocketLive` — consumes [`BarStreamEvent::Bar`] events.
//!    On [`BarStreamEvent::GapDetected`], the event is logged but
//!    not yielded (the next event drives `next_bar`).
//! 3. `PollFallback` — consumes from [`AlpacaLivePoll::next_bar`].
//!    Transient network errors retry with bounded backoff; after five
//!    consecutive failures, transitions to `Closed`.
//!    Explicitly fatal errors transition to `Closed` immediately.
//! 4. `Closed` — `next_bar()` returns `None` forever.
//!
//! ## Live loop wiring status
//!
//! Single-asset Alpaca paper live is wired end-to-end: `LiveStream` is
//! consumed by the `Executor` constructed via `build_live_executor` in
//! `api/eval.rs`. Multi-asset fanout (§4, cline-live-followups L2) is
//! provided by [`MultiLiveStream`], which owns one [`LiveStream`] per
//! active asset and merges their bar streams.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::stream::{self, BoxStream, SelectAll};
use futures::{Stream, StreamExt};
use thiserror::Error;
use tokio::sync::{broadcast, Mutex};
use xvision_core::market::Ohlcv;
use xvision_core::trading::AssetSymbol;
use xvision_data::alpaca::{BarGranularity, MarketBar};
use xvision_data::alpaca_live::{BarStreamEvent, BarSubscription};
use xvision_data::alpaca_live_poll::{AlpacaLivePoll, AlpacaPollError};

use crate::api::ApiContext;
use crate::eval::bars::load_warmup_window_with_fetcher;
use crate::eval::executor::traits::BarSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveStreamState {
    Warmup,
    Broadcast,
    WebsocketLive,
    PollFallback,
    Closed,
}

const POLL_MAX_CONSECUTIVE_FAILURES_PROD: u32 = 12;
const POLL_RETRY_BASE_DELAY_MS_PROD: u64 = 1_000;
const POLL_RETRY_MAX_DELAY_MS_PROD: u64 = 60_000;

const POLL_MAX_CONSECUTIVE_FAILURES_TEST: u32 = 5;
const POLL_RETRY_BASE_DELAY_MS_TEST: u64 = 100;
const POLL_RETRY_MAX_DELAY_MS_TEST: u64 = 2_000;

/// Live [`BarSource`] composing warmup + websocket/broadcast + polling.
pub struct LiveStream {
    warmup: VecDeque<Ohlcv>,
    broadcast_rx: Option<broadcast::Receiver<Ohlcv>>,
    ws: Option<BarSubscription>,
    poll: Option<AlpacaLivePoll>,
    state: LiveStreamState,
    last_yielded_ts: Option<DateTime<Utc>>,
    poll_failures: u32,
    max_poll_failures: u32,
    poll_retry_base_ms: u64,
    poll_retry_max_ms: u64,
}

/// Errors returned by [`LiveStream::new_with_warmup`]. The warmup
/// path is the only fallible piece at construction; runtime errors
/// during streaming are logged and surface as a state transition
/// rather than an error return (because the [`BarSource`] trait is
/// itself infallible).
#[derive(Debug, Error)]
pub enum LiveStreamError {
    #[error("live stream: warmup fetch failed: {0}")]
    Warmup(String),
}

impl LiveStream {
    /// Production constructor. Performs a synchronous historical
    /// warmup fetch ending at `now()` before any live bars are
    /// pulled. Once `new_with_warmup` returns, callers should drain
    /// the warmup through [`Self::take_warmup`] into decision history;
    /// `next_bar()` itself yields only tradable live bars.
    pub async fn new_with_warmup(
        ctx: &ApiContext,
        asset: &str,
        granularity: BarGranularity,
        warmup_bars: u32,
        ws: BarSubscription,
        poll: AlpacaLivePoll,
    ) -> Result<Self, LiveStreamError> {
        Self::new_with_warmup_and_fetcher(ctx, asset, granularity, warmup_bars, ws, poll, None).await
    }

    /// Production constructor with an explicit AlpacaBarsFetcher for the
    /// warmup fetch.  When `Some`, the warmup uses `fetcher` directly
    /// (with the caller's credentials); when `None`, falls back to the
    /// context's default fetcher (which may be uncredentialed).
    pub async fn new_with_warmup_and_fetcher(
        ctx: &ApiContext,
        asset: &str,
        granularity: BarGranularity,
        warmup_bars: u32,
        ws: BarSubscription,
        mut poll: AlpacaLivePoll,
        alpaca_fetcher: Option<&xvision_data::alpaca::AlpacaBarsFetcher>,
    ) -> Result<Self, LiveStreamError> {
        let now = Utc::now();
        let warmup =
            load_warmup_window_with_fetcher(ctx, asset, granularity, now, warmup_bars, alpaca_fetcher)
                .await
                .map_err(|e| LiveStreamError::Warmup(format!("{e:?}")))?;
        if let Some(last) = warmup.last() {
            poll.set_last_delivered(last.timestamp);
        }
        Ok(Self {
            warmup: warmup.into(),
            broadcast_rx: None,
            ws: Some(ws),
            poll: Some(poll),
            state: if warmup_bars == 0 {
                LiveStreamState::WebsocketLive
            } else {
                LiveStreamState::Warmup
            },
            last_yielded_ts: None,
            poll_failures: 0,
            max_poll_failures: POLL_MAX_CONSECUTIVE_FAILURES_PROD,
            poll_retry_base_ms: POLL_RETRY_BASE_DELAY_MS_PROD,
            poll_retry_max_ms: POLL_RETRY_MAX_DELAY_MS_PROD,
        })
    }

    /// Build a websocket + polling `LiveStream` from a pre-fetched warmup buffer.
    pub fn new_ws_and_poll(warmup: Vec<Ohlcv>, ws: BarSubscription, poll: AlpacaLivePoll) -> Self {
        let starts_in_warmup = !warmup.is_empty();
        Self {
            warmup: warmup.into(),
            broadcast_rx: None,
            ws: Some(ws),
            poll: Some(poll),
            state: if starts_in_warmup {
                LiveStreamState::Warmup
            } else {
                LiveStreamState::WebsocketLive
            },
            last_yielded_ts: None,
            poll_failures: 0,
            max_poll_failures: POLL_MAX_CONSECUTIVE_FAILURES_PROD,
            poll_retry_base_ms: POLL_RETRY_BASE_DELAY_MS_PROD,
            poll_retry_max_ms: POLL_RETRY_MAX_DELAY_MS_PROD,
        }
    }

    /// Build a broadcast-backed `LiveStream` subscribed to an in-process
    /// [`SharedLiveFeedHub`] upstream pump. Warmup bars are drained via
    /// [`Self::take_warmup`]; live bars arrive from `rx` with timestamp dedup.
    pub fn new_broadcast(warmup: Vec<Ohlcv>, rx: broadcast::Receiver<Ohlcv>) -> Self {
        let starts_in_warmup = !warmup.is_empty();
        let last_warmup_ts = warmup.last().map(|b| b.timestamp);
        Self {
            warmup: warmup.into(),
            broadcast_rx: Some(rx),
            ws: None,
            poll: None,
            state: if starts_in_warmup {
                LiveStreamState::Warmup
            } else {
                LiveStreamState::Broadcast
            },
            last_yielded_ts: last_warmup_ts,
            poll_failures: 0,
            max_poll_failures: POLL_MAX_CONSECUTIVE_FAILURES_PROD,
            poll_retry_base_ms: POLL_RETRY_BASE_DELAY_MS_PROD,
            poll_retry_max_ms: POLL_RETRY_MAX_DELAY_MS_PROD,
        }
    }

    /// Test-only: build a [`LiveStream`] from a pre-loaded warmup
    /// buffer + injected websocket/poll handles. Used by unit tests
    /// that don't have a running `ApiContext`. The acceptance
    /// bullet requires that the production path goes through
    /// `load_warmup_window_with_fetcher`; this variant is strictly for tests.
    #[doc(hidden)]
    pub fn new_for_test(warmup: Vec<Ohlcv>, ws: BarSubscription, poll: AlpacaLivePoll) -> Self {
        let starts_in_warmup = !warmup.is_empty();
        Self {
            warmup: warmup.into(),
            broadcast_rx: None,
            ws: Some(ws),
            poll: Some(poll),
            state: if starts_in_warmup {
                LiveStreamState::Warmup
            } else {
                LiveStreamState::WebsocketLive
            },
            last_yielded_ts: None,
            poll_failures: 0,
            max_poll_failures: POLL_MAX_CONSECUTIVE_FAILURES_TEST,
            poll_retry_base_ms: POLL_RETRY_BASE_DELAY_MS_TEST,
            poll_retry_max_ms: POLL_RETRY_MAX_DELAY_MS_TEST,
        }
    }

    /// Build a **poll-only** `LiveStream` (no websocket) from a pre-fetched
    /// warmup buffer + a REST poll source. For venues without an Alpaca
    /// websocket — e.g. Hyperliquid / Degen Arena, where bars come from REST
    /// polling (`HlBarFetcher`) only. `warmup` is drained via
    /// [`Self::take_warmup`] like the websocket path; with no ws, `next_bar`
    /// goes straight to the poll fallback.
    pub fn new_poll_only(warmup: Vec<Ohlcv>, poll: AlpacaLivePoll) -> Self {
        let starts_in_warmup = !warmup.is_empty();
        Self {
            warmup: warmup.into(),
            broadcast_rx: None,
            ws: None,
            poll: Some(poll),
            state: if starts_in_warmup {
                LiveStreamState::Warmup
            } else {
                LiveStreamState::PollFallback
            },
            last_yielded_ts: None,
            poll_failures: 0,
            max_poll_failures: POLL_MAX_CONSECUTIVE_FAILURES_PROD,
            poll_retry_base_ms: POLL_RETRY_BASE_DELAY_MS_PROD,
            poll_retry_max_ms: POLL_RETRY_MAX_DELAY_MS_PROD,
        }
    }

    /// Timestamp of the most recent bar handed to the caller.
    /// Public for diagnostics + Stage-2/4 trace events.
    pub fn last_yielded_ts(&self) -> Option<DateTime<Utc>> {
        self.last_yielded_ts
    }

    fn post_warmup_state(&self) -> LiveStreamState {
        if self.broadcast_rx.is_some() {
            LiveStreamState::Broadcast
        } else if self.ws.is_some() {
            LiveStreamState::WebsocketLive
        } else if self.poll.is_some() {
            LiveStreamState::PollFallback
        } else {
            LiveStreamState::Closed
        }
    }

    /// Drain historical warmup bars without yielding them as live
    /// decisions. The live executor uses these bars only as
    /// `bar_history` context for the first tradable websocket/poll bar.
    pub fn take_warmup(&mut self) -> Vec<Ohlcv> {
        let warmup = self.warmup.drain(..).collect();
        if self.state == LiveStreamState::Warmup {
            self.state = self.post_warmup_state();
        }
        warmup
    }
}

#[async_trait]
impl BarSource for LiveStream {
    async fn next_bar(&mut self) -> Option<Ohlcv> {
        loop {
            match self.state {
                LiveStreamState::Warmup => {
                    self.warmup.clear();
                    self.state = self.post_warmup_state();
                    tracing::info!(
                        target: "xvision_engine::live_source",
                        next_state = ?self.state,
                        "LiveStream: warmup drained, entering live feed"
                    );
                }
                LiveStreamState::Broadcast => {
                    let rx = match self.broadcast_rx.as_mut() {
                        Some(rx) => rx,
                        None => {
                            self.state = LiveStreamState::Closed;
                            continue;
                        }
                    };
                    match rx.recv().await {
                        Ok(ohlcv) => {
                            if self.last_yielded_ts.is_some_and(|prev| ohlcv.timestamp <= prev) {
                                continue;
                            }
                            self.last_yielded_ts = Some(ohlcv.timestamp);
                            return Some(ohlcv);
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(
                                target: "xvision_engine::live_source",
                                skipped,
                                "LiveStream: shared broadcast subscriber lagged; continuing"
                            );
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            tracing::info!(
                                target: "xvision_engine::live_source",
                                "LiveStream: shared broadcast feed closed"
                            );
                            self.broadcast_rx = None;
                            self.state = LiveStreamState::Closed;
                        }
                    }
                }
                LiveStreamState::WebsocketLive => {
                    let ws = match self.ws.as_mut() {
                        Some(ws) => ws,
                        None => {
                            self.state = LiveStreamState::PollFallback;
                            continue;
                        }
                    };
                    match ws.next().await {
                        Some(BarStreamEvent::Bar(bar)) => {
                            let ohlcv = market_bar_to_ohlcv(&bar);
                            self.last_yielded_ts = Some(ohlcv.timestamp);
                            return Some(ohlcv);
                        }
                        Some(BarStreamEvent::GapDetected {
                            expected_next,
                            observed,
                        }) => {
                            tracing::warn!(
                                target: "xvision_engine::live_source",
                                expected_next = %expected_next,
                                observed = %observed,
                                "LiveStream: gap detected from websocket; continuing"
                            );
                            // Loop and pull the next event (which is
                            // the bar that triggered the gap).
                            continue;
                        }
                        Some(BarStreamEvent::BudgetExhausted { attempts, last_error }) => {
                            tracing::warn!(
                                target: "xvision_engine::live_source",
                                attempts,
                                last_error = %last_error,
                                "LiveStream: websocket budget exhausted; falling back to polling"
                            );
                            self.ws = None;
                            // Seed the poll cursor so we don't
                            // re-deliver the most recent ws bar.
                            if let (Some(ts), Some(poll)) = (self.last_yielded_ts, self.poll.as_mut()) {
                                poll.set_last_delivered(ts);
                            }
                            self.state = LiveStreamState::PollFallback;
                        }
                        None => {
                            // Stream cleanly closed without budget
                            // exhaustion (test path or apca close).
                            tracing::info!(
                                target: "xvision_engine::live_source",
                                "LiveStream: websocket closed cleanly, falling back to polling"
                            );
                            self.ws = None;
                            self.state = LiveStreamState::PollFallback;
                        }
                    }
                }
                LiveStreamState::PollFallback => {
                    let poll = match self.poll.as_mut() {
                        Some(p) => p,
                        None => {
                            self.state = LiveStreamState::Closed;
                            continue;
                        }
                    };
                    let result = poll.next_bar().await;
                    match result {
                        Ok(bar) => {
                            self.poll_failures = 0;
                            let ohlcv = market_bar_to_ohlcv(&bar);
                            self.last_yielded_ts = Some(ohlcv.timestamp);
                            return Some(ohlcv);
                        }
                        Err(AlpacaPollError::Empty) => {
                            // Empty signals the test mode — close so
                            // tests get a deterministic terminator.
                            self.state = LiveStreamState::Closed;
                        }
                        Err(AlpacaPollError::RateLimited { retry_after_secs }) => {
                            let delay_secs = retry_after_secs.clamp(2, 60);
                            tracing::warn!(
                                target: "xvision_engine::live_source",
                                retry_after_secs,
                                delay_secs,
                                "LiveStream: polling rate limited (HTTP 429); backing off without closing"
                            );
                            tokio::time::sleep(std::time::Duration::from_secs(delay_secs)).await;
                        }
                        Err(e) if matches!(&e, AlpacaPollError::Network(_)) => {
                            self.poll_failures = self.poll_failures.saturating_add(1);
                            if self.poll_failures >= self.max_poll_failures {
                                tracing::error!(
                                    target: "xvision_engine::live_source",
                                    failures = self.poll_failures,
                                    max_failures = self.max_poll_failures,
                                    error = %e,
                                    "LiveStream: polling fallback exceeded retry budget; closing stream"
                                );
                                self.state = LiveStreamState::Closed;
                            } else {
                                let exponent = self.poll_failures.saturating_sub(1).min(6);
                                let delay_ms = self
                                    .poll_retry_base_ms
                                    .saturating_mul(1u64 << exponent)
                                    .min(self.poll_retry_max_ms);
                                tracing::warn!(
                                    target: "xvision_engine::live_source",
                                    failures = self.poll_failures,
                                    max_failures = self.max_poll_failures,
                                    delay_ms,
                                    error = %e,
                                    "LiveStream: transient polling error; retrying"
                                );
                                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                            }
                        }
                        Err(e) => {
                            tracing::error!(
                                target: "xvision_engine::live_source",
                                error = %e,
                                "LiveStream: polling fallback raised a fatal error; closing stream"
                            );
                            self.state = LiveStreamState::Closed;
                        }
                    }
                }
                LiveStreamState::Closed => return None,
            }
        }
    }
}

fn market_bar_to_ohlcv(bar: &MarketBar) -> Ohlcv {
    Ohlcv {
        timestamp: bar.timestamp,
        open: bar.open,
        high: bar.high,
        low: bar.low,
        close: bar.close,
        volume: bar.volume,
        funding_rate_8h: bar.funding_rate_8h,
        open_interest: bar.open_interest,
        mark_price: bar.mark_price,
        mark_index_basis: bar.mark_index_basis,
        long_short_ratio: bar.long_short_ratio,
    }
}

// ---------------------------------------------------------------------------
// MultiLiveStream — multi-asset live bar fanout (§4, cline-live-followups L2)
// ---------------------------------------------------------------------------

/// One bar tagged with the asset whose [`LiveStream`] produced it.
pub type TaggedBar = (AssetSymbol, Ohlcv);

/// Multi-asset live [`BarSource`] fanning N per-asset [`LiveStream`]s into
/// a single tagged-bar stream.
///
/// ## Merge strategy
///
/// Each owned `(AssetSymbol, LiveStream)` is wrapped in a `futures::Stream`
/// (via [`stream::unfold`]) that pulls `LiveStream::next_bar()` and tags
/// each yielded bar with its asset. The N tagged sub-streams are merged
/// with [`stream::select_all`], which polls every sub-stream and yields
/// whichever is ready first.
///
/// This gives the §4 behaviours for free:
///
/// * **Sparse / lagging bars (item 4):** a sub-stream that is `Pending`
///   (waiting on its websocket) does not block the others — `select_all`
///   keeps polling the ready ones.
/// * **Closed sub-streams (item 4):** when a `LiveStream` returns `None`
///   its wrapping stream ends; `select_all` drops it automatically and
///   continues yielding from the live ones.
/// * **All closed:** once every sub-stream has ended, `select_all` yields
///   `None`, which `next_bar()` surfaces so the live loop exits.
///
/// ## Determinism
///
/// For real websocket streams the *arrival* order across assets is
/// inherently non-deterministic (it tracks the market). Deterministic
/// ordering of effects (equity-PK keying, per-asset decision indices) is
/// enforced by the consuming live loop, which processes each arriving
/// `(asset, bar)` independently and keys persisted rows by the bar
/// timestamp + a single monotonic decision counter — exactly as the
/// multi-asset backtest does. For tests, `new_for_test` sub-streams that
/// yield eagerly produce a stable interleaving (round-robin across the
/// ready sub-streams), so the 2-asset hermetic test is reproducible.
///
/// ## Single-asset equivalence
///
/// A 1-element `MultiLiveStream` is behaviourally identical to consuming
/// the single `LiveStream` directly: `select_all` over one sub-stream just
/// forwards that stream's bars, each tagged with the one asset. This
/// preserves L1 single-asset byte-identity.
pub struct MultiLiveStream {
    merged: SelectAll<BoxStream<'static, TaggedBar>>,
    warmup_history: BTreeMap<AssetSymbol, Vec<Ohlcv>>,
    last_yielded_ts: Option<DateTime<Utc>>,
}

impl MultiLiveStream {
    /// Build a multi-asset live source from one [`LiveStream`] per active
    /// asset. The input must be non-empty (the caller resolves the active
    /// asset set first); an empty `Vec` yields a stream that closes
    /// immediately.
    pub fn new(streams: Vec<(AssetSymbol, LiveStream)>) -> Self {
        let mut warmup_history = BTreeMap::new();
        let tagged: Vec<BoxStream<'static, TaggedBar>> = streams
            .into_iter()
            .map(|(asset, mut stream)| {
                let warmup = stream.take_warmup();
                if !warmup.is_empty() {
                    warmup_history.insert(asset, warmup);
                }
                tag_stream(asset, stream)
            })
            .collect();
        Self {
            merged: stream::select_all(tagged),
            warmup_history,
            last_yielded_ts: None,
        }
    }

    /// Drain per-asset historical warmup bars for seeding live
    /// `bar_history`. These bars are not emitted as tradable stream bars.
    pub fn take_warmup_history(&mut self) -> BTreeMap<AssetSymbol, Vec<Ohlcv>> {
        std::mem::take(&mut self.warmup_history)
    }

    /// Pull the next `(asset, bar)` across all sub-streams, or `None` when
    /// every sub-stream has closed.
    pub async fn next_tagged(&mut self) -> Option<TaggedBar> {
        let next = self.merged.next().await;
        if let Some((_, bar)) = next.as_ref() {
            self.last_yielded_ts = Some(bar.timestamp);
        }
        next
    }

    /// Timestamp of the most recent bar handed to the caller (across all
    /// assets). Public for diagnostics + trace events.
    pub fn last_yielded_ts(&self) -> Option<DateTime<Utc>> {
        self.last_yielded_ts
    }
}

/// Wrap a single [`LiveStream`] into a `'static` stream that tags every
/// bar with its asset. `stream::unfold` drives `next_bar()` and ends when
/// the underlying stream closes (returns `None`).
fn tag_stream(asset: AssetSymbol, stream: LiveStream) -> BoxStream<'static, TaggedBar> {
    let s = stream::unfold(stream, move |mut s| async move {
        s.next_bar().await.map(|bar| ((asset, bar), s))
    });
    let s: Pin<Box<dyn Stream<Item = TaggedBar> + Send>> = Box::pin(s);
    s
}

// ---------------------------------------------------------------------------
// SharedLiveFeedHub — per-(venue, asset, granularity) broadcast fan-out
// ---------------------------------------------------------------------------

type FeedKey = (String, String, BarGranularity);

/// In-process fan-out hub so N concurrent forward-test runs in the same daemon
/// share **one** upstream `(venue, asset, granularity)` WebSocket or REST
/// poller instead of opening N duplicate connections/pollers.
///
/// When the last subscriber drops, the background pump exits cleanly and
/// removes its map entry so idle feeds do not leak tasks or sockets.
pub struct SharedLiveFeedHub {
    feeds: Arc<Mutex<HashMap<FeedKey, (u64, broadcast::Sender<Ohlcv>)>>>,
    next_gen: AtomicU64,
}

impl Default for SharedLiveFeedHub {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedLiveFeedHub {
    pub fn new() -> Self {
        Self {
            feeds: Arc::new(Mutex::new(HashMap::new())),
            next_gen: AtomicU64::new(1),
        }
    }

    /// Subscribe to an already-active upstream feed for `(venue, asset, granularity)`.
    pub async fn subscribe_existing(
        &self,
        venue: &str,
        asset: &str,
        granularity: BarGranularity,
    ) -> Option<broadcast::Receiver<Ohlcv>> {
        let key = (venue.to_owned(), asset.to_owned(), granularity);
        let guard = self.feeds.lock().await;
        guard.get(&key).and_then(|(_, tx)| {
            if tx.receiver_count() > 0 {
                Some(tx.subscribe())
            } else {
                None
            }
        })
    }

    /// Publish `upstream` under `(venue, asset, granularity)` and return a
    /// subscriber receiver. If another concurrent launch beat us to registering
    /// an active feed for the same key, drops `upstream` and subscribes to the
    /// existing feed instead.
    pub async fn publish_or_subscribe(
        &self,
        venue: &str,
        asset: &str,
        granularity: BarGranularity,
        mut upstream: LiveStream,
    ) -> broadcast::Receiver<Ohlcv> {
        let key = (venue.to_owned(), asset.to_owned(), granularity);
        let mut guard = self.feeds.lock().await;
        if let Some((_, existing_tx)) = guard.get(&key) {
            if existing_tx.receiver_count() > 0 {
                return existing_tx.subscribe();
            }
        }
        let gen_id = self.next_gen.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = broadcast::channel::<Ohlcv>(256);
        guard.insert(key.clone(), (gen_id, tx.clone()));
        drop(guard);

        // Drain any warmup bars from the upstream handle — each subscriber
        // holds its own warmup buffer.
        let _ = upstream.take_warmup();
        let feeds = Arc::clone(&self.feeds);
        tokio::spawn(async move {
            tracing::info!(
                target: "xvision_engine::live_source",
                venue = %key.0,
                asset = %key.1,
                granularity = ?key.2,
                gen_id,
                "SharedLiveFeedHub: started shared upstream pump"
            );
            while let Some(bar) = upstream.next_bar().await {
                if tx.send(bar).is_err() {
                    let mut guard = feeds.lock().await;
                    if guard.get(&key).is_some_and(|(g, cur)| *g == gen_id && cur.receiver_count() == 0) {
                        guard.remove(&key);
                        break;
                    }
                }
            }
            let mut guard = feeds.lock().await;
            if guard.get(&key).is_some_and(|(g, _)| *g == gen_id) {
                guard.remove(&key);
            }
            tracing::info!(
                target: "xvision_engine::live_source",
                venue = %key.0,
                asset = %key.1,
                granularity = ?key.2,
                gen_id,
                "SharedLiveFeedHub: stopped shared upstream pump"
            );
        });
        rx
    }

    /// Number of currently active shared upstream pumps (for diagnostics/tests).
    pub async fn active_feed_count(&self) -> usize {
        self.feeds.lock().await.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use xvision_data::alpaca_live_poll::LivePollFetcher;

    struct CountingPollFetcher {
        calls: Arc<AtomicUsize>,
        batches: std::sync::Mutex<Vec<Result<Vec<MarketBar>, AlpacaPollError>>>,
    }

    #[async_trait]
    impl LivePollFetcher for CountingPollFetcher {
        async fn fetch_window(
            &self,
            _asset: &str,
            _granularity: BarGranularity,
            _start: DateTime<Utc>,
            _end: DateTime<Utc>,
        ) -> Result<Vec<MarketBar>, AlpacaPollError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut guard = self.batches.lock().expect("batches lock");
            if guard.is_empty() {
                Err(AlpacaPollError::Empty)
            } else {
                guard.remove(0)
            }
        }
    }

    fn make_bar(ts_secs: i64, close: f64) -> MarketBar {
        MarketBar {
            timestamp: DateTime::from_timestamp(ts_secs, 0).expect("valid ts"),
            open: close,
            high: close + 1.0,
            low: close - 1.0,
            close,
            volume: 10.0,
            funding_rate_8h: None,
            open_interest: None,
            mark_price: None,
            mark_index_basis: None,
            long_short_ratio: None,
        }
    }

    #[tokio::test]
    async fn shared_live_feed_hub_fans_out_single_upstream_to_two_subscribers() {
        let calls = Arc::new(AtomicUsize::new(0));
        // Gate delivery so both subscribers are registered before bars emit.
        let (gate_tx, mut gate_rx) = tokio::sync::mpsc::channel::<()>(1);
        struct GatedFetcher {
            calls: Arc<AtomicUsize>,
            gate: tokio::sync::Mutex<Option<tokio::sync::mpsc::Receiver<()>>>,
            bars: std::sync::Mutex<Vec<MarketBar>>,
        }
        #[async_trait]
        impl LivePollFetcher for GatedFetcher {
            async fn fetch_window(
                &self,
                _asset: &str,
                _granularity: BarGranularity,
                _start: DateTime<Utc>,
                _end: DateTime<Utc>,
            ) -> Result<Vec<MarketBar>, AlpacaPollError> {
                if let Some(mut rx) = self.gate.lock().await.take() {
                    let _ = rx.recv().await;
                }
                self.calls.fetch_add(1, Ordering::SeqCst);
                let mut guard = self.bars.lock().expect("bars lock");
                if guard.is_empty() {
                    Err(AlpacaPollError::Empty)
                } else {
                    Ok(vec![guard.remove(0)])
                }
            }
        }

        let fetcher = Arc::new(GatedFetcher {
            calls: Arc::clone(&calls),
            gate: tokio::sync::Mutex::new(Some(gate_rx)),
            bars: std::sync::Mutex::new(vec![make_bar(1_700_000_000, 100.0), make_bar(1_700_000_300, 105.0)]),
        });
        let poll = AlpacaLivePoll::new(fetcher, "BTC/USD".into(), BarGranularity::Minute5)
            .with_poll_interval(std::time::Duration::ZERO);
        let upstream = LiveStream::new_poll_only(vec![], poll);

        let hub = SharedLiveFeedHub::new();
        let rx1 = hub
            .publish_or_subscribe("alpaca", "BTC/USD", BarGranularity::Minute5, upstream)
            .await;
        let rx2 = hub
            .subscribe_existing("alpaca", "BTC/USD", BarGranularity::Minute5)
            .await
            .expect("second subscriber should attach to existing feed");
        assert_eq!(hub.active_feed_count().await, 1);

        let mut s1 = LiveStream::new_broadcast(vec![], rx1);
        let mut s2 = LiveStream::new_broadcast(vec![], rx2);

        // Release upstream pump.
        let _ = gate_tx.send(()).await;

        let b1_a = s1.next_bar().await.expect("sub1 bar1");
        let b2_a = s2.next_bar().await.expect("sub2 bar1");
        let b1_b = s1.next_bar().await.expect("sub1 bar2");
        let b2_b = s2.next_bar().await.expect("sub2 bar2");
        assert_eq!(b1_a.close, 100.0);
        assert_eq!(b2_a.close, 100.0);
        assert_eq!(b1_b.close, 105.0);
        assert_eq!(b2_b.close, 105.0);
        // Only one upstream fetcher ran (2 bars + 1 terminal Empty = 3 calls).
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn live_stream_rate_limited_does_not_close_stream() {
        let calls = Arc::new(AtomicUsize::new(0));
        let fetcher = Arc::new(CountingPollFetcher {
            calls: Arc::clone(&calls),
            batches: std::sync::Mutex::new(vec![
                Err(AlpacaPollError::RateLimited { retry_after_secs: 0 }),
                Ok(vec![make_bar(1_700_000_000, 42.0)]),
            ]),
        });
        let poll = AlpacaLivePoll::new(fetcher, "BTC/USD".into(), BarGranularity::Minute5)
            .with_poll_interval(std::time::Duration::ZERO);
        let mut stream = LiveStream::new_poll_only(vec![], poll);
        let bar = stream.next_bar().await.expect("should recover after 429");
        assert_eq!(bar.close, 42.0);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}

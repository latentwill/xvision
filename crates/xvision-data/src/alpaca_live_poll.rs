//! REST polling fallback for the Alpaca live bar source.
//!
//! This module is the secondary bar feed for the eval-engine `LiveStream`
//! `BarSource`. When the websocket subscription in
//! [`crate::alpaca_live`] exhausts its reconnect budget, the live source
//! transitions to polling — repeatedly calling the existing Alpaca
//! historical bars endpoint at the configured granularity cadence and
//! emitting only bars strictly newer than the last delivered timestamp.
//!
//! The polling client is intentionally thin: it does NOT manage its own
//! background task or buffering; callers `.await` `next_bar()` from a
//! single async context. Dedup is keyed on `MarketBar.timestamp`.
//!
//! ## Testability
//!
//! Production wires this to the existing `xvision_data::alpaca`
//! historical fetcher via [`production_fetcher`]. Tests inject a stub
//! [`LivePollFetcher`] impl (see `tests/alpaca_live_poll.rs`) so dedup
//! and strictly-newer filtering can be pinned without network.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use thiserror::Error;

use crate::alpaca::{AlpacaBarsFetcher, BarGranularity, FetchError, MarketBar};

/// Adapter trait for the historical bars endpoint. The polling
/// fallback calls `fetch_window` once per polling tick; production
/// wires this to `AlpacaBarsFetcher::fetch_crypto_bars`.
#[async_trait]
pub trait LivePollFetcher: Send + Sync {
    /// Fetch all bars for `asset` at `granularity` within `[start, end]`.
    /// Returned bars are ordered oldest-first (matches the underlying
    /// Alpaca endpoint shape).
    async fn fetch_window(
        &self,
        asset: &str,
        granularity: BarGranularity,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<MarketBar>, AlpacaPollError>;
}

/// REST polling fallback.
///
/// One instance per `(asset, granularity)` subscription. Calls to
/// [`AlpacaLivePoll::next_bar`] block (await) until the upstream
/// historical endpoint reports a bar strictly newer than the most
/// recently delivered one; the bar is then memoised so the next call
/// won't re-deliver it.
pub struct AlpacaLivePoll {
    fetcher: Arc<dyn LivePollFetcher>,
    granularity: BarGranularity,
    asset: String,
    last_delivered: Option<DateTime<Utc>>,
    /// Buffer of bars fetched in the most recent `fetch_window` call
    /// that haven't yet been handed to the caller. Drained
    /// front-to-back; once empty, the next `next_bar` issues a new
    /// poll.
    queued: std::collections::VecDeque<MarketBar>,
    /// How long to sleep between empty polls. Defaults to the
    /// granularity in seconds; tests can shrink this via
    /// [`AlpacaLivePoll::with_poll_interval`].
    poll_interval: std::time::Duration,
    /// Consecutive empty polls where a newly closed bar was expected but not
    /// yet indexed by Alpaca. Drives gentle short retry backoff (5s -> 30s)
    /// rather than sleeping a full bar period (e.g. 4 hours).
    empty_polls: u32,
}

impl AlpacaLivePoll {
    pub fn new(fetcher: Arc<dyn LivePollFetcher>, asset: String, granularity: BarGranularity) -> Self {
        let poll_interval = std::time::Duration::from_secs(granularity.seconds().max(1));
        Self {
            fetcher,
            granularity,
            asset,
            last_delivered: None,
            queued: std::collections::VecDeque::new(),
            poll_interval,
            empty_polls: 0,
        }
    }

    /// Override the inter-poll sleep. Tests pass `Duration::ZERO` so
    /// the polling loop spins without time-based gating.
    pub fn with_poll_interval(mut self, interval: std::time::Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Pre-seed the `last_delivered` cursor — used by `LiveStream` to
    /// hand off from a known-recent websocket bar without immediately
    /// re-delivering the same bar through the polling path.
    pub fn set_last_delivered(&mut self, ts: DateTime<Utc>) {
        self.last_delivered = Some(ts);
    }

    /// Await the next bar strictly newer than the most recently
    /// delivered one. Returns an error only when the upstream fetcher
    /// raises one; an empty fetch result triggers a sleep + retry.
    pub async fn next_bar(&mut self) -> Result<MarketBar, AlpacaPollError> {
        loop {
            // 1. Drain any queued bars first.
            while let Some(bar) = self.queued.pop_front() {
                if self.is_new(&bar) {
                    self.last_delivered = Some(bar.timestamp);
                    return Ok(bar);
                }
                // Else: dedup — drop and keep draining.
            }

            let period_secs = self.granularity.seconds().max(1) as i64;
            let now = Utc::now();
            let end = completed_bar_end(now, self.granularity);
            let latest_closed_open = end - chrono::Duration::seconds(period_secs);
            let span_secs = period_secs * 4;
            let start = self
                .last_delivered
                .map(|ts| ts + chrono::Duration::seconds(1))
                .unwrap_or_else(|| end - chrono::Duration::seconds(span_secs));

            // Guard against querying Alpaca when the latest closed bar was
            // already delivered or `start >= end` (which triggers HTTP 400
            // Bad Request on Alpaca's historical bars endpoint).
            if self.last_delivered.is_some_and(|ts| ts >= latest_closed_open) || start >= end {
                if self.poll_interval.is_zero() {
                    return Err(AlpacaPollError::Empty);
                }
                let next_bar_close = end + chrono::Duration::seconds(period_secs);
                let sleep_dur = duration_until_next_close(&self.asset, self.granularity, now, next_bar_close);
                tracing::debug!(
                    target: "xvision_data::alpaca_live_poll",
                    asset = %self.asset,
                    last_delivered = ?self.last_delivered,
                    latest_closed_open = %latest_closed_open,
                    end = %end,
                    sleep_secs = sleep_dur.as_secs_f64(),
                    "alpaca live poll: latest closed bar already delivered; sleeping until next bar close"
                );
                tokio::time::sleep(sleep_dur).await;
                continue;
            }

            let mut bars = match self
                .fetcher
                .fetch_window(&self.asset, self.granularity, start, end)
                .await
            {
                Ok(bars) => bars,
                Err(AlpacaPollError::RateLimited { retry_after_secs }) => {
                    if self.poll_interval.is_zero() {
                        return Err(AlpacaPollError::RateLimited { retry_after_secs });
                    }
                    let backoff = rate_limit_backoff_duration(&self.asset, retry_after_secs);
                    tracing::warn!(
                        target: "xvision_data::alpaca_live_poll",
                        asset = %self.asset,
                        retry_after_secs,
                        sleep_secs = backoff.as_secs_f64(),
                        "alpaca live poll: HTTP 429 rate limited; backing off before retry"
                    );
                    tokio::time::sleep(backoff).await;
                    continue;
                }
                Err(e) => return Err(e),
            };

            // Alpaca normally returns oldest-first, but the polling
            // contract must not depend on upstream ordering. Canonicalise
            // each fetched batch before queuing it so delivery is
            // deterministic and duplicate timestamps are removed.
            bars.sort_by_key(|bar| bar.timestamp);
            bars.dedup_by_key(|bar| bar.timestamp);
            for bar in bars {
                if self.is_new(&bar) {
                    self.queued.push_back(bar);
                }
            }

            if self.queued.is_empty() {
                if self.poll_interval.is_zero() {
                    // Tests use ZERO; bail out with an Empty error so
                    // the test can drive the loop deterministically.
                    return Err(AlpacaPollError::Empty);
                }
                self.empty_polls = self.empty_polls.saturating_add(1);
                let retry_secs = match self.empty_polls {
                    1 => 5,
                    2 => 10,
                    3 => 20,
                    _ => 30,
                };
                let retry_sleep = self
                    .poll_interval
                    .min(std::time::Duration::from_secs(retry_secs))
                    + std::time::Duration::from_millis(poll_jitter_ms(&self.asset, self.granularity));
                tokio::time::sleep(retry_sleep).await;
            } else {
                self.empty_polls = 0;
            }
        }
    }

    fn is_new(&self, bar: &MarketBar) -> bool {
        match self.last_delivered {
            Some(prev) => bar.timestamp > prev,
            None => true,
        }
    }
}

fn completed_bar_end(now: DateTime<Utc>, granularity: BarGranularity) -> DateTime<Utc> {
    let period_secs = granularity.seconds().max(1) as i64;
    let end_secs = now.timestamp().div_euclid(period_secs) * period_secs;
    DateTime::from_timestamp(end_secs, 0).expect("UTC bar boundary must be representable")
}

/// Deterministic small jitter (`0..1500ms`) derived from `(asset, granularity)`
/// so multiple concurrent pollers do not stampede Alpaca at `.000s` on bar close.
fn poll_jitter_ms(asset: &str, granularity: BarGranularity) -> u64 {
    let mut hash: u64 = 1469598103934665603;
    for b in asset.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(1099511628211);
    }
    hash ^= granularity.seconds();
    hash.wrapping_mul(1099511628211) % 1_500
}

fn duration_until_next_close(
    asset: &str,
    granularity: BarGranularity,
    now: DateTime<Utc>,
    next_bar_close: DateTime<Utc>,
) -> std::time::Duration {
    let target = next_bar_close + chrono::Duration::seconds(3);
    let base_ms = (target - now).num_milliseconds().max(1_000) as u64;
    std::time::Duration::from_millis(base_ms + poll_jitter_ms(asset, granularity))
}

fn rate_limit_backoff_duration(asset: &str, retry_after_secs: u64) -> std::time::Duration {
    let base_secs = retry_after_secs.clamp(2, 60);
    let jitter_ms = poll_jitter_ms(asset, BarGranularity::Minute1);
    std::time::Duration::from_secs(base_secs) + std::time::Duration::from_millis(jitter_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct RecordingFetcher {
        end: Mutex<Option<DateTime<Utc>>>,
    }

    #[async_trait]
    impl LivePollFetcher for RecordingFetcher {
        async fn fetch_window(
            &self,
            _asset: &str,
            granularity: BarGranularity,
            _start: DateTime<Utc>,
            end: DateTime<Utc>,
        ) -> Result<Vec<MarketBar>, AlpacaPollError> {
            *self.end.lock().expect("recording fetcher lock") = Some(end);
            let timestamp = end - chrono::Duration::seconds(granularity.seconds() as i64);
            Ok(vec![MarketBar {
                timestamp,
                open: 1.0,
                high: 1.0,
                low: 1.0,
                close: 1.0,
                volume: 1.0,
                ..Default::default()
            }])
        }
    }

    #[test]
    fn completed_bar_end_floors_to_period_boundary() {
        let now = DateTime::from_timestamp(1_700_000_123, 456_000_000).expect("valid test timestamp");
        let end = completed_bar_end(now, BarGranularity::Minute5);

        assert_eq!(
            end,
            DateTime::from_timestamp(1_700_000_100, 0).expect("valid expected timestamp")
        );
        assert!(end < now);
    }

    #[tokio::test]
    async fn poll_window_ends_at_completed_boundary() {
        let fetcher = Arc::new(RecordingFetcher {
            end: Mutex::new(None),
        });
        let mut poll = AlpacaLivePoll::new(fetcher.clone(), "BTC/USD".to_string(), BarGranularity::Minute1)
            .with_poll_interval(std::time::Duration::ZERO);

        let bar = poll.next_bar().await.expect("closed bar");
        let end = fetcher
            .end
            .lock()
            .expect("recording fetcher lock")
            .expect("poll end was recorded");

        assert_eq!(
            end.timestamp()
                .rem_euclid(BarGranularity::Minute1.seconds() as i64),
            0
        );
        assert!(bar.timestamp < end);
    }

    #[tokio::test]
    async fn already_delivered_latest_closed_bar_does_not_call_fetcher() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct CountingFetcher(AtomicUsize);
        #[async_trait]
        impl LivePollFetcher for CountingFetcher {
            async fn fetch_window(
                &self,
                _asset: &str,
                _granularity: BarGranularity,
                _start: DateTime<Utc>,
                _end: DateTime<Utc>,
            ) -> Result<Vec<MarketBar>, AlpacaPollError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(vec![])
            }
        }

        let fetcher = Arc::new(CountingFetcher(AtomicUsize::new(0)));
        let mut poll = AlpacaLivePoll::new(fetcher.clone(), "BTC/USD".to_string(), BarGranularity::Minute5)
            .with_poll_interval(std::time::Duration::ZERO);
        let latest_closed_open = completed_bar_end(Utc::now(), BarGranularity::Minute5)
            - chrono::Duration::seconds(300);
        poll.set_last_delivered(latest_closed_open);

        let err = poll.next_bar().await.unwrap_err();
        assert!(matches!(err, AlpacaPollError::Empty));
        assert_eq!(
            fetcher.0.load(Ordering::SeqCst),
            0,
            "must NOT issue HTTP request when latest closed bar was already delivered"
        );
    }

    #[test]
    fn rate_limited_fetch_error_maps_to_typed_poll_error() {
        let err: AlpacaPollError = FetchError::RateLimited { retry_after_secs: 7 }.into();
        assert!(matches!(
            err,
            AlpacaPollError::RateLimited { retry_after_secs: 7 }
        ));
    }
}

/// Production adapter wrapping [`AlpacaBarsFetcher::fetch_crypto_bars`].
struct AlpacaHistoricalFetcher {
    inner: AlpacaBarsFetcher,
}

#[async_trait]
impl LivePollFetcher for AlpacaHistoricalFetcher {
    async fn fetch_window(
        &self,
        asset: &str,
        granularity: BarGranularity,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<MarketBar>, AlpacaPollError> {
        self.inner
            .fetch_crypto_bars(asset, granularity, start, end)
            .await
            .map_err(AlpacaPollError::from)
    }
}

/// Construct a production-ready [`LivePollFetcher`] from environment
/// credentials (`APCA_API_KEY_ID`, `APCA_API_SECRET_KEY`,
/// `APCA_API_BASE_URL`). Returns a stubbed error if any required env
/// var is missing so callers fail fast at executor construction time
/// rather than partway through a polling tick.
pub fn production_fetcher_from_env() -> Result<Arc<dyn LivePollFetcher>, AlpacaPollError> {
    let key_id =
        std::env::var("APCA_API_KEY_ID").map_err(|_| AlpacaPollError::MissingEnvVar("APCA_API_KEY_ID"))?;
    let secret = std::env::var("APCA_API_SECRET_KEY")
        .map_err(|_| AlpacaPollError::MissingEnvVar("APCA_API_SECRET_KEY"))?;
    let base_url =
        std::env::var("APCA_API_DATA_URL").unwrap_or_else(|_| "https://data.alpaca.markets".to_string());
    Ok(Arc::new(AlpacaHistoricalFetcher {
        inner: AlpacaBarsFetcher::new(base_url, key_id, secret),
    }))
}

/// Construct a [`LivePollFetcher`] from explicit credentials. Useful for
/// callers that source credentials from somewhere other than the
/// process environment (e.g. the eval-engine `ApiContext`'s creds
/// store).
pub fn production_fetcher(base_url: String, key_id: String, secret: String) -> Arc<dyn LivePollFetcher> {
    Arc::new(AlpacaHistoricalFetcher {
        inner: AlpacaBarsFetcher::new(base_url, key_id, secret),
    })
}

/// Polling fallback error taxonomy. Mirrors the broker error classes
/// used elsewhere so the engine can map polling failures onto the same
/// `classify_run_failure` taxonomy as broker submits.
#[derive(Debug, Error)]
pub enum AlpacaPollError {
    #[error("alpaca live poll: auth failure: {0}")]
    Auth(String),
    #[error("alpaca live poll: rate limited; retry after {retry_after_secs}s")]
    RateLimited { retry_after_secs: u64 },
    #[error("alpaca live poll: network failure: {0}")]
    Network(String),
    #[error("alpaca live poll: rejected: {0}")]
    Rejected(String),
    #[error("alpaca live poll: empty window")]
    Empty,
    #[error("alpaca live poll: missing env var {0}")]
    MissingEnvVar(&'static str),
}

impl From<FetchError> for AlpacaPollError {
    fn from(value: FetchError) -> Self {
        match value {
            FetchError::Unauthorized => Self::Auth("401 from Alpaca historical".into()),
            FetchError::RateLimited { retry_after_secs } => Self::RateLimited {
                retry_after_secs: u64::from(retry_after_secs),
            },
            FetchError::AssetNotFound(asset) => Self::Rejected(format!("asset not found: {asset}")),
            FetchError::RangeOutsideHistory { earliest_available } => Self::Rejected(format!(
                "range outside history (earliest_available={earliest_available})"
            )),
            FetchError::Network(e) => Self::Network(e.to_string()),
            FetchError::Parse(e) => Self::Rejected(format!("parse: {e}")),
            // U16(c): the historical fetcher now applies a 30s HTTP timeout and
            // surfaces it as `FetchError::Timeout`. Treat it as a transient
            // network condition for the live poller.
            FetchError::Timeout(secs) => Self::Network(format!("request timed out after {secs}s")),
        }
    }
}

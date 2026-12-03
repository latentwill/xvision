//! Public Aster perpetual futures candles for historical loads and live polling.

use std::{num::NonZeroU32, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use reqwest::{Client, StatusCode};
use serde::{de::Error as _, Serialize};
use serde_json::Value;

use crate::alpaca::{BarGranularity, BarGranularityUnit, FetchError, MarketBar};
use crate::alpaca_live_poll::{AlpacaPollError, LivePollFetcher};

pub const ASTER_MAINNET_FAPI: &str = "https://fapi.asterdex.com";
pub const ASTER_TESTNET_FAPI: &str = "https://fapi.asterdex-testnet.com";
pub const ASTER_MAX_KLINES_LIMIT: usize = 1500;
pub const ASTER_DEFAULT_RATE_LIMIT_RPM: u32 = 180;

fn invalid(message: impl std::fmt::Display) -> FetchError {
    FetchError::Parse(serde_json::Error::custom(message))
}

/// Map a bare ticker or USD pair to USDT, preserving other explicit quotes.
pub fn aster_symbol_for(asset: &str) -> Result<String, FetchError> {
    let symbol = asset.trim().to_ascii_uppercase();
    let (base, quote) = if let Some(pair) = symbol.split_once(['/', '-']) {
        pair
    } else if let Some(base) = symbol.strip_suffix("USDT") {
        (base, "USDT")
    } else if let Some(base) = symbol.strip_suffix("USDC") {
        (base, "USDC")
    } else {
        (symbol.as_str(), "USDT")
    };
    let valid = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric());
    if !valid(base) || !valid(quote) {
        return Err(invalid(format!("invalid Aster symbol {asset:?}")));
    }
    let quote = if quote == "USD" { "USDT" } else { quote };
    Ok(format!("{base}{quote}"))
}

pub fn aster_interval_for(granularity: BarGranularity) -> Result<&'static str, FetchError> {
    use BarGranularityUnit::*;
    Ok(match (granularity.amount(), granularity.unit()) {
        (1, Minute) => "1m",
        (3, Minute) => "3m",
        (5, Minute) => "5m",
        (15, Minute) => "15m",
        (30, Minute) => "30m",
        (1, Hour) => "1h",
        (2, Hour) => "2h",
        (4, Hour) => "4h",
        (6, Hour) => "6h",
        (8, Hour) => "8h",
        (12, Hour) => "12h",
        (1, Day) => "1d",
        (1, Week) => "1w",
        (1, Month) => "1M",
        _ => return Err(invalid(format!("unsupported Aster interval {granularity}"))),
    })
}

pub(crate) fn aster_number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KlineQuery<'a> {
    symbol: &'a str,
    interval: &'static str,
    start_time: i64,
    end_time: i64,
    limit: usize,
}

pub struct AsterBarsFetcher {
    http: Client,
    klines_url: String,
    limiter: Option<DefaultDirectRateLimiter>,
}

impl AsterBarsFetcher {
    pub fn mainnet() -> Self {
        Self::new(ASTER_MAINNET_FAPI)
    }

    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_rate_limit_rpm(base_url, ASTER_DEFAULT_RATE_LIMIT_RPM)
    }

    pub fn with_rate_limit_rpm(base_url: impl Into<String>, rpm: u32) -> Self {
        Self::with_client(Client::new(), base_url, rpm)
    }

    pub fn with_client(http: Client, base_url: impl Into<String>, rpm: u32) -> Self {
        Self {
            http,
            klines_url: format!("{}/fapi/v1/klines", base_url.into().trim_end_matches('/')),
            limiter: NonZeroU32::new(rpm)
                .map(|rpm| RateLimiter::direct(Quota::per_minute(rpm).allow_burst(NonZeroU32::MIN))),
        }
    }

    /// Fetch closed bars whose opening timestamps fall within `[start, end)`.
    pub async fn fetch_bars(
        &self,
        asset: &str,
        granularity: BarGranularity,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<MarketBar>, FetchError> {
        if end <= start {
            return Ok(Vec::new());
        }
        let symbol = aster_symbol_for(asset)?;
        let interval = aster_interval_for(granularity)?;
        let interval_ms = (granularity.seconds() * 1000) as i64;
        // Aster accepts inclusive integer milliseconds, even for fractional-ms windows.
        let end_time = end.timestamp_millis() - i64::from(end.timestamp_subsec_nanos() % 1_000_000 == 0);
        let mut query = KlineQuery {
            symbol: &symbol,
            interval,
            start_time: start.timestamp_millis(),
            end_time,
            limit: ASTER_MAX_KLINES_LIMIT,
        };
        let mut bars = Vec::new();
        while query.start_time <= end_time {
            if let Some(limiter) = &self.limiter {
                limiter.until_ready().await;
            }
            let response = self
                .http
                .get(&self.klines_url)
                .query(&query)
                .timeout(Duration::from_secs(30))
                .send()
                .await?;
            if matches!(
                response.status(),
                StatusCode::TOO_MANY_REQUESTS | StatusCode::IM_A_TEAPOT
            ) {
                let retry_after_secs = response
                    .headers()
                    .get("Retry-After")
                    .and_then(|v| v.to_str().ok()?.parse().ok())
                    .unwrap_or(60);
                return Err(FetchError::RateLimited { retry_after_secs });
            }
            let response = response.error_for_status()?;
            if !response.status().is_success() {
                return Err(invalid(format!(
                    "unexpected Aster klines HTTP {}",
                    response.status()
                )));
            }
            let rows: Vec<Vec<Value>> = serde_json::from_slice(&response.bytes().await?)?;
            let now_ms = Utc::now().timestamp_millis();
            let mut next_cursor = query.start_time;
            for row in &rows {
                let timestamp = row
                    .first()
                    .and_then(Value::as_i64)
                    .and_then(DateTime::from_timestamp_millis)
                    .ok_or_else(|| invalid("invalid Aster kline open time"))?;
                let close_ms = row
                    .get(6)
                    .and_then(Value::as_i64)
                    .ok_or_else(|| invalid("invalid Aster kline close time"))?;
                // Calendar months are not a fixed number of milliseconds.
                let next = if interval == "1M" {
                    close_ms.saturating_add(1)
                } else {
                    timestamp.timestamp_millis() + interval_ms
                };
                next_cursor = next_cursor.max(next);
                if close_ms > now_ms || timestamp < start || timestamp >= end {
                    continue;
                }
                let number = |i: usize| {
                    row.get(i)
                        .and_then(aster_number)
                        .ok_or_else(|| invalid(format!("invalid Aster kline field {i} at {timestamp}")))
                };
                bars.push(MarketBar {
                    timestamp,
                    open: number(1)?,
                    high: number(2)?,
                    low: number(3)?,
                    close: number(4)?,
                    volume: number(5)?,
                });
            }
            if rows.len() < ASTER_MAX_KLINES_LIMIT || next_cursor <= query.start_time {
                break;
            }
            query.start_time = next_cursor;
        }
        bars.sort_by_key(|bar| bar.timestamp);
        bars.dedup_by_key(|bar| bar.timestamp);
        Ok(bars)
    }
}

#[async_trait]
impl LivePollFetcher for AsterBarsFetcher {
    async fn fetch_window(
        &self,
        asset: &str,
        granularity: BarGranularity,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<MarketBar>, AlpacaPollError> {
        Ok(self.fetch_bars(asset, granularity, start, end).await?)
    }
}

pub fn production_aster_fetcher(base_url: impl Into<String>) -> Arc<dyn LivePollFetcher> {
    Arc::new(AsterBarsFetcher::new(base_url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::{Matcher, Server};
    use serde_json::json;

    const STEP: i64 = 60_000;

    fn ts(ms: i64) -> DateTime<Utc> {
        DateTime::from_timestamp_millis(ms).unwrap()
    }

    fn row(index: i64) -> Value {
        json!([
            index * STEP,
            "4",
            5,
            "2",
            3.5,
            "0.25",
            (index + 1) * STEP - 1,
            "0",
            1
        ])
    }

    fn query(start: i64, end_inclusive: i64) -> Matcher {
        Matcher::AllOf(vec![
            Matcher::UrlEncoded("symbol".into(), "BTCUSDT".into()),
            Matcher::UrlEncoded("interval".into(), "1m".into()),
            Matcher::UrlEncoded("startTime".into(), start.to_string()),
            Matcher::UrlEncoded("endTime".into(), end_inclusive.to_string()),
            Matcher::UrlEncoded("limit".into(), "1500".into()),
        ])
    }

    #[test]
    fn symbols_preserve_explicit_quotes() {
        for (asset, symbol) in [
            ("BTC", "BTCUSDT"),
            (" btc/usd ", "BTCUSDT"),
            ("btc-usd", "BTCUSDT"),
            ("BTC/USDT", "BTCUSDT"),
            ("BTC-USDT", "BTCUSDT"),
            ("BTCUSDT", "BTCUSDT"),
            ("BTC/USDC", "BTCUSDC"),
            ("BTC-USDC", "BTCUSDC"),
            ("BTCUSDC", "BTCUSDC"),
            ("BTC/EUR", "BTCEUR"),
            ("eth-usd1", "ETHUSD1"),
            ("ASTER", "ASTERUSDT"),
            ("ETH/USDT", "ETHUSDT"),
            ("SOL/USDC", "SOLUSDC"),
            ("ETH", "ETHUSDT"),
            ("SOL", "SOLUSDT"),
            ("BNB", "BNBUSDT"),
            ("HYPE", "HYPEUSDT"),
        ] {
            assert_eq!(aster_symbol_for(asset).unwrap(), symbol);
        }
        for asset in [
            "", "  ", "/USD", "BTC/", "USDT", "USDC", "BTC//USD", "BTC/U$D", "B TC", "BTC?",
        ] {
            assert!(aster_symbol_for(asset).is_err(), "{asset}");
        }
    }

    #[test]
    fn maps_only_supported_intervals() {
        for interval in [
            "1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "6h", "8h", "12h", "1d", "1w", "1M",
        ] {
            assert_eq!(aster_interval_for(interval.parse().unwrap()).unwrap(), interval);
        }
        for interval in ["2m", "6mo"] {
            assert!(aster_interval_for(interval.parse().unwrap()).is_err());
        }
    }

    #[tokio::test]
    async fn paginates_from_max_raw_open_and_returns_sorted_unique_window() {
        let mut server = Server::new_async().await;
        let end = 1502 * STEP;
        let first = server
            .mock("GET", "/fapi/v1/klines")
            .match_query(query(0, end - 1))
            .with_body(serde_json::to_vec(&(0..1500).rev().map(row).collect::<Vec<_>>()).unwrap())
            .create_async()
            .await;
        let second = server
            .mock("GET", "/fapi/v1/klines")
            .match_query(query(1500 * STEP, end - 1))
            .with_body(json!([row(1502), row(1501), row(1499), row(-1), row(1500)]).to_string())
            .create_async()
            .await;
        let fetcher = AsterBarsFetcher::with_rate_limit_rpm(server.url(), 0);
        let bars = fetcher
            .fetch_bars("BTC", BarGranularity::Minute1, ts(0), ts(end))
            .await
            .unwrap();
        assert!(bars
            .iter()
            .map(|b| b.timestamp)
            .eq((0..1502).map(|i| ts(i * STEP))));
        first.assert_async().await;
        second.assert_async().await;
    }

    #[tokio::test]
    async fn poll_skips_unclosed_bars_and_respects_fractional_bounds() {
        let mut server = Server::new_async().await;
        let mut pending = row(1);
        pending[6] = json!(i64::MAX);
        let mock = server
            .mock("GET", "/fapi/v1/klines")
            .match_query(query(0, 2 * STEP))
            .with_body(json!([row(0), pending, row(2)]).to_string())
            .create_async()
            .await;
        let poll = production_aster_fetcher(server.url());
        let ns = chrono::Duration::nanoseconds(1);
        let bars = poll
            .fetch_window("BTC/USD", BarGranularity::Minute1, ts(0) + ns, ts(2 * STEP) + ns)
            .await
            .unwrap();
        assert_eq!(bars.len(), 1);
        let b = &bars[0];
        assert_eq!(b.timestamp, ts(2 * STEP));
        assert_eq!(
            (b.open, b.high, b.low, b.close, b.volume),
            (4., 5., 2., 3.5, 0.25)
        );
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn empty_or_reversed_window_returns_no_bars() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/fapi/v1/klines")
            .match_query(query(0, STEP - 1))
            .with_body("[]")
            .create_async()
            .await;
        let fetcher = AsterBarsFetcher::new(server.url());
        for end in [STEP, 0, -STEP] {
            assert!(fetcher
                .fetch_bars("BTC", BarGranularity::Minute1, ts(0), ts(end))
                .await
                .unwrap()
                .is_empty());
        }
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn propagates_http_and_malformed_data_errors() {
        let mut server = Server::new_async().await;
        let fetcher = AsterBarsFetcher::with_rate_limit_rpm(server.url(), 0);
        for status in [429, 418, 400, 503, 200] {
            let mock = server
                .mock("GET", "/fapi/v1/klines")
                .match_query(query(0, STEP - 1))
                .with_status(status)
                .with_header("Retry-After", "17")
                .with_body("[[0]]")
                .create_async()
                .await;
            let err = fetcher
                .fetch_bars("BTC", BarGranularity::Minute1, ts(0), ts(STEP))
                .await
                .unwrap_err();
            match status {
                429 | 418 => assert!(matches!(err, FetchError::RateLimited { retry_after_secs: 17 })),
                200 => assert!(matches!(err, FetchError::Parse(_))),
                _ => assert!(
                    matches!(err, FetchError::Network(e) if e.status().unwrap().as_u16() == status as u16)
                ),
            }
            mock.assert_async().await;
            mock.remove_async().await;
        }
    }
}

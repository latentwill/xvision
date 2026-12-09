//! Public perpetual-futures data feed (funding rate, open interest, mark
//! price) sourced from public Hyperliquid and Aster endpoints.
//!
//! This is live-only: it populates [`OnchainPanel`] (funding + OI) for the
//! agent briefing and supplies the mark price the engine threads onto the
//! filter `Bar` perps fields. The backtest path leaves all perps fields
//! `None` (perps backtesting is deferred — see the spec).
//!
//! Hyperliquid returns asset contexts with string-typed numeric fields
//! (`funding`, `openInterest`, `markPx`); we parse them to `f64` and drop
//! any context we can't read rather than failing the whole cycle.

use serde::Deserialize;
use xvision_core::OnchainPanel;

const HYPERLIQUID_INFO_URL: &str = "https://api.hyperliquid.xyz/info";

/// One snapshot of perps state for a single market.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerpSnapshot {
    /// Funding rate as a per-interval fraction (e.g. `0.0000125`).
    pub funding_rate: f64,
    /// Open interest in USD.
    pub open_interest: f64,
    /// Venue mark price.
    pub mark_price: f64,
    /// `(mark_price - index_price) / index_price` when index/oracle price is present.
    pub mark_index_basis: Option<f64>,
}

/// Hyperliquid asset-context wire shape (string-typed numerics).
#[derive(Debug, Deserialize)]
struct AssetCtx {
    funding: String,
    #[serde(rename = "openInterest")]
    open_interest: String,
    #[serde(rename = "markPx")]
    mark_px: String,
    #[serde(rename = "oraclePx", default)]
    oracle_px: Option<String>,
}

/// Parse a single Hyperliquid asset-context JSON object into a
/// [`PerpSnapshot`]. Returns `None` if the body is not the expected shape or
/// any numeric string fails to parse — callers degrade gracefully (perps
/// fields stay `None`/stale rather than erroring the decision cycle).
pub fn parse_perp_snapshot(body: &str) -> Option<PerpSnapshot> {
    let ctx: AssetCtx = serde_json::from_str(body).ok()?;
    let mark_price: f64 = ctx.mark_px.parse().ok()?;
    let mark_index_basis = ctx
        .oracle_px
        .as_deref()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|&oracle| oracle > 0.0 && oracle.is_finite() && mark_price.is_finite())
        .map(|oracle| (mark_price - oracle) / oracle);
    Some(PerpSnapshot {
        funding_rate: ctx.funding.parse().ok()?,
        open_interest: ctx.open_interest.parse().ok()?,
        mark_price,
        mark_index_basis,
    })
}

/// Write the funding + open-interest readings onto an [`OnchainPanel`] for the
/// agent briefing. Mark price is not part of the panel (it rides on the filter
/// `Bar` instead), so it is intentionally not applied here.
pub fn apply_to_onchain(snap: &PerpSnapshot, panel: &mut OnchainPanel) {
    panel.funding_rate_8h = Some(snap.funding_rate);
    panel.open_interest_usd = Some(snap.open_interest);
}

/// Fetch the latest perps snapshot for `symbol` (bare coin, e.g. `"BTC"`)
/// from the Hyperliquid public info endpoint. No auth required.
///
/// Network errors and unexpected response shapes return `None` so the caller
/// can fall back to the last-known reading.
pub async fn fetch_perp_snapshot(client: &reqwest::Client, symbol: &str) -> Option<PerpSnapshot> {
    // Hyperliquid's `metaAndAssetCtxs` returns [universe, [assetCtx...]] where
    // assetCtx[i] aligns with universe.universe[i]. We request it and match the
    // coin by index.
    let body = serde_json::json!({ "type": "metaAndAssetCtxs" });
    let resp = client.post(HYPERLIQUID_INFO_URL).json(&body).send().await.ok()?;
    let value: serde_json::Value = resp.json().await.ok()?;
    let universe = value.get(0)?.get("universe")?.as_array()?;
    let ctxs = value.get(1)?.as_array()?;
    let idx = universe
        .iter()
        .position(|u| u.get("name").and_then(|n| n.as_str()) == Some(symbol))?;
    let ctx = ctxs.get(idx)?;
    parse_perp_snapshot(&ctx.to_string())
}

/// Aster reports open interest in base contracts. Multiply by the mark price
/// to return USD notional, the unit expected by [`OnchainPanel`].
pub fn parse_aster_perp_snapshot(premium_index_body: &str, open_interest_body: &str) -> Option<PerpSnapshot> {
    use crate::aster_bars::aster_number;
    let premium: serde_json::Value = serde_json::from_str(premium_index_body).ok()?;
    let interest: serde_json::Value = serde_json::from_str(open_interest_body).ok()?;
    let mark_price = aster_number(premium.get("markPrice")?)?;
    let funding_rate = aster_number(premium.get("lastFundingRate")?)?;
    let open_interest = aster_number(interest.get("openInterest")?)? * mark_price;
    let mark_index_basis = premium
        .get("indexPrice")
        .and_then(aster_number)
        .filter(|&index| index > 0.0)
        .map(|index| (mark_price - index) / index);
    open_interest.is_finite().then_some(PerpSnapshot {
        funding_rate,
        open_interest,
        mark_price,
        mark_index_basis,
    })
}

/// Best-effort live snapshot with a 3-second cap: queries Aster FAPI first and
/// falls back to Hyperliquid if unavailable.
pub async fn fetch_live_perp_snapshot(
    client: &reqwest::Client,
    symbol: &str,
    aster_base_url: Option<&str>,
) -> Option<PerpSnapshot> {
    let base = aster_base_url.unwrap_or(crate::aster_bars::ASTER_MAINNET_FAPI);
    let fut = async {
        if let Some(snap) = fetch_aster_perp_snapshot(client, base, symbol).await {
            return Some(snap);
        }
        let bare = symbol
            .split(['/', '-'])
            .next()
            .unwrap_or(symbol)
            .trim()
            .to_ascii_uppercase();
        fetch_perp_snapshot(client, &bare).await
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), fut)
        .await
        .ok()
        .flatten()
}

/// Read both sides of an Aster snapshot; never publish a partial reading.
pub async fn fetch_aster_perp_snapshot(
    client: &reqwest::Client,
    base_url: &str,
    symbol: &str,
) -> Option<PerpSnapshot> {
    let symbol = crate::aster_bars::aster_symbol_for(symbol).ok()?;
    let base = base_url.trim_end_matches('/');
    let get = |endpoint: &'static str| {
        let request = client
            .get(format!("{base}/fapi/v1/{endpoint}"))
            .query(&[("symbol", &symbol)]);
        async move { request.send().await?.error_for_status()?.text().await }
    };
    let (premium, interest) = tokio::try_join!(get("premiumIndex"), get("openInterest")).ok()?;
    parse_aster_perp_snapshot(&premium, &interest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREMIUM: &str = r#"{"lastFundingRate":"-0.0001","markPrice":"40000.5"}"#;
    const INTEREST: &str = r#"{"openInterest":"2.5"}"#;

    #[test]
    fn aster_converts_contracts_to_usd_and_rejects_invalid_readings() {
        let snap = parse_aster_perp_snapshot(PREMIUM, INTEREST).unwrap();
        assert_eq!(snap.funding_rate, -0.0001);
        assert_eq!(snap.mark_price, 40000.5);
        assert_eq!(snap.open_interest, 100001.25);
        for (premium, interest) in [
            ("{}", INTEREST),
            (PREMIUM, "invalid"),
            (PREMIUM, r#"{"openInterest":"NaN"}"#),
        ] {
            assert_eq!(parse_aster_perp_snapshot(premium, interest), None);
        }
    }

    #[tokio::test]
    async fn aster_requests_both_readings_for_the_normalized_symbol() {
        let mut server = mockito::Server::new_async().await;
        let client = reqwest::Client::new();
        for status in [200, 503] {
            let premium = server
                .mock("GET", "/fapi/v1/premiumIndex?symbol=SOLUSDC")
                .with_body(PREMIUM)
                .create_async()
                .await;
            let interest = server
                .mock("GET", "/fapi/v1/openInterest?symbol=SOLUSDC")
                .with_status(status)
                .with_body(INTEREST)
                .create_async()
                .await;
            let snap = fetch_aster_perp_snapshot(&client, &server.url(), "sol/usdc").await;
            let expected = if status == 200 {
                parse_aster_perp_snapshot(PREMIUM, INTEREST)
            } else {
                None
            };
            assert_eq!(snap, expected);
            premium.assert_async().await;
            interest.assert_async().await;
            premium.remove_async().await;
            interest.remove_async().await;
        }
    }

    #[test]
    fn parses_hyperliquid_funding_oi_mark() {
        let body = r#"{ "funding": "0.0000125", "openInterest": "9000000", "markPx": "60000.5" }"#;
        let snap = parse_perp_snapshot(body).expect("valid body must parse");
        assert!((snap.funding_rate - 0.0000125).abs() < 1e-12);
        assert_eq!(snap.open_interest, 9_000_000.0);
        assert_eq!(snap.mark_price, 60_000.5);
    }

    #[test]
    fn malformed_body_returns_none() {
        assert_eq!(parse_perp_snapshot("not json"), None);
        // Missing fields → None.
        assert_eq!(parse_perp_snapshot(r#"{ "funding": "0.1" }"#), None);
        // Non-numeric string → None.
        assert_eq!(
            parse_perp_snapshot(r#"{ "funding": "x", "openInterest": "1", "markPx": "2" }"#),
            None
        );
    }

    #[test]
    fn apply_writes_funding_and_oi_to_panel() {
        let snap = PerpSnapshot {
            funding_rate: 0.0003,
            open_interest: 12_000_000.0,
            mark_price: 61_000.0,
            mark_index_basis: None,
        };
        let mut panel = OnchainPanel::default();
        apply_to_onchain(&snap, &mut panel);
        assert_eq!(panel.funding_rate_8h, Some(0.0003));
        assert_eq!(panel.open_interest_usd, Some(12_000_000.0));
        // Mark price is not a panel field — must remain untouched elsewhere.
        assert_eq!(panel.long_short_ratio, None);
    }

    #[test]
    fn computes_mark_index_basis_for_aster_and_hyperliquid() {
        let aster_premium =
            r#"{"lastFundingRate":"0.0001","markPrice":"50250.0","indexPrice":"50000.0"}"#;
        let aster = parse_aster_perp_snapshot(aster_premium, INTEREST).unwrap();
        assert!((aster.mark_index_basis.unwrap() - 0.005).abs() < 1e-12);

        let hl_body =
            r#"{ "funding": "0.0001", "openInterest": "100", "markPx": "49900.0", "oraclePx": "50000.0" }"#;
        let hl = parse_perp_snapshot(hl_body).unwrap();
        assert!((hl.mark_index_basis.unwrap() - (-0.002)).abs() < 1e-12);
    }
}

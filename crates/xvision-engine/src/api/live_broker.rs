//! Live broker (execution venue) status — `venue_account`.
//!
//! Operator-facing snapshot of the Orderly Network account that backs
//! live-trading runs (live-trading hackathon, 2026-06-11). The dashboard's
//! `GET /api/live/venue-account` handler is a thin wrapper over
//! [`venue_account`]; all venue logic lives here so the dashboard never
//! depends on `xvision-execution` directly.
//!
//! Missing credentials (stored or env) is NOT an error: the endpoint reports
//! `{ connected: false, reason: "…" }` so the live page can render a
//! "not configured" state instead of a 500. Venue fetch failures are
//! reported the same way — this is a status surface, not a trade path.

use std::path::Path;

use serde::Serialize;

use xvision_execution::orderly::Credentials;
use xvision_execution::OrderlyExecutor;

use crate::api::settings::brokers::resolve_orderly_credentials;

use super::ApiResult;

/// One open position on the venue, flattened for the dashboard.
#[derive(Debug, Clone, Serialize)]
pub struct VenuePositionDto {
    /// Venue market string, e.g. `"PERP_BTC_USDC"`.
    pub symbol: String,
    /// Signed base-asset quantity (positive = long, negative = short).
    pub qty: f64,
    pub entry_price: f64,
    pub mark_price: f64,
    pub unrealized_pnl: f64,
}

/// Connection + account snapshot for the live execution venue.
#[derive(Debug, Clone, Serialize)]
pub struct VenueAccountDto {
    pub connected: bool,
    /// Execution venue identifier.
    pub venue: String,
    /// Effective credential network.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    /// Public account identifier, never a signing key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equity_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usdc_holding: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_margin_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unrealized_pnl: Option<f64>,
    pub positions: Vec<VenuePositionDto>,
    /// Populated when `connected == false`: why the venue is unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl VenueAccountDto {
    fn disconnected(venue: &str, reason: String) -> Self {
        Self {
            connected: false,
            venue: venue.into(),
            network: None,
            account_id: None,
            equity_usd: None,
            usdc_holding: None,
            available_margin_usd: None,
            unrealized_pnl: None,
            positions: Vec::new(),
            reason: Some(reason),
        }
    }
}

/// Derive the operator-facing network label from `ORDERLY_BASE_URL`. An
/// unset URL means the executor defaults to the mainnet EVM gateway.
fn network_from_base_url(base_url: Option<&str>) -> &'static str {
    match base_url {
        Some(url) if url.contains("testnet") => "testnet",
        _ => "mainnet",
    }
}

/// Snapshot the selected live venue (Orderly by default). Missing credentials
/// and unreachable venues return a disconnected DTO rather than an HTTP error.
pub async fn venue_account(venue: Option<&str>, xvn_home: &Path) -> ApiResult<VenueAccountDto> {
    // Route non-Orderly venue requests to a stub response.
    match venue {
        Some("aster") => return Ok(aster_account(xvn_home).await),
        Some(v) if v != "orderly" => {
            return Ok(VenueAccountDto::disconnected(
                v,
                format!("Live ledger snapshot for {v} is not wired yet"),
            ));
        }
        _ => {}
    }

    // Resolve credentials: stored (Settings → Brokers) wins over env.
    let resolved = resolve_orderly_credentials(xvn_home).await?;
    let (creds, network) = match resolved {
        Some(c) => {
            let network = network_from_base_url(c.base_url.as_deref()).to_string();
            (c, network)
        }
        None => {
            return Ok(VenueAccountDto::disconnected(
                "orderly",
                "Orderly credentials not configured: store them in Settings → Brokers \
                 or set ORDERLY_KEY, ORDERLY_SECRET, ORDERLY_ACCOUNT_ID env vars"
                    .into(),
            ));
        }
    };

    let executor = match OrderlyExecutor::connect(
        Credentials {
            orderly_key: creds.api_key,
            orderly_secret: creds.api_secret,
            orderly_account_id: creds.account_id.clone(),
        },
        creds.base_url.as_deref(),
    ) {
        Ok(e) => e,
        Err(e) => {
            return Ok(VenueAccountDto::disconnected(
                "orderly",
                format!("Orderly client build failed: {e}"),
            ));
        }
    };

    match executor.venue_snapshot().await {
        Ok(snap) => Ok(VenueAccountDto {
            connected: true,
            venue: "orderly".into(),
            network: Some(network),
            account_id: Some(creds.account_id),
            equity_usd: Some(snap.equity_usd),
            usdc_holding: Some(snap.usdc_holding),
            available_margin_usd: None,
            unrealized_pnl: Some(snap.unrealized_pnl),
            positions: snap
                .positions
                .into_iter()
                .map(|p| VenuePositionDto {
                    symbol: p.symbol,
                    qty: p.position_qty,
                    entry_price: p.average_open_price,
                    mark_price: p.mark_price,
                    unrealized_pnl: p.unsettled_pnl,
                })
                .collect(),
            reason: None,
        }),
        Err(e) => Ok(VenueAccountDto::disconnected(
            "orderly",
            format!("Orderly snapshot failed: {e}"),
        )),
    }
}

async fn aster_account(xvn_home: &Path) -> VenueAccountDto {
    use crate::api::settings::brokers::resolve_aster_credentials;
    use xvision_execution::aster::AsterApi;
    let disconnected = |reason| VenueAccountDto::disconnected("aster", reason);
    let creds = match resolve_aster_credentials(xvn_home).await {
        Ok(Some(creds)) => creds,
        Ok(None) => return disconnected("Aster credentials not configured: use Settings → Brokers or ASTER_API_KEY and ASTER_ACCOUNT_ADDRESS".into()),
        Err(e) => return disconnected(e.to_string()),
    };
    let client = match creds.client() {
        Ok(api) => api,
        Err(e) => return disconnected(e.to_string()),
    };
    match tokio::try_join!(client.account_summary(), client.positions()) {
        Ok((account, positions)) => VenueAccountDto {
            connected: true,
            venue: "aster".into(),
            network: Some(creds.network),
            account_id: Some(creds.account_address),
            equity_usd: Some(account.total_margin_balance),
            usdc_holding: None,
            available_margin_usd: Some(account.available_balance),
            unrealized_pnl: Some(account.total_unrealized_profit),
            positions: positions
                .into_iter()
                .filter(|p| p.position_amt.abs() > 0.0)
                .map(|p| VenuePositionDto {
                    symbol: p.symbol,
                    qty: p.position_amt,
                    entry_price: p.entry_price,
                    mark_price: p.mark_price,
                    unrealized_pnl: p.unrealized_profit,
                })
                .collect(),
            reason: None,
        },
        Err(e) => disconnected(format!("Aster snapshot failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn aster_account_reports_margin_and_nonzero_positions() {
        use crate::api::settings::brokers::{set_aster, SetAsterReq};
        use crate::api::{Actor, ApiContext};
        let dir = tempfile::tempdir().unwrap();
        let ctx = ApiContext::open(dir.path(), Actor::Cli { user: "test".into() })
            .await
            .unwrap();
        let mut server = mockito::Server::new_async().await;
        set_aster(
            &ctx,
            SetAsterReq {
                api_key: "0x0000000000000000000000000000000000000000000000000000000000000001".into(),
                account_address: "0x1111111111111111111111111111111111111111".into(),
                network: Some("testnet".into()),
                base_url: Some(server.url()),
            },
        )
        .await
        .unwrap();
        let _account = server.mock("GET", "/fapi/v3/account").match_query(mockito::Matcher::Any).with_body(r#"{"totalMarginBalance":"101","totalWalletBalance":"99","availableBalance":"70","totalUnrealizedProfit":"2"}"#).create_async().await;
        let _positions = server.mock("GET", "/fapi/v3/positionRisk").match_query(mockito::Matcher::Any).with_body(r#"[{"symbol":"SOLUSDT","positionAmt":"0","entryPrice":"0","markPrice":"100","unRealizedProfit":"0"},{"symbol":"ASTERUSDT","positionAmt":"-2","entryPrice":"5","markPrice":"4","unRealizedProfit":"2"}]"#).create_async().await;
        let snap = venue_account(Some("aster"), dir.path()).await.unwrap();
        assert!(snap.connected, "{:?}", snap.reason);
        assert_eq!(
            (snap.equity_usd, snap.available_margin_usd, snap.unrealized_pnl),
            (Some(101.), Some(70.), Some(2.))
        );
        assert!(serde_json::to_value(&snap).unwrap().get("usdc_holding").is_none());
        assert_eq!(snap.network.as_deref(), Some("testnet"));
        assert_eq!(snap.positions.len(), 1);
        assert_eq!(snap.positions[0].symbol, "ASTERUSDT");
        assert_eq!(snap.positions[0].qty, -2.);
        _positions.remove_async().await;
        let failed = venue_account(Some("aster"), dir.path()).await.unwrap();
        assert!(!failed.connected && failed.reason.is_some());
    }

    #[test]
    fn network_label_derives_from_base_url() {
        assert_eq!(
            network_from_base_url(Some("https://testnet-api-evm.orderly.org")),
            "testnet"
        );
        assert_eq!(
            network_from_base_url(Some("https://api-evm.orderly.org")),
            "mainnet"
        );
        assert_eq!(network_from_base_url(None), "mainnet");
    }

    #[tokio::test]
    async fn aster_account_env_fallback_and_missing_credentials() {
        use crate::api::settings::brokers::resolve_aster_credentials;
        const CASE: &str = "XVN_TEST_ASTER_ENV_CASE";
        let dir = tempfile::tempdir().unwrap();
        match std::env::var(CASE).as_deref() {
            Ok("unset") => {
                let dto = venue_account(Some("aster"), dir.path()).await.unwrap();
                assert!(!dto.connected && dto.venue == "aster");
                assert!(dto.reason.unwrap().contains("not configured"));
            }
            Ok("set") => {
                let creds = resolve_aster_credentials(dir.path()).await.unwrap().unwrap();
                assert_eq!((creds.source, creds.network.as_str()), ("env", "mainnet"));
                assert_eq!(creds.base_url.as_deref(), Some("http://localhost"));
                let path = dir.path().join("secrets/brokers.toml");
                std::fs::create_dir(path.parent().unwrap()).unwrap();
                // Neither invalid TOML nor an I/O error (directory in place of
                // the file) may let valid environment credentials take over.
                std::fs::write(&path, "[aster").unwrap();
                assert!(matches!(resolve_aster_credentials(dir.path()).await, Err(crate::api::ApiError::Internal(_))));
                std::fs::remove_file(&path).unwrap();
                std::fs::create_dir(path).unwrap();
                assert!(matches!(resolve_aster_credentials(dir.path()).await, Err(crate::api::ApiError::Internal(_))));
            }
            _ => {
                for case in ["set", "unset"] {
                    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
                    cmd.args([
                        "--exact",
                        "api::live_broker::tests::aster_account_env_fallback_and_missing_credentials",
                    ])
                    .env(CASE, case)
                    .env_remove("ASTER_NETWORK")
                    .env_remove("ASTER_API_KEY")
                    .env_remove("ASTER_ACCOUNT_ADDRESS");
                    if case == "set" {
                        cmd.env(
                            "ASTER_API_KEY",
                            "0x0000000000000000000000000000000000000000000000000000000000000001",
                        )
                        .env(
                            "ASTER_ACCOUNT_ADDRESS",
                            "0x1111111111111111111111111111111111111111",
                        )
                        .env("ASTER_BASE_URL", "http://localhost");
                    }
                    assert!(cmd.status().unwrap().success());
                }
            }
        }
    }

    #[test]
    fn disconnected_dto_serializes_without_account_fields() {
        let dto = VenueAccountDto::disconnected("orderly", "Orderly credentials not configured".into());
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["connected"], false);
        assert_eq!(json["venue"], "orderly");
        assert!(json.get("equity_usd").is_none(), "no equity when disconnected");
        assert!(json["reason"].as_str().unwrap().contains("not configured"));
        assert!(json["positions"].as_array().unwrap().is_empty());
    }

    #[test]
    fn connected_dto_serializes_positions() {
        let dto = VenueAccountDto {
            connected: true,
            venue: "orderly".into(),
            network: Some("testnet".into()),
            account_id: Some("0xabc".into()),
            equity_usd: Some(1_025.5),
            usdc_holding: Some(1_000.0),
            available_margin_usd: None,
            unrealized_pnl: Some(25.5),
            positions: vec![VenuePositionDto {
                symbol: "PERP_BTC_USDC".into(),
                qty: 0.5,
                entry_price: 70_000.0,
                mark_price: 71_000.0,
                unrealized_pnl: 500.0,
            }],
            reason: None,
        };
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["network"], "testnet");
        assert_eq!(json["usdc_holding"], 1000.0);
        assert!(json.get("available_margin_usd").is_none());
        assert_eq!(json["positions"][0]["symbol"], "PERP_BTC_USDC");
        assert_eq!(json["positions"][0]["qty"], 0.5);
        assert!(json.get("reason").is_none());
    }
}

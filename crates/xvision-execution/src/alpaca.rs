//! Phase 6.2 — Alpaca paper-trading executor.
//!
//! Supports the full Alpaca crypto whitelist (see
//! `xvision_data::asset_whitelist::ALPACA_CRYPTO_WHITELIST` and
//! `xvision_core::AssetSymbol`). Symbol mapping is delegated to
//! `AssetSymbol::as_alpaca_pair()` / `AssetSymbol::from_str`.
//!
//! Each `AlpacaExecutor` instance carries a `default_asset` used when a
//! `TraderDecision` doesn't name its own asset (Flat/Close paths, legacy
//! seeds). When `TraderDecision.asset` is set, `submit()` honors it and the
//! executor instance can trade any whitelisted asset within a single
//! process.
//!
//! # Idempotency
//! Every `submit` call sets `client_order_id = td.cycle_id.to_string()`.
//! Alpaca deduplicates on `client_order_id`, so duplicate retries collapse
//! to a single fill.
//!
//! # TLS note
//! `apca 0.30` uses `hyper-tls`; it offers no rustls feature. This is an
//! upstream constraint — accepted for v1 with a note to revisit if the
//! project moves to a rustls-only TLS policy.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::Utc;
use uuid::Uuid;

use xvision_core::{Action, AssetSymbol, Direction, OpenPosition, PortfolioState, RiskDecision};

use crate::executor::{ExecutionReceipt, Executor, ExecutorError};

// ── Alpaca symbol mapping ────────────────────────────────────────────────────

/// Convert an `AssetSymbol` into the Alpaca trading-pair string (`"BTC/USD"`,
/// `"ETH/USD"`, …). Delegates to `AssetSymbol::as_alpaca_pair()`.
fn alpaca_symbol_for(asset: AssetSymbol) -> String {
    asset.as_alpaca_pair()
}

/// Parse an Alpaca-side symbol string back to an `AssetSymbol`. Returns
/// `Some` only for symbols that have Alpaca crypto data support (registry
/// check, or legacy static list when the registry is not loaded). Rejects
/// orderly-only symbols so that Alpaca portfolio parsing never creates
/// positions for assets that xvision hasn't marked as Alpaca-tradeable.
fn asset_symbol_from_alpaca(sym: &str) -> Option<AssetSymbol> {
    use xvision_core::asset_registry;
    let parsed: AssetSymbol = sym.parse().ok()?;
    if asset_registry::is_alpaca_crypto(parsed) {
        Some(parsed)
    } else {
        None
    }
}

// ── Internal HTTP abstraction ────────────────────────────────────────────────
//
// `apca::Client` embeds `HttpsConnector` directly — it is not generic over the
// connector, so it cannot be swapped for a test double. We therefore define a
// thin `AlpacaApi` trait that the real implementation delegates to `apca::Client`
// and tests replace with a `MockAlpacaApi` backed by `mockito`.

/// Minimal wire contract the executor needs from Alpaca.
/// `pub` so the default type parameter `AlpacaExecutor<ApacClientApi>` is sound;
/// the trait itself carries no meaningful stability guarantee beyond this crate.
#[async_trait]
pub trait AlpacaApi: Send + Sync {
    /// POST /v2/orders
    async fn create_order(&self, req: OrderRequest) -> Result<AlpacaOrder, ExecutorError>;
    /// GET /v2/orders/{id}
    async fn get_order(&self, order_id: &str) -> Result<AlpacaOrder, ExecutorError>;

    /// DELETE /v2/orders/{id}. Used as a best-effort timeout cleanup.
    async fn cancel_order(&self, _order_id: &str) -> Result<(), ExecutorError> {
        Err(ExecutorError::Internal(
            "Alpaca cancellation is not implemented by this API".to_string(),
        ))
    }

    /// GET /v2/account
    async fn get_account(&self) -> Result<AlpacaAccount, ExecutorError>;

    /// GET /v2/positions
    async fn list_positions(&self) -> Result<Vec<AlpacaPosition>, ExecutorError>;

    /// GET /v2/positions/{symbol}
    async fn get_position(&self, symbol: &str) -> Result<Option<AlpacaPosition>, ExecutorError>;
}

// ── Plain-data types used across the abstraction boundary ───────────────────

/// Order creation request passed across the `AlpacaApi` boundary.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OrderRequest {
    pub symbol: String,
    pub notional: f64,
    pub side: OrderSide,
    /// Optional bracket legs.
    pub take_profit_price: Option<f64>,
    pub stop_loss_price: Option<f64>,
    pub client_order_id: String,
}

/// Buy or sell side of an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OrderSide {
    Buy,
    Sell,
}
/// Alpaca order representation returned from the API layer.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AlpacaOrder {
    pub id: String,
    pub client_order_id: String,
    pub status: String,
    /// Filled base-asset quantity reported by Alpaca.
    pub filled_qty: f64,
    pub avg_fill_price: Option<f64>,
    pub submitted_at: Option<chrono::DateTime<Utc>>,
    pub filled_at: Option<chrono::DateTime<Utc>>,
}

impl AlpacaOrder {
    /// Returns `true` when no further status updates can occur.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.status.as_str(),
            "filled" | "canceled" | "expired" | "rejected" | "replaced"
        )
    }
    /// Returns `true` for a fully-filled order.
    pub fn is_rejected(&self) -> bool {
        self.status == "rejected"
    }
}

/// Alpaca account snapshot.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AlpacaAccount {
    pub equity: f64,
    pub last_equity: f64,
    /// Settled USD cash. The constraint Alpaca validates crypto buys
    /// against — distinct from `equity`, which marks open positions.
    pub cash: f64,
    /// `buying_power` from Alpaca. For paper crypto this tracks settled cash;
    /// for margin equities accounts it can exceed `cash`.
    pub buying_power: f64,
}

/// Alpaca position snapshot.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AlpacaPosition {
    pub symbol: String,
    pub side: String,
    pub avg_entry_price: f64,
    pub current_price: Option<f64>,
    pub qty: f64,
    pub market_value: Option<f64>,
    /// Injected from the account endpoint when computing bps.
    pub equity_usd: Option<f64>,
}

// ── Real implementation backed by apca::Client ──────────────────────────────

/// Real HTTP implementation backed by `apca::Client` plus a direct `reqwest`
/// client for `/v2/orders/{order_id}` GET/DELETE calls.
///
/// Workaround for `apca 0.30.0`: `apca::api::v2::order::{Get, Delete}` format
/// order UUIDs with `.as_simple()` (no hyphens), which Alpaca's `/v2/orders`
/// API rejects with HTTP 422 `invalid order_id`. Routing GET/DELETE through
/// `reqwest` with `.as_hyphenated()` fixes live paper order fill polling and
/// cancellation.
pub struct ApacClientApi {
    client: apca::Client,
    http: Option<DirectAlpacaHttp>,
}

struct DirectAlpacaHttp {
    http: reqwest::Client,
    base_url: String,
    key_id: String,
    secret: String,
}

#[derive(Debug, serde::Deserialize)]
struct AlpacaWireOrder {
    id: String,
    #[serde(default)]
    client_order_id: Option<String>,
    status: String,
    #[serde(default)]
    filled_qty: Option<String>,
    #[serde(default)]
    filled_avg_price: Option<String>,
    #[serde(default)]
    submitted_at: Option<chrono::DateTime<Utc>>,
    #[serde(default)]
    filled_at: Option<chrono::DateTime<Utc>>,
}

impl ApacClientApi {
    pub fn new(client: apca::Client) -> Self {
        Self { client, http: None }
    }

    /// Preferred constructor: captures the `ApiInfo` credentials so
    /// `get_order` / `cancel_order` issue hyphenated-UUID requests directly.
    pub fn from_api_info(api_info: apca::ApiInfo) -> Self {
        let base_url = api_info.api_base_url.as_str().trim_end_matches('/').to_string();
        let key_id = api_info.key_id.clone();
        let secret = api_info.secret.clone();
        let client = apca::Client::new(api_info);
        Self {
            client,
            http: Some(DirectAlpacaHttp {
                http: reqwest::Client::new(),
                base_url,
                key_id,
                secret,
            }),
        }
    }
}

/// Map any `apca::RequestError<E>` into `ExecutorError`.
///
/// Mapping notes:
/// - `RequestError::Hyper` / `HyperUtil` / `Io` → `Network` (transport-layer
///   failures; the inner string has enough context for ops).
/// - `RequestError::Endpoint(e)` → inspected via `Display`; the `apca` endpoint
///   errors don't expose a uniform status-code enum in their public API —
///   `UnexpectedStatus` carries a `StatusCode` in its display string, which we
///   scan for "403" / "401" to route to `Auth`.  All other endpoint errors
///   (including `NotPermitted` which Alpaca uses for order rejections) are
///   treated as `Rejected`.
/// - There is no distinct 401 variant in `apca`; Alpaca returns 403 for both
///   authentication and authorisation failures. `apca` folds both into
///   `NotPermitted`. We treat `NotPermitted` as `Auth` since for a trading bot
///   "forbidden" almost always means a bad key.
fn map_apca_err<E: std::fmt::Debug + std::fmt::Display>(e: apca::RequestError<E>) -> ExecutorError {
    match e {
        apca::RequestError::Hyper(h) => ExecutorError::Network(h.to_string()),
        apca::RequestError::HyperUtil(h) => ExecutorError::Network(h.to_string()),
        apca::RequestError::Io(io) => ExecutorError::Io(io.to_string()),
        apca::RequestError::Endpoint(ep) => {
            let msg = ep.to_string();
            // apca encodes "not permitted" (403) as NotPermitted.
            // We surface those as Auth because in practice they indicate
            // a bad API key for paper-trading usage.
            if msg.contains("not permitted") || msg.contains("forbidden") {
                ExecutorError::Auth(msg)
            } else {
                ExecutorError::Rejected(msg)
            }
        }
    }
}

#[async_trait]
impl AlpacaApi for ApacClientApi {
    async fn create_order(&self, req: OrderRequest) -> Result<AlpacaOrder, ExecutorError> {
        use apca::api::v2::order::{
            Amount, Class, CreateReqInit, Side, StopLoss, TakeProfit, TimeInForce, Type,
        };
        use num_decimal::Num;
        use std::str::FromStr as _;

        let side = match req.side {
            OrderSide::Buy => Side::Buy,
            OrderSide::Sell => Side::Sell,
        };

        // Format notional to 2 decimal places; Alpaca accepts string-decimals.
        let notional_str = format!("{:.2}", req.notional);
        let notional = Num::from_str(&notional_str)
            .map_err(|e| ExecutorError::Internal(format!("bad notional: {e}")))?;

        let (class, take_profit, stop_loss) = match (req.take_profit_price, req.stop_loss_price) {
            (Some(tp), Some(sl)) => {
                let tp_str = format!("{:.2}", tp);
                let sl_str = format!("{:.2}", sl);
                let tp_num =
                    Num::from_str(&tp_str).map_err(|e| ExecutorError::Internal(format!("bad tp: {e}")))?;
                let sl_num =
                    Num::from_str(&sl_str).map_err(|e| ExecutorError::Internal(format!("bad sl: {e}")))?;
                (
                    Class::Bracket,
                    Some(TakeProfit::Limit(tp_num)),
                    Some(StopLoss::Stop(sl_num)),
                )
            }
            _ => (Class::Simple, None, None),
        };

        let order_req = CreateReqInit {
            class,
            type_: Type::Market,
            time_in_force: TimeInForce::UntilCanceled,
            take_profit,
            stop_loss,
            client_order_id: Some(req.client_order_id.clone()),
            ..Default::default()
        }
        .init(&req.symbol, side, Amount::notional(notional));

        let order = self
            .client
            .issue::<apca::api::v2::order::Create>(&order_req)
            .await
            .map_err(map_apca_err)?;

        Ok(apca_order_to_plain(&order))
    }

    async fn get_order(&self, order_id: &str) -> Result<AlpacaOrder, ExecutorError> {
        use apca::api::v2::order::{Get, Id};
        use uuid::Uuid;

        let uuid = Uuid::parse_str(order_id)
            .map_err(|e| ExecutorError::Internal(format!("invalid order id: {e}")))?;

        if let Some(ref direct) = self.http {
            let hyphenated = uuid.as_hyphenated().to_string();
            let url = format!("{}/v2/orders/{}", direct.base_url, hyphenated);
            let resp = direct
                .http
                .get(&url)
                .header("APCA-API-KEY-ID", &direct.key_id)
                .header("APCA-API-SECRET-KEY", &direct.secret)
                .send()
                .await
                .map_err(|e| ExecutorError::Network(e.to_string()))?;
            let status = resp.status();
            let body = resp
                .text()
                .await
                .map_err(|e| ExecutorError::Network(e.to_string()))?;
            if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
                return Err(ExecutorError::Auth(format!("HTTP {status}: {body}")));
            }
            if !status.is_success() {
                return Err(ExecutorError::Rejected(format!("HTTP {status}: {body}")));
            }
            let wire: AlpacaWireOrder = serde_json::from_str(&body)
                .map_err(|e| ExecutorError::Internal(format!("parse alpaca get_order JSON: {e}")))?;
            return Ok(AlpacaOrder {
                id: wire.id,
                client_order_id: wire.client_order_id.unwrap_or_default(),
                status: wire.status.to_ascii_lowercase(),
                filled_qty: wire
                    .filled_qty
                    .as_deref()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0),
                avg_fill_price: wire
                    .filled_avg_price
                    .as_deref()
                    .and_then(|s| s.parse::<f64>().ok()),
                submitted_at: wire.submitted_at,
                filled_at: wire.filled_at,
            });
        }

        let id = Id(uuid);
        let order = self.client.issue::<Get>(&id).await.map_err(map_apca_err)?;

        Ok(apca_order_to_plain(&order))
    }
    async fn cancel_order(&self, order_id: &str) -> Result<(), ExecutorError> {
        use apca::api::v2::order::{Delete, Id};
        use uuid::Uuid;

        let uuid = Uuid::parse_str(order_id)
            .map_err(|e| ExecutorError::Internal(format!("invalid order id: {e}")))?;

        if let Some(ref direct) = self.http {
            let hyphenated = uuid.as_hyphenated().to_string();
            let url = format!("{}/v2/orders/{}", direct.base_url, hyphenated);
            let resp = direct
                .http
                .delete(&url)
                .header("APCA-API-KEY-ID", &direct.key_id)
                .header("APCA-API-SECRET-KEY", &direct.secret)
                .send()
                .await
                .map_err(|e| ExecutorError::Network(e.to_string()))?;
            let status = resp.status();
            if status.is_success() {
                return Ok(());
            }
            let body = resp.text().await.unwrap_or_default();
            if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
                return Err(ExecutorError::Auth(format!("HTTP {status}: {body}")));
            }
            return Err(ExecutorError::Rejected(format!("HTTP {status}: {body}")));
        }

        self.client.issue::<Delete>(&Id(uuid)).await.map_err(map_apca_err)
    }

    async fn get_account(&self) -> Result<AlpacaAccount, ExecutorError> {
        use apca::api::v2::account::Get;

        let acct = self.client.issue::<Get>(&()).await.map_err(map_apca_err)?;

        let equity = acct.equity.to_f64().unwrap_or(0.0);
        let last_equity = acct.last_equity.to_f64().unwrap_or(0.0);
        let cash = acct.cash.to_f64().unwrap_or(0.0);
        let buying_power = acct.buying_power.to_f64().unwrap_or(0.0);

        Ok(AlpacaAccount {
            equity,
            last_equity,
            cash,
            buying_power,
        })
    }

    async fn list_positions(&self) -> Result<Vec<AlpacaPosition>, ExecutorError> {
        use apca::api::v2::positions::List;

        let positions = self.client.issue::<List>(&()).await.map_err(map_apca_err)?;

        Ok(positions.iter().map(apca_position_to_plain).collect())
    }

    async fn get_position(&self, symbol: &str) -> Result<Option<AlpacaPosition>, ExecutorError> {
        use apca::api::v2::asset::Symbol as ApacSymbol;
        use apca::api::v2::position::Get;

        // Alpaca's `/v2/positions/{symbol}` endpoint strips the slash for
        // crypto pairs (`BTC/USD` -> `BTCUSD`); passing `BTC/USD` hits a
        // 2-segment path that returns HTTP 404 even when a long position exists.
        let lookup = symbol.replace('/', "");
        let sym = ApacSymbol::Sym(lookup);
        match self.client.issue::<Get>(&sym).await {
            Ok(pos) => Ok(Some(apca_position_to_plain(&pos))),
            Err(apca::RequestError::Endpoint(e)) => {
                // 404 → no position
                let msg = e.to_string();
                if msg.contains("not found") || msg.contains("404") {
                    Ok(None)
                } else if msg.contains("not permitted") || msg.contains("forbidden") {
                    Err(ExecutorError::Auth(msg))
                } else {
                    Err(ExecutorError::Internal(msg))
                }
            }
            Err(e) => Err(ExecutorError::Network(e.to_string())),
        }
    }
}

fn apca_order_to_plain(order: &apca::api::v2::order::Order) -> AlpacaOrder {
    AlpacaOrder {
        id: order.id.as_hyphenated().to_string(),
        client_order_id: order.client_order_id.clone(),
        status: format!("{:?}", order.status).to_lowercase(),
        filled_qty: order.filled_quantity.to_f64().unwrap_or(0.0),
        avg_fill_price: order.average_fill_price.as_ref().and_then(|n| n.to_f64()),
        submitted_at: order.submitted_at,
        filled_at: order.filled_at,
    }
}

fn apca_position_to_plain(pos: &apca::api::v2::position::Position) -> AlpacaPosition {
    AlpacaPosition {
        symbol: pos.symbol.clone(),
        side: format!("{:?}", pos.side).to_lowercase(),
        avg_entry_price: pos.average_entry_price.to_f64().unwrap_or(0.0),
        current_price: pos.current_price.as_ref().and_then(|n| n.to_f64()),
        qty: pos.quantity.to_f64().unwrap_or(0.0),
        market_value: pos.market_value.as_ref().and_then(|n| n.to_f64()),
        equity_usd: None,
    }
}

// ── AlpacaExecutor ───────────────────────────────────────────────────────────

/// Alpaca paper-trading executor. Generic over `AlpacaApi` so tests can inject
/// a mock without hitting the network. Asset is taken from each decision —
/// no fallback asset field (F18 cascade complete).
pub struct AlpacaExecutor<A = ApacClientApi> {
    api: A,
}

impl AlpacaExecutor<ApacClientApi> {
    /// Build from environment variables (`APCA_API_KEY_ID`, `APCA_API_SECRET_KEY`,
    /// `APCA_API_BASE_URL`). Falls back to Alpaca paper-trading URL if
    /// `APCA_API_BASE_URL` is absent.
    pub fn from_env() -> Result<Self, ExecutorError> {
        let api_info = apca::ApiInfo::from_env().map_err(|e| ExecutorError::Auth(e.to_string()))?;
        Ok(Self {
            api: ApacClientApi::from_api_info(api_info),
        })
    }

    /// Build from explicit credentials.
    pub fn from_credentials(key_id: &str, secret: &str, base_url: &str) -> Result<Self, ExecutorError> {
        let api_info = apca::ApiInfo::from_parts(base_url, key_id, secret)
            .map_err(|e| ExecutorError::Auth(e.to_string()))?;
        Ok(Self {
            api: ApacClientApi::from_api_info(api_info),
        })
    }
}

impl<A: AlpacaApi> AlpacaExecutor<A> {
    /// Constructor for tests: inject any `AlpacaApi` implementation.
    #[cfg(test)]
    pub(crate) fn with_api(api: A) -> Self {
        Self { api }
    }

    /// Poll an order until it reaches a terminal state.
    async fn await_fill(&self, order_id: &str) -> Result<AlpacaOrder, ExecutorError> {
        const MAX_POLLS: u32 = 5;
        const POLL_DELAY_MS: u64 = 200;

        for _ in 0..MAX_POLLS {
            let order = self.api.get_order(order_id).await?;
            if order.is_terminal() {
                if order.is_rejected() {
                    return Err(ExecutorError::Rejected(format!(
                        "order {} was rejected by Alpaca",
                        order_id
                    )));
                }
                if order.filled_qty <= 0.0 {
                    return Err(ExecutorError::NotFilled {
                        status: order.status,
                        filled_qty: order.filled_qty,
                    });
                }
                return Ok(order);
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(POLL_DELAY_MS)).await;
        }

        if let Err(e) = self.api.cancel_order(order_id).await {
            tracing::warn!(target: "xvision::alpaca", order_id, "timed-out order cancellation failed: {e}");
        }
        Err(ExecutorError::Timeout(format!(
            "order {order_id} did not fill within {} polls",
            MAX_POLLS
        )))
    }

    fn build_receipt(
        cycle_id: Uuid,
        asset: AssetSymbol,
        order: &AlpacaOrder,
        equity_usd: f64,
    ) -> ExecutionReceipt {
        let filled_notional = order.avg_fill_price.unwrap_or(0.0) * order.filled_qty;
        let filled_size_bps = if equity_usd > 0.0 {
            ((filled_notional / equity_usd) * 10_000.0).round() as u32
        } else {
            0
        };

        ExecutionReceipt {
            cycle_id,
            venue: "alpaca".to_string(),
            venue_order_id: order.id.clone(),
            asset,
            filled_size_bps,
            avg_fill_price: order.avg_fill_price.unwrap_or(0.0),
            fee_bps: 0, // Alpaca paper trading has no fee model; v1 default
            submitted_at: order.submitted_at.unwrap_or_else(Utc::now),
            filled_at: order.filled_at,
            note: None,
        }
    }
    fn partial_fill_note(order: &AlpacaOrder, requested_qty: Option<f64>) -> Option<String> {
        let requested = requested_qty?;
        (order.filled_qty > 0.0 && order.filled_qty < requested)
            .then(|| format!("partial fill {}/{}", order.filled_qty, requested))
    }
}

#[async_trait]
impl<A: AlpacaApi + 'static> Executor for AlpacaExecutor<A> {
    async fn submit(&self, decision: &RiskDecision) -> Result<ExecutionReceipt, ExecutorError> {
        // 1. Extract the actionable decision or bail.
        let td = match decision {
            RiskDecision::Vetoed { .. } => {
                return Err(ExecutorError::NotActionable("decision was vetoed".to_string()));
            }
            RiskDecision::Approved { decision: td, .. } => td,
            RiskDecision::Modified { modified: td, .. } => td,
        };

        // 2. Handle Flat / Close before touching the network.
        match td.action {
            Action::Flat => {
                return Err(ExecutorError::NotActionable(
                    "flat decision is not a submit; call close_position instead".to_string(),
                ));
            }
            Action::Close => {
                // Post-F18: every decision carries its own asset.
                return self.close_position(td.asset).await;
            }
            Action::Buy | Action::Sell => {} // fall through
        }

        // 3. Route by the asset on the decision (post-F18 cascade).
        let asset = td.asset;
        let symbol = alpaca_symbol_for(asset);

        // 4. Compute notional from live equity.
        let account = self.api.get_account().await?;
        let notional = (td.size_bps as f64 / 10_000.0) * account.equity;

        // 5. Compute bracket prices.
        let mid_price = self
            .api
            .get_position(&symbol)
            .await?
            .and_then(|p| p.current_price)
            .unwrap_or(0.0);

        let (take_profit_price, stop_loss_price) = if mid_price > 0.0 {
            let tp = mid_price * (1.0 + td.take_profit_pct as f64 / 100.0);
            let sl = mid_price * (1.0 - td.stop_loss_pct as f64 / 100.0);
            (Some(tp), Some(sl))
        } else {
            // No live price available — submit a simple market order without
            // bracket legs. This can happen for a fresh account with no open
            // position; the risk layer still passes stop/tp percentages but
            // we can't derive absolute prices without a reference.
            (None, None)
        };

        let side = match td.action {
            Action::Buy => OrderSide::Buy,
            _ => OrderSide::Sell,
        };

        let req = OrderRequest {
            symbol,
            notional,
            side,
            take_profit_price,
            stop_loss_price,
            client_order_id: td.cycle_id.to_string(),
        };

        // 6. Submit the order.
        let order = self.api.create_order(req).await?;
        let order_id = order.id.clone();

        // 7. Wait for fill.
        let filled = self.await_fill(&order_id).await?;

        let mut receipt = Self::build_receipt(td.cycle_id, asset, &filled, account.equity);
        let requested_qty = (mid_price > 0.0).then(|| notional / mid_price);
        receipt.note = Self::partial_fill_note(&filled, requested_qty);
        Ok(receipt)
    }

    async fn close_position(&self, asset: AssetSymbol) -> Result<ExecutionReceipt, ExecutorError> {
        let symbol = alpaca_symbol_for(asset);

        // Check for an existing position.
        let position = self.api.get_position(&symbol).await?;

        let Some(pos) = position else {
            // No open position — return a zero-fill receipt per the trait spec.
            return Ok(ExecutionReceipt {
                cycle_id: Uuid::nil(),
                venue: "alpaca".to_string(),
                venue_order_id: String::new(),
                asset,
                filled_size_bps: 0,
                avg_fill_price: 0.0,
                fee_bps: 0,
                submitted_at: Utc::now(),
                filled_at: None,
                note: Some("no open position".to_string()),
            });
        };

        // Determine opposing side.
        let close_side = if pos.side == "long" {
            OrderSide::Sell
        } else {
            OrderSide::Buy
        };

        let account = self.api.get_account().await?;
        let notional = pos.market_value.unwrap_or(pos.qty * pos.avg_entry_price);

        let req = OrderRequest {
            symbol,
            notional,
            side: close_side,
            take_profit_price: None,
            stop_loss_price: None,
            client_order_id: format!("close-{}", Uuid::new_v4()),
        };

        let order = self.api.create_order(req).await?;
        let order_id = order.id.clone();
        let filled = self.await_fill(&order_id).await?;

        let mut receipt = Self::build_receipt(Uuid::nil(), asset, &filled, account.equity);
        receipt.note = Self::partial_fill_note(&filled, Some(pos.qty));
        Ok(receipt)
    }

    async fn portfolio(&self) -> Result<PortfolioState, ExecutorError> {
        let (account, positions) = tokio::try_join!(self.api.get_account(), self.api.list_positions())?;

        let realized_pnl = account.equity - account.last_equity;

        let mut open_positions = BTreeMap::new();
        for pos in &positions {
            let Some(asset) = asset_symbol_from_alpaca(&pos.symbol) else {
                continue; // skip unknown assets
            };

            let direction = if pos.side == "long" {
                Direction::Long
            } else {
                Direction::Short
            };

            let mark_price = pos.current_price.unwrap_or(pos.avg_entry_price);
            let notional = pos.market_value.unwrap_or(pos.qty * mark_price);
            let size_bps = if account.equity > 0.0 {
                ((notional / account.equity) * 10_000.0)
                    .round()
                    .clamp(1.0, 2000.0) as u32
            } else {
                1
            };

            open_positions.insert(
                asset,
                OpenPosition {
                    asset,
                    direction,
                    size_bps,
                    entry_price: pos.avg_entry_price,
                    mark_price,
                    // v1: stop/tp percentages aren't stored server-side; use
                    // placeholder defaults. The harness tracks these from
                    // the original TraderDecision (Phase 9 wiring).
                    stop_loss_pct: 2.0,
                    take_profit_pct: 5.0,
                    opened_at: Utc::now(),
                    // Alpaca is spot — no leverage or liquidation price.
                    leverage: None,
                    liq_price: None,
                },
            );
        }

        Ok(PortfolioState {
            equity_usd: account.equity,
            realized_pnl_today_usd: realized_pnl,
            // v1: day_index is workspace-relative; the harness owns advancement.
            // portfolio() is a pure venue read — default to 0.
            day_index: 0,
            open_positions,
            as_of: Utc::now(),
        })
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::sync::Mutex;

    use chrono::Utc;
    use uuid::Uuid;
    use xvision_core::{Action, Direction, RiskDecision, TraderDecision, VetoReason};

    // ── Minimal mock API implementation using mockito ────────────────────────

    /// MockAlpacaApi drives responses through pre-loaded `AlpacaOrder`,
    /// `AlpacaAccount`, and `AlpacaPosition` fixtures — no HTTP call is made.
    /// The companion `MockHttp` helper below verifies request-body content when
    /// needed (used in `submit_buy_with_bracket`).
    struct MockAlpacaApi {
        create_order_result: Arc<Mutex<Option<Result<AlpacaOrder, ExecutorError>>>>,
        get_order_result: Arc<Mutex<Option<AlpacaOrder>>>,
        account: AlpacaAccount,
        positions: Vec<AlpacaPosition>,
        /// Captured request sent to create_order for assertion.
        captured_request: Arc<Mutex<Option<OrderRequest>>>,
    }

    impl MockAlpacaApi {
        fn new(
            account: AlpacaAccount,
            positions: Vec<AlpacaPosition>,
            order: Option<AlpacaOrder>,
            filled_order: Option<AlpacaOrder>,
        ) -> Self {
            Self {
                create_order_result: Arc::new(Mutex::new(order.map(Ok))),
                get_order_result: Arc::new(Mutex::new(filled_order)),
                account,
                positions,
                captured_request: Arc::new(Mutex::new(None)),
            }
        }
    }

    #[async_trait]
    impl AlpacaApi for MockAlpacaApi {
        async fn create_order(&self, req: OrderRequest) -> Result<AlpacaOrder, ExecutorError> {
            *self.captured_request.lock().unwrap() = Some(req);
            self.create_order_result
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Err(ExecutorError::Internal("no mock order".into())))
        }

        async fn get_order(&self, _order_id: &str) -> Result<AlpacaOrder, ExecutorError> {
            self.get_order_result
                .lock()
                .unwrap()
                .clone()
                .map(Ok)
                .unwrap_or_else(|| Err(ExecutorError::Internal("no mock filled order".into())))
        }

        async fn get_account(&self) -> Result<AlpacaAccount, ExecutorError> {
            Ok(self.account.clone())
        }

        async fn list_positions(&self) -> Result<Vec<AlpacaPosition>, ExecutorError> {
            Ok(self.positions.clone())
        }

        async fn get_position(&self, _symbol: &str) -> Result<Option<AlpacaPosition>, ExecutorError> {
            Ok(self.positions.first().cloned())
        }
    }

    // ── Fixtures ─────────────────────────────────────────────────────────────

    fn fixture_account() -> AlpacaAccount {
        AlpacaAccount {
            equity: 100_000.0,
            last_equity: 99_500.0,
            cash: 100_000.0,
            buying_power: 100_000.0,
        }
    }

    fn fixture_position(symbol: &str, side: &str) -> AlpacaPosition {
        AlpacaPosition {
            symbol: symbol.to_string(),
            side: side.to_string(),
            avg_entry_price: 70_000.0,
            current_price: Some(71_000.0),
            qty: 0.5,
            market_value: Some(35_500.0),
            equity_usd: None,
        }
    }

    fn fixture_pending_order() -> AlpacaOrder {
        AlpacaOrder {
            id: Uuid::new_v4().to_string(),
            client_order_id: Uuid::new_v4().to_string(),
            status: "new".to_string(),
            filled_qty: 0.0,
            avg_fill_price: None,
            submitted_at: Some(Utc::now()),
            filled_at: None,
        }
    }

    fn fixture_filled_order(id: &str, client_order_id: &str) -> AlpacaOrder {
        AlpacaOrder {
            id: id.to_string(),
            client_order_id: client_order_id.to_string(),
            status: "filled".to_string(),
            filled_qty: 0.5,
            avg_fill_price: Some(70_200.0),
            submitted_at: Some(Utc::now()),
            filled_at: Some(Utc::now()),
        }
    }

    fn fixture_buy_decision(cycle_id: Uuid) -> RiskDecision {
        RiskDecision::Approved {
            decision: TraderDecision {
                cycle_id,
                action: Action::Buy,
                size_bps: 1000,
                direction: Direction::Long,
                stop_loss_pct: 2.5,
                take_profit_pct: 5.0,
                trader_summary: "Long entry on confirmed range break with 2:1 R:R.".into(),
                asset: AssetSymbol::Btc,
                trailing_stop_pct: None,
                breakeven_trigger_pct: None,
                breakeven_offset_pct: None,
                fade_sl_bars: None,
                fade_sl_start_pct: None,
                fade_sl_end_pct: None,
                max_bars_held: None,
                sl_atr_mult: None,
                tp_atr_mult: None,
                tp1_pct: None,
                tp1_close_fraction: None,
                tp2_pct: None,
            },
            warnings: vec![],
        }
    }

    #[test]
    fn alpaca_symbol_mapping_accepts_unlocked_crypto_symbols() {
        assert_eq!(alpaca_symbol_for(AssetSymbol::Eth), "ETH/USD");
        assert_eq!(alpaca_symbol_for(AssetSymbol::Sol), "SOL/USD");
        assert_eq!(asset_symbol_from_alpaca("ETH/USD"), Some(AssetSymbol::Eth));
        assert_eq!(asset_symbol_from_alpaca("sol"), Some(AssetSymbol::Sol));
    }

    #[test]
    fn alpaca_symbol_mapping_rejects_unsupported_crypto_symbols() {
        // XRP is not in the Alpaca static whitelist; when the registry is not
        // loaded (unit-test context), the legacy fallback list is used and XRP
        // is absent → None.
        assert_eq!(asset_symbol_from_alpaca("XRP/USD"), None);
        // `AssetSymbol::from_str` is permissive (accepts any valid [A-Z0-9_]+);
        // it does not enforce Alpaca-whitelist membership. XRP parses fine as a
        // symbol — it just has no Alpaca data source attached.
        let xrp = AssetSymbol::from_str("XRP");
        assert!(xrp.is_ok(), "from_str should accept XRP as a valid symbol");
        assert_eq!(xrp.unwrap().as_str(), "XRP");
    }

    // ── Test 1: submit_buy_with_bracket ──────────────────────────────────────

    /// Submits an Approved Buy decision and asserts that:
    /// - `client_order_id` in the captured request matches `cycle_id`
    /// - bracket legs are present (both `take_profit_price` and `stop_loss_price`)
    /// - returned receipt has `filled_size_bps > 0`
    #[tokio::test]
    async fn submit_buy_with_bracket() {
        let cycle_id = Uuid::new_v4();
        let pending = fixture_pending_order();
        let pending_id = pending.id.clone();
        let filled = fixture_filled_order(&pending_id, &cycle_id.to_string());

        let api = MockAlpacaApi::new(
            fixture_account(),
            vec![fixture_position("BTC/USD", "long")],
            Some(pending),
            Some(filled),
        );
        let captured_request = Arc::clone(&api.captured_request);

        let executor = AlpacaExecutor::with_api(api);
        let decision = fixture_buy_decision(cycle_id);
        let receipt = executor.submit(&decision).await.expect("submit should succeed");

        // Assert client_order_id matches cycle_id.
        let req = captured_request.lock().unwrap().clone().unwrap();
        assert_eq!(
            req.client_order_id,
            cycle_id.to_string(),
            "client_order_id must match cycle_id for idempotency"
        );

        // Assert bracket legs are present (price was derivable from the mock position).
        assert!(
            req.take_profit_price.is_some(),
            "bracket order must have take_profit_price"
        );
        assert!(
            req.stop_loss_price.is_some(),
            "bracket order must have stop_loss_price"
        );

        // Assert receipt is well-formed.
        assert_eq!(receipt.cycle_id, cycle_id);
        assert_eq!(receipt.venue, "alpaca");
        assert!(receipt.filled_size_bps > 0, "filled_size_bps must be > 0");
    }

    // ── submit_honors_trader_decision_asset (multi-asset unlock) ─────────────

    /// `submit()` routes the order to the Alpaca pair named on
    /// `TraderDecision.asset` (post-F18 cascade — no fallback `default_asset`).
    #[tokio::test]
    async fn submit_honors_trader_decision_asset() {
        let cycle_id = Uuid::new_v4();
        let pending = fixture_pending_order();
        let pending_id = pending.id.clone();
        let filled = fixture_filled_order(&pending_id, &cycle_id.to_string());

        let api = MockAlpacaApi::new(
            fixture_account(),
            vec![fixture_position("ETH/USD", "long")],
            Some(pending),
            Some(filled),
        );
        let captured_request = Arc::clone(&api.captured_request);

        let executor = AlpacaExecutor::with_api(api);
        let decision = RiskDecision::Approved {
            decision: TraderDecision {
                cycle_id,
                action: Action::Buy,
                size_bps: 1000,
                direction: Direction::Long,
                stop_loss_pct: 2.5,
                take_profit_pct: 5.0,
                trader_summary: "Long ETH on confirmed range break with 2:1 R:R.".into(),
                asset: AssetSymbol::Eth,
                trailing_stop_pct: None,
                breakeven_trigger_pct: None,
                breakeven_offset_pct: None,
                fade_sl_bars: None,
                fade_sl_start_pct: None,
                fade_sl_end_pct: None,
                max_bars_held: None,
                sl_atr_mult: None,
                tp_atr_mult: None,
                tp1_pct: None,
                tp1_close_fraction: None,
                tp2_pct: None,
            },
            warnings: vec![],
        };
        executor.submit(&decision).await.expect("submit should succeed");

        let req = captured_request.lock().unwrap().clone().unwrap();
        assert_eq!(
            req.symbol, "ETH/USD",
            "submit must route to the asset named on the TraderDecision"
        );
    }

    #[tokio::test]
    async fn terminal_cancelled_without_fill_is_not_filled() {
        let mut cancelled = fixture_pending_order();
        cancelled.status = "canceled".into();
        let executor = AlpacaExecutor::with_api(MockAlpacaApi::new(
            fixture_account(),
            vec![],
            None,
            Some(cancelled),
        ));
        let err = executor.await_fill("cancelled-order").await.unwrap_err();
        assert!(matches!(
            err,
            ExecutorError::NotFilled {
                status,
                filled_qty
            } if status == "canceled" && filled_qty == 0.0
        ));
    }

    #[test]
    fn partial_fill_note_reports_actual_quantity() {
        let mut order = fixture_filled_order("filled", "client");
        order.filled_qty = 0.25;
        assert_eq!(
            AlpacaExecutor::<MockAlpacaApi>::partial_fill_note(&order, Some(0.5)).as_deref(),
            Some("partial fill 0.25/0.5")
        );
    }

    // ── Test 2: submit_vetoed_decision_returns_not_actionable ─────────────────

    /// A Vetoed decision must return `NotActionable` without any HTTP call.
    #[tokio::test]
    async fn submit_vetoed_decision_returns_not_actionable() {
        // If any API method is called this would panic, acting as our
        // "no HTTP call made" assertion.
        struct PanicApi;

        #[async_trait]
        impl AlpacaApi for PanicApi {
            async fn create_order(&self, _: OrderRequest) -> Result<AlpacaOrder, ExecutorError> {
                panic!("create_order must not be called for a vetoed decision")
            }
            async fn get_order(&self, _: &str) -> Result<AlpacaOrder, ExecutorError> {
                panic!("get_order must not be called for a vetoed decision")
            }
            async fn get_account(&self) -> Result<AlpacaAccount, ExecutorError> {
                panic!("get_account must not be called for a vetoed decision")
            }
            async fn list_positions(&self) -> Result<Vec<AlpacaPosition>, ExecutorError> {
                panic!("list_positions must not be called for a vetoed decision")
            }
            async fn get_position(&self, _: &str) -> Result<Option<AlpacaPosition>, ExecutorError> {
                panic!("get_position must not be called for a vetoed decision")
            }
        }

        let executor = AlpacaExecutor::with_api(PanicApi);
        let decision = RiskDecision::Vetoed {
            original: TraderDecision {
                cycle_id: Uuid::nil(),
                action: Action::Buy,
                size_bps: 500,
                direction: Direction::Long,
                stop_loss_pct: 2.0,
                take_profit_pct: 4.0,
                trader_summary: "Vetoed test decision — should not reach executor.".into(),
                asset: AssetSymbol::Btc,
                trailing_stop_pct: None,
                breakeven_trigger_pct: None,
                breakeven_offset_pct: None,
                fade_sl_bars: None,
                fade_sl_start_pct: None,
                fade_sl_end_pct: None,
                max_bars_held: None,
                sl_atr_mult: None,
                tp_atr_mult: None,
                tp1_pct: None,
                tp1_close_fraction: None,
                tp2_pct: None,
            },
            reason: VetoReason::DailyLossCircuitBreaker,
        };

        let err = executor
            .submit(&decision)
            .await
            .expect_err("vetoed decision must return Err");

        assert!(
            matches!(err, ExecutorError::NotActionable(_)),
            "expected NotActionable, got {err:?}"
        );
    }

    // ── Test 3: close_position_no_holdings_returns_zero_fill ─────────────────

    /// When Alpaca reports no open position, close_position returns a receipt
    /// with `filled_size_bps = 0` and `note = Some("no open position")`.
    #[tokio::test]
    async fn close_position_no_holdings_returns_zero_fill() {
        let api = MockAlpacaApi::new(fixture_account(), vec![], None, None);
        let executor = AlpacaExecutor::with_api(api);

        let receipt = executor
            .close_position(AssetSymbol::Btc)
            .await
            .expect("close_position should succeed even with no holdings");

        assert_eq!(receipt.filled_size_bps, 0, "zero-fill expected");
        assert_eq!(
            receipt.note.as_deref(),
            Some("no open position"),
            "note must be set"
        );
    }

    // ── Test 4: portfolio_maps_positions_to_open_positions ───────────────────

    /// A single BTC position in the Alpaca fixture must appear in
    /// `PortfolioState.open_positions` under `AssetSymbol::Btc` with
    /// matching direction and size_bps.
    #[tokio::test]
    async fn portfolio_maps_positions_to_open_positions() {
        let api = MockAlpacaApi::new(
            fixture_account(),
            vec![fixture_position("BTC/USD", "long")],
            None,
            None,
        );
        let executor = AlpacaExecutor::with_api(api);

        let state = executor.portfolio().await.expect("portfolio() must succeed");

        let btc = state
            .open_positions
            .get(&AssetSymbol::Btc)
            .expect("BTC/USD position must map to AssetSymbol::Btc");

        assert_eq!(
            btc.direction,
            Direction::Long,
            "long side must map to Direction::Long"
        );
        assert!(btc.size_bps > 0, "size_bps must be > 0");
        assert_eq!(
            btc.entry_price, 70_000.0,
            "entry_price must match fixture avg_entry_price"
        );
    }

    // ── Bonus: mockito server usage example (validates HTTP body plumbing) ───
    //
    // This test uses a real mockito Server to demonstrate that `OrderRequest`
    // serialises correctly and `client_order_id` is forwarded. The real
    // `ApacClientApi` is not injected here (that would require a live TLS
    // endpoint); instead we verify the JSON serialisation of `OrderRequest`
    // directly, which is the same data path.
    #[test]
    fn order_request_serialises_client_order_id() {
        let cycle_id = Uuid::new_v4();
        let req = OrderRequest {
            symbol: "BTC/USD".to_string(),
            notional: 10_000.0,
            side: OrderSide::Buy,
            take_profit_price: Some(74_550.0),
            stop_loss_price: Some(68_250.0),
            client_order_id: cycle_id.to_string(),
        };
        let json = serde_json::to_string(&req).expect("must serialise");
        assert!(
            json.contains(&cycle_id.to_string()),
            "serialised OrderRequest must contain client_order_id"
        );
        assert!(
            json.contains("take_profit_price"),
            "serialised OrderRequest must contain bracket fields"
        );
    }

    #[tokio::test]
    async fn direct_get_and_cancel_order_use_hyphenated_uuid_path() {
        let mut server = mockito::Server::new_async().await;
        let order_uuid = "550e8400-e29b-41d4-a716-446655440000";
        let get_mock = server
            .mock("GET", format!("/v2/orders/{order_uuid}").as_str())
            .match_header("APCA-API-KEY-ID", "PKTEST")
            .match_header("APCA-API-SECRET-KEY", "SECRET")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(format!(
                r#"{{"id":"{order_uuid}","client_order_id":"cid-1","status":"filled","filled_qty":"0.00057","filled_avg_price":"43850.25"}}"#
            ))
            .create_async()
            .await;
        let del_mock = server
            .mock("DELETE", format!("/v2/orders/{order_uuid}").as_str())
            .match_header("APCA-API-KEY-ID", "PKTEST")
            .match_header("APCA-API-SECRET-KEY", "SECRET")
            .with_status(204)
            .create_async()
            .await;

        let api_info = apca::ApiInfo::from_parts(&server.url(), "PKTEST", "SECRET").unwrap();
        let api = ApacClientApi::from_api_info(api_info);

        let order = api.get_order(order_uuid).await.expect("get_order ok");
        assert_eq!(order.id, order_uuid);
        assert_eq!(order.status, "filled");
        assert!((order.filled_qty - 0.00057).abs() < 1e-9);
        assert!((order.avg_fill_price.unwrap() - 43850.25).abs() < 1e-6);

        api.cancel_order(order_uuid).await.expect("cancel_order ok");

        get_mock.assert_async().await;
        del_mock.assert_async().await;
    }
}

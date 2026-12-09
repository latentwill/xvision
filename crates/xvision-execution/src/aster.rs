//! Aster perpetuals: native EIP-712 signing and One-Way market execution.
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use num_decimal::Num;
use reqwest::{Method, RequestBuilder};
use serde::{de::DeserializeOwned, Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, OnceCell};

use crate::{
    BrokerOrderKind, BrokerOrderRequest as OrderRequest, BrokerSurface, ExecutorError,
    OrderConfirmation, Side,
};

pub const ASTER_MAINNET_BASE: &str = "https://fapi.asterdex.com";
pub const ASTER_TESTNET_BASE: &str = "https://fapi.asterdex-testnet.com";
pub const ASTER_MAINNET_CHAIN_ID: u64 = 1666;
pub const ASTER_TESTNET_CHAIN_ID: u64 = 714;

const HEDGE_MODE_ERROR: &str = "aster Hedge Mode (-4061): switch account position mode to One-Way Mode";

type Params = BTreeMap<String, String>;
type ApiResult<T> = Result<T, ExecutorError>;

pub fn aster_symbol_for(asset: &str) -> ApiResult<String> {
    let asset = asset.trim().to_ascii_uppercase();
    let valid = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
    let invalid = || ExecutorError::Rejected(format!("aster unsupported asset {asset}"));
    if let Some((base, quote)) = asset.split_once(['/', '-']) {
        if !valid(base) || !valid(quote) {
            return Err(invalid());
        }
        return Ok(format!("{base}{}", if quote == "USD" { "USDT" } else { quote }));
    }
    if !valid(&asset) {
        return Err(invalid());
    }
    // A quote alone has no base; never turn it into a bogus USDTUSDT pair.
    if matches!(asset.as_str(), "USDT" | "USDC") {
        return Err(invalid());
    }
    if asset.ends_with("USDT") || asset.ends_with("USDC") {
        Ok(asset)
    } else {
        Ok(format!("{asset}USDT"))
    }
}

pub fn sanitize_client_order_id(key: &str) -> String {
    let mut id: String = key
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".:/_-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    if id.is_empty() {
        return "xvn-order".into();
    }
    if id.len() > 36 {
        id.truncate(23);
        id.push('-');
        id.push_str(&alloy::hex::encode(&Sha256::digest(key.as_bytes())[..6]));
    }
    id
}

pub mod sign {
    use super::{ApiResult, ExecutorError, Params};
    use alloy::{
        primitives::Address,
        signers::{local::PrivateKeySigner, SignerSync},
        sol_types::{eip712_domain, Eip712Domain, SolStruct},
    };
    use std::{
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    alloy::sol! { struct Message { string msg; } }

    #[derive(Default)]
    pub struct NonceGenerator(AtomicU64);

    impl NonceGenerator {
        pub fn next(&self) -> u64 {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros() as u64;
            let previous = self
                .0
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(now.max(n + 1)))
                .unwrap();
            now.max(previous + 1)
        }
    }

    pub struct AsterSigner {
        key: PrivateKeySigner,
        user: Address,
        domain: Eip712Domain,
    }

    impl AsterSigner {
        pub fn new(api_key: &str, account_address: &str, chain_id: u64) -> ApiResult<Self> {
            let key_error =
                || ExecutorError::Auth("aster API key must be a 0x-prefixed trade-only private key".into());
            if api_key.len() != 66 || !api_key.starts_with("0x") {
                return Err(key_error());
            }
            let key: PrivateKeySigner = api_key.parse().map_err(|_| key_error())?;
            let addr_error =
                || ExecutorError::Auth("aster account address must be a 0x-prefixed wallet address".into());
            if account_address.len() != 42 || !account_address.starts_with("0x") {
                return Err(addr_error());
            }
            let user: Address = account_address.parse().map_err(|_| addr_error())?;
            if key.address() == user {
                return Err(ExecutorError::Auth(
                    "aster signer must not be the master account; use a trade-only API key".into(),
                ));
            }
            Ok(Self {
                key,
                user,
                domain: eip712_domain! {
                    name: "AsterSignTransaction", version: "1", chain_id: chain_id, verifying_contract: Address::ZERO,
                },
            })
        }

        /// The third return value is ready to transmit. Never re-encode it.
        pub fn sign_v3_params(&self, mut params: Params, nonce: u64) -> ApiResult<(String, String, String)> {
            params.insert("nonce".into(), nonce.to_string());
            params.insert("user".into(), format!("{:#x}", self.user));
            params.insert("signer".into(), format!("{:#x}", self.key.address()));
            // reqwest re-exports Url and its form-url-encoded pair serializer.
            let mut url = reqwest::Url::parse(super::ASTER_MAINNET_BASE).unwrap();
            url.query_pairs_mut().extend_pairs(&params);
            let message = Message {
                msg: url.query().unwrap().to_owned(),
            };
            let hash = message.eip712_signing_hash(&self.domain);
            let sig = self
                .key
                .sign_hash_sync(&hash)
                .map_err(|e| ExecutorError::Auth(format!("aster sign: {e}")))?;
            let hex = alloy::hex::encode(sig.as_bytes());
            let full = format!("{}&signature=0x{hex}", message.msg);
            Ok((message.msg, hex, full))
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct AsterExchangeInfo {
    pub symbols: BTreeMap<String, AsterSymbolFilterInfo>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AsterSymbolFilterInfo {
    pub step_size: f64,
    pub min_qty: f64,
    pub market_step_size: f64,
    pub market_min_qty: f64,
    pub tick_size: f64,
    pub min_notional: f64,
}

#[derive(Clone, Debug)]
pub struct AsterOrderReq {
    pub symbol: String,
    pub side: Side,
    pub order_type: &'static str,
    pub quantity: String,
    pub price: Option<String>,
    pub time_in_force: Option<&'static str>,
    pub client_order_id: Option<String>,
    pub stop_price: Option<String>,
    pub reduce_only: bool,
}

impl AsterOrderReq {
    fn into_params(self) -> Params {
        let mut params = Params::from([
            ("symbol".into(), self.symbol),
            ("quantity".into(), self.quantity),
            (
                "side".into(),
                if self.side == Side::Buy { "BUY" } else { "SELL" }.into(),
            ),
            ("type".into(), self.order_type.into()),
            ("newOrderRespType".into(), "RESULT".into()),
        ]);
        if let Some(price) = self.price {
            params.insert("price".into(), price);
        }
        if let Some(tif) = self.time_in_force {
            params.insert("timeInForce".into(), tif.into());
        }
        if let Some(id) = self.client_order_id {
            params.insert("newClientOrderId".into(), id);
        }
        if self.reduce_only {
            params.insert("reduceOnly".into(), "true".into());
        }
        if let Some(price) = self.stop_price {
            params.insert("stopPrice".into(), price);
            params.insert("workingType".into(), "MARK_PRICE".into());
        }
        params
    }
}

// Aster transmits financial values as decimal strings. Missing or malformed
// fields must not turn into a fictitious zero balance, position or fill.
fn number<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    let value: f64 = <&str>::deserialize(d)?
        .parse()
        .map_err(serde::de::Error::custom)?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(serde::de::Error::custom("non-finite Aster number"))
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AsterOrderResp {
    pub order_id: u64,
    pub status: String,
    #[serde(deserialize_with = "number")]
    pub executed_qty: f64,
    #[serde(deserialize_with = "number")]
    pub avg_price: f64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AsterPosition {
    pub symbol: String,
    #[serde(deserialize_with = "number")]
    pub position_amt: f64,
    #[serde(deserialize_with = "number")]
    pub entry_price: f64,
    #[serde(deserialize_with = "number")]
    pub mark_price: f64,
    #[serde(
        rename = "unRealizedProfit",
        alias = "unrealizedProfit",
        deserialize_with = "number"
    )]
    pub unrealized_profit: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AsterAccountSummary {
    #[serde(deserialize_with = "number")]
    pub total_margin_balance: f64,
    #[serde(deserialize_with = "number")]
    pub total_wallet_balance: f64,
    #[serde(deserialize_with = "number")]
    pub available_balance: f64,
    #[serde(deserialize_with = "number")]
    pub total_unrealized_profit: f64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AsterPositionMode {
    pub dual_side_position: bool,
}

#[async_trait]
pub trait AsterApi: Send + Sync {
    async fn exchange_info(&self) -> ApiResult<AsterExchangeInfo>;
    async fn place_order(&self, req: AsterOrderReq) -> ApiResult<AsterOrderResp>;
    async fn get_order(&self, symbol: &str, order_id: &str) -> ApiResult<AsterOrderResp>;
    async fn positions(&self) -> ApiResult<Vec<AsterPosition>>;
    async fn account_summary(&self) -> ApiResult<AsterAccountSummary>;
    async fn position_mode(&self) -> ApiResult<AsterPositionMode>;
    async fn set_leverage(&self, symbol: &str, leverage: u32) -> ApiResult<()>;
}

pub struct ReqwestAsterApi {
    client: reqwest::Client,
    base_url: String,
    signer: Arc<sign::AsterSigner>,
    nonces: Arc<sign::NonceGenerator>,
}

fn network_error(e: reqwest::Error) -> ExecutorError {
    // Signed GET URLs contain replayable signatures; never log them.
    ExecutorError::Network(format!("aster: {}", e.without_url()))
}

impl ReqwestAsterApi {
    pub fn from_credentials(
        api_key: &str,
        account_address: &str,
        network: &str,
        base_url: Option<&str>,
    ) -> ApiResult<Self> {
        let base = base_url.map(str::trim).filter(|s| !s.is_empty());
        let network = network.trim();
        let (default, chain) = if network.eq_ignore_ascii_case("testnet") {
            (ASTER_TESTNET_BASE, ASTER_TESTNET_CHAIN_ID)
        } else if network.eq_ignore_ascii_case("mainnet") || (network.is_empty() && base_url.is_none()) {
            (ASTER_MAINNET_BASE, ASTER_MAINNET_CHAIN_ID)
        } else {
            return Err(ExecutorError::Auth(
                "ASTER_NETWORK must be mainnet or testnet (required with ASTER_BASE_URL)".into(),
            ));
        };
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(network_error)?,
            base_url: base.unwrap_or(default).trim_end_matches('/').into(),
            signer: Arc::new(sign::AsterSigner::new(api_key, account_address, chain)?),
            nonces: Arc::default(),
        })
    }

    async fn send<T: DeserializeOwned>(&self, request: RequestBuilder) -> ApiResult<T> {
        let resp = request.send().await.map_err(network_error)?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(network_error)?;
        if !status.is_success() {
            #[derive(Deserialize)]
            struct Failure {
                code: i64,
                msg: String,
            }
            let mut message = format!("aster http {status}");
            let mut auth = matches!(status.as_u16(), 401 | 403);
            if let Ok(failure) = serde_json::from_slice::<Failure>(&bytes) {
                message.push_str(&format!(" code={}: {}", failure.code, failure.msg));
                if failure.code == -4061 {
                    message.push_str("; ");
                    message.push_str(HEDGE_MODE_ERROR);
                }
                auth |= matches!(failure.code, -1021 | -1022 | -2015 | -5050);
            }
            return Err(if auth {
                ExecutorError::Auth(message)
            } else {
                ExecutorError::Rejected(message)
            });
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| ExecutorError::Internal(format!("invalid Aster response: {e}")))
    }

    async fn signed<T: DeserializeOwned>(&self, method: Method, path: &str, params: Params) -> ApiResult<T> {
        let (_, _, signed) = self.signer.sign_v3_params(params, self.nonces.next())?;
        let url = format!("{}/fapi/v3/{path}", self.base_url);
        let req = if method == Method::GET {
            self.client.get(format!("{url}?{signed}"))
        } else {
            self.client
                .post(url)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(signed)
        };
        self.send(req).await
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "filterType",
    rename_all = "SCREAMING_SNAKE_CASE",
    rename_all_fields = "camelCase"
)]
enum Filter {
    LotSize {
        #[serde(deserialize_with = "number")]
        step_size: f64,
        #[serde(deserialize_with = "number")]
        min_qty: f64,
    },
    MarketLotSize {
        #[serde(deserialize_with = "number")]
        step_size: f64,
        #[serde(deserialize_with = "number")]
        min_qty: f64,
    },
    PriceFilter {
        #[serde(deserialize_with = "number")]
        tick_size: f64,
    },
    #[serde(alias = "NOTIONAL")]
    MinNotional {
        #[serde(alias = "notional", deserialize_with = "number")]
        min_notional: f64,
    },
    #[serde(other)]
    Other,
}

#[async_trait]
impl AsterApi for ReqwestAsterApi {
    async fn exchange_info(&self) -> ApiResult<AsterExchangeInfo> {
        #[derive(Deserialize)]
        struct Symbol {
            symbol: String,
            filters: Vec<Filter>,
        }
        #[derive(Deserialize)]
        struct Exchange {
            symbols: Vec<Symbol>,
        }
        let raw: Exchange = self
            .send(self.client.get(format!("{}/fapi/v3/exchangeInfo", self.base_url)))
            .await?;
        let mut info = AsterExchangeInfo::default();
        for symbol in raw.symbols {
            let mut f = AsterSymbolFilterInfo::default();
            for filter in symbol.filters {
                match filter {
                    Filter::LotSize { step_size, min_qty } => {
                        f.step_size = step_size;
                        f.min_qty = min_qty;
                    }
                    Filter::MarketLotSize { step_size, min_qty } => {
                        f.market_step_size = step_size;
                        f.market_min_qty = min_qty;
                    }
                    Filter::PriceFilter { tick_size } => f.tick_size = tick_size,
                    Filter::MinNotional { min_notional } => f.min_notional = min_notional,
                    Filter::Other => (),
                }
            }
            info.symbols.insert(symbol.symbol, f);
        }
        Ok(info)
    }
    async fn place_order(&self, req: AsterOrderReq) -> ApiResult<AsterOrderResp> {
        self.signed(Method::POST, "order", req.into_params()).await
    }
    async fn get_order(&self, symbol: &str, order_id: &str) -> ApiResult<AsterOrderResp> {
        self.signed(
            Method::GET,
            "order",
            Params::from([
                ("symbol".into(), symbol.into()),
                ("orderId".into(), order_id.into()),
            ]),
        )
        .await
    }
    async fn positions(&self) -> ApiResult<Vec<AsterPosition>> {
        self.signed(Method::GET, "positionRisk", Params::new()).await
    }
    async fn account_summary(&self) -> ApiResult<AsterAccountSummary> {
        self.signed(Method::GET, "account", Params::new()).await
    }
    async fn position_mode(&self) -> ApiResult<AsterPositionMode> {
        self.signed(Method::GET, "positionSide/dual", Params::new()).await
    }
    async fn set_leverage(&self, symbol: &str, leverage: u32) -> ApiResult<()> {
        self.signed::<serde::de::IgnoredAny>(
            Method::POST,
            "leverage",
            Params::from([
                ("symbol".into(), symbol.into()),
                ("leverage".into(), leverage.to_string()),
            ]),
        )
        .await?;
        Ok(())
    }
}

/// Use decimal arithmetic, not floor(value / step) on binary floats: even
/// exactly on-grid sizes such as 0.58 can otherwise lose one lot.
fn decimal(value: f64) -> anyhow::Result<Num> {
    Ok(value.to_string().parse()?)
}

fn grid(value: &Num, step: f64, nearest: bool) -> anyhow::Result<String> {
    anyhow::ensure!(
        step.is_finite() && step > 0.0,
        "aster missing positive exchange grid size"
    );
    let text = step.to_string();
    let precision = text.split_once('.').map_or(0, |(_, frac)| frac.len());
    let step: Num = text.parse()?;
    let units = value / &step;
    let rounded = if nearest { units.round() } else { units.trunc() } * step;
    let mut result = format!("{rounded:.precision$}");
    if precision > 0 {
        result.truncate(result.trim_end_matches('0').trim_end_matches('.').len());
    }
    Ok(result)
}

pub struct AsterSurface<A = ReqwestAsterApi> {
    api: A,
    exchange: Mutex<Option<AsterExchangeInfo>>,
    one_way: OnceCell<()>,
}

impl AsterSurface {
    pub fn from_env() -> ApiResult<Self> {
        let env = |key| std::env::var(key).map_err(|_| ExecutorError::Auth(format!("{key} not set")));
        Self::from_credentials(
            &env("ASTER_API_KEY")?,
            &env("ASTER_ACCOUNT_ADDRESS")?,
            &std::env::var("ASTER_NETWORK").unwrap_or_default(),
            std::env::var("ASTER_BASE_URL").ok().as_deref(),
        )
    }
    pub fn from_credentials(
        api_key: &str,
        account_address: &str,
        network: &str,
        base_url: Option<&str>,
    ) -> ApiResult<Self> {
        Ok(Self::with_api(ReqwestAsterApi::from_credentials(
            api_key,
            account_address,
            network,
            base_url,
        )?))
    }
}

impl<A: AsterApi> AsterSurface<A> {
    pub fn with_api(api: A) -> Self {
        Self {
            api,
            exchange: Mutex::new(None),
            one_way: OnceCell::new(),
        }
    }
    async fn filters(&self, symbol: &str) -> anyhow::Result<AsterSymbolFilterInfo> {
        let mut cache = self.exchange.lock().await;
        let info = match cache.as_ref() {
            Some(info) => info,
            None => cache.insert(self.api.exchange_info().await?),
        };
        info.symbols
            .get(symbol)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("aster unsupported asset {symbol}"))
    }
    async fn check_one_way(&self) -> anyhow::Result<()> {
        self.one_way
            .get_or_try_init(|| async {
                anyhow::ensure!(
                    !self.api.position_mode().await?.dual_side_position,
                    "{HEDGE_MODE_ERROR}"
                );
                anyhow::Ok(())
            })
            .await?;
        Ok(())
    }
}

#[async_trait]
impl<A: AsterApi> BrokerSurface for AsterSurface<A> {
    async fn submit_order(&self, req: OrderRequest) -> anyhow::Result<OrderConfirmation> {
        let symbol = aster_symbol_for(&req.asset)?;
        let f = self.filters(&symbol).await?;
        let step = if f.market_step_size > 0.0 {
            f.market_step_size
        } else {
            f.step_size
        };
        anyhow::ensure!(
            req.reference_price_usd.is_finite() && req.reference_price_usd > 0.0,
            "aster missing positive reference_price_usd"
        );
        let quantity = grid(&decimal(req.size)?, step, false)?;
        let qty: Num = quantity.parse()?;
        anyhow::ensure!(qty.is_positive() && qty >= decimal(f.market_min_qty.max(f.min_qty))? && &qty * decimal(req.reference_price_usd)? >= decimal(f.min_notional)?, "aster order amount is too small ({quantity} below minimum quantity or notional) (min order size)");
        self.check_one_way().await?;
        let (order_type, limit_price, time_in_force) = match req.execution_hint.as_ref() {
            Some(hint) if hint.order_kind == BrokerOrderKind::Limit => {
                let raw_px = hint.limit_price.unwrap_or(req.reference_price_usd);
                anyhow::ensure!(
                    raw_px.is_finite() && raw_px > 0.0,
                    "aster limit order requires positive limit_price"
                );
                let px_num = decimal(raw_px)?;
                let quantized_px = grid(&px_num, f.tick_size, req.side == Side::Sell)?;
                let tif = if hint.post_only { "GTX" } else { "GTC" };
                ("LIMIT", Some(quantized_px), Some(tif))
            }
            _ => ("MARKET", None, None),
        };
        let mut ack = self
            .api
            .place_order(AsterOrderReq {
                symbol: symbol.clone(),
                side: req.side,
                order_type,
                quantity,
                price: limit_price,
                time_in_force,
                client_order_id: Some(sanitize_client_order_id(&req.idempotency_key)),
                stop_price: None,
                reduce_only: false,
            })
            .await?;
        let order_id = ack.order_id.to_string();
        let mut notes = Vec::new();
        for _ in 0..3 {
            if !matches!(ack.status.as_str(), "NEW" | "PARTIALLY_FILLED") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            match self.api.get_order(&symbol, &order_id).await {
                Ok(updated) => ack = updated,
                Err(e) => notes.push(format!("order {order_id} fill lookup failed: {e}")),
            }
        }
        if ack.executed_qty <= 0.0 {
            // RealBrokerFills interprets a successful zero as the requested quantity.
            anyhow::bail!(
                "aster order {order_id} status {} has no confirmed fill; reconcile before retrying. {}",
                ack.status,
                notes.join("; ")
            );
        }
        if ack.status != "FILLED" {
            notes.push(format!("order {order_id}: {}", ack.status));
        }
        // Fills are exchange quantities (a partial execution can be smaller
        // than the market submission grid). Do not floor a real fill away.
        let filled_quantity = ack.executed_qty.to_string();
        let fill_price = (ack.avg_price > 0.0).then_some(ack.avg_price);
        let anchor = decimal(fill_price.unwrap_or(req.reference_price_usd))?;
        let (opposite, dir) = if req.side == Side::Buy {
            (Side::Sell, 1)
        } else {
            (Side::Buy, -1)
        };
        for (pct, direction, order_type, label) in [
            (req.take_profit_pct, dir, "TAKE_PROFIT_MARKET", "TP"),
            (req.stop_loss_pct, -dir, "STOP_MARKET", "SL"),
        ] {
            let Some(pct) = pct.filter(|v| *v > 0.0) else {
                continue;
            };
            let place_leg = async {
                let move_pct: Num = pct.to_string().parse()?;
                let trigger = &anchor + &anchor * move_pct * direction / 100;
                let price = grid(&trigger, f.tick_size, true)?;
                anyhow::ensure!(
                    price.parse::<Num>()?.is_positive(),
                    "invalid trigger price {price}"
                );
                self.api
                    .place_order(AsterOrderReq {
                        symbol: symbol.clone(),
                        side: opposite,
                        order_type,
                        quantity: filled_quantity.clone(),
                        price: None,
                        time_in_force: None,
                        client_order_id: None,
                        stop_price: Some(price),
                        reduce_only: true,
                    })
                    .await?;
                anyhow::Ok(())
            };
            if let Err(e) = place_leg.await {
                notes.push(format!("{label} placement failed: {e}"));
            }
        }
        Ok(OrderConfirmation {
            broker_order_id: order_id,
            fill_price,
            fill_size: ack.executed_qty,
            fee: None,
            note: (!notes.is_empty()).then(|| notes.join("; ")),
        })
    }
    async fn position(&self, asset: &str) -> anyhow::Result<f64> {
        let symbol = aster_symbol_for(asset)?;
        Ok(self
            .api
            .positions()
            .await?
            .iter()
            .find(|p| p.symbol == symbol)
            .map_or(0.0, |p| p.position_amt))
    }
    async fn balance(&self) -> anyhow::Result<f64> {
        Ok(self.api.account_summary().await?.total_margin_balance)
    }
    async fn buying_power(&self, _: &str) -> anyhow::Result<f64> {
        Ok(self.api.account_summary().await?.available_balance)
    }
    fn venue(&self) -> &str {
        "aster"
    }
    fn signing_scheme(&self) -> &str {
        "eip712"
    }
    fn is_perp_venue(&self) -> bool {
        true
    }
}

/// Script entry/leg acknowledgements separately from poll results. An empty
/// script fails loudly rather than inventing a fill in a consumer's test.
#[derive(Default)]
pub struct MockAsterApi {
    pub exchange: AsterExchangeInfo,
    pub placed: Mutex<Vec<AsterOrderReq>>,
    pub place_results: Mutex<VecDeque<ApiResult<AsterOrderResp>>>,
    pub poll_results: Mutex<VecDeque<ApiResult<AsterOrderResp>>>,
    pub positions: Vec<AsterPosition>,
    pub account: AsterAccountSummary,
    pub mode: AsterPositionMode,
    pub leverages: Mutex<BTreeMap<String, u32>>,
}

#[async_trait]
impl AsterApi for MockAsterApi {
    async fn exchange_info(&self) -> ApiResult<AsterExchangeInfo> {
        Ok(self.exchange.clone())
    }
    async fn place_order(&self, req: AsterOrderReq) -> ApiResult<AsterOrderResp> {
        self.placed.lock().await.push(req);
        self.place_results
            .lock()
            .await
            .pop_front()
            .ok_or_else(|| ExecutorError::Internal("missing mock place_order response".into()))?
    }
    async fn get_order(&self, _: &str, _: &str) -> ApiResult<AsterOrderResp> {
        self.poll_results
            .lock()
            .await
            .pop_front()
            .ok_or_else(|| ExecutorError::Internal("missing mock get_order response".into()))?
    }
    async fn positions(&self) -> ApiResult<Vec<AsterPosition>> {
        Ok(self.positions.clone())
    }
    async fn account_summary(&self) -> ApiResult<AsterAccountSummary> {
        Ok(self.account.clone())
    }
    async fn position_mode(&self) -> ApiResult<AsterPositionMode> {
        Ok(self.mode)
    }
    async fn set_leverage(&self, symbol: &str, leverage: u32) -> ApiResult<()> {
        self.leverages.lock().await.insert(symbol.into(), leverage);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker_surface::{classify_broker_error_message as classify, BrokerErrorClass::*};
    use alloy::primitives::{keccak256, Address, Signature, B256, U256};
    use mockito::{Matcher, Server};

    // Public test scalar 1 and its independently known Ethereum address.
    const KEY: &str = "0x0000000000000000000000000000000000000000000000000000000000000001";
    const SIGNER: &str = "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
    const USER: &str = "0x2222222222222222222222222222222222222222";

    fn message_hashes(chain: u64, msg: &str) -> (B256, B256, B256) {
        let domain = keccak256(
            [
                keccak256(
                    "EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)",
                )
                .0,
                keccak256("AsterSignTransaction").0,
                keccak256("1").0,
                U256::from(chain).to_be_bytes::<32>(),
                [0; 32],
            ]
            .concat(),
        );
        let message = keccak256([keccak256("Message(string msg)").0, keccak256(msg).0].concat());
        let digest = keccak256([&b"\x19\x01"[..], domain.as_slice(), message.as_slice()].concat());
        (domain, message, digest)
    }

    fn verify_wire(wire: &str, chain: u64) -> bool {
        let Some((msg, hex)) = wire.rsplit_once("&signature=0x") else {
            return false;
        };
        hex.len() == 130
            && (hex.ends_with("1b") || hex.ends_with("1c"))
            && hex
                .parse::<Signature>()
                .ok()
                .and_then(|sig| sig.recover_address_from_prehash(&message_hashes(chain, msg).2).ok())
                == Some(SIGNER.parse::<Address>().unwrap())
    }

    #[test]
    fn both_domains_match_independent_eip712_vectors() {
        // Python eth-account 0.14.0: encode_typed_data + Account.sign_message,
        // using urllib.parse.urlencode on the sorted pairs, scalar 1 and nonce 17.
        let struct_hash = "9d706d881a3847fe50de806601727c18aa38b0480fad31cc47d6105db4dc20e4";
        let query = format!("a=%2B%26&nonce=17&signer={SIGNER}&user={USER}&z=%2F+a");
        for (chain, domain, digest, signature) in [
            (
                1666,
                "a95d0a7a6f3f17fcebb0c2336645385ce79cde7523f71ab147fdb7f15e9f37f9",
                "cd2399b1af878e4f49abebbe8d89c7d9e7793832d4e663e6b1f6ad22815d3757",
                "9a264c2c154e41dc9c37a9dc2abbf364bc1b6950f0d3a194c24adbf7748320bb3001acbf641e3023e2fe9922a4e0a7265dfcbb40f9769415e9c4c3e798afbcf61c",
            ),
            (
                714,
                "fad01b07bed5729a04dbb977fd86da612eba71d668660bf12cf10b3d65b74d94",
                "6590ef192154862770690c60e15cbcb443cc29f0d5f850d7a8dd97f4c0021bbb",
                "6cb4cee43dd749ae5680b1c4a52dc960b274606c440eaa159da65d0f7dd5da70073cbe1e40fcf95a66461d69a1d4182e40b3eb064fd103befa5c5f5d770da31c1c",
            ),
        ] {
            let signer = sign::AsterSigner::new(KEY, USER, chain).unwrap();
            let (msg, sig, signed) = signer
                .sign_v3_params(
                    Params::from([("z".into(), "/ a".into()), ("a".into(), "+&".into())]),
                    17,
                )
                .unwrap();
            assert_eq!(msg, query);
            assert_eq!(
                message_hashes(chain, &msg),
                (domain.parse().unwrap(), struct_hash.parse().unwrap(), digest.parse().unwrap())
            );
            assert_eq!(sig, signature);
            assert_eq!(signed, format!("{query}&signature=0x{signature}"));
        }
    }

    #[test]
    fn network_selects_domain_independently_of_url_override() {
        for (network, base, host, chain) in [
            ("", None, ASTER_MAINNET_BASE, 1666),
            (" TestNet ", None, ASTER_TESTNET_BASE, 714),
            (
                "testnet",
                Some("https://testnet.invalid/"),
                "https://testnet.invalid",
                714,
            ),
            (
                " MAINnet ",
                Some("https://testnet.invalid/"),
                "https://testnet.invalid",
                1666,
            ),
        ] {
            let api = ReqwestAsterApi::from_credentials(KEY, USER, network, base).unwrap();
            assert_eq!(api.base_url, host);
            let (_, _, signed) = api.signer.sign_v3_params(Params::new(), 123).unwrap();
            assert!(verify_wire(&signed, chain));
        }
    }

    #[test]
    fn unknown_network_or_override_without_network_is_rejected() {
        for network in ["testnt", "staging", "devnet", "not-testnet"] {
            for base in [None, Some(ASTER_TESTNET_BASE)] {
                assert!(matches!(
                    ReqwestAsterApi::from_credentials(KEY, USER, network, base),
                    Err(ExecutorError::Auth(_))
                ));
            }
        }
        assert!(matches!(
            ReqwestAsterApi::from_credentials(KEY, USER, " ", Some(ASTER_TESTNET_BASE)),
            Err(ExecutorError::Auth(_))
        ));
    }

    #[test]
    fn rejects_master_key_and_invalid_credentials() {
        for (key, user) in [(KEY, SIGNER), (&KEY[2..], USER), (KEY, "abc")] {
            assert!(matches!(
                sign::AsterSigner::new(key, user, 714),
                Err(ExecutorError::Auth(_))
            ));
        }
    }

    #[test]
    fn microsecond_nonces_are_strictly_increasing() {
        let n = sign::NonceGenerator::default();
        let mut prev = n.next();
        for _ in 0..1000 {
            let current = n.next();
            assert!(current > prev);
            prev = current;
        }
    }

    #[test]
    fn symbol_and_client_id_boundaries() {
        for (raw, expected) in [
            (" BTC ", "BTCUSDT"),
            ("btc/USD", "BTCUSDT"),
            ("BTC-USD", "BTCUSDT"),
            ("btc/usdt", "BTCUSDT"),
            ("BTC-USDT", "BTCUSDT"),
            ("BTCUSDT", "BTCUSDT"),
            ("BTCUSDC", "BTCUSDC"),
            ("btc-usdc", "BTCUSDC"),
            ("SOL/USDC", "SOLUSDC"),
            ("ETH/USDT", "ETHUSDT"),
            ("ETH/BTC", "ETHBTC"),
            ("ASTER", "ASTERUSDT"),
            ("BNB", "BNBUSDT"),
            ("HYPE", "HYPEUSDT"),
            ("X", "XUSDT"),
        ] {
            assert_eq!(aster_symbol_for(raw).unwrap(), expected);
        }
        for invalid in [
            "", " ", "USDT", "USDC", "/BTC", "BTC-", "BTC//USD", "BTC&", "S O L",
        ] {
            assert!(aster_symbol_for(invalid).is_err());
        }
        assert_eq!(sanitize_client_order_id(" "), "xvn-order");
        assert_eq!(sanitize_client_order_id("a.:-/_Z9+💲"), "a.:-/_Z9__");
        assert_eq!(sanitize_client_order_id(&"a".repeat(36)), "a".repeat(36));
        let key = "abcdefghijklmnopqrstuvwxyz-0123456789-end";
        let id = sanitize_client_order_id(key);
        assert_eq!(
            id,
            format!("{}-{}", &key[..23], &format!("{:x}", Sha256::digest(key))[..12])
        );
        assert_ne!(id, sanitize_client_order_id(&format!("{key}2")));
    }

    fn request() -> OrderRequest {
        OrderRequest {
            asset: "BTC".into(),
            side: Side::Buy,
            size: 0.589,
            reference_price_usd: 100.,
            take_profit_pct: Some(2.),
            stop_loss_pct: Some(1.),
            idempotency_key: "test:1/2".into(),
            execution_hint: None,
        }
    }

    fn ack(status: &str, executed_qty: f64) -> AsterOrderResp {
        AsterOrderResp {
            order_id: 123,
            status: status.into(),
            executed_qty,
            avg_price: 100.11,
        }
    }

    fn mock_api() -> MockAsterApi {
        let mut api = MockAsterApi::default();
        api.exchange.symbols.insert(
            "BTCUSDT".into(),
            AsterSymbolFilterInfo {
                step_size: 0.001,
                min_qty: 0.001,
                market_step_size: 0.01,
                market_min_qty: 0.02,
                min_notional: 5.,
                tick_size: 0.25,
            },
        );
        api
    }

    #[tokio::test]
    async fn confirm_polled_fill_and_opposing_brackets_at_market_grid() {
        for (side, other, tp, sl) in [
            (Side::Buy, Side::Sell, "102", "99"),
            (Side::Sell, Side::Buy, "98", "101"),
        ] {
            let mut api = mock_api();
            api.place_results.get_mut().extend([
                Ok(ack("NEW", 0.)),
                Err(ExecutorError::Rejected("test bracket rejection".into())),
                Ok(ack("NEW", 0.)),
            ]);
            api.poll_results
                .get_mut()
                .extend([Ok(ack("PARTIALLY_FILLED", 0.11)), Ok(ack("FILLED", 0.29))]);
            let surface = AsterSurface::with_api(api);
            let result = surface
                .submit_order(OrderRequest { side, ..request() })
                .await
                .unwrap();
            assert_eq!((result.fill_price, result.fill_size), (Some(100.11), 0.29));
            assert!(result.note.unwrap().contains("TP placement failed"));
            let placed = surface.api.placed.lock().await;
            let [entry, profit, loss] = &placed[..] else {
                panic!("expected entry and both brackets")
            };
            assert_eq!(entry.quantity, "0.58");
            for (leg, kind, trigger) in [(profit, "TAKE_PROFIT_MARKET", tp), (loss, "STOP_MARKET", sl)] {
                assert_eq!(
                    (leg.side, leg.order_type, leg.stop_price.as_deref()),
                    (other, kind, Some(trigger))
                );
                let params = leg.clone().into_params();
                assert_eq!(params["reduceOnly"], "true");
                assert_eq!(params["workingType"], "MARK_PRICE");
                assert_eq!(params["quantity"], "0.29");
            }
        }
    }

    #[tokio::test]
    async fn reject_small_unlisted_and_hedged_before_submit() {
        let mut api = mock_api();
        api.mode.dual_side_position = true;
        let surface = AsterSurface::with_api(api);
        for (size, reference_price_usd) in [(0.019, 1000.), (0.049, 100.)] {
            let err = surface
                .submit_order(OrderRequest {
                    size,
                    reference_price_usd,
                    ..request()
                })
                .await
                .unwrap_err();
            assert_eq!(classify(&err.to_string()), MinOrderSize);
        }
        let err = surface
            .submit_order(OrderRequest {
                asset: "XYZ".into(),
                ..request()
            })
            .await
            .unwrap_err();
        assert_eq!(classify(&err.to_string()), UnsupportedAsset);
        let err = surface.submit_order(request()).await.unwrap_err().to_string();
        assert!(err.contains("-4061") && err.contains("One-Way"));
        assert!(surface.api.placed.lock().await.is_empty());
    }

    #[tokio::test]
    async fn unconfirmed_zero_never_books_or_brackets_requested_qty() {
        let mut api = mock_api();
        api.place_results.get_mut().push_back(Ok(ack("NEW", 0.)));
        api.poll_results
            .get_mut()
            .extend((0..3).map(|_| Ok(ack("NEW", 0.))));
        let surface = AsterSurface::with_api(api);
        assert!(surface
            .submit_order(request())
            .await
            .unwrap_err()
            .to_string()
            .contains("no confirmed fill"));
        assert!(surface.api.poll_results.lock().await.is_empty());
        assert_eq!(surface.api.placed.lock().await.len(), 1);
    }

    #[test]
    fn no_one_lot_loss_or_roundup_at_grid_boundaries() {
        for (value, step, expected) in [
            (0.58, 0.01, "0.58"),
            (0.5799999999999999, 0.01, "0.57"),
            (19., 5., "15"),
            (0.0000000299, 0.000000001, "0.000000029"),
        ] {
            assert_eq!(grid(&decimal(value).unwrap(), step, false).unwrap(), expected);
        }
    }

    const FILLED: &str = r#"{"orderId":123,"status":"FILLED","avgPrice":"100.11","executedQty":"0.29"}"#;
    const INFO: &str = r#"{"symbols":[{"symbol":"BTCUSDT","filters":[{"filterType":"LOT_SIZE","stepSize":"0.010","minQty":"0.01"},{"filterType":"MARKET_LOT_SIZE","stepSize":"0","minQty":"0"},{"filterType":"PRICE_FILTER","tickSize":"0.25"},{"filterType":"MIN_NOTIONAL","notional":"5.00"},{"filterType":"MAX_NUM_ORDERS","limit":200}]}]}"#;

    fn real(server: &Server) -> ReqwestAsterApi {
        ReqwestAsterApi::from_credentials(KEY, USER, "testnet", Some(&server.url())).unwrap()
    }

    #[tokio::test]
    async fn post_and_get_signed_bytes_match_wire_and_metadata_is_cached() {
        let mut server = Server::new_async().await;
        let info = server
            .mock("GET", "/fapi/v3/exchangeInfo")
            .with_body(INFO)
            .expect(1)
            .create_async()
            .await;
        let mode = server
            .mock("GET", "/fapi/v3/positionSide/dual")
            .match_query(Matcher::Any)
            .with_body(r#"{"dualSidePosition":false}"#)
            .expect(1)
            .create_async()
            .await;
        let post = server
            .mock("POST", "/fapi/v3/order")
            .match_header("content-type", "application/x-www-form-urlencoded")
            .match_request(|r| {
                let body = r.utf8_lossy_body().unwrap();
                verify_wire(&body, 714)
                    && body.starts_with("newClientOrderId=test%3A1%2F2&newOrderRespType=RESULT&nonce=")
                    && body.contains("&quantity=0.58&side=BUY&")
                    && body.contains("&symbol=BTCUSDT&type=MARKET&")
            })
            .with_body(r#"{"orderId":123,"status":"NEW","avgPrice":"0","executedQty":"0"}"#)
            .expect(2)
            .create_async()
            .await;
        let get = server
            .mock("GET", "/fapi/v3/order")
            .match_query(Matcher::Any)
            .match_request(|r| {
                let wire = r.path_and_query().split_once('?').unwrap().1;
                verify_wire(wire, 714) && wire.contains("&orderId=123&") && wire.contains("&symbol=BTCUSDT&")
            })
            .with_body(FILLED)
            .expect(2)
            .create_async()
            .await;
        let surface = AsterSurface::with_api(real(&server));
        for _ in 0..2 {
            let result = surface
                .submit_order(OrderRequest {
                    stop_loss_pct: None,
                    take_profit_pct: None,
                    ..request()
                })
                .await
                .unwrap();
            assert_eq!(
                (
                    result.broker_order_id.as_str(),
                    result.fill_size,
                    result.fill_price
                ),
                ("123", 0.29, Some(100.11))
            );
        }
        for mock in [info, mode, post, get] {
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn hedge_order_rejection_after_cached_one_way_probe_is_fatal() {
        let mut server = Server::new_async().await;
        let mode = server
            .mock("GET", "/fapi/v3/positionSide/dual")
            .match_query(Matcher::Any)
            .with_body(r#"{"dualSidePosition":false}"#)
            .create_async()
            .await;
        let info = server.mock("GET", "/fapi/v3/exchangeInfo").with_body(INFO).create_async().await;
        let order = server
            .mock("POST", "/fapi/v3/order")
            .with_status(400)
            .with_body(r#"{"code":-4061,"msg":"Position side does not match"}"#)
            .create_async()
            .await;
        let surface = AsterSurface::with_api(real(&server));
        surface.check_one_way().await.unwrap();
        let error = surface.submit_order(request()).await.unwrap_err().to_string();
        assert!(error.contains("aster Hedge Mode (-4061): switch account position mode to One-Way Mode"));
        assert_eq!(classify(&error), UnsupportedAsset);
        for mock in [mode, info, order] {
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn signed_account_position_and_leverage_calls() {
        let mut server = Server::new_async().await;
        let _acct = server.mock("GET", "/fapi/v3/account").match_query(Matcher::Any).with_body(r#"{"totalMarginBalance":"100","totalWalletBalance":"110","availableBalance":"60","totalUnrealizedProfit":"-10"}"#).create_async().await;
        let _pos = server.mock("GET", "/fapi/v3/positionRisk").match_query(Matcher::Any).with_body(r#"[{"symbol":"BTCUSDT","positionAmt":"-0.3","entryPrice":"60","markPrice":"50","unRealizedProfit":"3"}]"#).create_async().await;
        let lev = server
            .mock("POST", "/fapi/v3/leverage")
            .match_request(|r| {
                let body = r.utf8_lossy_body().unwrap();
                verify_wire(&body, 714)
                    && body.starts_with("leverage=3&")
                    && body.contains("&symbol=BTCUSDT&")
            })
            .with_body(r#"{"leverage":3}"#)
            .create_async()
            .await;
        let surface = AsterSurface::with_api(real(&server));
        assert_eq!(surface.balance().await.unwrap(), 100.);
        assert_eq!(surface.buying_power("BTC").await.unwrap(), 60.);
        assert_eq!(surface.position("BTC/USD").await.unwrap(), -0.3);
        assert_eq!(surface.position("ETH").await.unwrap(), 0.);
        assert_eq!(
            (surface.venue(), surface.signing_scheme(), surface.is_perp_venue()),
            ("aster", "eip712", true)
        );
        surface.api.set_leverage("BTCUSDT", 3).await.unwrap();
        lev.assert_async().await;
    }

    #[tokio::test]
    async fn venue_errors_preserve_status_code_and_message() {
        let mut server = Server::new_async().await;
        let api = real(&server);
        for (status, code, expected) in [
            (400, -2019, InsufficientFunds),
            (400, -4164, MinOrderSize),
            (403, -5050, AuthFailed),
            (429, -1003, RateLimited),
        ] {
            let mock = server
                .mock("GET", "/fapi/v3/order")
                .match_query(Matcher::Any)
                .with_status(status)
                .with_body(format!(r#"{{"code":{code},"msg":"wire reason"}}"#))
                .create_async()
                .await;
            let err = api.get_order("BTCUSDT", "123").await.unwrap_err().to_string();
            assert!(
                err.contains(&format!("http {status}")) && err.contains(&format!("code={code}: wire reason"))
            );
            assert_eq!(classify(&err), expected);
            mock.remove_async().await;
        }
    }

    #[tokio::test]
    async fn maker_limit_hint_submits_gtx_limit_with_quantized_price() {
        let mut api = mock_api();
        api.place_results.get_mut().push_back(Ok(ack("FILLED", 0.58)));
        let surface = AsterSurface::with_api(api);
        let mut req = request();
        req.take_profit_pct = None;
        req.stop_loss_pct = None;
        req.execution_hint = Some(crate::OrderExecutionHint {
            order_kind: BrokerOrderKind::Limit,
            limit_price: Some(99.88),
            post_only: true,
        });
        surface.submit_order(req).await.expect("maker limit ok");
        let orders = surface.api.placed.lock().await;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].order_type, "LIMIT");
        assert_eq!(orders[0].time_in_force, Some("GTX"));
        // tick_size is 0.25 -> 99.88 floors to 99.75 for Buy
        assert_eq!(orders[0].price.as_deref(), Some("99.75"));
        let params = orders[0].clone().into_params();
        assert_eq!(params.get("timeInForce").map(String::as_str), Some("GTX"));
        assert_eq!(params.get("price").map(String::as_str), Some("99.75"));
    }
}

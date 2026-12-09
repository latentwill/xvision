mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use futures::stream;
use xvision_core::market::Ohlcv;
use xvision_core::trading::AssetSymbol;
use xvision_core::Capital;
use xvision_data::alpaca::{BarGranularity, MarketBar};
use xvision_data::alpaca_live::{AlpacaLiveClient, AlpacaLiveCredentials, LiveBarItem};
use xvision_data::alpaca_live_poll::{AlpacaLivePoll, AlpacaPollError, LivePollFetcher};
use xvision_execution::broker_surface::{BrokerSurface, OrderConfirmation, OrderRequest};
use xvision_engine::agent::llm::{
    ContentBlock, LlmDispatch, LlmRequest, LlmResponse, MockDispatch, StopReason,
};
use xvision_engine::eval::cost_arrays::{BarCostEntry, BarCostTable};
use xvision_engine::eval::executor::{Executor, LiveStream, MultiLiveStream, RunExecutor, WallClock};
use xvision_engine::eval::limits::EvalLimits;
use xvision_engine::eval::live_config::{LiveConfig, StopPolicy};
use xvision_engine::eval::run::{Run, RunMode};
use xvision_engine::eval::scenario::{AssetClass, AssetRef, Fees, Scenario, SlippageModel};
use xvision_engine::eval::store::RunStore;
use xvision_engine::safety::VenueLabel;
use xvision_engine::strategies::manifest::PublicManifest;
use xvision_engine::strategies::risk::RiskPreset;
use xvision_engine::strategies::slot::LLMSlot;
use xvision_engine::strategies::Strategy;
use xvision_engine::tools::ToolRegistry;
use xvision_filters::{
    ActivationMode, Condition, ConditionItem, ConditionTree, Filter, FilterStatus, IndicatorName,
    IndicatorRef, Operand, Operator, ScanCadence, WakeInPosition, DEFAULT_AGENT_CONTEXT_TEMPLATE,
};

fn ts(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(seconds, 0).single().expect("valid ts")
}

fn bar_at(seconds: i64, open: f64, high: f64, low: f64, close: f64) -> Ohlcv {
    Ohlcv::new(ts(seconds), open, high, low, close, 1_000.0)
}

fn market_bar_at(seconds: i64, close: f64) -> MarketBar {
    MarketBar {
        timestamp: ts(seconds),
        open: close - 1.0,
        high: close + 1.0,
        low: close - 2.0,
        close,
        volume: 1_000.0,
        ..Default::default()
    }
}

fn base_strategy(id: &str, assets: Vec<String>, cadence_minutes: u32) -> Strategy {
    Strategy {
        manifest: PublicManifest {
            id: id.into(),
            display_name: "wave-a parity strategy".into(),
            plain_summary: "wave-a parity coverage".into(),
            creator: "@tester".into(),
            template: "custom".into(),
            regime_fit: vec![],
            asset_universe: assets,
            decision_cadence_minutes: cadence_minutes,
            attested_with: vec![],
            required_tools: vec![],
            risk_preset_or_config: "balanced".into(),
            published_at: None,
            min_warmup_bars: None,
            color: None,
            execution_mode: Default::default(),
            capital_mode: Default::default(),
            timeframe_requirements: Default::default(),
        },
        hypothesis: None,
        agents: Vec::new(),
        pipeline: Default::default(),
        regime_slot: None,
        trader_slot: Some(LLMSlot {
            role: "trader".into(),
            attested_with: "anthropic.claude-sonnet-4.6+".into(),
            allowed_tools: vec![],
            provider: None,
            model: None,
        }),
        risk: RiskPreset::Balanced.expand(),
        activation_mode: ActivationMode::EveryBar,
        filter: None,
        acknowledge_no_filter: true,
        decision_mode: Default::default(),
        mechanistic_config: None,
        briefing_indicators: Vec::new(),
        tunable_bounds: Vec::new(),
        exit_policy: None,
        execution_policy: None,
    }
}

fn base_scenario(initial: f64) -> Scenario {
    #[allow(deprecated)]
    let mut scenario = xvision_engine::eval::scenario::canonical_scenarios()
        .into_iter()
        .find(|s| s.id == "flash-crash-2024-08")
        .expect("canonical scenario must exist");
    scenario.capital = Capital {
        initial,
        currency: "USD".into(),
    };
    scenario.warmup_bars = 0;
    scenario.venue.fees = Fees {
        maker_bps: 5,
        taker_bps: 10,
    };
    scenario.venue.slippage = SlippageModel::None;
    scenario.venue.overrides.clear();
    scenario
}

#[tokio::test]
async fn sltp_exit_uses_per_bar_cost_table_overrides() {
    let (ctx, _dir) = common::open_api_context().await;
    let store = RunStore::new(ctx.db.clone());
    let mut strategy = base_strategy("01WAVEACOSTTEST", vec!["BTC/USD".into()], 60);
    strategy.risk.risk_pct_per_trade = 0.1;
    strategy.risk.stop_loss_atr_multiple = 0.0;
    let mut scenario = base_scenario(10_000.0);
    scenario.id = common::seeded_scenario_id(&ctx).await;

    let mut run = Run::new_queued(strategy.manifest.id.clone(), scenario.id.clone(), RunMode::Backtest);
    store.create(&run).await.unwrap();
    store.ensure_agent_run_baseline(&run.id, "hash_only").await.unwrap();

    // Bar 0: opens long (stop_loss_pct = 5.0) -> fills at bar 1 open (100.0), qty = 1000 / 100 = 10.0.
    // Bar 1: low hits 94.0 (< 95.0 SL) -> SLTP FullExit fires, fills at bar 2 open (90.0) using bar 1 costs!
    let t0 = 1_735_689_600; // 2025-01-01T00:00:00Z
    let bars = vec![
        bar_at(t0, 100.0, 101.0, 99.0, 100.0),
        bar_at(t0 + 3_600, 100.0, 101.0, 94.0, 96.0),
        bar_at(t0 + 7_200, 90.0, 91.0, 89.0, 90.0),
    ];
    let cost_table = BarCostTable::from_entries(vec![BarCostEntry {
        timestamp: ts(t0 + 3_600),
        fee_bps: Some(100.0),   // 100 bps taker override (vs 10 bps default)
        slip_bps: Some(50.0),   // 50 bps slip override (vs 0 bps default)
        spread_bps: Some(20.0), // 20 bps spread -> 10 bps half-spread
    }]);

    let dispatch: Arc<dyn LlmDispatch> = Arc::new(MockDispatch::sequence(vec![
        LlmResponse {
            content: vec![ContentBlock::Text {
                text: r#"{"action":"long_open","conviction":0.9,"stop_loss_pct":5.0,"justification":"enter"}"#.into(),
            }],
            stop_reason: StopReason::EndTurn,
            input_tokens: 0,
            output_tokens: 0,
        },
        LlmResponse {
            content: vec![ContentBlock::Text {
                text: r#"{"action":"hold","conviction":0.5,"justification":"hold"}"#.into(),
            }],
            stop_reason: StopReason::EndTurn,
            input_tokens: 0,
            output_tokens: 0,
        },
    ]));

    Executor::with_bars(bars)
        .with_bar_cost_table(cost_table)
        .run(&mut run, &strategy, &scenario, &[], dispatch, Arc::new(ToolRegistry::empty()), &store)
        .await
        .expect("backtest succeeds");

    let decisions = store.read_decisions(&run.id).await.unwrap();
    let entry_price = decisions
        .iter()
        .find(|d| d.action == "long_open")
        .and_then(|d| d.fill_price)
        .expect("entry fill price");
    let sl_row = decisions
        .iter()
        .find(|d| d.action == "stop_loss")
        .expect("stop_loss exit row recorded");
    let qty = sl_row.fill_size.expect("sltp fill size");
    let fill_price = sl_row.fill_price.expect("sltp fill price");
    let fee = sl_row.fee.expect("sltp fee");
    let pnl = sl_row.pnl_realized.expect("sltp pnl");
    assert!((fill_price - 89.46).abs() < 1e-6, "got fill_price={fill_price}");
    assert!((fee - qty * fill_price * 0.01).abs() < 1e-6, "got fee={fee}");
    assert!(
        (pnl - (qty * (fill_price - entry_price) - fee)).abs() < 1e-6,
        "got pnl={pnl}"
    );
}

#[tokio::test]
async fn multi_asset_filter_hooks_isolate_indicator_windows() {
    let (ctx, _dir) = common::open_api_context().await;
    let store = RunStore::new(ctx.db.clone());
    let mut strategy = base_strategy("01WAVEAFILTERISO", vec!["BTC/USD".into(), "ETH/USD".into()], 60);
    strategy.activation_mode = ActivationMode::FilterGated;
    strategy.acknowledge_no_filter = false;
    strategy.filter = Some(Filter {
        id: "f_01WAVEAFILTER0000000000001".into(),
        strategy_id: xvision_filters::StrategyId(strategy.manifest.id.clone()),
        display_name: "Close above SMA3".into(),
        description: None,
        status: FilterStatus::Active,
        asset_scope: vec!["BTC/USD".into(), "ETH/USD".into()],
        timeframe: "1h".into(),
        scan_cadence: ScanCadence::BarClose,
        conditions: ConditionTree::All(vec![ConditionItem::Leaf(Condition {
            lhs: Operand::Indicator(IndicatorRef::close()),
            op: Operator::Gt,
            rhs: Operand::Indicator(IndicatorRef::periodic(IndicatorName::Sma, 3)),
        })]),
        fire: None,
        cooldown_bars: 0,
        max_wakeups_per_day: None,
        wake_when_in_position: WakeInPosition::Always,
        agent_context_template: DEFAULT_AGENT_CONTEXT_TEMPLATE.into(),
    });
    let mut scenario = base_scenario(10_000.0);
    scenario.id = common::seeded_scenario_id(&ctx).await;
    let mut run = Run::new_queued(strategy.manifest.id.clone(), scenario.id.clone(), RunMode::Backtest);
    store.create(&run).await.unwrap();
    store.ensure_agent_run_baseline(&run.id, "hash_only").await.unwrap();

    let t0 = 1_735_689_600;
    let btc_bars = [100.0, 100.0, 100.0, 120.0, 125.0]
        .iter()
        .enumerate()
        .map(|(i, &c)| bar_at(t0 + (i as i64) * 3_600, c, c + 1.0, c - 1.0, c))
        .collect();
    let eth_bars = [100.0, 100.0, 100.0, 80.0, 75.0]
        .iter()
        .enumerate()
        .map(|(i, &c)| bar_at(t0 + (i as i64) * 3_600, c, c + 1.0, c - 1.0, c))
        .collect();

    let asset_bars = BTreeMap::from([(AssetSymbol::Btc, btc_bars), (AssetSymbol::Eth, eth_bars)]);
    let dispatch: Arc<dyn LlmDispatch> = Arc::new(MockDispatch::echo(
        r#"{"action":"long_open","conviction":0.8,"justification":"filter-passed"}"#,
    ));

    Executor::default()
        .with_asset_bars(asset_bars)
        .run(&mut run, &strategy, &scenario, &[], dispatch, Arc::new(ToolRegistry::empty()), &store)
        .await
        .expect("multi-asset filter-gated backtest succeeds");

    let decisions = store.read_decisions(&run.id).await.unwrap();
    let btc_decisions = decisions.iter().filter(|d| d.asset == "BTC/USD").count();
    let eth_decisions = decisions.iter().filter(|d| d.asset == "ETH/USD").count();
    assert!(btc_decisions >= 1, "BTC should trigger filter and record decisions");
    assert_eq!(eth_decisions, 0, "ETH should stay gated out by its own filter state");
}

struct EmptyFetcher;
#[async_trait]
impl LivePollFetcher for EmptyFetcher {
    async fn fetch_window(
        &self,
        _asset: &str,
        _granularity: BarGranularity,
        _start: DateTime<Utc>,
        _end: DateTime<Utc>,
    ) -> Result<Vec<MarketBar>, AlpacaPollError> {
        Err(AlpacaPollError::Empty)
    }
}

fn single_live_stream(bars: Vec<MarketBar>) -> MultiLiveStream {
    let client = AlpacaLiveClient::new(AlpacaLiveCredentials {
        key_id: "test".into(),
        secret_key: "test".into(),
    });
    let ws_items: Vec<LiveBarItem> = bars.into_iter().map(LiveBarItem::Bar).collect();
    let ws = client.subscription_from_stream(BarGranularity::Minute1, stream::iter(ws_items));
    let poll = AlpacaLivePoll::new(Arc::new(EmptyFetcher), "BTC/USD".into(), BarGranularity::Minute1)
        .with_poll_interval(Duration::ZERO);
    MultiLiveStream::new(vec![(
        AssetSymbol::Btc,
        LiveStream::new_for_test(Vec::new(), ws, poll),
    )])
}

struct DelayedDispatch {
    delay: Duration,
    text: String,
}

#[async_trait]
impl LlmDispatch for DelayedDispatch {
    async fn complete(&self, _req: LlmRequest) -> anyhow::Result<LlmResponse> {
        tokio::time::sleep(self.delay).await;
        Ok(LlmResponse {
            content: vec![ContentBlock::Text {
                text: self.text.clone(),
            }],
            stop_reason: StopReason::EndTurn,
            input_tokens: 0,
            output_tokens: 0,
        })
    }
}

struct DelayedRecordingBroker {
    delay: Duration,
    fill_price: f64,
    submitted: Mutex<Vec<OrderRequest>>,
}

impl DelayedRecordingBroker {
    fn new(delay: Duration, fill_price: f64) -> Arc<Self> {
        Arc::new(Self {
            delay,
            fill_price,
            submitted: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl BrokerSurface for DelayedRecordingBroker {
    async fn submit_order(&self, req: OrderRequest) -> anyhow::Result<OrderConfirmation> {
        tokio::time::sleep(self.delay).await;
        self.submitted.lock().unwrap().push(req.clone());
        Ok(OrderConfirmation {
            broker_order_id: format!("ord-{}", req.idempotency_key),
            fill_price: Some(self.fill_price),
            fill_size: req.size,
            fee: Some(0.5),
            note: None,
        })
    }
    async fn position(&self, _asset: &str) -> anyhow::Result<f64> {
        Ok(0.0)
    }
    async fn balance(&self) -> anyhow::Result<f64> {
        Ok(0.0)
    }
}

fn live_config_for(strategy_id: &str) -> LiveConfig {
    LiveConfig {
        strategy_id: strategy_id.into(),
        assets: vec![AssetRef {
            class: AssetClass::Crypto,
            symbol: "BTC/USD".into(),
            venue_symbol: "BTC/USD".into(),
        }],
        capital: Capital {
            initial: 100_000.0,
            currency: "USD".into(),
        },
        broker_creds_ref: "alpaca".into(),
        stop_policy: StopPolicy {
            bar_limit: Some(10),
            ..Default::default()
        },
        granularity: BarGranularity::Minute1,
        venue_label: VenueLabel::Paper,
        warmup_bars: Some(0),
        safety_limits: None,
        display_name: "wave-a live timeout test".into(),
        description: None,
        tags: vec![],
        notes: None,
    }
}

#[tokio::test]
async fn max_agent_ms_times_out_slow_inference_without_submitting_order() {
    let (ctx, _dir) = common::open_api_context().await;
    let store = RunStore::new(ctx.db.clone());
    let strategy = base_strategy("01WAVEATIMEOUTA", vec!["BTC/USD".into()], 1);
    let scenario = base_scenario(100_000.0);
    let cfg = live_config_for(&strategy.manifest.id);
    let mut run = Run::new_queued(strategy.manifest.id.clone(), String::new(), RunMode::Forward);
    run.live_config = Some(cfg.clone());
    store.create(&run).await.unwrap();
    store.ensure_agent_run_baseline(&run.id, "hash_only").await.unwrap();

    let broker = DelayedRecordingBroker::new(Duration::ZERO, 50_000.0);
    let dispatch: Arc<dyn LlmDispatch> = Arc::new(DelayedDispatch {
        delay: Duration::from_millis(350),
        text: r#"{"action":"long_open","conviction":0.9,"justification":"slow"}"#.into(),
    });
    let executor = Executor::live(
        &cfg,
        broker.clone(),
        single_live_stream(vec![market_bar_at(60, 50_000.0)]),
        WallClock::with_now_fn(|| ts(60)),
        None,
    )
    .unwrap()
    .with_limits(EvalLimits {
        max_agent_ms: Some(100),
        ..Default::default()
    });

    let metrics = executor
        .run(&mut run, &strategy, &scenario, &[], dispatch, Arc::new(ToolRegistry::empty()), &store)
        .await
        .expect("live run finishes after timed-out bar");
    assert_eq!(metrics.forced_cancels, 1);
    assert!(broker.submitted.lock().unwrap().is_empty());
}

#[tokio::test]
async fn max_agent_ms_does_not_abort_slow_broker_submit_after_fast_inference() {
    let (ctx, _dir) = common::open_api_context().await;
    let store = RunStore::new(ctx.db.clone());
    let strategy = base_strategy("01WAVEATIMEOUTB", vec!["BTC/USD".into()], 1);
    let scenario = base_scenario(100_000.0);
    let cfg = live_config_for(&strategy.manifest.id);
    let mut run = Run::new_queued(strategy.manifest.id.clone(), String::new(), RunMode::Forward);
    run.live_config = Some(cfg.clone());
    store.create(&run).await.unwrap();
    store.ensure_agent_run_baseline(&run.id, "hash_only").await.unwrap();

    // Inference is 0ms (< 100ms limit), broker POST takes 250ms (> 100ms limit).
    let broker = DelayedRecordingBroker::new(Duration::from_millis(250), 50_000.0);
    let dispatch: Arc<dyn LlmDispatch> = Arc::new(DelayedDispatch {
        delay: Duration::ZERO,
        text: r#"{"action":"long_open","conviction":0.9,"justification":"fast"}"#.into(),
    });
    let executor = Executor::live(
        &cfg,
        broker.clone(),
        single_live_stream(vec![market_bar_at(60, 50_000.0)]),
        WallClock::with_now_fn(|| ts(60)),
        None,
    )
    .unwrap()
    .with_limits(EvalLimits {
        max_agent_ms: Some(100),
        ..Default::default()
    });

    let metrics = executor
        .run(&mut run, &strategy, &scenario, &[], dispatch, Arc::new(ToolRegistry::empty()), &store)
        .await
        .expect("live run completes without orphaning broker order");
    assert_eq!(metrics.forced_cancels, 0);
    assert_eq!(broker.submitted.lock().unwrap().len(), 1);
    let decisions = store.read_decisions(&run.id).await.unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].fill_price, Some(50_000.0));
}

//! Native trader dispatch is mandatory; a missing context cannot fall back.

#[path = "support/native_fixture.rs"]
mod native_fixture;

use std::sync::Arc;

use serde_json::json;

use xvision_core::config::{AgentRuntime, ProviderEntry, ProviderKind};
use xvision_engine::agent::dispatch_capability::NativeDispatchCtx;
use xvision_engine::agent::llm::{LlmDispatch, LlmResponse, MockDispatch};
use xvision_engine::agent::pipeline::{run_pipeline, PipelineInputs, ResolvedAgentSlot};
use xvision_engine::agents::Capability;
use xvision_engine::strategies::agent_ref::AgentRef;
use xvision_engine::strategies::manifest::{PublicManifest, RegimeFit};
use xvision_engine::strategies::risk::RiskPreset;
use xvision_engine::strategies::slot::LLMSlot;
use xvision_engine::strategies::{PipelineDef, PipelineKind, Strategy};
use xvision_engine::tools::ToolRegistry;

fn trader_strategy() -> Strategy {
    Strategy {
        manifest: PublicManifest {
            id: "01HZCLINEFLAG".into(),
            display_name: "nativeFlag".into(),
            plain_summary: "x".into(),
            creator: "@t".into(),
            template: "mean_reversion".into(),
            regime_fit: vec![RegimeFit::RangeBound],
            asset_universe: vec!["BTC/USD".into()],
            decision_cadence_minutes: 15,
            attested_with: vec!["anthropic.claude-sonnet-4-6".into()],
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
        agents: vec![AgentRef {
            agent_id: "01HZT".into(),
            role: "trader".into(),
            activates: Some(Capability::Trader),
            prompt: String::new(),
            model_override: None,
            checkpoint: None,
            veto: None,
        }],
        pipeline: PipelineDef {
            kind: PipelineKind::Sequential,
            edges: Vec::new(),
            route: None,
        },
        regime_slot: None,
        trader_slot: None,
        risk: RiskPreset::Balanced.expand(),
        activation_mode: xvision_filters::ActivationMode::EveryBar,
        filter: None,
        acknowledge_no_filter: false,
        decision_mode: Default::default(),
        mechanistic_config: None,
        briefing_indicators: Vec::new(),
        tunable_bounds: Vec::new(),
        exit_policy: None,
        execution_policy: None,
    }
}

fn trader_slot() -> ResolvedAgentSlot {
    ResolvedAgentSlot {
        role: "trader".into(),
        slot: LLMSlot {
            role: "trader".into(),
            attested_with: "anthropic.claude-sonnet-4-6".into(),
            allowed_tools: Vec::new(),
            provider: Some("anthropic".into()),
            model: Some("claude-sonnet-4-6".into()),
        },
        system_prompt: "Decide.".into(),
        max_tokens: Some(4096),
        max_wall_ms: None,
        temperature: None,
        inputs_policy: xvision_engine::agents::InputsPolicy::Raw,
        bar_history_limit: None,
        memory_mode: xvision_memory::types::MemoryMode::Off,
        agent_id: String::new(),
        noop_skip: false,
        nano: None,
    }
}

fn anthropic_entry() -> ProviderEntry {
    ProviderEntry {
        name: "anthropic".into(),
        kind: ProviderKind::Anthropic,
        base_url: String::new(),
        api_key_env: "K".into(),
        enabled_models: vec!["claude-sonnet-4-6".into()],
    }
}

fn assert_is_trader_decision(resp: &LlmResponse) {
    let decision: serde_json::Value =
        serde_json::from_str(&resp.text()).expect("trader output must be valid JSON");
    assert!(
        decision.get("action").is_some(),
        "trader output must carry an `action`; got: {decision}"
    );
}

#[tokio::test]
async fn pipeline_native_runtime_produces_trader_decision() {
    let strategy = trader_strategy();
    let slots = vec![trader_slot()];
    // The dispatch is still required by the signature but should be unused
    // on the native path; a MockDispatch that would emit a DISTINCT decision
    // proves the output came from native, not the fallback.
    let dispatch: Arc<dyn LlmDispatch> = Arc::new(MockDispatch::echo(
        r#"{"action":"flat","conviction":0.0,"justification":"FROM LLMDISPATCH not native"}"#,
    ));
    let tools = Arc::new(ToolRegistry::default_with_builtins());

    let outs = run_pipeline(PipelineInputs {
        strategy: &strategy,
        agent_slots: &slots,
        seed_inputs: json!({"market_data": {"bar_history": []}}),
        dispatch,
        tools,
        obs: None,
        memory_recorder: None,
        scenario_start: None,
        source_window_start: None,
        source_window_end: None,
        run_id: "run-native".into(),
        scenario_id: "sc-1".into(),
        cycle_idx: 0,
        provider_catalogs: std::collections::HashMap::new(),
        filter_ctx: None,
        trace_attrs: None,
        recorder: None,
        runtime: AgentRuntime::Native,
        native: Some(NativeDispatchCtx {
            stream_dispatch: Some(native_fixture::stream(
                serde_json::json!(r#"{"action":"long_open","conviction":0.7,"justification":"native"}"#),
                None,
            )),
            ..NativeDispatchCtx::new(
                anthropic_entry(),
                None,
                xvision_engine::eval::run::RunMode::Backtest,
            )
        }),
        model_call_span_id: None,
    })
    .await
    .expect("native pipeline runs");

    let trader = outs.trader.expect("trader output present");
    assert_is_trader_decision(&trader);
    let decision: serde_json::Value = serde_json::from_str(&trader.text()).unwrap();
    assert_eq!(
        decision["action"], "long_open",
        "decision must come from the stream dispatcher, not the LlmDispatch fallback"
    );
}

#[tokio::test]
async fn pipeline_native_without_context_is_hard_error() {
    // WU-6: runtime = native but native = None must now return an error.
    // The LlmDispatch fallback was retired; a missing runtime context is a
    // programmer error that must never silently drop a decision.
    let strategy = trader_strategy();
    let slots = vec![trader_slot()];
    let dispatch: Arc<dyn LlmDispatch> = Arc::new(MockDispatch::echo(
        r#"{"action":"hold","conviction":0.1,"justification":"should not reach here"}"#,
    ));
    let tools = Arc::new(ToolRegistry::default_with_builtins());

    let result = run_pipeline(PipelineInputs {
        strategy: &strategy,
        agent_slots: &slots,
        seed_inputs: json!({}),
        dispatch,
        tools,
        obs: None,
        memory_recorder: None,
        scenario_start: None,
        source_window_start: None,
        source_window_end: None,
        run_id: "run-no-context".into(),
        scenario_id: "sc-1".into(),
        cycle_idx: 0,
        provider_catalogs: std::collections::HashMap::new(),
        filter_ctx: None,
        trace_attrs: None,
        recorder: None,
        runtime: AgentRuntime::Native,
        native: None,
        model_call_span_id: None,
    })
    .await;

    assert!(
        result.is_err(),
        "pipeline with native runtime but no runtime context must return an error (WU-6)"
    );
    let err_msg = format!("{:?}", result.unwrap_err());
    assert!(
        err_msg.contains("missing native runtime"),
        "error message should mention the runtime context requirement; got: {err_msg}"
    );
}

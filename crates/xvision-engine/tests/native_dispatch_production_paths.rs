//! Verify trader dispatch through the native executor for every run surface.

#[path = "support/native_fixture.rs"]
mod native_fixture;

use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;
use xvision_engine::agent::trajectory_recording;
use xvision_observability::trajectory::frame::TrajectoryFrame;

use xvision_core::config::{ProviderEntry, ProviderKind};
use xvision_engine::agent::dispatch_capability::{
    dispatch_capability, AgentOutput, DispatchInput, NativeDispatchCtx,
};
use xvision_engine::agent::llm::MockDispatch;
use xvision_engine::agent::pipeline::ResolvedAgentSlot;
use xvision_engine::agents::{Capability, InputsPolicy};
use xvision_engine::eval::run::RunMode;
use xvision_engine::strategies::slot::LLMSlot;
use xvision_engine::tools::ToolRegistry;

fn anthropic_entry() -> ProviderEntry {
    ProviderEntry {
        name: "anthropic".into(),
        kind: ProviderKind::Anthropic,
        base_url: String::new(),
        api_key_env: "K".into(),
        enabled_models: vec!["claude-haiku-4-5".into()],
    }
}

fn resolved_slot() -> ResolvedAgentSlot {
    let slot = LLMSlot {
        role: "trader".into(),
        attested_with: "anthropic.claude-haiku-4-5".into(),
        allowed_tools: vec!["indicators.rsi".into()],
        provider: Some("anthropic".into()),
        model: Some("claude-haiku-4-5".into()),
    };
    ResolvedAgentSlot {
        role: slot.role.clone(),
        slot,
        system_prompt: "Decide whether to trade.".into(),
        max_tokens: Some(4096),
        max_wall_ms: None,
        temperature: None,
        inputs_policy: InputsPolicy::Raw,
        bar_history_limit: None,
        memory_mode: xvision_memory::types::MemoryMode::Off,
        agent_id: "agent-native-production".into(),
        noop_skip: false,
        nano: None,
    }
}

async fn assert_surface_reaches_native_runner(surface: &str, run_mode: RunMode) {
    let dir = TempDir::new().expect("steps tempdir");
    let steps = dir.path().join(format!("{surface}.jsonl"));
    let resolved = resolved_slot();
    let slot = resolved.slot.clone();
    let run_id = format!("run-{surface}");

    let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    sqlx::query(include_str!("../migrations/040_trajectory_frames.sql"))
        .execute(&db)
        .await
        .unwrap();
    let store = Arc::new(
        trajectory_recording::open_store(db, dir.path().join("blobs"))
            .await
            .unwrap(),
    );
    let key = trajectory_recording::build_key(&run_id, "trader", "anthropic", "claude-haiku-4-5");
    let recording_id = store.begin_recording(&key).await.unwrap();
    let outcome = dispatch_capability(DispatchInput {
        resolved: &resolved,
        slot: &slot,
        system_prompt: resolved.system_prompt.clone(),
        upstream_inputs: json!({"surface": surface, "market_data": {"bar_history": [{"c": 100.0}]}}),
        dispatch: Arc::new(MockDispatch::echo("{}")),
        tools: Arc::new(ToolRegistry::default_with_builtins()),
        max_tokens: resolved.max_tokens,
        max_wall_ms: resolved.max_wall_ms,
        temperature: resolved.temperature,
        obs: None,
        memory: None,
        memory_mode: resolved.memory_mode,
        agent_id: resolved.agent_id.clone(),
        scenario_start: None,
        source_window_start: None,
        source_window_end: None,
        run_id: run_id.clone(),
        scenario_id: format!("scenario-{surface}"),
        cycle_idx: 0,
        invocation_suffix: None,
        catalog: None,
        delta_briefing: false,
        prev_briefing: None,
        trace_name: None,
        trace_attrs: None,
        current_index: 0,
        total_agents: 1,
        agent_roles: &["trader".to_string()],
        activates: Capability::Trader,
        recorder: None,
        runtime: Default::default(),
        native: Some(NativeDispatchCtx {
            recording: Some(trajectory_recording::RunRecording {
                store: store.clone(),
                recording_id: recording_id.clone(),
                slot_role: "trader".into(),
            }),
            stream_dispatch: Some(native_fixture::stream(
                serde_json::json!(native_fixture::HOLD),
                Some(steps.clone()),
            )),
            ..NativeDispatchCtx::new(anthropic_entry(), None, run_mode)
        }),
        model_call_span_id: None,
    })
    .await
    .expect("dispatch_capability should route trader through native runner");

    match outcome.output {
        AgentOutput::Trader(t) => assert!(t.response.text().contains("hold")),
        other => panic!("expected trader output, got {other:?}"),
    }
    assert_eq!(outcome.input_tokens, 11);
    assert_eq!(outcome.output_tokens, 7);

    let frames = store.read_frames(&recording_id, "trader", 0).await.unwrap();
    let Some(TrajectoryFrame::Request {
        tools, system_prompt, ..
    }) = frames.first()
    else {
        panic!("{surface}: expected recorded native request")
    };
    assert!(system_prompt
        .as_deref()
        .unwrap()
        .contains("Decide whether to trade"));
    let advertised = tools.as_array().unwrap();
    assert!(advertised
        .iter()
        .any(|t| t["name"] == "submit_decision" && t["input_schema"]["properties"].get("action").is_some()));
    let recorded = std::fs::read_to_string(&steps).expect("fixture should record a request");
    assert!(
        recorded.contains(surface),
        "surface-specific upstream inputs should reach model prompt: {recorded}"
    );
}

#[tokio::test]
async fn forward_test_dispatch_reaches_native_runner() {
    assert_surface_reaches_native_runner("forward", RunMode::Forward).await;
}

#[tokio::test]
async fn backtest_dispatch_reaches_native_runner() {
    assert_surface_reaches_native_runner("backtest", RunMode::Backtest).await;
}

#[tokio::test]
async fn optimizer_dispatch_reaches_native_runner() {
    assert_surface_reaches_native_runner("optimizer", RunMode::Backtest).await;
}

#[tokio::test]
async fn live_trading_dispatch_reaches_native_runner() {
    assert_surface_reaches_native_runner("live", RunMode::Forward).await;
}

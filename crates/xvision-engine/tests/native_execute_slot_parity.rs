use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use xvision_engine::{
    agent::{
        execute::{
            execute_slot_native, ExecuteSlotError, NativeRuntimeError, NativeSlotInput, NativeToolExecutor,
            TrajectoryMode, MAX_TOOL_LOOP_ITERATIONS,
        },
        genai_dispatch::{
            EventStream, ScriptedStreamDispatch, StreamEvent as E, StreamLlmDispatch, StreamRequest,
        },
        llm::{ResponseSchema, StopReason},
        memory_recorder::MemoryRecorder,
        observability::{ObsEmitter, ObsRetentionPolicy},
        trajectory_recording,
    },
    strategies::slot::LLMSlot,
    tools::ToolRegistry,
};
use xvision_memory::{
    store::MemoryStore,
    types::{MemoryItem, MemoryMode, Tier},
};
use xvision_observability::{
    trajectory::{frame::TrajectoryFrame as Frame, key::RecordingId, store::TrajectoryStore},
    BlobRef, BlobStore, NoopRecorder, RetentionMode, RunEvent, RunEventBus, SpanKind,
};

struct Script {
    turns: ScriptedStreamDispatch,
    seen: Mutex<Vec<StreamRequest>>,
}
impl Script {
    fn new(turns: Vec<Vec<E>>) -> Arc<Self> {
        Arc::new(Self {
            turns: ScriptedStreamDispatch::new(turns),
            seen: Mutex::default(),
        })
    }
}
#[async_trait]
impl StreamLlmDispatch for Script {
    fn provider_name(&self) -> &str {
        "test"
    }
    async fn stream(&self, req: StreamRequest) -> anyhow::Result<EventStream> {
        self.seen.lock().unwrap().push(req.clone());
        self.turns.stream(req).await
    }
}
fn slot() -> LLMSlot {
    LLMSlot {
        role: "trader".into(),
        attested_with: "test.model".into(),
        allowed_tools: vec![],
        provider: Some("test".into()),
        model: Some("model".into()),
    }
}
fn input(slot: &LLMSlot, stream_dispatch: Arc<Script>) -> NativeSlotInput<'_> {
    NativeSlotInput {
        slot,
        system_prompt: "Output strict JSON only.".into(),
        upstream_inputs: json!({"asset":"BTC"}),
        stream_dispatch,
        tools: Arc::new(ToolRegistry::default_with_builtins()),
        tool_executor: None,
        allowed_tools: vec!["submit_decision".into(), "ohlcv".into(), "ohlcv".into()],
        response_schema: Some(ResponseSchema::trader_output()),
        max_tokens: None,
        max_input_tokens: None,
        max_wall_ms: None,
        temperature: None,
        reasoning_effort: Some("high".into()),
        run_id: "run".into(),
        obs: None,
        model_call_span_id: None,
        trace_name: None,
        trace_attrs: None,
        memory: None,
        memory_mode: MemoryMode::Off,
        agent_id: "agent".into(),
        scenario_start: None,
        source_window_start: None,
        source_window_end: None,
        scenario_id: "scenario".into(),
        cycle_idx: 3,
        catalog: None,
        delta_briefing: false,
        prev_briefing: None,
        trajectory_mode: TrajectoryMode::Live,
        decision_context: None,
    }
}
fn decision(action: &str) -> Value {
    json!({"action":action,"conviction":0.75,"justification":"test rationale"})
}
fn call(name: &str, input: Value) -> E {
    E::ToolCall {
        id: "call".into(),
        name: name.into(),
        input,
    }
}
fn end(r: StopReason) -> E {
    E::Finish {
        stop_reason: r,
        raw_reason: None,
        error: None,
    }
}
fn usage(i: u64, o: u64) -> E {
    E::Usage {
        input_tokens: i,
        output_tokens: o,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cost_usd: None,
    }
}
fn submit(action: &str) -> Vec<E> {
    vec![
        call("submit_decision", decision(action)),
        usage(13, 7),
        end(StopReason::ToolUse),
    ]
}
fn text(s: &str) -> Vec<E> {
    vec![E::TextDelta(s.into()), end(StopReason::EndTurn)]
}
fn tool() -> Vec<E> {
    vec![call("ohlcv", json!({"asset":"BTC"})), end(StopReason::ToolUse)]
}
fn trace(dir: &tempfile::TempDir) -> (Arc<NoopRecorder>, Arc<RunEventBus>, ObsEmitter, BlobStore) {
    let rec = Arc::new(NoopRecorder::new());
    let bus = Arc::new(RunEventBus::new(vec![rec.clone()]));
    let blobs = BlobStore::new(dir.path().join("blobs"));
    let obs = ObsEmitter::new(bus.clone(), "run")
        .with_blob_store(blobs.clone())
        .with_retention(ObsRetentionPolicy {
            store_prompts: true,
            store_responses: true,
            mode: RetentionMode::FullDebug,
            mode_is_full_debug: true,
            max_payload_bytes: 0,
        });
    (rec, bus, obs, blobs)
}
#[tokio::test]
async fn submit_terminates_and_streams_to_borrowed_span_with_full_tool_schemas() {
    let tmp = tempfile::tempdir().unwrap();
    let (rec, bus, obs, blobs) = trace(&tmp);
    let mut turn = vec![
        E::TextDelta("one".into()),
        E::TextDelta("two".into()),
        E::ReasoningDelta("thought ".into()),
        E::ReasoningDelta("process".into()),
    ];
    turn.extend(submit("flat"));
    let script = Script::new(vec![turn]);
    let slot = slot();
    let mut i = input(&slot, script.clone());
    i.obs = Some(obs);
    i.model_call_span_id = Some("parent".into());
    i.decision_context = Some(json!({"symbol":"BTC","portfolio":{"positions":[{"qty":"2"}]}}));
    let resp = execute_slot_native(i).await.unwrap();
    assert_eq!(resp.text(), decision("flat").to_string());
    assert_eq!(
        (resp.stop_reason, resp.input_tokens, resp.output_tokens),
        (StopReason::EndTurn, 13, 7)
    );
    bus.quiesce().await;
    let events = rec.snapshot().await;
    assert_eq!(script.seen.lock().unwrap().len(), 1);
    let call = events
        .iter()
        .find_map(|e| {
            if let RunEvent::ModelCallFinished(e) = e {
                Some(e)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(call.span_id, "parent");
    let prompt: Value = serde_json::from_slice(
        &blobs
            .read(&BlobRef(call.prompt_payload_ref.clone().unwrap()))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(prompt["tools"].as_array().unwrap().len(), 2);
    assert_eq!(prompt["tools"][0]["input_schema"]["required"], json!(["asset"]));
    assert_eq!(
        prompt["tools"][1]["input_schema"],
        ResponseSchema::trader_output().schema
    );
    assert!(prompt["system_prompt"]
        .as_str()
        .unwrap()
        .contains("JSON text is also accepted"));
    assert!(prompt["messages"][0]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Prefer calling the submit_decision"));
    let chunks: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            RunEvent::AssistantTextDelta(d) => Some(d.delta_text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(chunks, ["one", "two"]);
    assert!(events.iter().any(|e|matches!(e,RunEvent::SpanStarted(s) if s.kind==SpanKind::DecisionReasoning && s.parent_span_id.as_deref()==Some("parent") && s.attributes_json.as_ref().unwrap().contains("thought process"))));
    assert!(!events
        .iter()
        .any(|e| matches!(e,RunEvent::SpanFinished(s) if s.span_id=="parent")));
    let span = events
        .iter()
        .find_map(|e| match e {
            RunEvent::SpanStarted(s) if s.kind == SpanKind::AgentDecision => Some(s),
            _ => None,
        })
        .unwrap();
    assert_eq!(span.name, "decision closed: flat");
    let event = events
        .iter()
        .find_map(|e| match e {
            RunEvent::EngineEvent(v) if v.kind == "decision_recorded" => Some(v),
            _ => None,
        })
        .unwrap();
    assert_eq!(event.span_id.as_ref(), Some(&span.span_id));
    let payload: Value = serde_json::from_str(event.payload_json.as_ref().unwrap()).unwrap();
    assert_eq!(payload["active_positions"], json!([{"qty":"2"}]));
    assert_eq!(payload["asset"], "BTC");
    assert!(!events.iter().any(|e| matches!(e, RunEvent::ToolCallStarted(_))));
}
#[tokio::test]
async fn submitted_decisions_match_reference_text_for_each_action() {
    use xvision_engine::{
        agent::llm::ContentBlock, eval::executor::trader_output::validate_trader_output_text,
    };
    let slot = slot();
    for text in [
        r#"{"action":"long_open","conviction":0.8,"justification":"trend up"}"#,
        r#"{"action":"short_open","conviction":0.62,"justification":"vol expansion"}"#,
        r#"{"action":"hold","conviction":0.5,"justification":"range-bound"}"#,
        r#"{"action":"flat","conviction":0.9,"justification":"target hit"}"#,
    ] {
        let turn = vec![
            call("submit_decision", serde_json::from_str(text).unwrap()),
            end(StopReason::ToolUse),
        ];
        let response = execute_slot_native(input(&slot, Script::new(vec![turn])))
            .await
            .unwrap();
        assert!(matches!(&response.content[..], [ContentBlock::Text { text: actual }] if actual == text));
        validate_trader_output_text(&response.text(), "native", 0).unwrap();
    }
}

#[tokio::test]
async fn raw_json_repair_and_think_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let (rec, bus, obs, _) = trace(&tmp);
    let slot = slot();
    let raw = format!("<think>private analysis</think>{}", decision("hold"));
    for repair in [false, true] {
        let mut turns = vec![];
        if repair {
            turns.push(text("not a decision"));
        }
        turns.push(text(&raw));
        let script = Script::new(turns);
        let mut i = input(&slot, script.clone());
        i.obs = Some(obs.clone());
        let r = execute_slot_native(i).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&r.text()).unwrap(),
            decision("hold")
        );
        let seen = script.seen.lock().unwrap();
        assert_eq!(seen.len(), 1 + usize::from(repair));
        if repair {
            assert!(serde_json::to_string(&seen[1].request.messages.last())
                .unwrap()
                .contains("Output only a JSON object"));
        }
    }
    bus.quiesce().await;
    assert_eq!(rec.snapshot().await.iter().filter(|e|matches!(e,RunEvent::SpanStarted(s) if s.kind==SpanKind::DecisionReasoning && s.attributes_json.as_ref().unwrap().contains("private analysis"))).count(),2);
    let script = Script::new(vec![text("{}"), text("unparseable"), submit("hold")]);
    let err = execute_slot_native(input(&slot, script.clone()))
        .await
        .unwrap_err();
    assert!(matches!(err.downcast_ref(), Some(NativeRuntimeError::NoDecision)));
    assert_eq!(script.seen.lock().unwrap().len(), 2);
    let mut i = input(&slot, Script::new(vec![text("{\"target_role\":\"risk\"}")]));
    i.response_schema = Some(ResponseSchema {
        name: "router".into(),
        schema: json!({"type":"object"}),
    });
    assert_eq!(
        execute_slot_native(i).await.unwrap().text(),
        "{\"target_role\":\"risk\"}"
    );
    let i = input(
        &slot,
        Script::new(vec![vec![
            call("submit_decision", json!(42)),
            end(StopReason::ToolUse),
        ]]),
    );
    assert!(matches!(
        execute_slot_native(i).await.unwrap_err().downcast_ref(),
        Some(NativeRuntimeError::InvalidDecision)
    ));
}
struct Executor {
    calls: AtomicUsize,
    hang: bool,
}
#[async_trait]
impl NativeToolExecutor for Executor {
    async fn invoke(&self, _: &str, _: Value) -> anyhow::Result<Value> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if self.hang {
            futures::future::pending().await
        } else {
            Ok(json!({"price":42}))
        }
    }
}
#[tokio::test]
async fn cumulative_budgets_cap_iterations_and_cancel_inflight_tool() {
    let slot = slot();
    for (dimension, first, second) in [
        ("input_tokens", usage(6, 0), usage(5, 0)),
        ("output_tokens", usage(0, 8000), usage(0, 193)),
    ] {
        let script = Script::new(vec![
            vec![call("unused", json!({})), first, end(StopReason::ToolUse)],
            vec![second, end(StopReason::EndTurn)],
        ]);
        let mut i = input(&slot, script.clone());
        i.max_input_tokens = Some(10);
        let e = execute_slot_native(i).await.unwrap_err();
        assert!(matches!(e.downcast_ref(),Some(NativeRuntimeError::BudgetExceeded(d)) if *d==dimension));
        assert_eq!(script.seen.lock().unwrap().len(), 2);
    }
    let script = Script::new(vec![
        vec![call("unused", json!({})), end(StopReason::ToolUse)];
        MAX_TOOL_LOOP_ITERATIONS + 1
    ]);
    let e = execute_slot_native(input(&slot, script.clone()))
        .await
        .unwrap_err();
    assert!(matches!(
        e.downcast_ref(),
        Some(ExecuteSlotError::ToolLoopCapExceeded {
            iterations: MAX_TOOL_LOOP_ITERATIONS,
            ..
        })
    ));
    assert_eq!(script.seen.lock().unwrap().len(), 12);
    let tmp = tempfile::tempdir().unwrap();
    let (rec, bus, obs, _) = trace(&tmp);
    let mut i = input(&slot, Script::new(vec![tool()]));
    i.obs = Some(obs);
    i.tool_executor = Some(Arc::new(Executor {
        calls: 0.into(),
        hang: true,
    }));
    i.max_wall_ms = Some(100);
    let e = execute_slot_native(i).await.unwrap_err();
    assert!(matches!(
        e.downcast_ref(),
        Some(NativeRuntimeError::BudgetExceeded("wall_ms"))
    ));
    tokio::task::yield_now().await;
    bus.quiesce().await;
    assert!(rec
        .snapshot()
        .await
        .iter()
        .any(|e| matches!(e, RunEvent::ToolCallCancelled(_))));
}
#[tokio::test]
async fn context_overflow_and_transient_recovery_meter_all_attempts() {
    use xvision_core::providers::{Catalog, ModelEntry};
    let slot = slot();
    for (error, summarize) in [("HTTP 503 unavailable", false), ("context_length_exceeded", true)] {
        let fail = vec![
            usage(3, 2),
            E::Finish {
                stop_reason: StopReason::EndTurn,
                raw_reason: None,
                error: Some(error.into()),
            },
        ];
        let mut turns = vec![fail];
        if summarize {
            turns.push(vec![
                E::TextDelta("summary".into()),
                usage(5, 1),
                end(StopReason::EndTurn),
            ]);
        }
        turns.push(submit("hold"));
        let script = Script::new(turns);
        let mut i = input(&slot, script.clone());
        i.catalog = Some(Arc::new(Catalog::new(
            "test",
            "test",
            vec![ModelEntry {
                pricing_per_million_input_usd: Some(0.1),
                ..ModelEntry::minimal("cheap")
            }],
        )));
        let r = execute_slot_native(i).await.unwrap();
        assert_eq!(
            (r.input_tokens, r.output_tokens),
            if summarize { (21, 10) } else { (16, 9) }
        );
        if summarize {
            assert_eq!(script.seen.lock().unwrap()[1].request.model, "cheap");
        }
    }
}
async fn fresh(store: &TrajectoryStore, label: &str) -> RecordingId {
    store
        .begin_recording(&trajectory_recording::build_key(label, "trader", "test", "model"))
        .await
        .unwrap()
}
#[tokio::test]
async fn sqlite_roundtrip_refuses_tools_network_divergence_and_exhaustion() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::query(include_str!("../migrations/040_trajectory_frames.sql"))
        .execute(&pool)
        .await
        .unwrap();
    let store = Arc::new(
        trajectory_recording::open_store(pool, tmp.path().join("blobs"))
            .await
            .unwrap(),
    );
    let id = fresh(&store, "original").await;
    let slot = slot();
    let exec = Arc::new(Executor {
        calls: 0.into(),
        hang: false,
    });
    let failed = Arc::new(AtomicBool::new(false));
    let mut first = vec![
        E::TextDelta("checking".into()),
        E::ReasoningDelta("inspect bars".into()),
    ];
    first.extend(tool());
    let mut i = input(&slot, Script::new(vec![first, submit("long_open")]));
    i.trajectory_mode = TrajectoryMode::Record {
        store: store.clone(),
        recording_id: id.clone(),
        slot_role: "trader".into(),
        persist_failed: failed.clone(),
    };
    i.tool_executor = Some(exec.clone());
    // A sibling stream fails after emitting partial frames. Its recording alone
    // must be refused for replay; a concurrent healthy run remains complete.
    let broken = fresh(&store, "broken").await;
    let mut b = input(&slot, Script::new(vec![vec![E::TextDelta("partial".into())]]));
    let sibling_failed = Arc::new(AtomicBool::new(false));
    b.trajectory_mode = TrajectoryMode::Record {
        store: store.clone(),
        recording_id: broken.clone(),
        slot_role: "trader".into(),
        persist_failed: sibling_failed.clone(),
    };
    let (result, sibling) = tokio::join!(execute_slot_native(i), execute_slot_native(b));
    for (rid, ok, lost) in [
        (&id, result.is_ok(), &failed),
        (&broken, sibling.is_ok(), &sibling_failed),
    ] {
        trajectory_recording::RunRecording {
            store: store.clone(),
            recording_id: rid.clone(),
            slot_role: "trader".into(),
        }
        .finalize(ok, lost.load(Ordering::Acquire))
        .await;
    }
    assert!(sibling.is_err());
    let partial = store.get_recording(broken.as_str()).await.unwrap();
    assert_eq!(
        partial.recovery_reason.as_deref(),
        Some(trajectory_recording::RECOVERY_RUN_FAILED)
    );
    assert!(store.validate(broken.as_str()).await.is_err());
    assert!(store
        .read_frames(&broken, "trader", 0)
        .await
        .unwrap()
        .iter()
        .any(|f| matches!(f, Frame::TextDelta {text, ..} if text == "partial")));
    assert_eq!(store.get_recording(id.as_str()).await.unwrap().status, "complete");
    let original = result.unwrap();
    assert!(!failed.load(Ordering::Acquire));
    assert_eq!(exec.calls.load(Ordering::Relaxed), 1);
    let network = Script::new(vec![]);
    let replay = |rid: RecordingId| {
        let mut i = input(&slot, network.clone());
        i.tool_executor = Some(exec.clone());
        i.trajectory_mode = TrajectoryMode::Replay {
            store: store.clone(),
            recording_id: rid,
        };
        i
    };
    let r = execute_slot_native(replay(id.clone())).await.unwrap();
    assert_eq!(
        serde_json::to_vec(&r).unwrap(),
        serde_json::to_vec(&original).unwrap()
    );
    let again = execute_slot_native(replay(id.clone())).await.unwrap();
    assert_eq!(again.text().as_bytes(), original.text().as_bytes());
    let frames = store.read_frames(&id, "trader", 0).await.unwrap();
    assert!(matches!(frames.first(), Some(Frame::Request { .. })));
    for kind in [
        "TextDelta",
        "ReasoningDelta",
        "ToolCallDelta",
        "Usage",
        "Finish",
        "ToolResult",
    ] {
        assert!(frames.iter().any(|f| f.kind_str() == kind), "missing {kind}");
    }
    assert!(frames.iter().any(|f| matches!(f, Frame::ToolCallDelta {tool_name: Some(name), input: Some(value), ..} if name == "submit_decision" && *value == decision("long_open"))));
    for mode in ["tool", "decision", "truncated", "empty"] {
        let rid = fresh(&store, mode).await;
        let mut altered = frames.clone();
        match mode {
            "tool" => {
                let f = altered
                    .iter_mut()
                    .find(|f| matches!(f,Frame::ToolResult{tool_call_id,..} if tool_call_id=="call"))
                    .unwrap();
                if let Frame::ToolResult { output, .. } = f {
                    *output = json!("different");
                }
            }
            "decision" => {
                let f = altered
                    .iter_mut()
                    .find(|f| matches!(f,Frame::ToolCallDelta{tool_name:Some(n),..} if n=="submit_decision"))
                    .unwrap();
                if let Frame::ToolCallDelta { input, .. } = f {
                    *input = Some(decision("flat"));
                }
            }
            "truncated" => altered.truncate(2),
            _ => altered.clear(),
        }
        for (index, f) in altered.iter().enumerate() {
            store
                .append_frame(&rid, "trader", 0, index as i64, f)
                .await
                .unwrap();
        }
        let err = execute_slot_native(replay(rid.clone())).await.unwrap_err();
        let reason = if mode == "empty" || mode == "truncated" {
            assert!(matches!(
                err.downcast_ref(),
                Some(NativeRuntimeError::ReplayFramesExhausted(_))
            ));
            "replay_frames_exhausted"
        } else {
            assert!(matches!(
                err.downcast_ref(),
                Some(NativeRuntimeError::ReplayDivergence(_))
            ));
            "replay_divergence"
        };
        let info = store.get_recording(rid.as_str()).await.unwrap();
        assert_eq!(info.status, "corrupt");
        assert_eq!(info.recovery_reason.as_deref(), Some(reason));
    }
    assert!(network.seen.lock().unwrap().is_empty());
    assert_eq!(exec.calls.load(Ordering::Relaxed), 1);
    let mut i = input(&slot, Script::new(vec![submit("hold")]));
    i.trajectory_mode = TrajectoryMode::Record {
        store,
        recording_id: RecordingId("missing".into()),
        slot_role: "trader".into(),
        persist_failed: failed.clone(),
    };
    execute_slot_native(i).await.unwrap();
    assert!(failed.load(Ordering::Acquire));
}
#[tokio::test]
async fn trader_recalls_patterns_then_records_one_observation() {
    let store = Arc::new(MemoryStore::open_in_memory().await.unwrap());
    let now = chrono::Utc::now();
    let item = MemoryItem {
        id: "m1".into(),
        namespace: "agent:agent".into(),
        tier: Tier::Pattern,
        text: "recalled pattern".into(),
        embedding: vec![1., 0.],
        created_at: now,
        run_id: None,
        scenario_id: None,
        cycle_idx: None,
        source_window_start: None,
        source_window_end: None,
        training_window_end: None,
        promotion_state: Some("active".into()),
        attestation_id: Some("test".into()),
        forgotten_at: None,
    };
    store.upsert_pattern(&item, "test").await.unwrap();
    let slot = slot();
    let script = Script::new(vec![submit("long_open")]);
    let mut i = input(&slot, script.clone());
    i.memory = Some(Arc::new(MemoryRecorder::with_static_embedder(
        store.clone(),
        "test",
        vec![1., 0.],
    )));
    i.memory_mode = MemoryMode::AgentScoped;
    i.source_window_start = Some(now - chrono::Duration::hours(1));
    i.source_window_end = Some(now);
    execute_slot_native(i).await.unwrap();
    assert!(script.seen.lock().unwrap()[0]
        .request
        .system_prompt
        .contains("recalled pattern"));
    let texts: Vec<String> = sqlx::query_scalar(
        "SELECT text FROM memory_items WHERE namespace='agent:agent' AND tier='observation'",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(texts.len(), 1);
    assert!(texts[0].contains("test rationale"));
}

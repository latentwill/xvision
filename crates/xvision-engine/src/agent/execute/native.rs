//! Streaming runtime options. Conversation, memory and registry policy live in the shared slot loop.
mod decision;
mod trajectory;
mod turn;

use super::{run_loop, SlotInput};
use crate::agent::{
    genai_dispatch::StreamLlmDispatch,
    llm::{LlmResponse, ResponseSchema},
    memory_recorder::MemoryRecorder,
    observability::ObsEmitter,
};
use crate::{strategies::slot::LLMSlot, tools::ToolRegistry};
use chrono::{DateTime, Utc};
pub use decision::strip_and_capture_think_blocks;
pub(super) use decision::{decision_instruction, definitions, repair_prompt, Decision};
use serde_json::Value;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use trajectory::{FrameWriter, ReplayStreamDispatch};
use xvision_core::providers::Catalog;
use xvision_memory::types::MemoryMode;
use xvision_observability::trajectory::{key::RecordingId, store::TrajectoryStore};

#[derive(Default, Clone)]
pub enum TrajectoryMode {
    #[default]
    Live,
    Record {
        store: Arc<TrajectoryStore>,
        recording_id: RecordingId,
        slot_role: String,
        persist_failed: Arc<AtomicBool>,
    },
    Replay {
        store: Arc<TrajectoryStore>,
        recording_id: RecordingId,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum NativeRuntimeError {
    #[error("run completed without calling submit_decision or returning valid JSON")]
    NoDecision,
    #[error("submit_decision input must be a JSON object")]
    InvalidDecision,
    #[error("budget_{0}_exceeded")]
    BudgetExceeded(&'static str),
    #[error("replay_frames_exhausted: {0}")]
    ReplayFramesExhausted(&'static str),
    #[error("replay_frames_unavailable: {0}")]
    ReplayFramesUnavailable(String),
    #[error("replay_divergence: {0}")]
    ReplayDivergence(&'static str),
}

/// An injected executor owns the run-mode, credit-budget and simulated-clock guards for signal tools.
#[async_trait::async_trait]
pub trait NativeToolExecutor: Send + Sync {
    async fn invoke(&self, name: &str, input: Value) -> anyhow::Result<Value>;
}

pub struct NativeSlotInput<'a> {
    pub slot: &'a LLMSlot,
    pub system_prompt: String,
    pub upstream_inputs: Value,
    pub stream_dispatch: Arc<dyn StreamLlmDispatch>,
    pub tools: Arc<ToolRegistry>,
    pub tool_executor: Option<Arc<dyn NativeToolExecutor>>,
    pub allowed_tools: Vec<String>,
    pub response_schema: Option<ResponseSchema>,
    pub max_tokens: Option<u32>,
    pub max_input_tokens: Option<u32>,
    pub max_wall_ms: Option<u32>,
    pub temperature: Option<f64>,
    pub reasoning_effort: Option<String>,
    pub run_id: String,
    pub obs: Option<ObsEmitter>,
    /// First turn borrows this span. Its caller alone emits SpanFinished; later turns are children.
    pub model_call_span_id: Option<String>,
    pub trace_name: Option<String>,
    pub trace_attrs: Option<Value>,
    pub memory: Option<Arc<MemoryRecorder>>,
    pub memory_mode: MemoryMode,
    pub agent_id: String,
    pub scenario_start: Option<DateTime<Utc>>,
    pub source_window_start: Option<DateTime<Utc>>,
    pub source_window_end: Option<DateTime<Utc>>,
    pub scenario_id: String,
    pub cycle_idx: i64,
    pub catalog: Option<Arc<Catalog>>,
    pub delta_briefing: bool,
    pub prev_briefing: Option<Value>,
    pub trajectory_mode: TrajectoryMode,
    pub decision_context: Option<Value>,
}

pub(super) struct NativeRun {
    stream: Arc<dyn StreamLlmDispatch>,
    writer: Option<FrameWriter>,
    pub(super) replay: Option<Arc<ReplayStreamDispatch>>,
    pub(super) allowed_tools: Vec<String>,
    pub(super) tool_executor: Option<Arc<dyn NativeToolExecutor>>,
    context: Option<Value>,
    reasoning_effort: Option<String>,
    obs: Option<ObsEmitter>,
    outer_span: Option<String>,
    first: AtomicBool,
    retried: AtomicBool,
    role: String,
    trace_name: Option<String>,
    trace_attrs: Option<Value>,
    token_limits: (u64, u64),
    totals: Mutex<(u64, u64)>,
    terminal_id: String,
}

impl NativeRun {
    pub(super) fn tokens(&self) -> (u32, u32) {
        let (i, o) = *self.totals.lock().unwrap();
        (i as u32, o as u32) // successful turns are bounded by u32 caps
    }
    pub(super) fn is_replay(&self) -> bool {
        self.replay.is_some()
    }
}

pub async fn execute_slot_native(input: NativeSlotInput<'_>) -> anyhow::Result<LlmResponse> {
    let mode = input.trajectory_mode;
    let role = &input.slot.role;
    let terminal_id = format!("native:decision:{}", input.cycle_idx);
    let result = async {
        let replay = match &mode {
            TrajectoryMode::Replay { store, recording_id } => Some(Arc::new(
                ReplayStreamDispatch::load(store, recording_id, role, &terminal_id).await?,
            )),
            _ => None,
        };
        let writer = match &mode {
            TrajectoryMode::Record {
                store,
                recording_id,
                slot_role,
                persist_failed,
            } if slot_role == role => Some(
                FrameWriter::new(
                    store.clone(),
                    recording_id.clone(),
                    role.clone(),
                    persist_failed.clone(),
                )
                .await,
            ),
            _ => None,
        };
        let env_limit = |key| std::env::var(key).ok().and_then(|v| v.parse::<u32>().ok());
        let run = Arc::new(NativeRun {
            stream: match &replay {
                Some(r) => r.clone(),
                None => input.stream_dispatch,
            },
            replay,
            writer,
            terminal_id,
            allowed_tools: input.allowed_tools,
            tool_executor: input.tool_executor,
            reasoning_effort: input.reasoning_effort,
            context: input.decision_context,
            obs: input.obs.clone(),
            outer_span: input.model_call_span_id,
            first: AtomicBool::new(true),
            retried: AtomicBool::new(false),
            role: role.clone(),
            trace_name: input.trace_name.clone(),
            trace_attrs: input.trace_attrs.clone(),
            token_limits: (
                input
                    .max_input_tokens
                    .or_else(|| env_limit("XVN_MAX_INPUT_TOKENS"))
                    .or_else(|| env_limit("XVN_CLINE_MAX_INPUT_TOKENS"))
                    .unwrap_or(1_000_000)
                    .into(),
                input.max_tokens.unwrap_or(0).saturating_mul(8).max(8192).into(),
            ),
            totals: Mutex::default(),
        });
        let mut system_prompt = input.system_prompt;
        if input.response_schema.is_some() {
            decision::sanitize(&mut system_prompt);
        }
        let shared = SlotInput {
            slot: input.slot,
            system_prompt,
            upstream_inputs: input.upstream_inputs,
            dispatch: run.clone(),
            tools: input.tools,
            response_schema: input.response_schema,
            max_tokens: input.max_tokens,
            temperature: input.temperature,
            obs: input.obs,
            memory: input.memory,
            memory_mode: input.memory_mode,
            agent_id: input.agent_id,
            scenario_start: input.scenario_start,
            source_window_start: input.source_window_start,
            source_window_end: input.source_window_end,
            run_id: input.run_id,
            scenario_id: input.scenario_id,
            cycle_idx: input.cycle_idx,
            catalog: input.catalog,
            delta_briefing: input.delta_briefing,
            prev_briefing: input.prev_briefing,
            trace_name: input.trace_name,
            trace_attrs: input.trace_attrs,
        };
        let work = run_loop(shared, Some(&run));
        match input.max_wall_ms {
            Some(ms) => match tokio::time::timeout(Duration::from_millis(ms.into()), work).await {
                Ok(result) => result,
                Err(_) => {
                    run.control("budget_wall_ms_exceeded").await;
                    Err(NativeRuntimeError::BudgetExceeded("wall_ms").into())
                }
            },
            None => work.await,
        }
    }
    .await;
    if let (Err(error), TrajectoryMode::Replay { store, recording_id }) = (&result, &mode) {
        let reason = match error.downcast_ref::<NativeRuntimeError>() {
            Some(
                NativeRuntimeError::ReplayFramesExhausted(_) | NativeRuntimeError::ReplayFramesUnavailable(_),
            ) => Some("replay_frames_exhausted"),
            Some(NativeRuntimeError::ReplayDivergence(_)) => Some("replay_divergence"),
            _ => None,
        };
        if let Some(reason) = reason {
            store.mark_corrupt(recording_id, reason).await?;
        }
    }
    result
}

/// Future cancellation (task abort or wall deadline) cannot await in Drop.
pub(super) struct SpanGuard(Option<(ObsEmitter, String, bool)>);
impl SpanGuard {
    pub(super) fn new(obs: Option<&ObsEmitter>, id: &str, tool: bool) -> Self {
        Self(obs.map(|o| (o.clone(), id.to_owned(), tool)))
    }
    pub(super) fn disarm(&mut self) {
        self.0 = None;
    }
}
impl Drop for SpanGuard {
    fn drop(&mut self) {
        if let Some((obs, id, tool)) = self.0.take() {
            tokio::spawn(async move { obs.emit_cancelled(id, tool).await });
        }
    }
}

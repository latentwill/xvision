//! Phase B — unified capability-typed dispatch seam.
//!
//! Single entry point [`dispatch_capability`] replaces the role-string
//! switch that used to live in [`crate::agent::pipeline::run_agent_pipeline`].
//! Each [`crate::agents::Capability`] variant routes to a typed handler
//! that returns an [`AgentOutput`]:
//!
//! * `Trader`  → unchanged LLM call wrapped as `AgentOutput::Trader`. The
//!   inputs are byte-identical to the pre-Phase-B path so existing eval
//!   runs (and the A/B cache pairing keyed on `(cycle_id, scenario_id)`)
//!   keep producing the same outputs.
//! * `Filter`  → stub handler returning a placeholder [`FilterSignal`].
//!   Phase C wires the real Filter LLM call + predicate-payload schema.
//! * `Router`  → fully implemented in v1 per operator Decision 2. Runs
//!   the Route Builder `{ "target_role": <role>, "reason": <optional text> }`
//!   shape or the legacy `{ "target_agent_ref_index": <usize> }` shape, then
//!   validates the normalized index against the current position in the pipeline (must be
//!   strictly greater than the current index — DAG-strict, no cycles per
//!   spec Decision 8).
//!
//! The seam is intentionally narrow: callers pass a small typed input
//! and receive an `AgentOutput`. The pipeline owns the iteration logic
//! (which agent to call next, edge-predicate evaluation, signal merge)
//! so the dispatch seam stays oblivious to graph topology.
//!
//! See `team/contracts/agent-graph-capability-dispatch.md` and
//! `docs/superpowers/specs/2026-05-22-capability-first-agent-model-and-graph-composition.md`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use xvision_core::trading::AssetSymbol;

use crate::agent::trajectory_recording::RunRecording;
use crate::agent::execute::{
    execute_slot, execute_slot_native, NativeSlotInput, NativeToolExecutor, SlotInput, TrajectoryMode,
};
use crate::agent::genai_dispatch::{GenaiStreamDispatch, StreamLlmDispatch};
use crate::agent::llm::{LlmDispatch, LlmResponse, ResponseSchema};
use crate::agent::memory_recorder::MemoryRecorder;
use crate::agent::nano_dispatch::{
    build_nano_request, resolve_nano_filter, run_nano_inference, NanoDirection, NanoInferenceResult,
};
use crate::agent::observability::ObsEmitter;
use crate::agent::pipeline::ResolvedAgentSlot;
use crate::agents::Capability;
use crate::strategies::slot::LLMSlot;
use crate::tools::ToolRegistry;
use std::sync::atomic::AtomicBool;
use xvision_core::config::{AgentRuntime, ProviderEntry};
use xvision_core::providers::Catalog;
use xvision_observability::trajectory::{key::RecordingId, store::TrajectoryStore};
use xvision_observability::Recorder;

/// Per-run provider, tool-policy and trajectory state shared by native slots.
#[derive(Clone)]
pub struct NativeDispatchCtx {
    pub provider_entry: ProviderEntry,
    pub api_key: Option<String>,
    pub stream_dispatch: Option<Arc<dyn StreamLlmDispatch>>,
    pub tool_executor: Option<Arc<dyn NativeToolExecutor>>,
    pub recording: Option<RunRecording>,
    pub recording_persist_failed: Arc<AtomicBool>,
    pub replay: Option<(Arc<TrajectoryStore>, RecordingId)>,
    pub tool_asset_guard: Option<Arc<tokio::sync::RwLock<Option<String>>>>,
    pub as_of_guard: Option<Arc<tokio::sync::RwLock<Option<DateTime<Utc>>>>>,
    pub run_mode: crate::eval::run::RunMode,
}

impl NativeDispatchCtx {
    pub fn new(
        provider_entry: ProviderEntry,
        api_key: Option<String>,
        run_mode: crate::eval::run::RunMode,
    ) -> Self {
        Self {
            provider_entry,
            api_key,
            run_mode,
            stream_dispatch: None,
            tool_executor: None,
            recording: None,
            recording_persist_failed: Default::default(),
            replay: None,
            tool_asset_guard: None,
            as_of_guard: None,
        }
    }

    fn trajectory(&self, role: &str) -> TrajectoryMode {
        if let Some((store, recording_id)) = &self.replay {
            TrajectoryMode::Replay {
                store: store.clone(),
                recording_id: recording_id.clone(),
            }
        } else if let Some(rec) = self.recording.as_ref().filter(|rec| rec.slot_role == role) {
            TrajectoryMode::Record {
                store: rec.store.clone(),
                recording_id: rec.recording_id.clone(),
                slot_role: rec.slot_role.clone(),
                persist_failed: self.recording_persist_failed.clone(),
            }
        } else {
            TrajectoryMode::Live
        }
    }
}

/// Scope at which a `FilterSignal` is meaningful. First-class so cross-asset
/// and global signals are not second-class "synthetic asset name" hacks.
/// In v1's `PerAsset` fan-out the dispatcher tags signals `Asset(current)`;
/// the other variants exist so future filters emit them with no key migration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalScope {
    #[default]
    Global,
    Asset(AssetSymbol),
    Pair(AssetSymbol, AssetSymbol),
    Custom(String),
}

/// Trader's typed decision output. Phase B wraps the existing `LlmResponse`
/// so the pre-Phase-B trader path is byte-identical — the trader still
/// returns a full `LlmResponse` to the eval executor; the eval executor's
/// downstream `TraderOutput::parse_response` keeps parsing it.
///
/// The wrapper exists so the typed `AgentOutput` sum can carry a Trader
/// variant without erasing the underlying response. Phase D's recorder
/// unification will refine this further.
#[derive(Debug, Clone)]
pub struct TraderDecision {
    /// Raw LLM response. Eval executors call `TraderOutput::parse_response`
    /// to turn this into a structured `TraderOutput`.
    pub response: LlmResponse,
}

/// Phase B stub shape for a Filter signal. The real Filter LLM call and
/// per-Filter granularity cache land in Phase C. `payload` is the JSON
/// blob downstream `EdgePredicate` evaluators read via `signal_field`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilterSignal {
    /// Producer's `AgentRef.role` (the briefing surface uses this as the
    /// key under `filter_signals[name]`).
    pub name: String,
    /// Predicate payload. Phase B stubs emit `Value::Null`; Phase C will
    /// populate this with the Filter's structured output.
    pub payload: serde_json::Value,
    /// Granularity at which this signal was produced. Phase B stubs
    /// always emit `Bar`.
    pub granularity: FilterGranularity,
    /// Bar timestamp the signal was computed on. Used for stale-signal
    /// detection in Phase C's per-granularity cache.
    pub ts: DateTime<Utc>,
    /// Scope this signal applies to. Defaults to `Global` for back-compat
    /// with pre-multi-asset signal JSON.
    #[serde(default)]
    pub scope: SignalScope,
}

/// Phase A's spec defines three granularities. Phase B carries the
/// type so the `FilterSignal` shape is stable; Phase C wires the
/// runtime cache that respects each granularity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FilterGranularity {
    /// Re-evaluate on every new bar from the scenario / live feed.
    #[default]
    Bar,
    /// Re-evaluate on a fixed 1-minute tick (bar-aligned by truncation).
    Minute,
    /// Re-evaluate only when a downstream Trader is about to be invoked.
    Decision,
}

/// Router's typed output. The dispatcher accepts the stable role-based
/// Route Builder shape (`target_role`) and the legacy index shape
/// (`target_agent_ref_index`), then normalizes both to an agent index for the
/// pipeline loop. Route-specific reachability is enforced by the pipeline
/// because it owns the route contract.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteSelection {
    /// Index into `Strategy.agents` of the next `AgentRef` to invoke.
    /// Must be strictly greater than the Router's own index — backward
    /// targets are rejected as cycle introductions.
    pub target_agent_ref_index: usize,
}

/// Typed sum of every capability-handler return value.
#[derive(Debug, Clone)]
pub enum AgentOutput {
    Trader(TraderDecision),
    Filter(FilterSignal),
    Router(RouteSelection),
}

impl AgentOutput {
    /// Convenience: extract a reference to the inner `FilterSignal` for
    /// edge-predicate evaluation. Returns `None` for any non-Filter
    /// output (the predicate evaluator treats this as "predicate fails"
    /// — a Trader / Router output never satisfies a `FilterSignal`
    /// predicate).
    pub fn as_filter_signal(&self) -> Option<&FilterSignal> {
        match self {
            AgentOutput::Filter(s) => Some(s),
            _ => None,
        }
    }
}

/// Inputs to a single `dispatch_capability` invocation. Carries
/// everything the inner Trader path's `SlotInput` needs plus the
/// capability-specific context (current index, total agent count) the
/// Router needs to bound its output.
pub struct DispatchInput<'a> {
    pub resolved: &'a ResolvedAgentSlot,
    /// The slot to dispatch with — usually `resolved.slot` but the
    /// pipeline may stamp in strategy-level `allowed_tools` first
    /// (`indicator-tool-wiring`). Borrowed so the caller controls the
    /// lifetime of any per-iteration clone.
    pub slot: &'a LLMSlot,
    pub system_prompt: String,
    pub upstream_inputs: serde_json::Value,
    pub dispatch: Arc<dyn LlmDispatch>,
    pub tools: Arc<ToolRegistry>,
    pub max_tokens: Option<u32>,
    /// QA30: optional per-step wall-clock budget for the Cline runtime.
    /// `None` means no enforcement. Plumbed through to
    /// `NativeSlotInput.max_wall_ms`. The dispatch input field is opt-in
    /// at every layer above — pipeline default is `None`.
    pub max_wall_ms: Option<u32>,
    pub temperature: Option<f64>,
    pub obs: Option<ObsEmitter>,
    pub memory: Option<Arc<MemoryRecorder>>,
    pub memory_mode: xvision_memory::types::MemoryMode,
    pub agent_id: String,
    pub scenario_start: Option<DateTime<Utc>>,
    pub source_window_start: Option<DateTime<Utc>>,
    pub source_window_end: Option<DateTime<Utc>>,
    pub run_id: String,
    pub scenario_id: String,
    pub cycle_idx: i64,
    /// Optional stable suffix for multiple logical dispatches of the same
    /// slot inside one decision cycle. The Cline sidecar deduplicates by
    /// run_id, so multi-filter re-fires of `trader` need distinct ids while
    /// preserving retry stability for each logical invocation.
    pub invocation_suffix: Option<String>,
    pub catalog: Option<Arc<Catalog>>,
    pub delta_briefing: bool,
    pub prev_briefing: Option<serde_json::Value>,
    pub trace_name: Option<String>,
    pub trace_attrs: Option<serde_json::Value>,
    /// Position of this agent in `Strategy.agents`. Router uses this to
    /// bound `target_agent_ref_index > current_index`.
    pub current_index: usize,
    /// `Strategy.agents.len()`. Router uses this to bound
    /// `target_agent_ref_index < total_agents`.
    pub total_agents: usize,
    /// Canonical role names in `Strategy.agents` order. Router uses this to
    /// resolve stable `target_role` output while preserving legacy index
    /// output.
    pub agent_roles: &'a [String],
    /// The capability this dispatch invocation should activate, resolved
    /// once by the pipeline per spec Decision 1 (explicit `activates` or
    /// the first capability in the slot's `BTreeSet`).
    pub activates: Capability,
    /// Phase D — unified recorder threaded from the pipeline / eval
    /// executor entry point. Each capability handler emits through this
    /// trait, never directly to `ObsEmitter` or a trace buffer. The
    /// harness path constructs a `HarnessRecorder`; the eval-executor
    /// path constructs an `EvalRecorder`; both implement `&dyn Recorder`
    /// so the dispatcher stays oblivious to which surface it's on.
    ///
    /// `None` is the back-compat default — existing call sites that
    /// haven't been migrated yet inherit a `NullRecorder`-shaped no-op
    /// without code changes. Phase D's pipeline + executor wiring sets
    /// this explicitly.
    pub recorder: Option<&'a dyn Recorder>,
    /// Resolved runtime for this pipeline.
    pub runtime: AgentRuntime,
    /// Run-scoped context for native Trader and Router slots.
    pub native: Option<NativeDispatchCtx>,
    /// WS-17 parent: the `decision.model` span id the executor opened
    /// around the enclosing `run_pipeline` call. Forwarded into
    /// `NativeSlotInput.model_call_span_id` so the captured
    /// `decision.reasoning` span nests under `decision.model`. `None`
    /// keeps the reasoning span top-level (rehearsal / non-eval paths).
    pub model_call_span_id: Option<String>,
}

/// Result of `dispatch_capability`: the typed `AgentOutput` AND the
/// accumulated input/output token counts from the underlying LLM call(s).
/// Filter stub handlers report `(0, 0)`; Trader and Router report whatever
/// the dispatcher returned.
#[derive(Debug)]
pub struct DispatchOutcome {
    pub output: AgentOutput,
    pub input_tokens: u32,
    pub output_tokens: u32,
    /// The raw `LlmResponse` from `execute_slot`, when a real LLM call
    /// happened. Trader and Router carry this; the Filter stub carries `None`.
    ///
    /// The pipeline reads this for two reasons: (1) eval executors still
    /// inspect the raw trader response, (2) the legacy
    /// `PipelineOutputs { regime, trader }` shape needs the
    /// trader's `LlmResponse` until the post-v1 cleanup deletes those
    /// fields.
    pub raw_response: Option<LlmResponse>,
}

/// Phase B unified dispatch seam. Routes a single `AgentRef`'s invocation
/// to the right capability handler.
///
/// Trader is byte-identical to the pre-Phase-B path: same `SlotInput`,
/// same `execute_slot` call, same `ResponseSchema::trader_output()`.
/// The A/B-cache key `(cycle_id, scenario_id)` flows through unchanged
/// — see the fixture test `dispatches_trader_with_unchanged_cycle_id`.
pub async fn dispatch_capability(input: DispatchInput<'_>) -> anyhow::Result<DispatchOutcome> {
    match input.capability_to_dispatch() {
        Capability::Trader => dispatch_trader(input).await,
        Capability::Filter => dispatch_filter(input).await,
        Capability::Router => dispatch_router(input).await,
    }
}

/// Phase C — Filter dispatcher. DSL-backed slots (slot `provider ==
/// Public entry point for the nanochat filter branch, callable directly
/// from integration tests without building a full `DispatchInput`.
///
/// `llm_dir`: the upstream LLM filter's direction (conditioning token).
/// `veto`: true = hard gate; false = advisory.
/// Returns a `FilterSignal` only after successful inference and payload
/// validation. Inference fail-safe results and invalid payloads return an
/// error so the pipeline cannot treat them as ordinary signals.
///
/// All nanochat fields (`weights_sha256`, `input_spec`, `veto`) come from the
/// caller (resolved from `NanoSlotConfig`). `CheckpointRef` carries only the
/// `model_id` for identity/logging — it does NOT carry `weights_sha256` or
/// `input_spec`.
pub async fn dispatch_filter_with_checkpoint(
    role: &str,
    llm_dir: NanoDirection,
    spec: &crate::agent::nano_dispatch::NanoInputSpec,
    ohlcv: &[[f64; 5]],
    indicator_values: &BTreeMap<String, f64>,
    worker_path: &std::path::Path,
    expected_sha256: &str,
    veto: bool,
    timeout_ms: u64,
) -> anyhow::Result<FilterSignal> {
    let request = build_nano_request(spec, llm_dir, ohlcv, indicator_values);
    let inference = run_nano_inference(worker_path, expected_sha256, &request, timeout_ms).await?;

    let payload = match inference {
        NanoInferenceResult::Ok {
            direction,
            confidence,
        } => resolve_nano_filter(llm_dir, direction, confidence, veto).ok_or_else(|| {
            anyhow::anyhow!(
                "nanochat filter validation failed: direction={direction:?}, \
                 conditioning={llm_dir:?}, confidence={confidence}, veto={veto}"
            )
        })?,
        NanoInferenceResult::FailSafe { reason } => {
            tracing::error!(
                event = "nanochat_fail_safe",
                role,
                reason,
                "nanochat inference failed; halting filter cycle"
            );
            return Err(anyhow::anyhow!("nanochat inference fail-safe: {reason}"));
        }
    };

    Ok(FilterSignal {
        name: role.to_string(),
        payload,
        granularity: FilterGranularity::Bar,
        ts: Utc::now(),
        scope: SignalScope::Global,
    })
}

/// Extract the direction from the one explicitly declared upstream Filter.
///
/// The pipeline sets `declared_filter_upstream` from graph edges. Refuse
/// missing or ambiguous declarations instead of selecting a map entry by
/// ordering.
fn extract_llm_direction(upstream: &serde_json::Value) -> anyhow::Result<NanoDirection> {
    let signals = upstream
        .get("declared_filter_upstream")
        .and_then(|value| value.as_object())
        .ok_or_else(|| anyhow::anyhow!("nanochat filter requires an explicit upstream Filter edge"))?;
    if signals.len() != 1 {
        anyhow::bail!(
            "nanochat filter requires exactly one declared upstream Filter; found {}",
            signals.len()
        );
    }
    let signal = signals.values().next().expect("length checked");
    let direction = signal
        .get("payload")
        .and_then(|payload| payload.get("direction"))
        .and_then(|direction| direction.as_str())
        .ok_or_else(|| anyhow::anyhow!("declared upstream Filter signal has no direction"))?;
    serde_json::from_value::<NanoDirection>(serde_json::Value::String(direction.to_string()))
        .map_err(|error| anyhow::anyhow!("declared upstream Filter direction is invalid: {error}"))
}

/// Extract OHLCV bars from `upstream_inputs["market_data"]["ohlcv"]`.
/// Every row must contain exactly five finite numbers.
fn extract_ohlcv(upstream: &serde_json::Value) -> anyhow::Result<Vec<[f64; 5]>> {
    let rows = upstream
        .get("market_data")
        .and_then(|market_data| market_data.get("ohlcv"))
        .and_then(|ohlcv| ohlcv.as_array())
        .ok_or_else(|| anyhow::anyhow!("market_data.ohlcv is missing or is not an array"))?;
    rows.iter()
        .enumerate()
        .map(|(row_index, row)| {
            let values = row
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("market_data.ohlcv row {row_index} is not an array"))?;
            if values.len() != 5 {
                anyhow::bail!(
                    "market_data.ohlcv row {row_index} must contain exactly 5 values, found {}",
                    values.len()
                );
            }
            let mut parsed = [0.0; 5];
            for (value_index, value) in values.iter().enumerate() {
                let number = value.as_f64().ok_or_else(|| {
                    anyhow::anyhow!("market_data.ohlcv row {row_index} value {value_index} is not a number")
                })?;
                if !number.is_finite() {
                    anyhow::bail!("market_data.ohlcv row {row_index} value {value_index} is not finite");
                }
                parsed[value_index] = number;
            }
            Ok(parsed)
        })
        .collect()
}

/// Extract named indicator values from `upstream_inputs["market_data"]["indicator_panel"]`.
/// Every indicator declared by the nano input spec must be present and numeric.
fn extract_indicators(
    upstream: &serde_json::Value,
    names: &[String],
) -> anyhow::Result<BTreeMap<String, f64>> {
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let panel = upstream
        .get("market_data")
        .and_then(|market_data| market_data.get("indicator_panel"))
        .and_then(|panel| panel.as_object())
        .ok_or_else(|| anyhow::anyhow!("market_data.indicator_panel is missing or is not an object"))?;

    names
        .iter()
        .map(|name| {
            let value = panel
                .get(name)
                .and_then(|value| value.as_f64())
                .ok_or_else(|| anyhow::anyhow!("indicator_panel is missing numeric indicator '{name}'"))?;
            if !value.is_finite() {
                anyhow::bail!("indicator_panel indicator '{name}' is not finite");
            }
            Ok((name.clone(), value))
        })
        .collect()
}

/// "dsl"`) route through the `xvision-filters` bridge for a thin
/// `RuntimeFilter → FilterSignal` adapter; everything else runs the
/// LLM Filter dispatcher in `filter_dispatch::run_llm_filter`.
///
/// Edge predicates work identically on both — they read
/// `FilterSignal.payload` regardless of the producer.
///
/// On LLM parse failure, the dispatcher records the
/// `filter_parse_error` event (inside `filter_dispatch`) and returns an
/// error. A failed Filter must fail the cycle; it must never become an
/// ordinary null signal that silently disables downstream gates.
fn propagate_filter_dispatch_error(
    error: crate::agent::filter_dispatch::FilterDispatchError,
) -> anyhow::Error {
    match error {
        crate::agent::filter_dispatch::FilterDispatchError::Parse(error) => {
            anyhow::anyhow!("filter output parse failed: {error}")
        }
        crate::agent::filter_dispatch::FilterDispatchError::Dispatch(error) => error,
    }
}
async fn dispatch_filter(input: DispatchInput<'_>) -> anyhow::Result<DispatchOutcome> {
    let role = input.resolved.role.clone();

    // Nanochat branch: ResolvedAgentSlot carries a NanoSlotConfig → local model dispatch.
    // `nano` is populated by the async resolvers (resolve_agent_slots_for_strategy /
    // HTTP eval resolver) when AgentRef.checkpoint is set. No LLM path is entered;
    // token counts are 0/0.
    //
    // NOTE: ALL nanochat fields (weights_sha256, input_spec, veto) are read from
    // `input.resolved.nano` (a NanoSlotConfig). CheckpointRef carries ONLY `model_id`
    // (identity); it does NOT carry weights_sha256 or input_spec.
    if let Some(nano) = input.resolved.nano.as_ref() {
        let worker_path = std::env::var("XVN_NANOCHAT_WORKER")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("nanochat/infer.py"));

        // The upstream FilterSignal conditioning direction must come from
        // one explicit graph edge. Missing or ambiguous declarations fail
        // closed instead of selecting an arbitrary map entry.
        let llm_dir = extract_llm_direction(&input.upstream_inputs)?;

        // veto and input_spec come from nano (NanoSlotConfig), not from CheckpointRef.
        let veto = nano.veto.unwrap_or(true);
        let spec = &nano.input_spec;

        let ohlcv = extract_ohlcv(&input.upstream_inputs)?;
        let indicator_values = extract_indicators(&input.upstream_inputs, &spec.indicators)?;

        // weights_sha256 comes from nano (loaded from trained_models at resolve time).
        // nano.checkpoint.model_id is used only for identity/logging.
        let signal = dispatch_filter_with_checkpoint(
            &role,
            llm_dir,
            spec,
            &ohlcv,
            &indicator_values,
            &worker_path,
            &nano.weights_sha256,
            veto,
            input.max_wall_ms.unwrap_or(10_000) as u64,
        )
        .await?;

        return Ok(DispatchOutcome {
            output: AgentOutput::Filter(signal),
            input_tokens: 0,
            output_tokens: 0,
            raw_response: None,
        });
    }

    if slot_is_dsl(input.slot) {
        // The DSL bridge runs synchronously — no LLM call, no token
        // accounting. The eval executor populates the bridge via
        // `xvision_filters::runtime::dsl_to_filter_signal` ahead of
        // the dispatch loop (Phase C). Reaching this branch without an
        // upstream-provided signal is a programmer error: we surface
        // it as a parse-error-shaped null signal so the trace records
        // the drift rather than silently producing a bogus payload.
        let signal = FilterSignal {
            name: role,
            payload: serde_json::Value::Null,
            granularity: FilterGranularity::Bar,
            ts: input.scenario_start.unwrap_or_else(Utc::now),
            scope: SignalScope::Global,
        };
        return Ok(DispatchOutcome {
            output: AgentOutput::Filter(signal),
            input_tokens: 0,
            output_tokens: 0,
            raw_response: None,
        });
    }

    // filter.eval span: wrap the LLM call so the trace dock can show
    // per-filter verdict without parsing model.call plaintext.
    let span_id = crate::agent::observability::fresh_span_id();
    let obs_clone = input.obs.clone();
    if let Some(obs) = obs_clone.as_ref() {
        obs.emit_filter_eval_started(&span_id, None, &input.scenario_id)
            .await;
    }
    let result = crate::agent::filter_dispatch::run_llm_filter(input).await;
    match result {
        Ok(result) => {
            let verdict = if result.signal.payload.is_null() {
                "reject"
            } else {
                "pass"
            };
            if let Some(obs) = obs_clone.as_ref() {
                obs.emit_filter_eval_finished(&span_id, verdict, None).await;
            }
            Ok(DispatchOutcome {
                output: AgentOutput::Filter(result.signal),
                input_tokens: result.input_tokens,
                output_tokens: result.output_tokens,
                raw_response: None,
            })
        }
        Err(error) => {
            let reason = error.to_string();
            if let Some(obs) = obs_clone.as_ref() {
                obs.emit_filter_eval_finished(&span_id, "error", Some(&reason))
                    .await;
            }
            Err(propagate_filter_dispatch_error(error))
        }
    }
}

/// DSL-backed slot detection. The marker is `slot.provider == "dsl"`
/// (case-insensitive) — same convention the rest of the engine uses
/// for the existing `xvision-filters` DSL substrate. Other markers
/// are reserved for future provider-style integrations.
fn slot_is_dsl(slot: &LLMSlot) -> bool {
    slot.provider
        .as_deref()
        .map(|p| p.trim().eq_ignore_ascii_case("dsl"))
        .unwrap_or(false)
}

impl DispatchInput<'_> {
    /// Resolved capability for this dispatch invocation. The pipeline
    /// computed it once via [`resolve_activates`] before building the
    /// input, so the dispatcher's match arm is a single field read.
    fn capability_to_dispatch(&self) -> Capability {
        self.activates
    }
}

async fn execute_slot_for_runtime(
    input: DispatchInput<'_>,
    response_schema: ResponseSchema,
) -> anyhow::Result<LlmResponse> {
    let synthetic = input.dispatch.bypasses_native_for_synthetic_baseline();
    let slot = SlotInput {
        dispatch: input.dispatch,
        slot: input.slot,
        system_prompt: input.system_prompt,
        upstream_inputs: input.upstream_inputs,
        tools: input.tools,
        response_schema: Some(response_schema),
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
    if synthetic {
        return execute_slot(slot).await;
    }
    let ctx = input
        .native
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing native runtime for slot {}", input.slot.role))?;
    execute_native_slot(ctx, slot, input.max_wall_ms, input.model_call_span_id).await
}

pub(super) async fn execute_native_slot(
    ctx: &NativeDispatchCtx,
    slot: SlotInput<'_>,
    max_wall_ms: Option<u32>,
    model_call_span_id: Option<String>,
) -> anyhow::Result<LlmResponse> {
    let stream_dispatch = match &ctx.stream_dispatch {
        Some(dispatch) => dispatch.clone(),
        None => Arc::new(GenaiStreamDispatch::new(
            &ctx.provider_entry,
            ctx.api_key.as_deref(),
        )?),
    };
    execute_slot_native(NativeSlotInput {
        stream_dispatch,
        max_wall_ms,
        model_call_span_id,
        allowed_tools: crate::tools::signal_policy::filter_tools_for_mode(
            &slot.slot.allowed_tools,
            ctx.run_mode,
        ),
        tool_executor: ctx.tool_executor.clone(),
        max_input_tokens: None,
        reasoning_effort: None,
        trajectory_mode: ctx.trajectory(slot.slot.role.as_str()),
        decision_context: Some(slot.upstream_inputs.clone()),
        slot: slot.slot,
        system_prompt: slot.system_prompt,
        upstream_inputs: slot.upstream_inputs,
        tools: slot.tools,
        response_schema: slot.response_schema,
        max_tokens: slot.max_tokens,
        temperature: slot.temperature,
        obs: slot.obs,
        memory: slot.memory,
        memory_mode: slot.memory_mode,
        agent_id: slot.agent_id,
        scenario_start: slot.scenario_start,
        source_window_start: slot.source_window_start,
        source_window_end: slot.source_window_end,
        run_id: slot.run_id,
        scenario_id: slot.scenario_id,
        cycle_idx: slot.cycle_idx,
        catalog: slot.catalog,
        delta_briefing: slot.delta_briefing,
        prev_briefing: slot.prev_briefing,
        trace_name: slot.trace_name,
        trace_attrs: slot.trace_attrs,
    })
    .await
}

/// Trader handler. The surrounding pipeline handles the `noop_skip`
/// short-circuit before reaching this seam, so the LLM call is unconditional.
async fn dispatch_trader(input: DispatchInput<'_>) -> anyhow::Result<DispatchOutcome> {
    let resp = execute_slot_for_runtime(input, ResponseSchema::trader_output()).await?;
    let input_tokens = resp.input_tokens;
    let output_tokens = resp.output_tokens;
    Ok(DispatchOutcome {
        output: AgentOutput::Trader(TraderDecision {
            response: resp.clone(),
        }),
        input_tokens,
        output_tokens,
        raw_response: Some(resp),
    })
}

/// Router handler. Runs the slot's LLM with a strict JSON response schema
/// requiring either `{ "target_role": <role>, "reason": <optional text> }`
/// or the legacy `{ "target_agent_ref_index": <usize> }`, parses the output,
/// and validates that the normalized index is strictly greater than the Router's own
/// position and in range. Route-specific branch-target validation is performed
/// by the pipeline after dispatch.
async fn dispatch_router(input: DispatchInput<'_>) -> anyhow::Result<DispatchOutcome> {
    let current_index = input.current_index;
    let total_agents = input.total_agents;
    let agent_roles = input.agent_roles;
    let resp = execute_slot_for_runtime(input, router_response_schema()).await?;

    let input_tokens = resp.input_tokens;
    let output_tokens = resp.output_tokens;
    let selection = parse_router_response(&resp, current_index, total_agents, agent_roles)?;
    Ok(DispatchOutcome {
        output: AgentOutput::Router(selection),
        input_tokens,
        output_tokens,
        raw_response: Some(resp),
    })
}

/// Pin the Router's response schema in one place so the dispatcher and
/// any future Phase F UI agree on the wire shape.
fn router_response_schema() -> ResponseSchema {
    ResponseSchema {
        name: "router_output".to_string(),
        schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "oneOf": [
                { "required": ["target_role"] },
                { "required": ["target_agent_ref_index"] }
            ],
            "properties": {
                "target_role": {
                    "type": "string",
                    "minLength": 1
                },
                "target_agent_ref_index": {
                    "type": "integer",
                    "minimum": 0,
                },
                "reason": {
                    "type": "string"
                }
            }
        }),
    }
}

/// Parse + validate a Router's LLM response.
///
/// Validation rules:
/// 1. The text must parse as JSON with exactly one top-level target:
///    `target_role` or legacy `target_agent_ref_index`.
/// 2. Role targets must resolve to a known agent role.
/// 3. The normalized index must be strictly greater than the Router's
///    `current_index` (no self-loops, no backward jumps).
/// 4. The normalized index must be strictly less than `total_agents`
///    (in-range).
fn parse_router_response(
    resp: &LlmResponse,
    current_index: usize,
    total_agents: usize,
    agent_roles: &[String],
) -> anyhow::Result<RouteSelection> {
    let text = resp.text();
    let parsed: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| anyhow::anyhow!("router output is not valid JSON: {e} (raw: {text:.200})"))?;
    let has_role = parsed.get("target_role").is_some();
    let has_index = parsed.get("target_agent_ref_index").is_some();
    if has_role && has_index {
        anyhow::bail!(
            "router output must choose exactly one of `target_role` or `target_agent_ref_index` (raw: {text:.200})"
        );
    }

    let idx = if let Some(target_role) = parsed.get("target_role").and_then(|v| v.as_str()) {
        let target_role = crate::strategies::agent_ref::canonical_role(target_role);
        agent_roles
            .iter()
            .position(|role| role == &target_role)
            .ok_or_else(|| {
                anyhow::anyhow!("router target_role='{target_role}' does not match any configured agent role")
            })?
    } else {
        parsed
            .get("target_agent_ref_index")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "router output missing `target_agent_ref_index` or `target_role` (raw: {text:.200})"
                )
            })? as usize
    };
    if idx <= current_index {
        anyhow::bail!(
            "router target index={idx} is not strictly greater than current_index={current_index} \
             (DAG-strict: no self-loops or backward jumps)"
        );
    }
    if idx >= total_agents {
        anyhow::bail!("router target_agent_ref_index={idx} is out of range (total_agents={total_agents})");
    }
    Ok(RouteSelection {
        target_agent_ref_index: idx,
    })
}

/// Resolve `AgentRef.activates` → `Capability` per spec Decision 1.
///
/// * `Some(c)` → `c`.
/// * `None` → first capability in the slot's `BTreeSet` iteration order
///   (the enum declaration order: Trader, Filter, Router).
///   The default capability set is `{Trader}` so legacy/pre-033 slots
///   resolve to `Trader` and behave identically to the pre-Phase-B path.
/// * Empty set (defensive) → `Trader`.
pub fn resolve_activates(
    activates: Option<Capability>,
    capabilities: &std::collections::BTreeSet<Capability>,
) -> Capability {
    if let Some(c) = activates {
        return c;
    }
    capabilities.iter().next().copied().unwrap_or(Capability::Trader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::llm::{ContentBlock, StopReason};
    use std::collections::BTreeSet;

    #[test]
    fn signal_scope_round_trips_each_variant() {
        use xvision_core::trading::AssetSymbol;
        for scope in [
            SignalScope::Global,
            SignalScope::Asset(AssetSymbol::Btc),
            SignalScope::Pair(AssetSymbol::Btc, AssetSymbol::Eth),
            SignalScope::Custom("vol_basket".into()),
        ] {
            let s = serde_json::to_string(&scope).unwrap();
            let back: SignalScope = serde_json::from_str(&s).unwrap();
            assert_eq!(scope, back);
        }
    }

    #[test]
    fn filter_signal_defaults_scope_to_global_when_absent() {
        let json = serde_json::json!({
            "name": "regime", "payload": {"regime":"trend"},
            "granularity": "bar", "ts": "2026-05-24T00:00:00Z"
        });
        let sig: FilterSignal = serde_json::from_value(json).unwrap();
        assert_eq!(sig.scope, SignalScope::Global);
    }

    #[test]
    fn resolve_activates_prefers_explicit_field() {
        let caps: BTreeSet<Capability> = [Capability::Trader, Capability::Router].into_iter().collect();
        assert_eq!(
            resolve_activates(Some(Capability::Router), &caps),
            Capability::Router,
        );
    }

    #[test]
    fn resolve_activates_falls_back_to_first_capability_in_btreeset_order() {
        // BTreeSet iteration is enum-declaration order: Trader < Filter < Router.
        let caps: BTreeSet<Capability> = [Capability::Router, Capability::Trader].into_iter().collect();
        assert_eq!(resolve_activates(None, &caps), Capability::Trader);

        // No Trader present — the first non-Trader wins.
        let caps: BTreeSet<Capability> = [Capability::Router, Capability::Filter].into_iter().collect();
        assert_eq!(resolve_activates(None, &caps), Capability::Filter);
    }

    #[test]
    fn resolve_activates_handles_empty_set_with_trader_default() {
        let caps: BTreeSet<Capability> = BTreeSet::new();
        assert_eq!(resolve_activates(None, &caps), Capability::Trader);
    }

    fn router_resp(text: &str) -> LlmResponse {
        LlmResponse {
            content: vec![ContentBlock::Text { text: text.into() }],
            stop_reason: StopReason::EndTurn,
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    #[test]
    fn parse_router_response_accepts_forward_target() {
        let resp = router_resp(r#"{"target_agent_ref_index": 2}"#);
        let roles = vec!["router".to_string(), "filter".to_string(), "trader".to_string()];
        let sel = parse_router_response(&resp, 0, 3, &roles).unwrap();
        assert_eq!(sel.target_agent_ref_index, 2);
    }

    #[test]
    fn parse_router_response_accepts_forward_role_target() {
        let resp = router_resp(r#"{"target_role": "trend_trader"}"#);
        let roles = vec![
            "router".to_string(),
            "trend_trader".to_string(),
            "range_trader".to_string(),
        ];
        let sel = parse_router_response(&resp, 0, 3, &roles).unwrap();
        assert_eq!(sel.target_agent_ref_index, 1);
    }

    #[test]
    fn parse_router_response_accepts_forward_role_target_with_reason() {
        let resp = router_resp(r#"{"target_role": "trend_trader", "reason": "ADX trend regime"}"#);
        let roles = vec![
            "router".to_string(),
            "trend_trader".to_string(),
            "range_trader".to_string(),
        ];
        let sel = parse_router_response(&resp, 0, 3, &roles).unwrap();
        assert_eq!(
            sel.target_agent_ref_index, 1,
            "documented Route Builder output with an explanatory reason must resolve to the configured target role"
        );
    }

    #[test]
    fn router_response_schema_allows_optional_reason_while_staying_closed() {
        let schema = router_response_schema();
        let properties = schema
            .schema
            .pointer("/properties")
            .and_then(|v| v.as_object())
            .expect("router schema properties object");

        assert_eq!(
            schema.schema.pointer("/additionalProperties"),
            Some(&serde_json::Value::Bool(false)),
            "router schema must stay closed so unrelated unknown keys are rejected by strict structured-output providers"
        );
        assert!(
            properties.contains_key("reason"),
            "router schema must permit the documented Cline output {{\"target_role\":\"trend_trader\",\"reason\":\"ADX trend regime\"}}"
        );
        assert_eq!(
            schema
                .schema
                .pointer("/properties/reason/type")
                .and_then(|v| v.as_str()),
            Some("string"),
            "router reason is explanatory text, not another routing discriminator"
        );
        let required = schema
            .schema
            .pointer("/required")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        assert!(
            !required.iter().any(|v| v.as_str() == Some("reason")),
            "reason must be optional so legacy router outputs remain valid"
        );
        assert!(
            !properties.contains_key("confidence"),
            "closed router schema must not permit unrelated unknown keys"
        );
    }

    #[test]
    fn parse_router_response_rejects_same_index() {
        let resp = router_resp(r#"{"target_agent_ref_index": 1}"#);
        let roles = vec!["router".to_string(), "trader".to_string()];
        let err = parse_router_response(&resp, 1, 3, &roles).unwrap_err();
        assert!(err.to_string().contains("not strictly greater"), "got: {err}");
    }

    #[test]
    fn parse_router_response_rejects_backward_target() {
        let resp = router_resp(r#"{"target_agent_ref_index": 0}"#);
        let roles = vec!["router".to_string(), "trader".to_string()];
        let err = parse_router_response(&resp, 1, 3, &roles).unwrap_err();
        assert!(err.to_string().contains("not strictly greater"), "got: {err}");
    }

    #[test]
    fn parse_router_response_rejects_out_of_range_target() {
        let resp = router_resp(r#"{"target_agent_ref_index": 5}"#);
        let roles = vec!["router".to_string(), "trader".to_string()];
        let err = parse_router_response(&resp, 0, 3, &roles).unwrap_err();
        assert!(err.to_string().contains("out of range"), "got: {err}");
    }

    #[test]
    fn parse_router_response_rejects_invalid_json() {
        let resp = router_resp("not json");
        let roles = vec!["router".to_string(), "trader".to_string()];
        let err = parse_router_response(&resp, 0, 3, &roles).unwrap_err();
        assert!(err.to_string().contains("not valid JSON"), "got: {err}");
    }
    #[test]
    fn filter_parse_error_propagates_as_error() {
        let error = crate::agent::filter_dispatch::FilterDispatchError::Parse(anyhow::anyhow!("bad json"));
        let propagated = propagate_filter_dispatch_error(error);
        assert!(propagated.to_string().contains("filter output parse failed"));
    }

    #[tokio::test]
    async fn nano_fail_safe_propagates_as_error() {
        let spec = crate::agent::nano_dispatch::NanoInputSpec {
            window_bars: 1,
            indicators: Vec::new(),
            normalization: crate::agent::nano_dispatch::NanoNormalization::None,
        };
        let error = dispatch_filter_with_checkpoint(
            "nano",
            NanoDirection::Neutral,
            &spec,
            &[],
            &BTreeMap::new(),
            std::path::Path::new("/definitely/missing/nanochat-worker.py"),
            "",
            true,
            1,
        )
        .await
        .expect_err("worker read fail-safe must fail the filter cycle");
        assert!(error.to_string().contains("nanochat inference fail-safe"));
    }

    #[test]
    fn ambiguous_or_missing_upstream_direction_is_an_error() {
        let missing = extract_llm_direction(&serde_json::json!({"filter_signals": {}}));
        assert!(missing.is_err());

        let ambiguous = extract_llm_direction(&serde_json::json!({
            "declared_filter_upstream": {
                "first": {"payload": {"direction": "LONG"}},
                "second": {"payload": {"direction": "SHORT"}}
            }
        }));
        assert!(ambiguous.is_err());
    }

    #[test]
    fn malformed_ohlcv_row_is_an_error() {
        let malformed = serde_json::json!({
            "market_data": {
                "ohlcv": [[1.0, 2.0, "bad", 4.0, 5.0]]
            }
        });
        let error = extract_ohlcv(&malformed).expect_err("malformed OHLCV must fail closed");
        assert!(error.to_string().contains("row 0 value 2"));
    }

    #[test]
    fn parse_router_response_rejects_missing_field() {
        let resp = router_resp(r#"{"other": 1}"#);
        let roles = vec!["router".to_string(), "trader".to_string()];
        let err = parse_router_response(&resp, 0, 3, &roles).unwrap_err();
        assert!(
            err.to_string().contains("missing `target_agent_ref_index`"),
            "got: {err}"
        );
    }
}

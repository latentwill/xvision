use super::*;
use crate::agent::{
    genai_dispatch::{EventStream, StreamEvent, StreamRequest},
    llm::{LlmRequest, StopReason},
};
use std::{collections::VecDeque, sync::atomic::AtomicI64};
use xvision_observability::trajectory::{frame::TrajectoryFrame as Frame, store::StoreError};
use NativeRuntimeError::{
    ReplayDivergence as Diverged, ReplayFramesExhausted as Exhausted, ReplayFramesUnavailable as Unavailable,
};

fn now() -> u64 {
    Utc::now().timestamp_millis() as u64
}
pub(super) struct FrameWriter {
    store: Arc<TrajectoryStore>,
    id: RecordingId,
    role: String,
    next: AtomicI64,
    failed: Arc<AtomicBool>,
}
impl FrameWriter {
    pub(super) async fn new(
        store: Arc<TrajectoryStore>,
        id: RecordingId,
        role: String,
        failed: Arc<AtomicBool>,
    ) -> Self {
        let first = match store.frame_counts(id.as_str()).await {
            Ok(counts) => counts
                .into_iter()
                .find(|c| c.step_index == 0 && c.slot_role == role)
                .map_or(0, |c| c.count),
            Err(error) => {
                tracing::error!(%error, %id, "trajectory index unavailable");
                failed.store(true, Ordering::Release);
                0
            }
        };
        Self {
            store,
            id,
            role,
            next: first.into(),
            failed,
        }
    }
    async fn push(&self, frame: Frame) {
        let index = self.next.fetch_add(1, Ordering::Relaxed);
        if let Err(error) = self
            .store
            .append_frame(&self.id, &self.role, 0, index, &frame)
            .await
        {
            tracing::error!(%error, recording_id=%self.id, index, "trajectory frame not persisted");
            self.failed.store(true, Ordering::Release);
        }
    }
}

fn request(req: &LlmRequest, ts_ms: u64) -> anyhow::Result<Frame> {
    Ok(Frame::Request {
        ts_ms,
        messages: serde_json::to_value(&req.messages)?,
        tools: serde_json::to_value(&req.tools)?,
        system_prompt: Some(req.system_prompt.clone()),
    })
}
fn reason(r: StopReason) -> &'static str {
    match r {
        StopReason::ToolUse => "tool_use",
        StopReason::MaxTokens => "max_tokens",
        StopReason::EndTurn => "end_turn",
    }
}
impl NativeRun {
    pub(super) async fn record_request(&self, req: &LlmRequest) -> anyhow::Result<()> {
        if let Some(w) = &self.writer {
            w.push(request(req, now())?).await;
        }
        Ok(())
    }
    pub(super) async fn record_event(&self, ev: &StreamEvent) {
        let Some(w) = &self.writer else {
            return;
        };
        let ts_ms = now();
        let count = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
        w.push(match ev {
            StreamEvent::TextDelta(text) => Frame::TextDelta {
                ts_ms,
                text: text.clone(),
            },
            StreamEvent::ReasoningDelta(text) => Frame::ReasoningDelta {
                ts_ms,
                text: text.clone(),
            },
            // Signatures are provider metadata, not input to the next LlmRequest.
            StreamEvent::ThoughtSignature(_) => return,
            StreamEvent::ToolCall { id, name, input } => Frame::ToolCallDelta {
                ts_ms,
                tool_call_id: Some(id.clone()),
                tool_name: Some(name.clone()),
                input: Some(input.clone()),
            },
            StreamEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                cost_usd,
            } => Frame::Usage {
                ts_ms,
                input_tokens: count(*input_tokens),
                output_tokens: count(*output_tokens),
                cache_read_tokens: count(*cache_read_tokens),
                cache_write_tokens: count(*cache_write_tokens),
                total_cost: cost_usd.unwrap_or_default(),
            },
            StreamEvent::Finish {
                stop_reason, error, ..
            } => Frame::Finish {
                ts_ms,
                reason: reason(*stop_reason).into(),
                error: error.clone(),
            },
        })
        .await;
    }
    pub(super) async fn control(&self, reason: &str) {
        if let Some(w) = &self.writer {
            w.push(Frame::RetryOrCancel {
                ts_ms: now(),
                reason: reason.into(),
            })
            .await;
        }
    }
    pub(in crate::agent::execute) async fn tool_result(
        &self,
        id: &str,
        body: &str,
        failed: bool,
    ) -> anyhow::Result<()> {
        if let Some(w) = &self.writer {
            w.push(Frame::ToolResult {
                ts_ms: now(),
                tool_call_id: id.into(),
                output: body.into(),
                error: failed.then(|| body.into()),
            })
            .await;
        }
        if let Some(r) = &self.replay {
            match r.pop()? {
                Frame::ToolResult {
                    tool_call_id,
                    output,
                    error,
                    ..
                } if tool_call_id == id
                    && output.as_str() == Some(body)
                    && error.as_deref() == failed.then_some(body) =>
                {
                    ()
                }
                _ => return Err(Diverged("tool result or terminal decision changed").into()),
            }
        }
        Ok(())
    }
    /// Independent receipt lets replay detect a changed final model event, including raw JSON decisions.
    pub(in crate::agent::execute) async fn terminal(&self, body: &str) -> anyhow::Result<()> {
        self.tool_result(&self.terminal_id, body, false).await?;
        if self
            .replay
            .as_ref()
            .is_some_and(|r| !r.frames.lock().unwrap().is_empty())
        {
            return Err(Diverged("unconsumed frames after terminal decision").into());
        }
        Ok(())
    }
}

pub(in crate::agent::execute) struct ReplayStreamDispatch {
    frames: Mutex<VecDeque<Frame>>,
}
impl ReplayStreamDispatch {
    pub(super) async fn load(
        store: &TrajectoryStore,
        id: &RecordingId,
        role: &str,
        terminal: &str,
    ) -> anyhow::Result<Self> {
        let frames = store.read_frames(id, role, 0).await.map_err(|e| match e {
            StoreError::NotFound(_) => Exhausted("no frames for slot"),
            _ => Unavailable(e.to_string()),
        })?;
        let mut segment = VecDeque::new();
        for f in frames {
            if matches!(&f, Frame::Finish { reason, .. } if reason.starts_with("hash_only:")) {
                return Err(Unavailable("hash-only recording has no replayable payload".into()).into());
            }
            let boundary = match &f {
                Frame::ToolResult { tool_call_id, .. } if tool_call_id.starts_with("native:decision:") => {
                    Some(tool_call_id == terminal)
                }
                _ => None,
            };
            segment.push_back(f);
            match boundary {
                Some(true) => break,
                Some(false) => segment.clear(),
                None => (),
            }
        }
        if segment.is_empty() {
            return Err(Exhausted("no frames for cycle").into());
        }
        Ok(Self {
            frames: Mutex::new(segment),
        })
    }
    fn pop(&self) -> anyhow::Result<Frame> {
        self.frames
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| Exhausted("trajectory ended mid-loop").into())
    }
    pub(super) fn recorded_retry(&self) -> Option<String> {
        let mut q = self.frames.lock().unwrap();
        if matches!(q.front(), Some(Frame::RetryOrCancel { .. })) {
            if let Some(Frame::RetryOrCancel { reason, .. }) = q.pop_front() {
                return Some(reason);
            }
        }
        None
    }
    /// Peek; the shared tool loop verifies and consumes this frame after guards, before re-dispatch.
    pub(in crate::agent::execute) fn tool_result(&self, id: &str) -> anyhow::Result<(String, Option<bool>)> {
        match self.frames.lock().unwrap().front() {
            Some(Frame::ToolResult {
                tool_call_id,
                output: Value::String(body),
                error,
                ..
            }) if id == tool_call_id => Ok((body.clone(), error.is_some().then_some(true))),
            None => Err(Exhausted("missing tool result").into()),
            _ => Err(Diverged("tool result does not match call").into()),
        }
    }
}
#[async_trait::async_trait]
impl StreamLlmDispatch for ReplayStreamDispatch {
    fn provider_name(&self) -> &str {
        "replay"
    }
    async fn stream(&self, req: StreamRequest) -> anyhow::Result<EventStream> {
        let start = self.pop()?;
        if start != request(&req.request, start.ts_ms())? {
            return Err(Diverged("model request differs from recording").into());
        }
        let mut events = Vec::new();
        loop {
            events.push(Ok(match self.pop()? {
                Frame::TextDelta { text, .. } => StreamEvent::TextDelta(text),
                Frame::ReasoningDelta { text, .. } => StreamEvent::ReasoningDelta(text),
                Frame::ToolCallDelta {
                    tool_call_id: Some(id),
                    tool_name: Some(name),
                    input: Some(input),
                    ..
                } => StreamEvent::ToolCall { id, name, input },
                Frame::Usage {
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    total_cost,
                    ..
                } => StreamEvent::Usage {
                    input_tokens: input_tokens.into(),
                    output_tokens: output_tokens.into(),
                    cache_read_tokens: cache_read_tokens.into(),
                    cache_write_tokens: cache_write_tokens.into(),
                    cost_usd: Some(total_cost),
                },
                Frame::Finish { reason, error, .. } => {
                    let stop_reason = match reason.as_str() {
                        "end_turn" => StopReason::EndTurn,
                        "tool_use" => StopReason::ToolUse,
                        "max_tokens" => StopReason::MaxTokens,
                        _ => return Err(Diverged("invalid finish reason").into()),
                    };
                    events.push(Ok(StreamEvent::Finish {
                        stop_reason,
                        error,
                        raw_reason: Some(reason),
                    }));
                    break;
                }
                _ => return Err(Diverged("unexpected frame in model stream").into()),
            }));
        }
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

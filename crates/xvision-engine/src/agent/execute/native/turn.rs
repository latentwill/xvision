use super::*;
use crate::agent::{
    genai_dispatch::{StreamEvent, StreamRequest},
    llm::{ContentBlock, LlmDispatch, LlmRequest, StopReason},
    observability::{compute_prompt_hash, compute_response_hash, fresh_span_id},
    recovery::{classify, FailureClass},
    summarize,
};
use futures::StreamExt;

impl NativeRun {
    fn charge(&self, input: u64, output: u64) -> anyhow::Result<()> {
        let mut totals = self.totals.lock().unwrap();
        totals.0 = totals.0.saturating_add(input);
        totals.1 = totals.1.saturating_add(output);
        if totals.0 > self.token_limits.0 {
            return Err(NativeRuntimeError::BudgetExceeded("input_tokens").into());
        }
        if totals.1 > self.token_limits.1 {
            return Err(NativeRuntimeError::BudgetExceeded("output_tokens").into());
        }
        Ok(())
    }

    pub(in crate::agent::execute) async fn turn(
        self: &Arc<Self>,
        mut req: LlmRequest,
        catalog: Option<&Catalog>,
    ) -> anyhow::Result<LlmResponse> {
        let err = match self.complete(req.clone()).await {
            Ok(r) => return Ok(r),
            Err(e) => e,
        };
        if err.is::<NativeRuntimeError>() {
            return Err(err);
        }
        let cheap = catalog.and_then(summarize::pick_cheap_model);
        let reason = if let Some(replay) = &self.replay {
            // Consume a recorded recovery, never initiate a fresh retry on replay.
            match replay.recorded_retry().as_deref() {
                Some("context_overflow") if cheap.is_some() => "context_overflow",
                Some("transient_provider") => "transient_provider",
                Some(_) => return Err(NativeRuntimeError::ReplayDivergence("recovery policy changed").into()),
                None => return Err(err),
            }
        } else {
            let class = classify(&err);
            if matches!(class, FailureClass::ContextOverflow { .. }) && cheap.is_some() {
                "context_overflow"
            } else if transient(&err, &class) {
                "transient_provider"
            } else {
                return Err(err);
            }
        };
        if self.retried.swap(true, Ordering::Relaxed) {
            return Err(err);
        }
        self.control(reason).await;
        if let Some(obs) = &self.obs {
            obs.emit_recovery_attempt(&fresh_span_id(), self.outer_span.clone(), reason, 1)
                .await;
        }
        if reason == "context_overflow" {
            let summary =
                summarize::summarize_history(&req.messages, self.clone(), &cheap.unwrap().id).await?;
            req.messages = summarize::build_summarized_messages(&req.messages, &summary);
        }
        self.complete(req).await
    }
}
fn transient(err: &anyhow::Error, class: &FailureClass) -> bool {
    if matches!(
        class,
        FailureClass::ProviderTimeout | FailureClass::ProviderConnect
    ) {
        return true;
    }
    if let Some(e) = err.downcast_ref::<reqwest::Error>() {
        return e.is_connect()
            || e.is_timeout()
            || e.is_body()
            || e.status().is_some_and(|s| s.is_server_error());
    }
    let msg = format!("{err:#}").to_ascii_lowercase();
    msg.contains("stream closed without finish")
        || msg.contains("connection reset")
        || msg.contains("broken pipe")
        || msg.contains("unexpected eof")
        || msg.contains("error reading a body")
        || msg
            .split(|c: char| !c.is_ascii_digit())
            .any(|part| part.len() == 3 && part.starts_with('5'))
}

/// One metered, recorded and traced model call, including cheap-model summary calls.
#[async_trait::async_trait]
impl LlmDispatch for NativeRun {
    async fn complete(&self, req: LlmRequest) -> anyhow::Result<LlmResponse> {
        let first = self.first.swap(false, Ordering::Relaxed);
        let borrowed = first && self.outer_span.is_some();
        let span = if borrowed {
            self.outer_span.clone().unwrap()
        } else {
            fresh_span_id()
        };
        let provider = self.stream.provider_name();
        let mut guard = SpanGuard::new(self.obs.as_ref().filter(|_| !borrowed), &span, false);
        if let Some(obs) = self.obs.as_ref().filter(|_| !borrowed) {
            obs.emit_model_call_started(
                &span,
                self.outer_span.clone(),
                provider,
                &req.model,
                Some(&self.role),
                self.trace_name.as_deref(),
                self.trace_attrs.as_ref(),
            )
            .await;
        }
        self.record_request(&req).await?;
        let prompt = self.obs.as_ref().map(|_| req.clone());
        let mut resp = LlmResponse {
            content: vec![],
            stop_reason: StopReason::EndTurn,
            input_tokens: 0,
            output_tokens: 0,
        };
        let mut reasoning = String::new();
        let mut cost = None;
        let result: anyhow::Result<()> = async {
            let mut stream = self
                .stream
                .stream(StreamRequest {
                    request: req,
                    reasoning_effort: self.reasoning_effort.clone(),
                })
                .await?;
            while let Some(ev) = stream.next().await {
                let ev = ev?;
                // Finish is persisted below so transport errors without a Finish also get a boundary.
                if !matches!(ev, StreamEvent::Finish { .. }) {
                    self.record_event(&ev).await;
                }
                match ev {
                    StreamEvent::TextDelta(delta) => {
                        if let Some(obs) = &self.obs {
                            obs.emit_assistant_text_delta(&span, &delta).await;
                        }
                        match resp.content.last_mut() {
                            Some(ContentBlock::Text { text }) => text.push_str(&delta),
                            _ => resp.content.push(ContentBlock::Text { text: delta }),
                        }
                    }
                    StreamEvent::ReasoningDelta(delta) => reasoning.push_str(&delta),
                    StreamEvent::ThoughtSignature(_) => (),
                    StreamEvent::ToolCall { id, name, input } => {
                        resp.content.push(ContentBlock::ToolUse { id, name, input })
                    }
                    StreamEvent::Usage {
                        input_tokens,
                        output_tokens,
                        cost_usd,
                        ..
                    } => {
                        resp.input_tokens = resp
                            .input_tokens
                            .saturating_add(u32::try_from(input_tokens).unwrap_or(u32::MAX));
                        resp.output_tokens = resp
                            .output_tokens
                            .saturating_add(u32::try_from(output_tokens).unwrap_or(u32::MAX));
                        if let Some(c) = cost_usd {
                            *cost.get_or_insert(0.) += c;
                        }
                        self.charge(input_tokens, output_tokens)?;
                    }
                    StreamEvent::Finish {
                        stop_reason, error, ..
                    } => {
                        resp.stop_reason = stop_reason;
                        if let Some(error) = error {
                            anyhow::bail!("{error}");
                        }
                        return Ok(());
                    }
                }
            }
            anyhow::bail!("stream closed without finish")
        }
        .await;
        let error = result.as_ref().err().map(|e| format!("{e:#}"));
        self.record_event(&StreamEvent::Finish {
            stop_reason: resp.stop_reason,
            raw_reason: None,
            error: error.clone(),
        })
        .await;
        if let Some(e) = result
            .as_ref()
            .err()
            .and_then(|e| e.downcast_ref::<NativeRuntimeError>())
        {
            if matches!(e, NativeRuntimeError::BudgetExceeded(_)) {
                self.control(&e.to_string()).await;
            }
        }
        if let (Some(obs), Some(req)) = (&self.obs, prompt) {
            let text = resp.text();
            if reasoning.is_empty() {
                reasoning = strip_and_capture_think_blocks(&text).1.unwrap_or_default();
            }
            if !reasoning.is_empty() {
                obs.emit_model_reasoning(Some(span.clone()), &reasoning).await;
            }
            let body = if resp
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
            {
                serde_json::to_string(&resp.content)?
            } else {
                text
            };
            obs.emit_model_call_finished_with_payloads(
                &span,
                provider,
                &req.model,
                Some(resp.input_tokens),
                Some(resp.output_tokens),
                cost,
                compute_prompt_hash(&req),
                (!body.is_empty()).then(|| compute_response_hash(&body)),
                Some(&req),
                Some(&body),
            )
            .await;
            if !borrowed {
                match error.as_deref() {
                    Some(msg) => obs.emit_span_finished_error(&span, msg).await,
                    None => obs.emit_span_finished_ok(&span).await,
                }
            }
        }
        guard.disarm();
        result.map(|_| resp)
    }
}

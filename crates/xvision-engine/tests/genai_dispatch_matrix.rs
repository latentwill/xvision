use futures::TryStreamExt;
use serde_json::{json, Value};
use wiremock::{
    matchers::{header, method, path},
    Mock, MockServer, ResponseTemplate,
};
use xvision_core::config::{ProviderEntry, ProviderKind};
use xvision_engine::agent::{
    genai_dispatch::{
        collect_stream_to_llm_response, GenaiStreamDispatch, ScriptedStreamDispatch, StreamEvent,
        StreamLlmDispatch, StreamRequest,
    },
    llm::{
        CacheControlMode, ContentBlock, LlmDispatch, LlmRequest, Message, ResponseSchema, StopReason,
        ToolDefinition,
    },
};

fn dispatch(kind: ProviderKind, base_url: String, key: Option<&str>) -> GenaiStreamDispatch {
    GenaiStreamDispatch::new(
        &ProviderEntry {
            name: "matrix".into(),
            kind,
            base_url,
            api_key_env: "UNUSED_DISPATCH_MATRIX_KEY".into(),
            enabled_models: vec![],
        },
        key,
    )
    .unwrap()
}

fn request() -> LlmRequest {
    let schema = json!({"type":"object", "properties":{"action":{"type":"string"}}, "required":["action"]});
    LlmRequest {
        model: "proxy/model".into(),
        system_prompt: "Follow the rules.".into(),
        messages: vec![
            Message::user_text("stable prefix"),
            Message {
                role: "assistant".into(),
                content: vec![ContentBlock::ToolUse {
                    id: "prev".into(),
                    name: "quote".into(),
                    input: json!({"symbol":"A"}),
                }],
            },
            Message {
                role: "user".into(),
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "prev".into(),
                    content: "missing symbol".into(),
                    is_error: Some(true),
                }],
            },
        ],
        tools: vec![ToolDefinition {
            name: "submit_decision".into(),
            description: "Record the action".into(),
            input_schema: schema.clone(),
        }],
        max_tokens: Some(2048),
        temperature: Some(0.25),
        force_json: false,
        response_schema: Some(ResponseSchema {
            name: "decision".into(),
            schema,
        }),
        cache_control: Some(CacheControlMode::Ephemeral),
    }
}

fn sse(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}
fn finish(stop_reason: StopReason, raw: &str) -> StreamEvent {
    StreamEvent::Finish {
        stop_reason,
        raw_reason: Some(raw.into()),
        error: None,
    }
}
fn call() -> StreamEvent {
    StreamEvent::ToolCall {
        id: "c1".into(),
        name: "submit_decision".into(),
        input: json!({"action":"hold"}),
    }
}
fn usage(
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
) -> StreamEvent {
    StreamEvent::Usage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        cost_usd: None,
    }
}

#[tokio::test]
async fn anthropic_signed_thinking_tools_usage_and_cache_breakpoints() {
    let server = MockServer::start().await;
    let frames = [
        json!({"type":"message_start","message":{"usage":{"input_tokens":11,"output_tokens":1,"cache_read_input_tokens":3,"cache_creation_input_tokens":5}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"consider"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"signed-data"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"answer"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","name":"submit_decision","id":"c1","input":{}}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"action\":"}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"hold\"}"}}),
        json!({"type":"content_block_stop","index":2}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":7}}),
        json!({"type":"message_stop"}),
    ];
    let body = frames
        .iter()
        .map(|frame| format!("event: {}\ndata: {frame}\n\n", frame["type"].as_str().unwrap()))
        .collect();
    Mock::given(method("POST"))
        .and(path("/bridge/v1/messages"))
        .and(header("x-api-key", "anth-key"))
        .respond_with(sse(body))
        .expect(1)
        .mount(&server)
        .await;
    let d = dispatch(
        ProviderKind::Anthropic,
        format!("{}/bridge/v1//", server.uri()),
        Some("anth-key"),
    );
    let mut req = request();
    req.model = "claude-sonnet-4-5".into();
    req.max_tokens = Some(16000);
    let events: Vec<_> = d
        .stream(StreamRequest {
            request: req,
            reasoning_effort: Some("low".into()),
        })
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(
        events,
        [
            StreamEvent::ReasoningDelta("consider".into()),
            StreamEvent::ThoughtSignature("signed-data".into()),
            StreamEvent::TextDelta("answer".into()),
            call(),
            usage(19, 7, 3, 5),
            finish(StopReason::ToolUse, "tool_use")
        ]
    );
    let body: Value = server.received_requests().await.unwrap()[0].body_json().unwrap();
    assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
    assert!(body["system"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Schema `decision`"));
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(body["tools"][0]["name"], "submit_decision");
    assert_eq!(body["thinking"]["type"], "enabled");
    assert_eq!(body["max_tokens"], 16000);
}

fn openai_stream(frames: &[Value]) -> ResponseTemplate {
    let mut body: String = frames.iter().map(|frame| format!("data: {frame}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    sse(body)
}

#[tokio::test]
async fn custom_proxy_preserves_tool_history_and_assembles_arguments_once() {
    let server = MockServer::start().await;
    let response = openai_stream(&[
        json!({"choices":[{"index":0,"delta":{"reasoning_content":"consider"}}]}),
        json!({"choices":[{"index":0,"delta":{"content":"answer"}}]}),
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"submit_decision","arguments":"{\"action\":"}}]}}]}),
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"hold\"}"}}]},"finish_reason":"tool_calls"}]}),
        json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":8,"prompt_tokens_details":{"cached_tokens":4}}}),
    ]);
    Mock::given(method("POST"))
        .and(path("/9router/api/chat/completions"))
        .and(header("Authorization", "Bearer proxy-key"))
        .respond_with(response)
        .expect(1)
        .mount(&server)
        .await;
    let d = dispatch(
        ProviderKind::OpenaiCompat,
        format!("{}/9router/api", server.uri()),
        Some("proxy-key"),
    );
    let events: Vec<_> = d
        .stream(request().into())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(
        events,
        [
            StreamEvent::ReasoningDelta("consider".into()),
            StreamEvent::TextDelta("answer".into()),
            call(),
            usage(12, 8, 4, 0),
            finish(StopReason::ToolUse, "tool_calls")
        ]
    );
    let body: Value = server.received_requests().await.unwrap()[0].body_json().unwrap();
    assert_eq!(body["model"], "proxy/model");
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert_eq!(body["temperature"], 0.25);
    assert_eq!(body["max_tokens"], 2048);
    assert_eq!(body["response_format"]["json_schema"]["name"], "decision");
    assert_eq!(
        body["tools"][0]["function"]["parameters"]["required"],
        json!(["action"])
    );
    assert_eq!(body["messages"][2]["tool_calls"][0]["function"]["name"], "quote");
    assert_eq!(body["messages"][3]["tool_call_id"], "prev");
    assert!(body["messages"][3]["content"]
        .as_str()
        .unwrap()
        .contains("[is_error: true]"));
}

#[tokio::test]
async fn local_keyless_streams_preserve_json_mode_and_token_limit_finish() {
    let server = MockServer::start().await;
    let response = openai_stream(&[
        json!({"choices":[{"index":0,"delta":{"content":"partial"},"finish_reason":"length"}]}),
    ]);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(response)
        .expect(2)
        .mount(&server)
        .await;
    for (kind, suffix, key) in [
        (ProviderKind::Ollama, "", None),
        (ProviderKind::Vllm, "/v1/", Some("")),
    ] {
        let d = dispatch(kind, format!("{}{suffix}", server.uri()), key);
        let mut req = request();
        req.response_schema = None;
        req.force_json = true;
        let response = d.complete(req).await.unwrap();
        assert_eq!(response.text(), "partial");
        assert_eq!(response.stop_reason, StopReason::MaxTokens);
    }
    for req in server.received_requests().await.unwrap() {
        assert!(
            !req.headers.contains_key("authorization"),
            "anonymous endpoints must not receive a Bearer header"
        );
        assert_eq!(
            req.body_json::<Value>().unwrap()["response_format"],
            json!({"type":"json_object"})
        );
    }
}

#[tokio::test]
async fn provider_http_errors_retain_status_and_context() {
    for status in [429, 500] {
        let server = MockServer::start().await;
        Mock::given(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"error":{"message":"provider unavailable"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let d = dispatch(ProviderKind::OpenaiCompat, server.uri(), Some("key"));
        let err = format!("{:#}", d.complete(request()).await.unwrap_err());
        assert!(
            err.contains(&status.to_string()) && err.contains("matrix"),
            "{err}"
        );
    }
}

#[tokio::test]
async fn scripted_turns_project_only_visible_blocks_and_reject_incomplete_streams() {
    let d = ScriptedStreamDispatch::new(vec![
        vec![
            StreamEvent::ReasoningDelta("hidden".into()),
            StreamEvent::TextDelta("a".into()),
            StreamEvent::TextDelta("b".into()),
            call(),
            usage(10, 5, 3, 0),
            finish(StopReason::ToolUse, "tool_calls"),
        ],
        vec![finish(StopReason::EndTurn, "stop")],
        vec![StreamEvent::TextDelta("unfinished".into())],
    ]);
    let first = collect_stream_to_llm_response(d.stream(request().into()).await.unwrap())
        .await
        .unwrap();
    assert_eq!(first.text(), "ab");
    assert_eq!(
        first.tool_uses(),
        [("c1", "submit_decision", &json!({"action":"hold"}))]
    );
    assert_eq!((first.input_tokens, first.output_tokens), (10, 5));
    assert_eq!(
        collect_stream_to_llm_response(d.stream(request().into()).await.unwrap())
            .await
            .unwrap()
            .stop_reason,
        StopReason::EndTurn
    );
    assert!(
        collect_stream_to_llm_response(d.stream(request().into()).await.unwrap())
            .await
            .is_err()
    );
    assert!(d.stream(request().into()).await.is_err());
}

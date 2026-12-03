//! A per-test OpenAI-compatible provider. Requests never leave loopback.
use serde_json::json;
use std::path::Path;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

pub const TRADER_PROMPT: &str = "Use the supplied OHLCV context, risk limits, and scenario metadata to produce a trading decision for the current asset. Explain position sizing and invalidation before choosing an action. Return a structured decision with action, conviction, and justification.";

pub async fn install(home: &Path, name: &str, models: &[&str]) -> MockServer {
    // Even with a local model, eval looks up reference pricing on a cache miss.
    let pricing =
        xvision_core::providers::Catalog::new("openrouter", "https://openrouter.ai/api/v1/models", vec![]);
    xvision_engine::providers::save_cached_catalog(home, &pricing)
        .await
        .unwrap();
    let server = MockServer::start().await;
    let url = server.uri();
    let decision = json!({"action":"hold", "conviction":0.5, "justification":"local fixture"});
    let chunk =
        json!({"choices":[{"index":0,"delta":{"content":decision.to_string()},"finish_reason":"stop"}]});
    let usage = json!({"choices":[], "usage":{"prompt_tokens":11,"completion_tokens":7}});
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("data: {chunk}\n\ndata: {usage}\n\ndata: [DONE]\n\n"),
            "text/event-stream",
        ))
        .mount(&server)
        .await;
    let config = home.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let models = serde_json::to_string(models).unwrap();
    std::fs::write(
        config.join("default.toml"),
        format!(
            r#"[runtime]
mode = "backtest"
executor = "alpaca"
random_seed = 42

[[providers]]
name = "{name}"
kind = "openai-compat"
base_url = "{url}/v1"
api_key_env = "XVN_TEST_NATIVE_PROVIDER_KEY"
enabled_models = {models}

[trader]
model_path = "models/x.gguf"
temperature = 0.0
forward_paper_temperature = 0.4
max_tokens = 512
[trader.vectors]
enabled = false
config = "off"

[backtest]
step = 24
horizon = 16
bootstrap_resamples = 1000
bootstrap_block_size = 8

[paths]
data_root = "data"
vectors = "data/vectors"
probes = "data/probes"
sqlite_url = "sqlite://x.db"
"#
        ),
    )
    .unwrap();
    let secrets = home.join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    std::fs::write(
        secrets.join("providers.toml"),
        format!(
            r#"[provider.{name}]
env_var = "XVN_TEST_NATIVE_PROVIDER_KEY"
api_key = "fixture"
"#
        ),
    )
    .unwrap();
    server
}

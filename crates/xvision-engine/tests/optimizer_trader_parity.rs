//! Optimizer trader runtime attachment.
use xvision_core::config::{AgentRuntime, ProviderEntry, ProviderKind};
use xvision_engine::agent::dispatch_capability::NativeDispatchCtx;
use xvision_engine::eval::executor::backtest::Executor;

fn anthropic_entry() -> ProviderEntry {
    ProviderEntry {
        name: "anthropic".into(),
        kind: ProviderKind::Anthropic,
        base_url: String::new(),
        api_key_env: "K".into(),
        enabled_models: vec!["claude-sonnet-4-6".into()],
    }
}

#[test]
fn executor_runtime_attachment() {
    assert!(!Executor::new().native_is_wired());
    let ctx = NativeDispatchCtx::new(
        anthropic_entry(),
        None,
        xvision_engine::eval::run::RunMode::Backtest,
    );
    let executor = Executor::new().with_native_runtime(AgentRuntime::Native, Some(ctx));

    assert!(
        executor.native_is_wired(),
        "Executor with a NativeDispatchCtx must report native_is_wired() == true"
    );
}

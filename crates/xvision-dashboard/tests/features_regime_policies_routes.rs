//! HTTP integration tests for Feature Flags, 5-Component Regime Router,
//! and Strategy Exit/Execution Policy routes.

use axum::http::StatusCode;
use axum_test::TestServer;
use chrono::{Duration, Utc};
use tempfile::TempDir;
use xvision_dashboard::server::build_router;
use xvision_dashboard::AppState;

async fn boot() -> (TestServer, TempDir) {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("default.toml"),
        r#"[runtime]
mode = "backtest"
executor = "alpaca"
random_seed = 42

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
bootstrap_resamples = 100
bootstrap_block_size = 8

[paths]
data_root = "data"
vectors = "data/vectors"
probes = "data/probes"
sqlite_url = "sqlite://x.db"

[features]
regime_router = true
decoupled_exit_engine = true
execution_policy = true
"#,
    )
    .unwrap();
    let state = AppState::new(tmp.path().to_path_buf())
        .await
        .expect("init dashboard state");
    let server = TestServer::new(build_router(state)).unwrap();
    (server, tmp)
}

async fn create_strategy(server: &TestServer) -> String {
    let resp = server
        .post("/api/strategies")
        .json(&serde_json::json!({ "name": "PolicyTestStrat", "creator": "@test" }))
        .await;
    resp.assert_status(StatusCode::CREATED);
    resp.json::<serde_json::Value>()["id"]
        .as_str()
        .expect("id")
        .to_string()
}

#[tokio::test]
async fn feature_flags_get_and_put_roundtrip() {
    let (server, _tmp) = boot().await;

    let get_resp = server.get("/api/settings/features").await;
    get_resp.assert_status_ok();
    let body: serde_json::Value = get_resp.json();
    assert_eq!(body["flags"]["regime_router"], true);
    assert_eq!(body["flags"]["decoupled_exit_engine"], true);
    assert_eq!(body["flags"]["execution_policy"], true);

    let put_resp = server
        .put("/api/settings/features")
        .json(&serde_json::json!({
            "regime_router": false,
            "execution_policy": false
        }))
        .await;
    put_resp.assert_status_ok();
    let updated: serde_json::Value = put_resp.json();
    assert_eq!(updated["flags"]["regime_router"], false);
    assert_eq!(updated["flags"]["decoupled_exit_engine"], true);
    assert_eq!(updated["flags"]["execution_policy"], false);

    // Re-enable regime_router for subsequent tests if needed.
    let restore = server
        .put("/api/settings/features")
        .json(&serde_json::json!({ "regime_router": true, "execution_policy": true }))
        .await;
    restore.assert_status_ok();
}

#[tokio::test]
async fn regime_router_get_put_and_evaluate_inline_bars() {
    let (server, _tmp) = boot().await;
    let strat_id = create_strategy(&server).await;

    let get_resp = server.get("/api/regime-router").await;
    get_resp.assert_status_ok();
    let mut cfg = get_resp.json::<serde_json::Value>()["config"].clone();
    assert_eq!(cfg["routes"].as_array().unwrap().len(), 4);

    // Assign created strategy to "crash" and "trend"
    for route in cfg["routes"].as_array_mut().unwrap() {
        if route["regime"] == "trend" || route["regime"] == "crash" {
            route["strategy_id"] = serde_json::json!(strat_id);
        }
    }
    cfg["classifier"]["adx_period"] = serde_json::json!(5);
    cfg["classifier"]["vol_window"] = serde_json::json!(5);
    cfg["classifier"]["vol_percentile_window"] = serde_json::json!(15);
    cfg["classifier"]["htf_aggregation_bars"] = serde_json::json!(2);
    cfg["classifier"]["htf_slope_lookback"] = serde_json::json!(4);

    let put_resp = server.put("/api/regime-router").json(&cfg).await;
    put_resp.assert_status_ok();

    let start = Utc::now();
    let mut bars = Vec::new();
    for i in 0..30 {
        let close = if i < 20 {
            100.0 + (i as f64) * 1.5
        } else {
            130.0 * (1.0 - ((i - 19) as f64) * 0.03)
        };
        bars.push(serde_json::json!({
            "timestamp": (start + Duration::hours(i as i64)).to_rfc3339(),
            "open": close,
            "high": close + 0.5,
            "low": close - 0.5,
            "close": close,
            "volume": 1000.0
        }));
    }

    let eval_resp = server
        .post("/api/regime-router/evaluate")
        .json(&serde_json::json!({
            "capital_usd": 10000.0,
            "bars": bars
        }))
        .await;
    eval_resp.assert_status_ok();
    let report: serde_json::Value = eval_resp.json();
    assert_eq!(report["bars_evaluated"], 30);
    assert_eq!(report["current"]["active_regime"], "crash");
    assert_eq!(report["allocation"]["active_strategy_id"], strat_id);

    // Disable regime_router feature flag -> evaluate must return 409 Conflict
    let disable_resp = server
        .put("/api/settings/features")
        .json(&serde_json::json!({ "regime_router": false }))
        .await;
    disable_resp.assert_status_ok();

    let blocked = server
        .post("/api/regime-router/evaluate")
        .json(&serde_json::json!({ "capital_usd": 10000.0, "bars": bars }))
        .await;
    blocked.assert_status(StatusCode::CONFLICT);
}

#[tokio::test]
async fn strategy_exit_and_execution_policy_roundtrip() {
    let (server, _tmp) = boot().await;
    let id = create_strategy(&server).await;

    let exit_resp = server
        .put(&format!("/api/strategy/{id}/exit-policy"))
        .json(&serde_json::json!({
            "enabled": true,
            "atr_trailing_stop": {
                "enabled": true,
                "atr_period": 14,
                "atr_multiplier": 2.2,
                "use_current_atr": true
            },
            "vol_adjusted_time_exit": {
                "enabled": true,
                "base_bars": 24,
                "min_bars": 6,
                "max_bars": 60,
                "reference_vol_pct": 1.0,
                "vol_scale_strength": 0.75
            },
            "partial_tp_legs": [
                {
                    "label": "TP1",
                    "target_atr_mult": 1.5,
                    "close_fraction": 0.5,
                    "move_sl_to_breakeven": true
                }
            ],
            "hard_stop_loss_pct": 2.5
        }))
        .await;
    exit_resp.assert_status_ok();
    let after_exit: serde_json::Value = exit_resp.json();
    assert_eq!(after_exit["exit_policy"]["enabled"], true);
    assert_eq!(
        after_exit["exit_policy"]["partial_tp_legs"][0]["label"],
        "TP1"
    );

    let exec_resp = server
        .put(&format!("/api/strategy/{id}/execution-policy"))
        .json(&serde_json::json!({
            "enabled": true,
            "mode": "auto",
            "max_spread_bps_for_taker": 6.0,
            "min_spread_bps_for_maker": 3.0,
            "maker_price_offset_bps": 1.5,
            "maker_timeout_secs": 15,
            "fallback_to_taker": true,
            "post_only": true,
            "entry_urgency": "normal",
            "tp_urgency": "low",
            "sl_urgency": "high"
        }))
        .await;
    exec_resp.assert_status_ok();
    let after_exec: serde_json::Value = exec_resp.json();
    assert_eq!(after_exec["execution_policy"]["mode"], "auto");
    assert_eq!(after_exec["execution_policy"]["post_only"], true);

    let del_exit = server
        .delete(&format!("/api/strategy/{id}/exit-policy"))
        .await;
    del_exit.assert_status_ok();
    assert!(del_exit.json::<serde_json::Value>()["exit_policy"].is_null());

    let del_exec = server
        .delete(&format!("/api/strategy/{id}/execution-policy"))
        .await;
    del_exec.assert_status_ok();
    assert!(del_exec.json::<serde_json::Value>()["execution_policy"].is_null());
}

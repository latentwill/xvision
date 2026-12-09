//! CLI integration tests for `xvn features`, `xvn regime-router`, and
//! `xvn strategy set-exit-policy` / `set-execution-policy`.

use std::process::Command;
use tempfile::TempDir;

fn xvn() -> Command {
    Command::new(env!("CARGO_BIN_EXE_xvn"))
}

fn setup_home() -> TempDir {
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
    tmp
}

#[test]
fn cli_features_list_get_set() {
    let tmp = setup_home();
    let home = tmp.path();

    let out = xvn()
        .env("XVN_HOME", home)
        .args(["features", "list", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["flags"]["regime_router"], true);

    let set_out = xvn()
        .env("XVN_HOME", home)
        .args(["features", "set", "execution_policy", "false", "--json"])
        .output()
        .unwrap();
    assert!(
        set_out.status.success(),
        "{}",
        String::from_utf8_lossy(&set_out.stderr)
    );
    let updated: serde_json::Value = serde_json::from_slice(&set_out.stdout).unwrap();
    assert_eq!(updated["flags"]["execution_policy"], false);

    let get_out = xvn()
        .env("XVN_HOME", home)
        .args(["features", "get", "execution_policy", "--json"])
        .output()
        .unwrap();
    assert!(get_out.status.success());
    let got: serde_json::Value = serde_json::from_slice(&get_out.stdout).unwrap();
    assert_eq!(got["effective"], false);
}

#[test]
fn cli_regime_router_show_and_set_route() {
    let tmp = setup_home();
    let home = tmp.path();

    let out = xvn()
        .env("XVN_HOME", home)
        .args(["regime-router", "show", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["feature_enabled"], true);
    assert_eq!(v["config"]["routes"].as_array().unwrap().len(), 4);

    let set_out = xvn()
        .env("XVN_HOME", home)
        .args([
            "regime-router",
            "set-route",
            "trend",
            "--strategy",
            "donchian-1h",
            "--weight",
            "0.75",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        set_out.status.success(),
        "{}",
        String::from_utf8_lossy(&set_out.stderr)
    );
    let updated: serde_json::Value = serde_json::from_slice(&set_out.stdout).unwrap();
    let trend = updated["config"]["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["regime"] == "trend")
        .unwrap();
    assert_eq!(trend["strategy_id"], "donchian-1h");
    assert_eq!(trend["target_weight"], 0.75);
}

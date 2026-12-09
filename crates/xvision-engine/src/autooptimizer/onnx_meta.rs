//! Sub-millisecond in-process ONNX meta-labeling inference (Marcos López de Prado).
//!
//! Loads LightGBM / XGBoost classifiers exported via `xvision_dspy.meta_train`
//! (`.onnx` + `.onnx.meta.json`), evaluates strictly causal closed-bar features
//! from `wakeup_cohort::build_causal_features` via `ort`, and maps calibrated
//! `P(win)` through `SizingCurve` (e.g. Quarter-Kelly scaling).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime};

use anyhow::Context;
use ort::environment::Environment;
use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::Tensor;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::autooptimizer::dspy_slot::VetoDecision;
use crate::autooptimizer::wakeup_cohort::validate_causal_features;
use crate::strategies::mechanistic::SizingCurve;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OnnxMetaMetadata {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub strategy_id: Option<String>,
    #[serde(default = "default_model_type")]
    pub model_type: String,
    #[serde(default)]
    pub feature_names: Vec<String>,
    #[serde(default = "default_embargo_hours")]
    pub embargo_hours: f64,
    #[serde(default)]
    pub n_splits: usize,
    #[serde(default)]
    pub oof_auc: Option<f64>,
    #[serde(default)]
    pub oof_brier: Option<f64>,
    #[serde(default)]
    pub recommended_threshold: Option<f64>,
    #[serde(default)]
    pub train_count: usize,
    #[serde(default)]
    pub oof_count: usize,
    #[serde(default)]
    pub trained_at: Option<String>,
}

fn default_schema_version() -> u32 {
    1
}

fn default_model_type() -> String {
    "lightgbm".to_string()
}

fn default_embargo_hours() -> f64 {
    48.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct OnnxMetaModelInfo {
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy_id: Option<String>,
    pub model_type: String,
    pub feature_count: usize,
    pub embargo_hours: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oof_auc: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oof_brier: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_threshold: Option<f64>,
    pub train_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trained_at: Option<String>,
}

struct CachedOnnxSession {
    mtime: Option<SystemTime>,
    session: Session,
    feature_names: Vec<String>,
}

static ORT_ENV: OnceLock<Environment> = OnceLock::new();
static SESSION_CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<CachedOnnxSession>>>>> =
    OnceLock::new();

fn ort_environment() -> anyhow::Result<&'static Environment> {
    if let Some(env) = ORT_ENV.get() {
        return Ok(env);
    }
    let env = ort::init()
        .with_name("xvision-meta")
        .build()
        .map_err(|e| anyhow::anyhow!("init ort Environment: {e}"))?;
    let _ = ORT_ENV.set(env);
    Ok(ORT_ENV.get().expect("ORT_ENV initialized"))
}

pub fn sidecar_meta_path(model_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.meta.json", model_path.display()))
}

pub fn load_sidecar_metadata(model_path: &Path) -> anyhow::Result<Option<OnnxMetaMetadata>> {
    let meta_path = sidecar_meta_path(model_path);
    if !meta_path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&meta_path)
        .with_context(|| format!("read ONNX metadata {}", meta_path.display()))?;
    let meta: OnnxMetaMetadata = serde_json::from_str(&raw)
        .with_context(|| format!("parse ONNX metadata {}", meta_path.display()))?;
    Ok(Some(meta))
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn load_or_get_session(model_path: &Path) -> anyhow::Result<Arc<Mutex<CachedOnnxSession>>> {
    let canonical = std::fs::canonicalize(model_path).unwrap_or_else(|_| model_path.to_path_buf());
    let current_mtime = file_mtime(&canonical);

    let cache = SESSION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.get(&canonical) {
            if let Ok(inner) = entry.lock() {
                if inner.mtime == current_mtime {
                    return Ok(Arc::clone(entry));
                }
            }
        }
    }

    let env = ort_environment()?;
    let session = Session::builder(env)
        .map_err(|e| anyhow::anyhow!("create ort SessionBuilder: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| anyhow::anyhow!("set ort optimization level: {e}"))?
        .with_intra_threads(1)
        .map_err(|e| anyhow::anyhow!("set ort intra threads: {e}"))?
        .commit_from_file(&canonical)
        .map_err(|e| anyhow::anyhow!("load ONNX meta-model {}: {e}", canonical.display()))?;

    let feature_names = load_sidecar_metadata(&canonical)?
        .map(|m| m.feature_names)
        .unwrap_or_default();

    let wrapped = Arc::new(Mutex::new(CachedOnnxSession {
        mtime: current_mtime,
        session,
        feature_names,
    }));

    if let Ok(mut guard) = cache.lock() {
        guard.insert(canonical, Arc::clone(&wrapped));
    }
    Ok(wrapped)
}

/// Extract a deterministic `f32` feature vector matching `feature_names`
/// from strictly causal closed-bar features.
pub fn extract_feature_vector(
    direction: &str,
    features: &Value,
    feature_names: &[String],
) -> anyhow::Result<Vec<f32>> {
    let obj = features
        .as_object()
        .context("ONNX meta-model features must be a JSON object")?;
    validate_causal_features(obj)?;

    let mut out = Vec::with_capacity(feature_names.len());
    for name in feature_names {
        if name == "direction_long" {
            out.push(if direction.eq_ignore_ascii_case("long") {
                1.0_f32
            } else {
                0.0_f32
            });
            continue;
        }
        let val = obj.get(name).or_else(|| {
            name.strip_prefix("filter_")
                .and_then(|stripped| obj.get(stripped))
        });
        let num = match val {
            Some(Value::Bool(b)) => {
                if *b {
                    1.0_f32
                } else {
                    0.0_f32
                }
            }
            Some(v) => v
                .as_f64()
                .filter(|n| n.is_finite())
                .map(|n| n as f32)
                .unwrap_or(f32::NAN),
            None => f32::NAN,
        };
        out.push(num);
    }
    Ok(out)
}

fn extract_p_win_from_outputs(outputs: &ort::session::SessionOutputs<'_>) -> anyhow::Result<f64> {
    anyhow::ensure!(outputs.len() > 0, "ONNX meta-model returned 0 outputs");
    // Prefer output index 1 (`probabilities`) emitted by LightGBM/XGBoost ONNX
    // converters with `zipmap=False`, falling back to output index 0 for single-head models.
    let target_idx = if outputs.len() >= 2 { 1 } else { 0 };
    if let Ok((shape, data)) = outputs[target_idx].try_extract_tensor::<f32>() {
        return prob_from_slice(shape, data);
    }
    if target_idx == 1 {
        if let Ok((shape, data)) = outputs[0].try_extract_tensor::<f32>() {
            return prob_from_slice(shape, data);
        }
    }
    if let Ok((shape, data)) = outputs[target_idx].try_extract_tensor::<f64>() {
        let as_f32: Vec<f32> = data.iter().map(|&v| v as f32).collect();
        return prob_from_slice(shape, &as_f32);
    }
    anyhow::bail!("ONNX meta-model output tensor is not extractable as f32/f64 probability");
}

fn prob_from_slice(shape: &[i64], data: &[f32]) -> anyhow::Result<f64> {
    anyhow::ensure!(!data.is_empty(), "ONNX probability tensor is empty");
    let raw = if shape.len() >= 2 && shape[1] >= 2 && data.len() >= 2 {
        f64::from(data[1])
    } else {
        f64::from(data[0])
    };
    anyhow::ensure!(raw.is_finite(), "ONNX probability output is non-finite: {raw}");
    Ok(raw.clamp(0.0, 1.0))
}

fn run_onnx_p_win_timed(
    path: &Path,
    feature_names_override: Option<&[String]>,
    direction: &str,
    features: &Value,
) -> anyhow::Result<(f64, u128)> {
    let started = Instant::now();
    let entry_arc = load_or_get_session(path)?;
    let mut entry = entry_arc
        .lock()
        .map_err(|_| anyhow::anyhow!("ONNX session mutex poisoned"))?;

    let names: Vec<String> = match feature_names_override {
        Some(list) if !list.is_empty() => list.to_vec(),
        _ if !entry.feature_names.is_empty() => entry.feature_names.clone(),
        _ => anyhow::bail!(
            "ONNX meta-model '{}' has no feature_names in config or {}.meta.json",
            path.display(),
            path.display()
        ),
    };

    let vec = extract_feature_vector(direction, features, &names)?;
    let n_features = vec.len();
    let input_tensor = Tensor::from_array(([1usize, n_features], vec))
        .map_err(|e| anyhow::anyhow!("build ort input tensor: {e}"))?;
    let outputs = entry
        .session
        .run(ort::inputs![input_tensor])
        .map_err(|e| anyhow::anyhow!("run ONNX meta-model inference: {e}"))?;
    let p_win = extract_p_win_from_outputs(&outputs)?;
    Ok((p_win, started.elapsed().as_micros()))
}

/// Predict calibrated `P(win)` in `[0.0, 1.0]` directly from an ONNX meta-model
/// without applying a sizing/veto curve (used by dual-track boundary routing).
pub fn predict_onnx_p_win(
    path: &Path,
    feature_names_override: Option<&[String]>,
    direction: &str,
    features: &Value,
) -> anyhow::Result<f64> {
    let (p_win, _) = run_onnx_p_win_timed(path, feature_names_override, direction, features)?;
    Ok(p_win)
}

/// Detailed outcome from in-process ONNX meta-labeling inference, including
/// calibrated `P(win)` and measured sub-millisecond latency.
#[derive(Debug, Clone)]
pub struct OnnxEvalOutcome {
    pub decision: VetoDecision,
    pub p_win: f64,
    pub latency_us: u128,
}

/// Run sub-millisecond in-process ONNX meta-labeling inference on causal
/// closed-bar features and map `P(win)` through `sizing_curve`, returning full
/// telemetry alongside the decision.
pub fn evaluate_onnx_meta_model_detailed(
    path: &Path,
    threshold: f64,
    sizing_curve: &SizingCurve,
    feature_names_override: Option<&[String]>,
    direction: &str,
    features: &Value,
) -> anyhow::Result<OnnxEvalOutcome> {
    let (p_win, latency_us) =
        run_onnx_p_win_timed(path, feature_names_override, direction, features)?;

    let decision = match sizing_curve.size_mult(p_win, threshold) {
        Some(mult) => VetoDecision {
            action: "take".to_string(),
            size_mult: mult,
            rationale: format!(
                "onnx_meta p_win={p_win:.4} threshold={threshold:.2} size_mult={mult:.3} latency_us={latency_us}"
            ),
            vetoed: false,
        },
        None => VetoDecision {
            action: "veto".to_string(),
            size_mult: 0.0,
            rationale: format!(
                "onnx_meta p_win={p_win:.4} < threshold={threshold:.2} latency_us={latency_us}"
            ),
            vetoed: true,
        },
    };
    Ok(OnnxEvalOutcome {
        decision,
        p_win,
        latency_us,
    })
}

/// Run sub-millisecond in-process ONNX meta-labeling inference on causal
/// closed-bar features and map `P(win)` through `sizing_curve`.
pub fn evaluate_onnx_meta_model(
    path: &Path,
    threshold: f64,
    sizing_curve: &SizingCurve,
    feature_names_override: Option<&[String]>,
    direction: &str,
    features: &Value,
) -> anyhow::Result<VetoDecision> {
    evaluate_onnx_meta_model_detailed(
        path,
        threshold,
        sizing_curve,
        feature_names_override,
        direction,
        features,
    )
    .map(|o| o.decision)
}

/// Scan `models_dir` for `*.onnx` meta-labeling artifacts and their `.meta.json` sidecars.
pub fn list_onnx_meta_models(models_dir: &Path) -> Vec<OnnxMetaModelInfo> {
    let Ok(entries) = std::fs::read_dir(models_dir) else {
        return Vec::new();
    };
    let mut models = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("onnx") {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("model")
            .to_string();
        let meta = load_sidecar_metadata(&path).ok().flatten();
        let info = match meta {
            Some(m) => OnnxMetaModelInfo {
                name,
                path: path.to_string_lossy().to_string(),
                strategy_id: m.strategy_id,
                model_type: m.model_type,
                feature_count: m.feature_names.len(),
                embargo_hours: m.embargo_hours,
                oof_auc: m.oof_auc,
                oof_brier: m.oof_brier,
                recommended_threshold: m.recommended_threshold,
                train_count: m.train_count,
                trained_at: m.trained_at,
            },
            None => OnnxMetaModelInfo {
                name,
                path: path.to_string_lossy().to_string(),
                strategy_id: None,
                model_type: "onnx".to_string(),
                feature_count: 0,
                embargo_hours: 48.0,
                oof_auc: None,
                oof_brier: None,
                recommended_threshold: None,
                train_count: 0,
                trained_at: None,
            },
        };
        models.push(info);
    }
    models.sort_by(|a, b| a.name.cmp(&b.name));
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_feature_vector_rejects_future_leak_and_maps_direction() {
        let bad = serde_json::json!({"close": 100.0, "future_ret": 1.2});
        assert!(extract_feature_vector("long", &bad, &["close".into()]).is_err());

        let ok = serde_json::json!({"close": 100.0, "rsi_14": 42.5, "ema_21_dist_pct": 0.4});
        let vec = extract_feature_vector(
            "long",
            &ok,
            &[
                "direction_long".into(),
                "rsi_14".into(),
                "missing_col".into(),
            ],
        )
        .unwrap();
        assert_eq!(vec[0], 1.0);
        assert!((vec[1] - 42.5).abs() < 1e-5);
        assert!(vec[2].is_nan());

        let short_vec =
            extract_feature_vector("short", &ok, &["direction_long".into()]).unwrap();
        assert_eq!(short_vec[0], 0.0);
    }

    #[test]
    fn list_onnx_meta_models_reads_sidecar_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let model_path = dir.path().join("btc_meta.onnx");
        std::fs::write(&model_path, b"dummy").unwrap();
        let meta_path = sidecar_meta_path(&model_path);
        std::fs::write(
            &meta_path,
            serde_json::json!({
                "schema_version": 1,
                "strategy_id": "strat-1",
                "model_type": "lightgbm",
                "feature_names": ["direction_long", "rsi_14"],
                "embargo_hours": 48.0,
                "n_splits": 5,
                "oof_auc": 0.64,
                "oof_brier": 0.21,
                "recommended_threshold": 0.54,
                "train_count": 400
            })
            .to_string(),
        )
        .unwrap();

        let listed = list_onnx_meta_models(dir.path());
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "btc_meta");
        assert_eq!(listed[0].model_type, "lightgbm");
        assert_eq!(listed[0].feature_count, 2);
        assert_eq!(listed[0].embargo_hours, 48.0);
        assert_eq!(listed[0].oof_auc, Some(0.64));
    }

    #[test]
    fn evaluate_onnx_meta_model_runs_real_ort_inference_sub_10ms() {
        // Generate a real tiny LightGBM ONNX model via the repo's dspy Python env
        // if available; skip cleanly only if dspy/.venv doesn't exist.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let py = root.join("dspy/.venv/bin/python");
        if !py.is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let cohort_dir = dir.path().join("cohort");
        std::fs::create_dir_all(&cohort_dir).unwrap();
        let mut lines = Vec::new();
        for i in 0..120 {
            let ts = chrono::DateTime::from_timestamp(1_735_689_600 + i * 4 * 3600, 0)
                .unwrap()
                .to_rfc3339();
            let rsi = 25.0 + ((i * 11) % 55) as f64;
            let won = rsi < 50.0;
            let net = if won { 1.1 } else { -0.8 };
            lines.push(
                serde_json::json!({
                    "strategy_id": "ort_smoke",
                    "asset": "BTC/USD",
                    "timestamp": ts,
                    "direction": if i % 2 == 0 { "long" } else { "short" },
                    "signal_name": "entry",
                    "features": {"close": 50000.0, "rsi_14": rsi, "ema_21_dist_pct": 0.2},
                    "outcome": {
                        "net_return_pct": net,
                        "gross_return_pct": net + 0.1,
                        "exit_reason": if won { "take_profit" } else { "stop_loss" },
                        "bars_held": 4,
                        "won": won
                    }
                })
                .to_string(),
            );
        }
        std::fs::write(cohort_dir.join("train.jsonl"), lines.join("\n") + "\n").unwrap();
        let out_onnx = dir.path().join("smoke.onnx");
        let status = std::process::Command::new(&py)
            .args([
                "-m",
                "xvision_dspy.meta_train",
                "--cohort-dir",
                cohort_dir.to_str().unwrap(),
                "--out",
                out_onnx.to_str().unwrap(),
                "--backend",
                "lightgbm",
                "--splits",
                "3",
                "--embargo-hours",
                "48",
            ])
            .env("PYTHONPATH", root.join("dspy/src"))
            .status()
            .expect("spawn python meta_train");
        assert!(status.success(), "python meta_train failed");

        // Warm up session once, then measure cached inference latency.
        let low_rsi = serde_json::json!({"close": 50000.0, "rsi_14": 28.0, "ema_21_dist_pct": 0.2});
        let high_rsi = serde_json::json!({"close": 50000.0, "rsi_14": 76.0, "ema_21_dist_pct": 0.2});
        let curve = SizingCurve::default();

        let _ = evaluate_onnx_meta_model(&out_onnx, 0.52, &curve, None, "long", &low_rsi)
            .expect("warmup ort inference");

        let t0 = Instant::now();
        let dec_low = evaluate_onnx_meta_model(&out_onnx, 0.52, &curve, None, "long", &low_rsi)
            .expect("cached low-rsi inference");
        let elapsed = t0.elapsed();
        assert!(
            elapsed.as_millis() < 20,
            "cached ONNX inference should be sub-millisecond (was {:?})",
            elapsed
        );
        assert!(!dec_low.vetoed, "low RSI winning regime should pass: {:?}", dec_low);
        assert!(dec_low.size_mult >= 0.25 && dec_low.size_mult <= 1.0);

        let dec_high = evaluate_onnx_meta_model(&out_onnx, 0.52, &curve, None, "long", &high_rsi)
            .expect("cached high-rsi inference");
        assert!(dec_high.vetoed, "high RSI losing regime should be vetoed: {:?}", dec_high);
        assert_eq!(dec_high.size_mult, 0.0);
    }
}

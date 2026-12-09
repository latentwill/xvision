//! `xvn decision-model …` — configure, test, train, list, and attach fast
//! decision models (in-process sub-ms ONNX meta-labeling + local Google
//! Vertex AI via cloud-credit ADC/gcloud auth).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use xvision_core::config::{DecisionModelBackendKind, VertexAiDecisionConfig};
use xvision_engine::api::settings::decision_models::{
    self, TestVertexDecisionModelRequest, UpdateDecisionModelsRequest,
};
use xvision_engine::api::{Actor, ApiContext};
use xvision_engine::autooptimizer::onnx_meta::list_onnx_meta_models;
use xvision_engine::strategies::mechanistic::{SizingCurve, VetoBackend};
use xvision_engine::strategies::store::{strategy_store_dir, FilesystemStore, StrategyStore};
use xvision_engine::strategies::validate::validate_strategy;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[clap(rename_all = "kebab-case")]
pub enum BackendArg {
    OnnxMetaModel,
    VertexAi,
    DspyLlm,
}

impl From<BackendArg> for DecisionModelBackendKind {
    fn from(v: BackendArg) -> Self {
        match v {
            BackendArg::OnnxMetaModel => Self::OnnxMetaModel,
            BackendArg::VertexAi => Self::VertexAi,
            BackendArg::DspyLlm => Self::DspyLlm,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[clap(rename_all = "kebab-case")]
pub enum SizingCurveArg {
    QuarterKelly,
    Linear,
    Step,
}

impl SizingCurveArg {
    fn as_config_str(self) -> &'static str {
        match self {
            Self::QuarterKelly => "quarter_kelly",
            Self::Linear => "linear",
            Self::Step => "step",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[clap(rename_all = "kebab-case")]
pub enum MetaTrainBackend {
    Lightgbm,
    Xgboost,
}

impl MetaTrainBackend {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lightgbm => "lightgbm",
            Self::Xgboost => "xgboost",
        }
    }
}

#[derive(Args, Debug)]
pub struct DecisionModelCmd {
    #[command(subcommand)]
    action: DecisionModelAction,
}

#[derive(Subcommand, Debug)]
enum DecisionModelAction {
    /// Show fast decision model settings, Vertex AI auth status, and discovered ONNX models.
    Status {
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Configure fast decision model defaults and local Google Vertex AI settings.
    Configure {
        #[arg(long)]
        enable: bool,
        #[arg(long)]
        disable: bool,
        #[arg(long, value_enum)]
        backend: Option<BackendArg>,
        #[arg(long)]
        threshold: Option<f64>,
        #[arg(long, value_enum)]
        sizing_curve: Option<SizingCurveArg>,
        #[arg(long)]
        onnx_models_dir: Option<String>,
        #[arg(long)]
        vertex_project: Option<String>,
        #[arg(long)]
        vertex_location: Option<String>,
        #[arg(long)]
        vertex_account: Option<String>,
        #[arg(long)]
        vertex_model: Option<String>,
        /// Upsert a `vertex-ai` entry into `[[providers]]` so it appears in model pickers.
        #[arg(long)]
        register_provider: bool,
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Probe local Google Vertex AI using ADC/gcloud OAuth2 credentials (cloud credits).
    TestVertex {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        location: Option<String>,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// List `.onnx` meta-labeling models and their `.meta.json` metrics.
    ListModels {
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Train a LightGBM/XGBoost tabular meta-labeling model with 48h-embargo Purged Walk-Forward CV.
    Train {
        #[arg(long)]
        cohort_dir: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, value_enum, default_value_t = MetaTrainBackend::Lightgbm)]
        backend: MetaTrainBackend,
        #[arg(long, default_value_t = 48.0)]
        embargo_hours: f64,
        #[arg(long, default_value_t = 5)]
        splits: usize,
        #[arg(long)]
        cadence_minutes: Option<f64>,
        #[arg(long)]
        json: bool,
    },
    /// Attach an ONNX meta-labeling model to a mechanistic strategy's `veto_backend`.
    Apply {
        #[arg(long)]
        strategy: String,
        #[arg(long)]
        model: PathBuf,
        #[arg(long, default_value_t = 0.52)]
        threshold: f64,
        #[arg(long, value_enum, default_value_t = SizingCurveArg::QuarterKelly)]
        sizing_curve: SizingCurveArg,
        #[arg(long, default_value_t = 0.80)]
        p_max: f64,
        #[arg(long, default_value_t = 0.25)]
        min_size_mult: f64,
        #[arg(long, default_value_t = 1.0)]
        max_size_mult: f64,
        /// Persist the updated strategy onto disk after validation.
        #[arg(long)]
        accept: bool,
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

fn resolve_config_path(xvn_home: &Path) -> PathBuf {
    let primary = xvision_core::config::runtime_config_path(xvn_home);
    if primary.is_file() {
        return primary;
    }
    let repo_default = PathBuf::from("config").join("default.toml");
    if repo_default.is_file() {
        return repo_default;
    }
    primary
}

async fn open_ctx(xvn_home: &Path) -> Result<ApiContext> {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "operator".to_string());
    ApiContext::open(xvn_home, Actor::Cli { user })
        .await
        .map_err(|e| anyhow::anyhow!("open ApiContext: {e}"))
}

pub async fn run(cmd: DecisionModelCmd) -> Result<()> {
    match cmd.action {
        DecisionModelAction::Status { xvn_home, json } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let config_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let snap = decision_models::get(&ctx, &config_path)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                println!("Decision Models enabled: {}", snap.config.enabled);
                println!("Default backend: {:?}", snap.config.default_backend);
                println!(
                    "Meta threshold: {:.2} ({})",
                    snap.config.default_threshold, snap.config.default_sizing_curve
                );
                println!(
                    "Vertex AI: project='{}' location='{}' model='{}' auth={} (source={}) provider_registered={}",
                    snap.config.vertex_ai.gcp_project,
                    snap.config.vertex_ai.location,
                    snap.config.vertex_ai.model,
                    snap.vertex_auth.available,
                    snap.vertex_auth.source,
                    snap.vertex_provider_registered,
                );
                println!(
                    "ONNX models dir: {} ({} found)",
                    snap.onnx_models_dir,
                    snap.onnx_models.len()
                );
                for m in &snap.onnx_models {
                    println!(
                        "  - {} ({}, features={}, embargo={}h, auc={:?}) -> {}",
                        m.name, m.model_type, m.feature_count, m.embargo_hours, m.oof_auc, m.path
                    );
                }
            }
            Ok(())
        }
        DecisionModelAction::Configure {
            enable,
            disable,
            backend,
            threshold,
            sizing_curve,
            onnx_models_dir,
            vertex_project,
            vertex_location,
            vertex_account,
            vertex_model,
            register_provider,
            xvn_home,
            json,
        } => {
            if enable && disable {
                anyhow::bail!("--enable and --disable cannot both be set");
            }
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let config_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let current = decision_models::get(&ctx, &config_path)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;

            let has_vertex_updates = vertex_project.is_some()
                || vertex_location.is_some()
                || vertex_account.is_some()
                || vertex_model.is_some();
            let vertex_ai = if has_vertex_updates {
                let mut v: VertexAiDecisionConfig = current.config.vertex_ai;
                if let Some(p) = vertex_project {
                    v.gcp_project = p;
                }
                if let Some(l) = vertex_location {
                    v.location = l;
                }
                if let Some(a) = vertex_account {
                    v.gcp_account = Some(a);
                }
                if let Some(m) = vertex_model {
                    v.model = m;
                }
                Some(v)
            } else {
                None
            };

            let req = UpdateDecisionModelsRequest {
                enabled: if enable {
                    Some(true)
                } else if disable {
                    Some(false)
                } else {
                    None
                },
                default_backend: backend.map(Into::into),
                default_threshold: threshold,
                default_sizing_curve: sizing_curve.map(|c| c.as_config_str().to_string()),
                onnx_models_dir,
                vertex_ai,
                register_vertex_provider: register_provider.then_some(true),
            };
            let updated = decision_models::update(&ctx, &config_path, req)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                println!(
                    "Updated decision_models: enabled={} backend={:?} vertex_project='{}' provider_registered={}",
                    updated.config.enabled,
                    updated.config.default_backend,
                    updated.config.vertex_ai.gcp_project,
                    updated.vertex_provider_registered,
                );
            }
            Ok(())
        }
        DecisionModelAction::TestVertex {
            project,
            location,
            account,
            model,
            xvn_home,
            json,
        } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let config_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let report = decision_models::test_vertex(
                &ctx,
                &config_path,
                TestVertexDecisionModelRequest {
                    gcp_project: project,
                    location,
                    gcp_account: account,
                    model,
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if report.ok {
                println!(
                    "Vertex AI OK ({} ms, auth={}, model={}): {}",
                    report.latency_ms,
                    report.auth_source,
                    report.model,
                    report.response_preview.as_deref().unwrap_or("")
                );
            } else {
                anyhow::bail!(
                    "Vertex AI check failed (auth={}): {}",
                    report.auth_source,
                    report.error.as_deref().unwrap_or("unknown error")
                );
            }
            Ok(())
        }
        DecisionModelAction::ListModels {
            dir,
            xvn_home,
            json,
        } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let models_dir = match dir {
                Some(d) => d,
                None => {
                    let config_path = resolve_config_path(&home);
                    let ctx = open_ctx(&home).await?;
                    let snap = decision_models::get(&ctx, &config_path)
                        .await
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    PathBuf::from(snap.onnx_models_dir)
                }
            };
            let models = list_onnx_meta_models(&models_dir);
            if json {
                println!("{}", serde_json::to_string_pretty(&models)?);
            } else if models.is_empty() {
                println!("No ONNX meta-models found in {}", models_dir.display());
            } else {
                for m in &models {
                    println!(
                        "{}\t{}\tfeatures={}\tembargo={}h\tauc={:?}\t{}",
                        m.name, m.model_type, m.feature_count, m.embargo_hours, m.oof_auc, m.path
                    );
                }
            }
            Ok(())
        }
        DecisionModelAction::Train {
            cohort_dir,
            out,
            backend,
            embargo_hours,
            splits,
            cadence_minutes,
            json,
        } => {
            let mut cmd = tokio::process::Command::new("uv");
            cmd.args([
                "run",
                "--project",
                "dspy",
                "python",
                "-m",
                "xvision_dspy.meta_train",
                "--cohort-dir",
            ])
            .arg(&cohort_dir)
            .arg("--out")
            .arg(&out)
            .args(["--backend", backend.as_str()])
            .args(["--embargo-hours", &embargo_hours.to_string()])
            .args(["--splits", &splits.to_string()]);
            if let Some(cad) = cadence_minutes {
                cmd.args(["--cadence-minutes", &cad.to_string()]);
            }
            if json {
                cmd.arg("--json");
            }
            let output = cmd
                .output()
                .await
                .context("failed to run `uv run --project dspy python -m xvision_dspy.meta_train`")?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                anyhow::bail!("meta_train failed ({}): {}", output.status, stderr.trim());
            }
            print!("{}", String::from_utf8_lossy(&output.stdout));
            Ok(())
        }
        DecisionModelAction::Apply {
            strategy,
            model,
            threshold,
            sizing_curve,
            p_max,
            min_size_mult,
            max_size_mult,
            accept,
            xvn_home,
            json,
        } => {
            if !model.is_file() {
                anyhow::bail!("ONNX meta-model file not found: {}", model.display());
            }
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let store = FilesystemStore::new(strategy_store_dir(&home));
            let mut strat = store
                .load(&strategy)
                .await
                .with_context(|| format!("load strategy '{strategy}'"))?;
            let mech = strat.mechanistic_config.as_mut().with_context(|| {
                format!("strategy '{strategy}' must have mechanistic_config to attach veto_backend")
            })?;
            let curve = match sizing_curve {
                SizingCurveArg::QuarterKelly => SizingCurve::QuarterKelly {
                    p_max,
                    min_size_mult,
                    max_size_mult,
                },
                SizingCurveArg::Linear => SizingCurve::Linear { max_size_mult },
                SizingCurveArg::Step => SizingCurve::Step {
                    size_mult: max_size_mult,
                },
            };
            let backend = VetoBackend::OnnxMetaModel {
                enabled: true,
                path: model.to_string_lossy().to_string(),
                threshold,
                sizing_curve: curve,
                feature_names: None,
            };
            mech.veto_backend = Some(backend.clone());
            validate_strategy(&strat).map_err(|e| anyhow::anyhow!("strategy validation: {e}"))?;
            if accept {
                store
                    .save(&strat)
                    .await
                    .with_context(|| format!("save strategy '{strategy}'"))?;
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "strategy": strategy,
                        "persisted": accept,
                        "veto_backend": backend,
                    }))?
                );
            } else {
                println!(
                    "Attached ONNX meta-model '{}' to strategy '{}' (persisted={})",
                    model.display(),
                    strategy,
                    accept
                );
            }
            Ok(())
        }
    }
}

//! `xvn features …` — inspect and toggle runtime feature flags.

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use xvision_engine::api::settings::features::{self, UpdateFeatureFlagsRequest};
use xvision_engine::api::{Actor, ApiContext};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[clap(rename_all = "snake_case")]
pub enum FeatureFlagName {
    #[value(alias = "regime-router")]
    RegimeRouter,
    #[value(alias = "decoupled-exit-engine")]
    DecoupledExitEngine,
    #[value(alias = "execution-policy")]
    ExecutionPolicy,
}

impl FeatureFlagName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RegimeRouter => "regime_router",
            Self::DecoupledExitEngine => "decoupled_exit_engine",
            Self::ExecutionPolicy => "execution_policy",
        }
    }
}

#[derive(Args, Debug)]
pub struct FeaturesCmd {
    #[command(subcommand)]
    action: FeaturesAction,
}

#[derive(Subcommand, Debug)]
enum FeaturesAction {
    /// List all runtime feature flags, effective values, and override sources.
    List {
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Get a single feature flag's effective value.
    Get {
        #[arg(value_enum)]
        flag: FeatureFlagName,
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Set a feature flag in runtime configuration (`true` | `false`).
    Set {
        #[arg(value_enum)]
        flag: FeatureFlagName,
        #[arg(action = clap::ArgAction::Set)]
        enabled: bool,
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

pub async fn run(cmd: FeaturesCmd) -> Result<()> {
    match cmd.action {
        FeaturesAction::List { xvn_home, json } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let config_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let snap = features::get(&ctx, &config_path)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                let rows = [
                    (
                        "regime_router",
                        snap.flags.regime_router,
                        snap.configured.regime_router,
                        snap.env_overrides.regime_router,
                    ),
                    (
                        "decoupled_exit_engine",
                        snap.flags.decoupled_exit_engine,
                        snap.configured.decoupled_exit_engine,
                        snap.env_overrides.decoupled_exit_engine,
                    ),
                    (
                        "execution_policy",
                        snap.flags.execution_policy,
                        snap.configured.execution_policy,
                        snap.env_overrides.execution_policy,
                    ),
                ];
                for (name, effective, configured, is_env) in rows {
                    let src = if is_env { "env" } else { "config" };
                    println!("{name:<24} effective={effective:<5} configured={configured:<5} source={src}");
                }
            }
            Ok(())
        }
        FeaturesAction::Get {
            flag,
            xvn_home,
            json,
        } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let config_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let snap = features::get(&ctx, &config_path)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let (effective, configured, is_env) = match flag {
                FeatureFlagName::RegimeRouter => (
                    snap.flags.regime_router,
                    snap.configured.regime_router,
                    snap.env_overrides.regime_router,
                ),
                FeatureFlagName::DecoupledExitEngine => (
                    snap.flags.decoupled_exit_engine,
                    snap.configured.decoupled_exit_engine,
                    snap.env_overrides.decoupled_exit_engine,
                ),
                FeatureFlagName::ExecutionPolicy => (
                    snap.flags.execution_policy,
                    snap.configured.execution_policy,
                    snap.env_overrides.execution_policy,
                ),
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "flag": flag.as_str(),
                        "effective": effective,
                        "configured": configured,
                        "env_override": is_env,
                    }))?
                );
            } else {
                let src = if is_env { "env" } else { "config" };
                println!(
                    "{} = {} (configured={}, source={})",
                    flag.as_str(),
                    effective,
                    configured,
                    src
                );
            }
            Ok(())
        }
        FeaturesAction::Set {
            flag,
            enabled,
            xvn_home,
            json,
        } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let config_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let mut req = UpdateFeatureFlagsRequest::default();
            match flag {
                FeatureFlagName::RegimeRouter => req.regime_router = Some(enabled),
                FeatureFlagName::DecoupledExitEngine => req.decoupled_exit_engine = Some(enabled),
                FeatureFlagName::ExecutionPolicy => req.execution_policy = Some(enabled),
            }
            let snap = features::update(&ctx, &config_path, req)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                println!("Set {} = {}", flag.as_str(), enabled);
            }
            Ok(())
        }
    }
}

//! `xvn regime-router …` — configure and evaluate the 5-component portfolio
//! regime router (`trend | chop | crash | expansion`).

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use xvision_engine::api::regime_router::{self, RegimeClassifyRequest};
use xvision_engine::api::{Actor, ApiContext};
use xvision_engine::portfolio::{MarketRegime, TransitionPolicy};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[clap(rename_all = "snake_case")]
pub enum RegimeArg {
    Trend,
    Chop,
    Crash,
    Expansion,
}

impl From<RegimeArg> for MarketRegime {
    fn from(v: RegimeArg) -> Self {
        match v {
            RegimeArg::Trend => Self::Trend,
            RegimeArg::Chop => Self::Chop,
            RegimeArg::Crash => Self::Crash,
            RegimeArg::Expansion => Self::Expansion,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[clap(rename_all = "snake_case")]
pub enum TransitionPolicyArg {
    FlattenOnSwitch,
    GradualRebalance,
    HoldExisting,
}

impl From<TransitionPolicyArg> for TransitionPolicy {
    fn from(v: TransitionPolicyArg) -> Self {
        match v {
            TransitionPolicyArg::FlattenOnSwitch => Self::FlattenOnSwitch,
            TransitionPolicyArg::GradualRebalance => Self::GradualRebalance,
            TransitionPolicyArg::HoldExisting => Self::HoldExisting,
        }
    }
}

#[derive(Args, Debug)]
pub struct RegimeRouterCmd {
    #[command(subcommand)]
    action: RegimeRouterAction,
}

#[derive(Subcommand, Debug)]
enum RegimeRouterAction {
    /// Show current 5-component regime router configuration, routes, and feature flag state.
    Show {
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Assign a specialized strategy (or cash) and target weight to a market regime.
    SetRoute {
        #[arg(value_enum)]
        regime: RegimeArg,
        /// Strategy ID to route to when this regime is active.
        #[arg(long, conflicts_with = "cash")]
        strategy: Option<String>,
        /// Route this regime to 100% cash / flat.
        #[arg(long)]
        cash: bool,
        /// Capital allocation weight in [0.0, 1.0].
        #[arg(long)]
        weight: Option<f64>,
        /// Enable or disable this regime route.
        #[arg(long)]
        enabled: Option<bool>,
        /// Optional operator note for this route.
        #[arg(long)]
        notes: Option<String>,
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Update deterministic Regime Classifier and Capital Allocator thresholds.
    SetThresholds {
        #[arg(long)]
        adx_period: Option<usize>,
        #[arg(long)]
        trend_adx: Option<f64>,
        #[arg(long)]
        vol_window: Option<usize>,
        #[arg(long)]
        vol_pct_window: Option<usize>,
        #[arg(long)]
        expansion_vol_pct: Option<f64>,
        #[arg(long)]
        crash_vol_pct: Option<f64>,
        #[arg(long)]
        crash_drawdown_pct: Option<f64>,
        #[arg(long)]
        htf_bars: Option<usize>,
        #[arg(long)]
        min_dwell_bars: Option<u32>,
        #[arg(long)]
        cash_reserve_pct: Option<f64>,
        #[arg(long)]
        crash_cash_floor_pct: Option<f64>,
        #[arg(long, value_enum)]
        transition_policy: Option<TransitionPolicyArg>,
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Evaluate the 5-component regime router deterministically over a scenario.
    Evaluate {
        #[arg(long)]
        scenario: String,
        #[arg(long, default_value = "BTC/USD")]
        asset: String,
        #[arg(long, default_value_t = 10_000.0)]
        capital: f64,
        #[arg(long)]
        xvn_home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Export a causal-vs-hindsight Regime-Lag & Boundary dataset (`regime_lag.jsonl`).
    ExportLagDataset {
        #[arg(long, default_value = "BTC/USD")]
        asset: String,
        #[arg(long, default_value = "1h")]
        granularity: String,
        #[arg(long, value_name = "YYYY-MM-DD")]
        start: Option<chrono::NaiveDate>,
        #[arg(long, value_name = "YYYY-MM-DD")]
        end: Option<chrono::NaiveDate>,
        #[arg(long, default_value_t = 48)]
        horizon_bars: usize,
        #[arg(long)]
        out: PathBuf,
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

pub async fn run(cmd: RegimeRouterCmd) -> Result<()> {
    match cmd.action {
        RegimeRouterAction::Show { xvn_home, json } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let cfg_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let snap = regime_router::get(&ctx, Some(&cfg_path))
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                println!("Regime Router feature_enabled={}", snap.feature_enabled);
                println!(
                    "Classifier: adx_period={} trend_adx={:.1} vol_window={} vol_pct_window={} expansion_vol_pct={:.1} crash_vol_pct={:.1} crash_dd={:.1}% htf_bars={} dwell={}",
                    snap.config.classifier.adx_period,
                    snap.config.classifier.trend_adx_threshold,
                    snap.config.classifier.vol_window,
                    snap.config.classifier.vol_percentile_window,
                    snap.config.classifier.expansion_vol_percentile,
                    snap.config.classifier.crash_vol_percentile,
                    snap.config.classifier.crash_drawdown_pct,
                    snap.config.classifier.htf_aggregation_bars,
                    snap.config.classifier.min_dwell_bars,
                );
                println!(
                    "Allocator: max_alloc={:.2} cash_reserve={:.2} crash_cash_floor={:.2} transition={:?}",
                    snap.config.allocator.max_total_allocation,
                    snap.config.allocator.cash_reserve_pct,
                    snap.config.allocator.crash_cash_floor_pct,
                    snap.config.allocator.transition_policy,
                );
                println!("Routes:");
                for r in &snap.config.routes {
                    println!(
                        "  {:<10} strategy={:<28} weight={:.2} enabled={}",
                        r.regime.as_str(),
                        r.strategy_id.as_deref().unwrap_or("<cash>"),
                        r.target_weight,
                        r.enabled,
                    );
                }
            }
            Ok(())
        }
        RegimeRouterAction::SetRoute {
            regime,
            strategy,
            cash,
            weight,
            enabled,
            notes,
            xvn_home,
            json,
        } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let cfg_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let mut snap = regime_router::get(&ctx, Some(&cfg_path))
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let target: MarketRegime = regime.into();
            let route = snap
                .config
                .routes
                .iter_mut()
                .find(|r| r.regime == target)
                .ok_or_else(|| anyhow::anyhow!("missing route for {}", target.as_str()))?;
            if cash {
                route.strategy_id = None;
            } else if let Some(s) = strategy {
                route.strategy_id = Some(s);
            }
            if let Some(w) = weight {
                route.target_weight = w;
            }
            if let Some(e) = enabled {
                route.enabled = e;
            }
            if let Some(n) = notes {
                route.notes = n;
            }
            let updated = regime_router::update(&ctx, Some(&cfg_path), snap.config)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                let r = updated
                    .config
                    .routes
                    .iter()
                    .find(|r| r.regime == target)
                    .unwrap();
                println!(
                    "Updated route `{}` -> strategy={} weight={:.2} enabled={}",
                    r.regime.as_str(),
                    r.strategy_id.as_deref().unwrap_or("<cash>"),
                    r.target_weight,
                    r.enabled
                );
            }
            Ok(())
        }
        RegimeRouterAction::SetThresholds {
            adx_period,
            trend_adx,
            vol_window,
            vol_pct_window,
            expansion_vol_pct,
            crash_vol_pct,
            crash_drawdown_pct,
            htf_bars,
            min_dwell_bars,
            cash_reserve_pct,
            crash_cash_floor_pct,
            transition_policy,
            xvn_home,
            json,
        } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let cfg_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let mut snap = regime_router::get(&ctx, Some(&cfg_path))
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let c = &mut snap.config.classifier;
            if let Some(v) = adx_period {
                c.adx_period = v;
            }
            if let Some(v) = trend_adx {
                c.trend_adx_threshold = v;
            }
            if let Some(v) = vol_window {
                c.vol_window = v;
            }
            if let Some(v) = vol_pct_window {
                c.vol_percentile_window = v;
            }
            if let Some(v) = expansion_vol_pct {
                c.expansion_vol_percentile = v;
            }
            if let Some(v) = crash_vol_pct {
                c.crash_vol_percentile = v;
            }
            if let Some(v) = crash_drawdown_pct {
                c.crash_drawdown_pct = v;
            }
            if let Some(v) = htf_bars {
                c.htf_aggregation_bars = v;
            }
            if let Some(v) = min_dwell_bars {
                c.min_dwell_bars = v;
            }
            let a = &mut snap.config.allocator;
            if let Some(v) = cash_reserve_pct {
                a.cash_reserve_pct = v;
            }
            if let Some(v) = crash_cash_floor_pct {
                a.crash_cash_floor_pct = v;
            }
            if let Some(tp) = transition_policy {
                a.transition_policy = tp.into();
            }
            let updated = regime_router::update(&ctx, Some(&cfg_path), snap.config)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                println!("Updated regime router thresholds");
            }
            Ok(())
        }
        RegimeRouterAction::Evaluate {
            scenario,
            asset,
            capital,
            xvn_home,
            json,
        } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let cfg_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let report = regime_router::classify_scenario(
                &ctx,
                Some(&cfg_path),
                RegimeClassifyRequest {
                    scenario_id: Some(scenario),
                    asset: Some(asset),
                    capital_usd: Some(capital),
                    bars: None,
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Active regime: {} (raw={}, dwell={} bars, bars_evaluated={})",
                    report.current.active_regime.as_str(),
                    report.current.raw_regime.as_str(),
                    report.current.dwell_bars,
                    report.bars_evaluated,
                );
                println!(
                    "Allocation: strategy={} allocated=${:.2} cash_reserve=${:.2} ({})",
                    report
                        .allocation
                        .active_strategy_id
                        .as_deref()
                        .unwrap_or("<cash>"),
                    report.allocation.allocated_capital_usd,
                    report.allocation.cash_reserve_usd,
                    report.allocation.reason,
                );
                println!("Distribution:");
                for d in &report.distribution {
                    println!("  {:<10} {:>5} bars ({:.1}%)", d.regime.as_str(), d.bars, d.pct);
                }
                println!("Transitions: {}", report.transitions.len());
            }
            Ok(())
        }
        RegimeRouterAction::ExportLagDataset {
            asset,
            granularity,
            start,
            end,
            horizon_bars,
            out,
            xvn_home,
            json,
        } => {
            let home = crate::commands::home::resolve_xvn_home(xvn_home)?;
            let cfg_path = resolve_config_path(&home);
            let ctx = open_ctx(&home).await?;
            let snap = regime_router::get(&ctx, Some(&cfg_path))
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let gran: xvision_data::alpaca::BarGranularity = granularity
                .parse()
                .map_err(|e: String| anyhow::anyhow!("invalid granularity '{granularity}': {e}"))?;
            let to_utc = |d: chrono::NaiveDate| {
                chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(
                    d.and_hms_opt(0, 0, 0).expect("valid midnight"),
                    chrono::Utc,
                )
            };
            let lag_cfg = xvision_engine::portfolio::RegimeLagConfig {
                classifier: snap.config.classifier,
                horizon_bars,
                ..Default::default()
            };
            let summary = xvision_engine::portfolio::export_regime_lag_dataset_from_db(
                &ctx.db,
                &asset,
                gran,
                start.map(to_utc),
                end.map(to_utc),
                &lag_cfg,
                &out,
            )
            .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
            } else {
                println!(
                    "Exported regime-lag dataset to {} (records={}, missed_crash={}, chop_whipsaw={}, missed_expansion={}, aligned={})",
                    summary.out_dir,
                    summary.exported_records,
                    summary.missed_crash_lag,
                    summary.chop_whipsaw_false_trend,
                    summary.missed_expansion_lag,
                    summary.aligned_controls
                );
            }
            Ok(())
        }
    }
}

//! `xvn eval probe-lookahead` — two-pass lookahead-bias prober for a
//! completed eval run.
//!
//! Runs the `LookaheadProber` post-hoc against the run's target strategy
//! (strict prefix-invariance verification on deterministic filters /
//! mechanistic rules) and/or built-in baseline algorithms, using the same
//! scenario bars as the original run (loaded from the SQLite DB bar cache
//! first, with legacy fixture fallback). Output: pretty-printed list of
//! `LookaheadFinding`s.
//!
//! ## Performance note
//!
//! The prober is 2× the cost of a normal baseline run (two passes). It is
//! opt-in via this CLI subcommand and is not run by default on every eval.

use clap::Args;
use uuid::Uuid;
use xvision_core::market::{IndicatorPanel, MarketSnapshot, Ohlcv, OnchainPanel};
use xvision_core::trading::{AssetSymbol, Regime};
use xvision_data::alpaca::{BarGranularity, MarketBar};
use xvision_data::fixtures::load_ohlcv_fixture;
use xvision_engine::api::{eval, scenario as api_scenario, strategy as api_strategy, ApiContext};
use xvision_engine::eval::bars::{compute_cache_key, load_bars, load_warmup_bars, BarCacheArgs};
use xvision_engine::eval::filter_hook::MechanisticRuleEvaluator;
use xvision_engine::eval::findings::Finding;
use xvision_engine::eval::scenario::Scenario;
use xvision_engine::strategies::{bar_granularity_for_cadence, Strategy};
use xvision_eval::baselines::{AlwaysLong, MaCrossover, MacdMomentum, RsiMeanReversion};
use xvision_eval::prober::{LookaheadFinding, LookaheadProber, ProberConfig};
use xvision_filters::runtime::{EvalContext, RuntimeFilter};
use xvision_filters::{Bar as FilterBar, FilterState};

use super::open_ctx;
use crate::exit::{CliResult, ResultExt, XvnExit};

// ---------------------------------------------------------------------------
// Clap args
// ---------------------------------------------------------------------------

#[derive(Args, Debug)]
pub struct ProbeLookaheadArgs {
    /// Run id (ULID) of a completed eval run. The prober uses the run's
    /// scenario (and target strategy) to re-load the same bars.
    #[arg(long)]
    pub run: String,

    /// Which target/baseline to probe.
    /// One of: `strategy`, `always_long`, `ma_crossover`, `macd_momentum`,
    /// `rsi_mean_reversion`, or `all` (default: probes `strategy` when the
    /// run's strategy has deterministic filter/mechanistic rules, plus all
    /// built-in baselines).
    ///
    /// `always_long` is an unconditional-signal baseline; the prober will
    /// report findings for every bar since it reads no bar data. Use
    /// `--skip-always-signal` to suppress.
    #[arg(long, default_value = "all")]
    pub baseline: String,

    /// Optional asset pair override (e.g. `BTC/USD`). Defaults to the run
    /// strategy's `asset_universe` (or `BTC/USD` when unavailable).
    #[arg(long)]
    pub asset: Option<String>,

    /// Skip unconditional-signal baselines (those that fire on every bar
    /// regardless of data). Suppresses expected-but-uninformative findings
    /// from `always_long`.
    #[arg(long)]
    pub skip_always_signal: bool,

    /// Override the xvn home directory.
    #[arg(long)]
    pub xvn_home: Option<std::path::PathBuf>,

    /// Emit findings as JSON (default: human-readable).
    #[arg(long)]
    pub json: bool,

    /// Number of warmup bars to prepend before the scenario window so
    /// stateful algorithms (MaCrossover, MacdMomentum) can reach stable
    /// state before the first signal bar. Default: 0 (uses scenario's
    /// `warmup_bars` when loading from the DB bar cache).
    #[arg(long, default_value_t = 0)]
    pub warmup_bars: usize,
}

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------

pub async fn run_probe_lookahead(args: ProbeLookaheadArgs) -> CliResult<()> {
    let ctx = open_ctx(args.xvn_home.clone())
        .await
        .exit_with(XvnExit::Upstream)?;

    // 1. Load the run to validate it exists and get scenario_id / strategy_id.
    let run = eval::get(&ctx, &args.run)
        .await
        .map_err(|e| super::api_to_cli("probe-lookahead get run", e))?;

    // 2. Load the scenario to get window, data source, and warmup_bars.
    let scenario = api_scenario::get(&ctx, &run.scenario_id)
        .await
        .map_err(|e| super::api_to_cli("probe-lookahead get scenario", e))?;

    // 3. Best-effort load of the run's strategy so we can derive asset universe,
    //    granularity, and probe its deterministic filter / mechanistic rules.
    let strategy = api_strategy::get(&ctx, &run.agent_id).await.ok();

    let granularity = strategy
        .as_ref()
        .map(|s| bar_granularity_for_cadence(s.manifest.decision_cadence_minutes))
        .unwrap_or_else(|| bar_granularity_for_cadence(60));

    let assets: Vec<String> = if let Some(ref override_asset) = args.asset {
        vec![override_asset.clone()]
    } else if let Some(ref strat) = strategy {
        if strat.manifest.asset_universe.is_empty() {
            vec!["BTC/USD".to_string()]
        } else {
            strat.manifest.asset_universe.clone()
        }
    } else {
        vec!["BTC/USD".to_string()]
    };

    let primary_asset = assets
        .first()
        .cloned()
        .unwrap_or_else(|| "BTC/USD".to_string());
    let cache_key = &scenario.bar_cache_policy.cache_key;

    eprintln!(
        "probe-lookahead: run={} strategy={} scenario={} granularity={} assets={:?}",
        run.id, run.agent_id, run.scenario_id, granularity, assets
    );

    // 4. Determine which targets/baselines to probe.
    let strategy_is_deterministic = strategy.as_ref().is_some_and(strategy_has_deterministic_rules);
    let targets: Vec<&str> = match args.baseline.as_str() {
        "all" => {
            let mut v = Vec::new();
            if strategy_is_deterministic {
                v.push("strategy");
            }
            v.extend([
                "always_long",
                "ma_crossover",
                "macd_momentum",
                "rsi_mean_reversion",
            ]);
            v
        }
        "strategy" => vec!["strategy"],
        b => vec![b],
    };

    let mut all_findings: Vec<(String, Vec<LookaheadFinding>)> = Vec::new();

    // 5. Probe the run's target strategy via strict prefix-invariance replay
    //    across every asset in its universe.
    if targets.contains(&"strategy") {
        let Some(ref strat) = strategy else {
            return Err(crate::exit::CliError {
                exit: XvnExit::Upstream,
                source: anyhow::anyhow!(
                    "probe-lookahead: strategy '{}' not found for run '{}'",
                    run.agent_id,
                    run.id
                ),
            });
        };
        if !strategy_has_deterministic_rules(strat) {
            eprintln!(
                "probe-lookahead: strategy '{}' has no deterministic filter or mechanistic rules; skipping strategy probe.",
                strat.manifest.id
            );
        } else {
            let mut strat_findings = Vec::new();
            let mut total_signals = 0usize;
            for asset in &assets {
                let (warmup_bars, window_bars) =
                    load_probe_bars(&ctx, &scenario, asset, granularity, args.warmup_bars).await?;
                let warmup_len = warmup_bars.len();
                let mut combined = warmup_bars;
                combined.extend(window_bars);
                if combined.len() <= warmup_len {
                    continue;
                }
                let label = format!("strategy:{}:{}", strat.manifest.id, asset);
                let (signals, findings) =
                    probe_strategy_prefix_invariance(strat, &combined, warmup_len, &label)
                        .map_err(|e| crate::exit::CliError {
                            exit: XvnExit::Upstream,
                            source: anyhow::anyhow!("probe-lookahead {label}: {e}"),
                        })?;
                total_signals += signals;
                eprintln!(
                    "probe-lookahead: target '{label}' ({} bars, {} signals) → {} finding(s)",
                    combined.len() - warmup_len,
                    signals,
                    findings.len()
                );
                strat_findings.extend(findings);
            }
            eprintln!(
                "probe-lookahead: strategy '{}' total ({} signals across {} asset(s)) → {} finding(s)",
                strat.manifest.id,
                total_signals,
                assets.len(),
                strat_findings.len()
            );
            all_findings.push((format!("strategy:{}", strat.manifest.id), strat_findings));
        }
    }

    // 6. Probe built-in raw-bar baselines (when requested).
    let baseline_targets: Vec<&str> = targets
        .iter()
        .copied()
        .filter(|t| *t != "strategy")
        .collect();

    if !baseline_targets.is_empty() {
        let (warmup_bars, window_bars) =
            load_probe_bars(&ctx, &scenario, &primary_asset, granularity, args.warmup_bars).await?;
        let mut raw_bars = warmup_bars;
        raw_bars.extend(window_bars);

        if raw_bars.is_empty() {
            eprintln!("probe-lookahead: no bars found — scenario window may be empty. Exiting.");
            return Ok(());
        }

        eprintln!(
            "probe-lookahead: loaded {} bars for baseline probing ({}, cache_key={})",
            raw_bars.len(),
            primary_asset,
            cache_key
        );

        let context_window = (args.warmup_bars + 200).max(200);
        let snapshots = bars_to_snapshots(&raw_bars, context_window, &primary_asset);

        eprintln!(
            "probe-lookahead: constructed {} decision snapshots",
            snapshots.len()
        );

        if snapshots.is_empty() {
            eprintln!("probe-lookahead: no snapshots — not enough bars for warmup. Exiting.");
            return Ok(());
        }

        for baseline_name in &baseline_targets {
            eprintln!("probe-lookahead: probing baseline '{baseline_name}'…");

            let cfg = ProberConfig {
                algorithm_name: Some(baseline_name.to_string()),
                skip_always_signal: args.skip_always_signal,
            };
            let prober = LookaheadProber::new(cfg);

            let findings = match *baseline_name {
                "always_long" => prober
                    .probe(|| Box::new(AlwaysLong), &snapshots)
                    .await
                    .map_err(|e| crate::exit::CliError {
                        exit: XvnExit::Upstream,
                        source: anyhow::anyhow!("probe-lookahead always_long: {e}"),
                    })?,
                "ma_crossover" => prober
                    .probe(|| Box::new(MaCrossover::new(30, 90)), &snapshots)
                    .await
                    .map_err(|e| crate::exit::CliError {
                        exit: XvnExit::Upstream,
                        source: anyhow::anyhow!("probe-lookahead ma_crossover: {e}"),
                    })?,
                "macd_momentum" => prober
                    .probe(|| Box::new(MacdMomentum::new()), &snapshots)
                    .await
                    .map_err(|e| crate::exit::CliError {
                        exit: XvnExit::Upstream,
                        source: anyhow::anyhow!("probe-lookahead macd_momentum: {e}"),
                    })?,
                "rsi_mean_reversion" => prober
                    .probe(|| Box::new(RsiMeanReversion::new()), &snapshots)
                    .await
                    .map_err(|e| crate::exit::CliError {
                        exit: XvnExit::Upstream,
                        source: anyhow::anyhow!("probe-lookahead rsi_mean_reversion: {e}"),
                    })?,
                unknown => {
                    return Err(crate::exit::CliError {
                        exit: XvnExit::Usage,
                        source: anyhow::anyhow!(
                            "unknown baseline '{unknown}'. Choose from: strategy, always_long, \
                             ma_crossover, macd_momentum, rsi_mean_reversion, all"
                        ),
                    });
                }
            };

            eprintln!(
                "probe-lookahead: baseline '{}' → {} finding(s)",
                baseline_name,
                findings.len()
            );
            all_findings.push((baseline_name.to_string(), findings));
        }
    }

    // 7. Build engine Finding objects from LookaheadFindings.
    let run_id_for_findings = run.id.clone();
    let engine_findings: Vec<Finding> = all_findings
        .iter()
        .flat_map(|(baseline_name, findings)| {
            let run_id = run_id_for_findings.clone();
            findings.iter().map(move |f| {
                Finding::lookahead_suspected(
                    &run_id,
                    &f.cycle_id.to_string(),
                    f.indicator_name.as_deref().or(Some(baseline_name.as_str())),
                    &f.pass_1_action,
                    f.pass_2_action.as_deref(),
                    f.snapshot_index,
                )
            })
        })
        .collect();

    // 8. Output.
    if args.json {
        crate::io::print_json(&engine_findings)?;
        return Ok(());
    }

    // Human-readable output.
    if engine_findings.is_empty() {
        println!("probe-lookahead: no lookahead-bias findings detected.");
        println!("  run_id    {}", run.id);
        println!("  strategy  {}", run.agent_id);
        println!("  scenario  {}", run.scenario_id);
        println!("  targets   {}", targets.join(", "));
        return Ok(());
    }

    println!("probe-lookahead: {} finding(s)", engine_findings.len());
    println!("  run_id    {}", run.id);
    println!("  strategy  {}", run.agent_id);
    println!("  scenario  {}", run.scenario_id);
    println!();

    for f in &engine_findings {
        let indicator = f
            .evidence
            .get("indicator_name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let snap_idx = f
            .evidence
            .get("snapshot_index")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let pass1 = f
            .evidence
            .get("pass_1_action")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let pass2 = f
            .evidence
            .get("pass_2_action")
            .map(|v| v.as_str().unwrap_or("none"))
            .unwrap_or("none");
        let cycle_id = f.evidence.get("cycle_id").and_then(|v| v.as_str()).unwrap_or("?");

        println!(
            "[{}] cycle={} snapshot={} indicator={} pass1={} pass2={}",
            f.severity.as_str(),
            cycle_id,
            snap_idx,
            indicator,
            pass1,
            pass2
        );
        println!("      {}", f.summary);
        println!();
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn market_bar_to_ohlcv(b: MarketBar) -> Ohlcv {
    Ohlcv {
        timestamp: b.timestamp,
        open: b.open,
        high: b.high,
        low: b.low,
        close: b.close,
        volume: b.volume,
        funding_rate_8h: b.funding_rate_8h,
        open_interest: b.open_interest,
        mark_price: b.mark_price,
        mark_index_basis: b.mark_index_basis,
        long_short_ratio: b.long_short_ratio,
    }
}

fn ohlcv_to_filter_bar(bar: &Ohlcv) -> FilterBar {
    let mut local = FilterBar::with_timestamp(bar.open, bar.high, bar.low, bar.close, bar.volume, bar.timestamp);
    local.funding_rate = bar.funding_rate_8h;
    local.open_interest = bar.open_interest;
    local.mark_price = bar.mark_price;
    local.mark_index_basis = bar.mark_index_basis;
    local.long_short_ratio = bar.long_short_ratio;
    local
}

fn strategy_has_deterministic_rules(strategy: &Strategy) -> bool {
    strategy.filter.is_some()
        || strategy
            .mechanistic_config
            .as_ref()
            .is_some_and(|cfg| cfg.has_rule_conditions())
}

/// Load `(warmup_bars, window_bars)` from the SQLite DB bar cache first,
/// falling back to the legacy parquet/fixture loader when the DB cache has no
/// matching rows.
async fn load_probe_bars(
    ctx: &ApiContext,
    scenario: &Scenario,
    asset: &str,
    granularity: BarGranularity,
    cli_warmup_override: usize,
) -> CliResult<(Vec<Ohlcv>, Vec<Ohlcv>)> {
    let tag = scenario.data_source.historical_tag();
    let window_key = compute_cache_key(
        asset,
        granularity,
        scenario.time_window.start,
        scenario.time_window.end,
        tag,
    );
    let db_window = load_bars(
        ctx,
        &BarCacheArgs {
            cache_key: window_key,
            asset_pair: asset.to_string(),
            granularity,
            start: scenario.time_window.start,
            end: scenario.time_window.end,
            data_source_tag: tag.into(),
        },
    )
    .await;

    match db_window {
        Ok(bars) if !bars.is_empty() => {
            let warmup_count = if cli_warmup_override > 0 {
                cli_warmup_override as u32
            } else {
                scenario.warmup_bars
            };
            let warmup = if warmup_count > 0 {
                load_warmup_bars(
                    ctx,
                    asset,
                    granularity,
                    scenario.time_window.start,
                    warmup_count,
                    scenario.data_source.warmup_tag(),
                )
                .await
                .unwrap_or_default()
                .into_iter()
                .map(market_bar_to_ohlcv)
                .collect()
            } else {
                Vec::new()
            };
            let window = bars.into_iter().map(market_bar_to_ohlcv).collect();
            Ok((warmup, window))
        }
        db_err => {
            // Fall back to legacy fixture path for canonical/offline fixture tests.
            let cache_key = &scenario.bar_cache_policy.cache_key;
            match load_ohlcv_fixture(cache_key, asset, usize::MAX) {
                Ok(raw) => Ok((Vec::new(), raw)),
                Err(fixture_err) => {
                    let db_msg = match db_err {
                        Ok(_) => "DB bar cache returned 0 bars".to_string(),
                        Err(e) => format!("DB bar cache error: {e}"),
                    };
                    Err(crate::exit::CliError {
                        exit: XvnExit::Upstream,
                        source: anyhow::anyhow!(
                            "probe-lookahead: bars not found for scenario '{}' (asset='{}', \
                             granularity='{}'). {db_msg}; legacy fixture fallback ('{}') also \
                             failed: {fixture_err}. Fetch bars with `xvn bars fetch` first.",
                            scenario.id,
                            asset,
                            granularity,
                            cache_key,
                        ),
                    })
                }
            }
        }
    }
}

/// Evaluate a deterministic strategy (its `filter` and/or `mechanistic_config`
/// rule trees) on a single bar slice and return a canonical per-bar signal
/// signature (`None` when silent, `Some(label)` when firing).
fn eval_strategy_signal_sequence(
    strategy: &Strategy,
    bars: &[Ohlcv],
) -> anyhow::Result<Vec<Option<String>>> {
    let mut filter_state = strategy.filter.as_ref().map(FilterState::new);
    let mut mech_eval = MechanisticRuleEvaluator::new(strategy)?;
    let mut out = Vec::with_capacity(bars.len());

    for bar in bars {
        let filter_active = if let (Some(filter), Some(state)) = (&strategy.filter, &mut filter_state) {
            let rt = RuntimeFilter::from_validated(filter);
            let local = ohlcv_to_filter_bar(bar);
            let outcome = rt.evaluate(
                state,
                &local,
                EvalContext {
                    ts: bar.timestamp,
                    in_position: false,
                },
            );
            outcome.decision.is_active()
        } else {
            false
        };

        let mech_sig = mech_eval
            .as_mut()
            .and_then(|ev| ev.evaluate_resampled(bar, false));

        let mut parts: Vec<String> = Vec::new();
        if filter_active {
            parts.push("filter_active".to_string());
        }
        if let Some(sig) = mech_sig {
            for idx in sig.entry_triggered {
                parts.push(format!("entry:{idx}"));
            }
            for idx in sig.exit_triggered {
                parts.push(format!("exit:{idx}"));
            }
        }

        if parts.is_empty() {
            out.push(None);
        } else {
            out.push(Some(parts.join("+")));
        }
    }

    Ok(out)
}

/// Compare full-series signals against strict prefix-only (`bars[..=t]`)
/// signals at every firing bar `t >= warmup_len`. Any divergence proves future
/// bars `t+1..N` leaked into bar `t`.
fn compare_prefix_invariance(
    full_signals: &[Option<String>],
    prefix_eval: impl Fn(usize) -> anyhow::Result<Option<String>>,
    warmup_len: usize,
    label: &str,
) -> anyhow::Result<(usize, Vec<LookaheadFinding>)> {
    let now = chrono::Utc::now();
    let mut signal_count = 0usize;
    let mut findings = Vec::new();

    for (t, full_sig) in full_signals.iter().enumerate().skip(warmup_len) {
        let Some(pass1) = full_sig.as_deref() else {
            continue;
        };
        signal_count += 1;
        let pass2 = prefix_eval(t)?;
        if pass2.as_deref() != Some(pass1) {
            findings.push(LookaheadFinding {
                cycle_id: Uuid::new_v4(),
                indicator_name: Some(label.to_string()),
                pass_1_action: pass1.to_string(),
                pass_2_action: pass2,
                snapshot_index: t - warmup_len,
                detected_at: now,
            });
        }
    }

    Ok((signal_count, findings))
}

/// Two-pass strict prefix-invariance prober for a strategy's deterministic
/// filter and mechanistic rules.
///
/// Pass 1 runs the strategy over all `bars[0..N]`.
/// Pass 2 replays a fresh instance on strictly truncated `bars[..=t]` for every
/// firing bar `t >= warmup_len` and flags any divergence as a `LookaheadFinding`.
fn probe_strategy_prefix_invariance(
    strategy: &Strategy,
    bars: &[Ohlcv],
    warmup_len: usize,
    label: &str,
) -> anyhow::Result<(usize, Vec<LookaheadFinding>)> {
    let full = eval_strategy_signal_sequence(strategy, bars)?;
    compare_prefix_invariance(
        &full,
        |t| {
            let prefix = eval_strategy_signal_sequence(strategy, &bars[..=t])?;
            Ok(prefix.last().cloned().flatten())
        },
        warmup_len,
        label,
    )
}

/// Convert a flat OHLCV bar sequence to a sequence of `MarketSnapshot`s.
///
/// Each snapshot at index `t` receives `recent_bars = bars[t.saturating_sub(window)..=t]`
/// (a sliding window of at most `window` bars ending at the current bar).
///
/// Indicators are left as `None` — the four audited baselines use either
/// `recent_bars` (MaCrossover) or IndicatorPanel fields (RSI, MACD, Bollinger).
/// The prober is designed for raw-bar baselines; indicator-based baselines
/// (RSI, MACD) will never fire because their `IndicatorPanel` fields are `None`.
/// This is documented behaviour: the prober catches ~90% of raw-bar-based
/// lookahead; indicator-panel-based lookahead requires a different approach.
fn bars_to_snapshots(bars: &[Ohlcv], context_window: usize, asset_venue_symbol: &str) -> Vec<MarketSnapshot> {
    // Map venue symbol to AssetSymbol (best-effort; default BTC)
    let asset = match asset_venue_symbol.to_uppercase().as_str() {
        s if s.contains("ETH") => AssetSymbol::Eth,
        s if s.contains("SOL") => AssetSymbol::Sol,
        _ => AssetSymbol::Btc,
    };

    bars.iter()
        .enumerate()
        .map(|(t, bar)| {
            let start = t.saturating_sub(context_window.saturating_sub(1));
            let recent: Vec<Ohlcv> = bars[start..=t].to_vec();
            MarketSnapshot {
                cycle_id: Uuid::new_v4(),
                asset,
                timestamp: bar.timestamp,
                price: bar.close,
                volume_24h: None,
                recent_bars: recent,
                indicators: IndicatorPanel::default(),
                onchain: OnchainPanel::default(),
                regime: Regime::Chop,
                horizon_hours: 24,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use xvision_engine::strategies::Strategy;

    #[test]
    fn bars_to_snapshots_window_is_capped() {
        // 5 bars, context_window=3 → snapshot[4] has recent_bars of length 3
        let bars: Vec<Ohlcv> = (0..5)
            .map(|i| Ohlcv {
                timestamp: chrono::Utc::now() + chrono::Duration::hours(i),
                open: 50_000.0,
                high: 50_100.0,
                low: 49_900.0,
                close: 50_000.0 + i as f64,
                volume: 1_000.0,
                ..Default::default()
            })
            .collect();

        let snaps = bars_to_snapshots(&bars, 3, "BTC/USD");
        assert_eq!(snaps.len(), 5);
        assert_eq!(snaps[0].recent_bars.len(), 1);
        assert_eq!(snaps[3].recent_bars.len(), 3);
        assert_eq!(snaps[4].recent_bars.len(), 3);
    }

    #[test]
    fn bars_to_snapshots_empty_returns_empty() {
        let snaps = bars_to_snapshots(&[], 200, "BTC/USD");
        assert!(snaps.is_empty());
    }

    #[test]
    fn causal_strategy_passes_prefix_invariance_with_zero_findings() {
        let strategy: Strategy = serde_json::from_value(serde_json::json!({
            "manifest": {
                "id": "strat_test",
                "display_name": "strat_test",
                "plain_summary": "test",
                "creator": "@test",
                "template": "mechanistic",
                "regime_fit": [],
                "asset_universe": ["BTC/USD"],
                "decision_cadence_minutes": 60,
                "timeframe_requirements": { "auxiliary": [] },
                "attested_with": [],
                "required_tools": [],
                "risk_preset_or_config": "balanced",
                "min_warmup_bars": 10
            },
            "risk": {
                "risk_pct_per_trade": 0.015,
                "max_concurrent_positions": 1,
                "max_leverage": 3.0,
                "stop_loss_atr_multiple": 0.0,
                "daily_loss_kill_pct": 0.06,
                "max_position_pct_nav": 25.0
            },
            "activation_mode": "filter_gated",
            "filter": {
                "id": "FLT_TEST",
                "strategy_id": "strat_test",
                "display_name": "test",
                "status": "active",
                "asset_scope": ["BTC/USD"],
                "timeframe": "1h",
                "scan_cadence": "bar_close",
                "conditions": {
                    "all": [
                        { "lhs": "close", "op": "crosses_above", "rhs": "highest_5" }
                    ]
                },
                "cooldown_bars": 0,
                "wake_when_in_position": "always",
                "agent_context_template": "compact_trade_context_v1"
            },
            "decision_mode": "mechanistic",
            "mechanistic_config": {
                "entry_rules": [
                    {
                        "signal_name": "breakout",
                        "direction": "long",
                        "conditions": {
                            "all": [
                                { "lhs": "close", "op": "crosses_above", "rhs": "highest_5" }
                            ]
                        }
                    }
                ],
                "close_policies": [
                    { "kind": "stop_loss", "pct": 2.5 }
                ]
            }
        }))
        .expect("valid test strategy JSON");

        let t0 = chrono::Utc::now();
        // Flat base at 100 then sharp breakout to 110 on bar 10, flat, then 120 on bar 20.
        let bars: Vec<Ohlcv> = (0..25)
            .map(|i| {
                let c = if i < 10 {
                    100.0
                } else if i < 20 {
                    110.0
                } else {
                    120.0
                };
                Ohlcv::new(t0 + chrono::Duration::hours(i), c, c + 0.5, c - 0.5, c, 1000.0)
            })
            .collect();

        let (signals, findings) =
            probe_strategy_prefix_invariance(&strategy, &bars, 5, "strategy:strat_test:BTC/USD")
                .expect("probe must succeed");
        assert!(signals >= 2, "expected breakout signals to fire, got {signals}");
        assert!(
            findings.is_empty(),
            "strictly causal strategy must emit 0 lookahead findings, got {:?}",
            findings
        );
    }

    #[test]
    fn prefix_divergence_emits_lookahead_finding() {
        let full = vec![None, Some("entry:0".to_string()), None];
        let (signals, findings) = compare_prefix_invariance(
            &full,
            |_t| Ok(None), // simulated lookahead: prefix replay fails to reproduce full-series signal
            0,
            "strategy:leaky:BTC/USD",
        )
        .unwrap();
        assert_eq!(signals, 1);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].snapshot_index, 1);
        assert_eq!(findings[0].pass_1_action, "entry:0");
        assert_eq!(findings[0].pass_2_action, None);
    }
}

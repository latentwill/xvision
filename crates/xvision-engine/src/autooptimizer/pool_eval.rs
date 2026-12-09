use anyhow::Result;

use crate::autooptimizer::eval_adapter::PaperTestRunner;
use crate::eval::scenario::Scenario;
use crate::strategies::Strategy;

#[derive(Debug, Clone)]
pub struct WindowOutcome {
    pub scenario_id: String,
    pub net_return_pct: f64,
    pub sharpe: f64,
    pub max_drawdown_pct: f64,
    pub n_trades: usize,
    pub regime_label: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PoolEvaluation {
    pub outcomes: Vec<WindowOutcome>,
    pub profitable_fraction: f64,
    pub mean_net_return_pct: f64,
    pub trimmed_mean_net_return_pct: f64,
    pub sortino: f64,
    pub calmar: f64,
    pub worst_max_drawdown_pct: f64,
    pub mean_trades_per_window: f64,
    pub composite_fitness: f64,
    /// Standard error of per-window child−parent deltas (noise floor).
    pub noise_floor: f64,
    /// Windows where child net return beats parent net return.
    pub wins_vs_parent: usize,
}
#[derive(Debug, Clone)]
pub struct PoolComparison {
    pub child: PoolEvaluation,
    pub parent: PoolEvaluation,
}

/// Evaluate one strategy on every day and holdout window in a scenario pool.
/// Each pair is evaluated with the same paper tester used by the cycle's normal
/// single-pair path; the returned outcomes are net of inference cost whenever
/// the runner provides pricing data.
pub async fn evaluate_pool(
    paper_tester: &dyn PaperTestRunner,
    strategy: &Strategy,
    scenario_pool: &[(Scenario, Scenario)],
) -> Result<PoolEvaluation> {
    let mut outcomes = Vec::with_capacity(scenario_pool.len() * 2);
    for (day, baseline) in scenario_pool {
        let day_metrics = paper_tester.run(strategy, day).await?;
        outcomes.push(window_outcome(day, &day_metrics));
        let baseline_metrics = paper_tester.run(strategy, baseline).await?;
        outcomes.push(window_outcome(baseline, &baseline_metrics));
    }
    Ok(summarize(outcomes, 0.0, 0))
}

/// Compare matching scenario windows from a child and parent evaluation.
/// Matching uses scenario id, preserving pool order and tolerating a missing
/// window in either side without inventing a zero-valued result.
pub fn compare_pool_evaluations(child: PoolEvaluation, parent: &PoolEvaluation) -> PoolComparison {
    let parent_by_id = parent
        .outcomes
        .iter()
        .map(|outcome| (outcome.scenario_id.as_str(), outcome.net_return_pct))
        .collect::<std::collections::HashMap<_, _>>();
    let deltas = child
        .outcomes
        .iter()
        .filter_map(|outcome| {
            parent_by_id
                .get(outcome.scenario_id.as_str())
                .map(|parent_return| outcome.net_return_pct - parent_return)
        })
        .collect::<Vec<_>>();
    let noise_floor = standard_error(&deltas);
    let wins_vs_parent = deltas.iter().filter(|delta| **delta > 0.0).count();
    let child = summarize(child.outcomes, noise_floor, wins_vs_parent);
    PoolComparison {
        child,
        parent: parent.clone(),
    }
}

fn window_outcome(
    scenario: &Scenario,
    metrics: &crate::eval::run::MetricsSummary,
) -> WindowOutcome {
    // Prefer the explicit formula so a runner cannot accidentally return a
    // gross value in a stale `net_return_pct` field.
    let net_return_pct = match (metrics.inference_cost_quote_total, scenario.capital.initial) {
        (Some(cost), capital) if capital > 0.0 => {
            metrics.total_return_pct - (cost / capital * 100.0)
        }
        _ => metrics.net_return_pct.unwrap_or(metrics.total_return_pct),
    };
    WindowOutcome {
        scenario_id: scenario.id.clone(),
        net_return_pct,
        sharpe: metrics.sharpe,
        max_drawdown_pct: metrics.max_drawdown_pct.abs(),
        n_trades: metrics.n_trades as usize,
        regime_label: scenario.regime_label.clone(),
    }
}

fn trimmed_mean_10(values: &[f64]) -> f64 {
    let mut finite: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() {
        return 0.0;
    }
    let n = finite.len();
    if n < 5 {
        return finite.iter().sum::<f64>() / n as f64;
    }
    finite.sort_by(|a, b| a.total_cmp(b));
    let trim = (n as f64 * 0.10).floor() as usize;
    let slice = &finite[trim..(n - trim)];
    if slice.is_empty() {
        finite.iter().sum::<f64>() / n as f64
    } else {
        slice.iter().sum::<f64>() / slice.len() as f64
    }
}

fn cross_window_sortino(returns: &[f64], mean_return: f64) -> f64 {
    let finite: Vec<f64> = returns.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() || !mean_return.is_finite() {
        return 0.0;
    }
    let downside_sq_mean = finite
        .iter()
        .map(|&r| {
            let neg = r.min(0.0);
            neg * neg
        })
        .sum::<f64>()
        / finite.len() as f64;
    let downside_dev = downside_sq_mean.sqrt();
    if downside_dev <= 1e-9 {
        if mean_return > 1e-9 {
            10.0
        } else {
            0.0
        }
    } else {
        (mean_return / downside_dev).clamp(-10.0, 10.0)
    }
}

fn summarize(
    outcomes: Vec<WindowOutcome>,
    noise_floor: f64,
    wins_vs_parent: usize,
) -> PoolEvaluation {
    let profitable_fraction = if outcomes.is_empty() {
        0.0
    } else {
        outcomes
            .iter()
            .filter(|outcome| outcome.net_return_pct > 0.0)
            .count() as f64
            / outcomes.len() as f64
    };
    let returns: Vec<f64> = outcomes
        .iter()
        .map(|outcome| outcome.net_return_pct)
        .filter(|v| v.is_finite())
        .collect();
    let mean_net_return_pct = if returns.is_empty() {
        0.0
    } else {
        returns.iter().sum::<f64>() / returns.len() as f64
    };
    let trimmed_mean_net_return_pct = trimmed_mean_10(&returns);
    let sortino = cross_window_sortino(&returns, mean_net_return_pct);
    let worst_max_drawdown_pct = outcomes
        .iter()
        .map(|outcome| outcome.max_drawdown_pct.abs())
        .filter(|dd| dd.is_finite())
        .fold(0.0_f64, f64::max);
    let calmar = (trimmed_mean_net_return_pct / worst_max_drawdown_pct.max(1.0)).clamp(-10.0, 10.0);
    let mean_trades_per_window = if outcomes.is_empty() {
        0.0
    } else {
        outcomes.iter().map(|o| o.n_trades as f64).sum::<f64>() / outcomes.len() as f64
    };
    let risk_adjusted = 0.5 * sortino.clamp(-5.0, 5.0) + 0.5 * calmar.clamp(-5.0, 5.0);
    let breadth_bonus = (profitable_fraction - 0.5) * 4.0;
    let composite_fitness = trimmed_mean_net_return_pct + risk_adjusted + breadth_bonus;

    PoolEvaluation {
        outcomes,
        profitable_fraction,
        mean_net_return_pct,
        trimmed_mean_net_return_pct,
        sortino,
        calmar,
        worst_max_drawdown_pct,
        mean_trades_per_window,
        composite_fitness,
        noise_floor,
        wins_vs_parent,
    }
}

fn standard_error(deltas: &[f64]) -> f64 {
    if deltas.len() < 2 {
        return 0.0;
    }
    let mean = deltas.iter().sum::<f64>() / deltas.len() as f64;
    let variance = deltas
        .iter()
        .map(|delta| {
            let centered = *delta - mean;
            centered * centered
        })
        .sum::<f64>()
        / (deltas.len() - 1) as f64;
    variance.sqrt() / (deltas.len() as f64).sqrt()
}

#[cfg(test)]
mod tests {
    use super::{standard_error, summarize, WindowOutcome};

    #[test]
    fn noise_floor_is_sample_standard_error() {
        let deltas = [1.0, 3.0, 5.0];
        // sample std = 2; standard error = 2/sqrt(3).
        let expected = 2.0 / 3.0_f64.sqrt();
        assert!((standard_error(&deltas) - expected).abs() < 1e-12);
        assert_eq!(standard_error(&[1.0]), 0.0);
    }

    fn outcome(id: &str, net_return_pct: f64, max_drawdown_pct: f64, n_trades: usize) -> WindowOutcome {
        WindowOutcome {
            scenario_id: id.to_string(),
            net_return_pct,
            sharpe: 0.0,
            max_drawdown_pct,
            n_trades,
            regime_label: None,
        }
    }

    #[test]
    fn fraction_and_mean_use_all_windows() {
        let evaluation = summarize(
            vec![
                outcome("a", 2.0, 1.0, 1),
                outcome("b", -1.0, 2.0, 1),
                outcome("c", 0.0, 0.5, 1),
            ],
            0.0,
            0,
        );
        assert!((evaluation.profitable_fraction - 1.0 / 3.0).abs() < 1e-12);
        assert!((evaluation.mean_net_return_pct - 1.0 / 3.0).abs() < 1e-12);
        assert!((evaluation.worst_max_drawdown_pct - 2.0).abs() < 1e-12);
        assert!((evaluation.mean_trades_per_window - 1.0).abs() < 1e-12);
    }

    #[test]
    fn trimmed_mean_resists_single_window_outlier_spike() {
        // 10 windows: 8 modest negative/flat windows, 1 tiny loss, 1 huge +100% spike.
        // 10% trim drops lowest (-5.0) and highest (+100.0).
        let outcomes = vec![
            outcome("w0", -5.0, 5.0, 4),
            outcome("w1", -1.0, 2.0, 4),
            outcome("w2", -1.0, 2.0, 4),
            outcome("w3", 0.0, 1.0, 4),
            outcome("w4", 0.0, 1.0, 4),
            outcome("w5", 0.5, 1.0, 4),
            outcome("w6", 0.5, 1.0, 4),
            outcome("w7", 1.0, 1.0, 4),
            outcome("w8", 1.0, 1.0, 4),
            outcome("w9", 100.0, 3.0, 4),
        ];
        let eval = summarize(outcomes, 0.0, 0);
        // Arithmetic mean is heavily skewed by the +100 spike (~9.6%).
        assert!(eval.mean_net_return_pct > 9.0);
        // Trimmed mean drops -5.0 and +100.0, leaving sum = 1.0 over 8 windows = 0.125.
        assert!((eval.trimmed_mean_net_return_pct - 0.125).abs() < 1e-12);
    }

    #[test]
    fn sortino_and_calmar_handle_zero_downside_and_zero_drawdown_floor() {
        // Zero-trade / bear-flat: 0 returns, 0 drawdown -> Sortino = 0, Calmar = 0.
        let bear_flat = summarize(
            vec![outcome("a", 0.0, 0.0, 0), outcome("b", 0.0, 0.0, 0)],
            0.0,
            0,
        );
        assert_eq!(bear_flat.sortino, 0.0);
        assert_eq!(bear_flat.calmar, 0.0);

        // Positive mean with zero downside and zero drawdown -> capped cleanly.
        let all_up = summarize(
            vec![outcome("a", 2.0, 0.0, 5), outcome("b", 4.0, 0.2, 5)],
            0.0,
            0,
        );
        assert_eq!(all_up.sortino, 10.0);
        // Calmar floors worst_max_drawdown_pct at 1.0 -> trimmed_mean 3.0 / 1.0 = 3.0.
        assert!((all_up.calmar - 3.0).abs() < 1e-12);
    }

    #[test]
    fn composite_fitness_prefers_consistent_trend_capture_over_bear_flat_and_one_window_spike() {
        let consistent = summarize(
            (0..10)
                .map(|i| outcome(&format!("c{i}"), if i < 7 { 2.5 } else { -0.5 }, 3.0, 12))
                .collect(),
            0.0,
            0,
        );
        let bear_flat = summarize(
            (0..10)
                .map(|i| outcome(&format!("b{i}"), 0.0, 0.0, 0))
                .collect(),
            0.0,
            0,
        );
        let one_window_spike = summarize(
            vec![
                outcome("s0", 25.0, 8.0, 2),
                outcome("s1", -1.5, 4.0, 2),
                outcome("s2", -1.5, 4.0, 2),
                outcome("s3", -1.5, 4.0, 2),
                outcome("s4", -1.5, 4.0, 2),
                outcome("s5", -1.5, 4.0, 2),
                outcome("s6", -1.5, 4.0, 2),
                outcome("s7", -1.5, 4.0, 2),
                outcome("s8", -1.5, 4.0, 2),
                outcome("s9", -1.5, 4.0, 2),
            ],
            0.0,
            0,
        );
        assert!(consistent.composite_fitness > bear_flat.composite_fitness);
        assert!(consistent.composite_fitness > one_window_spike.composite_fitness);
    }
}

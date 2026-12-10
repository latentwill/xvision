"""Unit tests for `quant_stats_gate`, `qtmath` HMM causality, and curated replay seeds."""

from __future__ import annotations

import json
import math
from pathlib import Path
import sys

import numpy as np
import qtmath as qm

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.strategies import quant_stats_gate as qsg  # noqa: E402
from scripts.xvn_dataset_v2 import extract_qtmath_replay_seeds as seed_ext  # noqa: E402


def test_dsr_drops_strictly_as_n_trials_increases() -> None:
    rng = np.random.default_rng(7)
    returns = rng.normal(loc=0.0012, scale=0.015, size=2190)

    r1 = qsg.evaluate_sweep_significance(
        returns,
        n_trials=1,
        sr_std_across_trials=0.025,
        periods_per_year=2190.0,
    )
    r25 = qsg.evaluate_sweep_significance(
        returns,
        n_trials=25,
        sr_std_across_trials=0.025,
        periods_per_year=2190.0,
    )
    r168 = qsg.evaluate_sweep_significance(
        returns,
        n_trials=168,
        sr_std_across_trials=0.025,
        periods_per_year=2190.0,
    )

    assert r1["deflated_sharpe_prob"] > r25["deflated_sharpe_prob"] > r168["deflated_sharpe_prob"]
    assert r1["expected_max_sr0"] == 0.0
    assert r168["expected_max_sr0"] > r25["expected_max_sr0"] > r1["expected_max_sr0"]
    assert r168["false_win_prob_5pct"] > r25["false_win_prob_5pct"] > r1["false_win_prob_5pct"]


def test_annualized_to_per_period_sharpe_matches_qtmath() -> None:
    ppy = 2190.0
    sr_ann = 1.4479
    sr_std_ann = 0.85
    n_obs = 2177
    n_trials = 228

    sr_per = qsg.annualized_to_per_period_sharpe(sr_ann, ppy)
    sr_std_per = qsg.annualized_to_per_period_sharpe(sr_std_ann, ppy)
    assert math.isclose(sr_per, sr_ann / math.sqrt(ppy), rel_tol=1e-12)

    res = qsg.evaluate_summary_sharpe_significance(
        sr_annualized=sr_ann,
        n_obs=n_obs,
        n_trials=n_trials,
        sr_std_annualized=sr_std_ann,
        periods_per_year=ppy,
        skew=0.0,
        raw_kurtosis=3.0,
    )

    expected_t = float(qm.sharpe_t_stat(sr_per, n_obs))
    expected_psr = float(qm.research.probabilistic_sharpe_ratio(sr_per, 0.0, n_obs, skew=0.0, kurtosis=3.0))
    expected_dsr = float(qm.research.deflated_sharpe_ratio(sr_per, n_trials, sr_std_per, n_obs, skew=0.0, kurtosis=3.0))

    assert math.isclose(res["sr_per_period"], sr_per, abs_tol=1e-6)
    assert math.isclose(res["sharpe_t_stat"], expected_t, abs_tol=1e-6)
    assert math.isclose(res["psr_vs_zero"], expected_psr, abs_tol=1e-6)
    assert math.isclose(res["deflated_sharpe_prob"], expected_dsr, abs_tol=1e-6)
    assert res["raw_kurtosis"] == 3.0


def test_hmm_filter_is_strictly_causal() -> None:
    rng = np.random.default_rng(42)
    train_rets = np.concatenate(
        [
            rng.normal(0.0005, 0.008, size=300),
            rng.normal(-0.002, 0.030, size=150),
            rng.normal(0.001, 0.015, size=250),
        ]
    )
    P, means, stds, _ = qm.research.fit_gaussian_hmm(train_rets, n_states=3, seed=42)

    val_rets = rng.normal(0.0, 0.015, size=200)
    t_cutoff = 85

    perturbed = val_rets.copy()
    perturbed[t_cutoff + 1 :] = perturbed[t_cutoff + 1 :] * -4.5 + 0.08

    probs_orig = qm.research.hmm_filter(val_rets, P, means, stds)
    probs_pert = qm.research.hmm_filter(perturbed, P, means, stds)

    assert np.array_equal(probs_orig[: t_cutoff + 1], probs_pert[: t_cutoff + 1])
    assert not np.allclose(probs_orig[t_cutoff + 1 :], probs_pert[t_cutoff + 1 :])


def test_qtmath_replay_seeds_exclude_options_and_equity_factors() -> None:
    seed_path = ROOT / "data" / "replay_seeds" / "qtmath_v3_seeds.json"
    assert seed_path.is_file()
    payload = json.loads(seed_path.read_text(encoding="utf-8"))
    seeds = payload["seeds"]

    assert 20 <= len(seeds) <= 25
    assert payload["count"] == len(seeds)

    levels = {s["level"] for s in seeds}
    ids = {s["formula_id"] for s in seeds}
    assert levels == {2, 3, 5, 8, 9, 10}
    assert 6 not in levels and 7 not in levels
    assert "8.1" not in ids and "8.2" not in ids
    assert set(seed_ext.INCLUDED_FORMULA_IDS) == ids

#!/usr/bin/env python3
"""Multiple-testing, Probabilistic Sharpe, and Deflated Sharpe gate backed by `qtmath`.

All `qtmath` PSR / DSR functions (`qtmath.level10_research_ml`) expect **per-period**
(non-annualized) Sharpe ratios and **raw kurtosis** (3.0 for normal, i.e.
`scipy.stats.kurtosis(..., fisher=False)`). Annualized Sharpe ratios are converted via
`sr_per_period = sr_annual / sqrt(periods_per_year)`.

Standard Xvision crypto 24/7 bar conventions (`periods_per_year`):
  - `15m`: 35040.0 (96 * 365)
  - `4h`:  2190.0  (6 * 365)
  - `8h`:  1095.0  (3 * 365)
  - `1d`:  365.0
"""

from __future__ import annotations

import argparse
import json
import math
from pathlib import Path
from typing import Any, Iterable

import numpy as np
import qtmath as qm
from scipy import stats


PERIODS_PER_YEAR_BY_TF: dict[str, float] = {
    "15m": 35040.0,
    "4h": 2190.0,
    "8h": 1095.0,
    "1d": 365.0,
}


def annualized_to_per_period_sharpe(sr_annual: float, periods_per_year: float) -> float:
    """Convert an annualized Sharpe ratio to per-period units."""
    if periods_per_year <= 0:
        raise ValueError("periods_per_year must be > 0")
    return float(sr_annual) / math.sqrt(float(periods_per_year))


def per_period_to_annualized_sharpe(sr_per_period: float, periods_per_year: float) -> float:
    """Convert a per-period Sharpe ratio to annualized units."""
    if periods_per_year <= 0:
        raise ValueError("periods_per_year must be > 0")
    return float(sr_per_period) * math.sqrt(float(periods_per_year))


def _run_qtmath_significance(
    *,
    sr_per_period: float,
    sr_annualized: float,
    n_obs: int,
    n_trials: int,
    sr_std_across_trials: float,
    periods_per_year: float,
    skew: float,
    raw_kurtosis: float,
    dsr_threshold: float,
    t_stat_threshold: float,
    gaussian_fallback: bool = False,
) -> dict[str, Any]:
    if n_trials < 1:
        raise ValueError("n_trials must be >= 1")
    if periods_per_year <= 0:
        raise ValueError("periods_per_year must be > 0")

    sr_std_clean = max(0.0, float(sr_std_across_trials))
    false_win_prob = float(qm.prob_at_least_one_false_win(int(n_trials), alpha=0.05))
    expected_max_sr0 = float(qm.research.expected_max_sharpe(int(n_trials), sr_std_clean))

    if n_obs < 2:
        return {
            "n_obs": int(n_obs),
            "n_trials": int(n_trials),
            "periods_per_year": float(periods_per_year),
            "sr_per_period": float(sr_per_period),
            "sr_annualized": float(sr_annualized),
            "sr_std_across_trials": sr_std_clean,
            "skew": float(skew),
            "raw_kurtosis": float(raw_kurtosis),
            "sharpe_t_stat": 0.0,
            "false_win_prob_5pct": false_win_prob,
            "expected_max_sr0": expected_max_sr0,
            "psr_vs_zero": 0.0,
            "deflated_sharpe_prob": 0.0,
            "passes_dsr_gate": False,
            "gaussian_fallback": gaussian_fallback,
        }

    t_stat = float(qm.sharpe_t_stat(float(sr_per_period), int(n_obs)))

    used_skew = float(skew)
    used_kurt = float(raw_kurtosis)
    used_fallback = gaussian_fallback
    try:
        psr_zero = float(
            qm.research.probabilistic_sharpe_ratio(
                float(sr_per_period),
                0.0,
                int(n_obs),
                skew=used_skew,
                kurtosis=used_kurt,
            )
        )
        dsr_prob = float(
            qm.research.deflated_sharpe_ratio(
                float(sr_per_period),
                int(n_trials),
                sr_std_clean,
                int(n_obs),
                skew=used_skew,
                kurtosis=used_kurt,
            )
        )
    except ValueError:
        # Guard against rare negative PSR denominator on extreme sample skew/kurtosis.
        used_skew = 0.0
        used_kurt = 3.0
        used_fallback = True
        psr_zero = float(
            qm.research.probabilistic_sharpe_ratio(
                float(sr_per_period),
                0.0,
                int(n_obs),
                skew=used_skew,
                kurtosis=used_kurt,
            )
        )
        dsr_prob = float(
            qm.research.deflated_sharpe_ratio(
                float(sr_per_period),
                int(n_trials),
                sr_std_clean,
                int(n_obs),
                skew=used_skew,
                kurtosis=used_kurt,
            )
        )

    passes = bool(dsr_prob >= dsr_threshold and t_stat >= t_stat_threshold)
    return {
        "n_obs": int(n_obs),
        "n_trials": int(n_trials),
        "periods_per_year": float(periods_per_year),
        "sr_per_period": round(float(sr_per_period), 6),
        "sr_annualized": round(float(sr_annualized), 6),
        "sr_std_across_trials": round(sr_std_clean, 6),
        "skew": round(used_skew, 6),
        "raw_kurtosis": round(used_kurt, 6),
        "sharpe_t_stat": round(t_stat, 6),
        "false_win_prob_5pct": round(false_win_prob, 6),
        "expected_max_sr0": round(expected_max_sr0, 6),
        "psr_vs_zero": round(psr_zero, 6),
        "deflated_sharpe_prob": round(dsr_prob, 6),
        "passes_dsr_gate": passes,
        "gaussian_fallback": used_fallback,
    }


def evaluate_sweep_significance(
    returns_series: Iterable[float],
    n_trials: int,
    sr_std_across_trials: float,
    periods_per_year: float,
    *,
    dsr_threshold: float = 0.95,
    t_stat_threshold: float = 2.0,
) -> dict[str, Any]:
    """Compute multiple-testing, PSR, and DSR gate metrics from a per-bar return series.

    Args:
        returns_series: 1-D sequence of per-bar simple or log returns.
        n_trials: Total candidate strategies/configs swept in the search.
        sr_std_across_trials: Cross-sectional standard deviation of **per-period**
            Sharpe ratios across the `n_trials` candidates.
        periods_per_year: Number of return bars per year (e.g., 2190 for 4h, 35040 for 15m).
        dsr_threshold: Minimum Deflated Sharpe Ratio probability to pass.
        t_stat_threshold: Minimum Sharpe t-statistic to pass.
    """
    r = np.asarray(list(returns_series), dtype=float)
    r = r[np.isfinite(r)]
    n_obs = int(r.size)
    if n_obs < 2:
        return _run_qtmath_significance(
            sr_per_period=0.0,
            sr_annualized=0.0,
            n_obs=n_obs,
            n_trials=n_trials,
            sr_std_across_trials=sr_std_across_trials,
            periods_per_year=periods_per_year,
            skew=0.0,
            raw_kurtosis=3.0,
            dsr_threshold=dsr_threshold,
            t_stat_threshold=t_stat_threshold,
        )

    std = float(r.std(ddof=1))
    if std <= 1e-12:
        return _run_qtmath_significance(
            sr_per_period=0.0,
            sr_annualized=0.0,
            n_obs=n_obs,
            n_trials=n_trials,
            sr_std_across_trials=sr_std_across_trials,
            periods_per_year=periods_per_year,
            skew=0.0,
            raw_kurtosis=3.0,
            dsr_threshold=dsr_threshold,
            t_stat_threshold=t_stat_threshold,
        )

    sr_per_period = float(r.mean() / std)
    sr_annualized = per_period_to_annualized_sharpe(sr_per_period, periods_per_year)
    skew_val = float(stats.skew(r, bias=False)) if n_obs >= 3 else 0.0
    kurt_val = float(stats.kurtosis(r, fisher=False, bias=False)) if n_obs >= 4 else 3.0
    if not math.isfinite(skew_val):
        skew_val = 0.0
    if not math.isfinite(kurt_val) or kurt_val < 1.0:
        kurt_val = 3.0

    return _run_qtmath_significance(
        sr_per_period=sr_per_period,
        sr_annualized=sr_annualized,
        n_obs=n_obs,
        n_trials=n_trials,
        sr_std_across_trials=sr_std_across_trials,
        periods_per_year=periods_per_year,
        skew=skew_val,
        raw_kurtosis=kurt_val,
        dsr_threshold=dsr_threshold,
        t_stat_threshold=t_stat_threshold,
    )


def evaluate_summary_sharpe_significance(
    sr_annualized: float,
    n_obs: int,
    n_trials: int,
    sr_std_annualized: float,
    periods_per_year: float,
    *,
    skew: float = 0.0,
    raw_kurtosis: float = 3.0,
    dsr_threshold: float = 0.95,
    t_stat_threshold: float = 2.0,
) -> dict[str, Any]:
    """Evaluate PSR/DSR from already-recorded annualized Sharpe metrics (normal-moment assumption by default)."""
    sr_per_period = annualized_to_per_period_sharpe(sr_annualized, periods_per_year)
    sr_std_per_period = annualized_to_per_period_sharpe(sr_std_annualized, periods_per_year)
    return _run_qtmath_significance(
        sr_per_period=sr_per_period,
        sr_annualized=float(sr_annualized),
        n_obs=n_obs,
        n_trials=n_trials,
        sr_std_across_trials=sr_std_per_period,
        periods_per_year=periods_per_year,
        skew=skew,
        raw_kurtosis=raw_kurtosis,
        dsr_threshold=dsr_threshold,
        t_stat_threshold=t_stat_threshold,
        gaussian_fallback=(skew == 0.0 and raw_kurtosis == 3.0),
    )


def per_period_trial_sharpe_std(
    annual_sharpes_and_periods: Iterable[tuple[float, float]],
) -> float:
    """Compute cross-sectional std of per-period Sharpes across swept trial candidates."""
    per_period_srs = [
        annualized_to_per_period_sharpe(sr_ann, ppy)
        for sr_ann, ppy in annual_sharpes_and_periods
        if math.isfinite(sr_ann) and abs(sr_ann) < 50.0 and ppy > 0
    ]
    if len(per_period_srs) < 2:
        return 0.0
    return float(np.std(per_period_srs, ddof=1))


def format_dsr_markdown_table(rows: list[tuple[str, dict[str, Any]]]) -> list[str]:
    """Render a Markdown table for `REPORT.md` from `(label, metrics_dict)` pairs."""
    lines = [
        "| Portfolio / Specialist | n_obs | Trials | Ann SR (Per-Bar SR) | t-stat | SR0 (Per-Bar) | PSR(>0) | DSR | Pass DSR Gate |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---|",
    ]
    for label, m in rows:
        lines.append(
            f"| {label} | {m['n_obs']} | {m['n_trials']} | "
            f"{m['sr_annualized']:.3f} ({m['sr_per_period']:.4f}) | "
            f"{m['sharpe_t_stat']:.2f} | {m['expected_max_sr0']:.4f} | "
            f"{m['psr_vs_zero']:.4f} | {m['deflated_sharpe_prob']:.4f} | "
            f"`{m['passes_dsr_gate']}` |"
        )
    return lines


def audit_summary_file(summary_path: Path) -> dict[str, Any]:
    """Read-only backfill audit of an existing `summary.json` without re-running backtests."""
    data = json.loads(summary_path.read_text(encoding="utf-8"))
    stage = str(data.get("stage", summary_path.parent.name))
    n_trials = int(data.get("total_configs_evaluated") or 1)

    trial_pairs: list[tuple[float, float]] = []
    default_ppy = float(data.get("bars_per_year_15m") or 2190.0)

    if "phase2_rows" in data and "phase3_top25" in data and stage == "alpha-hunt-stage-a-v3":
        for row in data.get("phase2_rows") or []:
            tf_key = str(row.get("tf_key") or "4h")
            ppy = PERIODS_PER_YEAR_BY_TF.get(tf_key, 2190.0)
            sh = row.get("sharpe")
            if isinstance(sh, (int, float)):
                trial_pairs.append((float(sh), ppy))
        for row in data.get("phase3_top25") or []:
            tf_key = str(row.get("tf_key") or "4h")
            ppy = PERIODS_PER_YEAR_BY_TF.get(tf_key, 2190.0)
            sh = (row.get("val") or {}).get("sharpe")
            if isinstance(sh, (int, float)):
                trial_pairs.append((float(sh), ppy))
    else:
        for row in data.get("phase1_rows") or []:
            sh = row.get("sharpe")
            if isinstance(sh, (int, float)):
                trial_pairs.append((float(sh), default_ppy))
        for row in data.get("phase2_rows") or []:
            sh = (row.get("val") or {}).get("sharpe")
            if isinstance(sh, (int, float)):
                trial_pairs.append((float(sh), default_ppy))

    sr_std_per_period = per_period_trial_sharpe_std(trial_pairs)

    val_1pct = (data.get("val_2024_ablation") or {}).get("1.0pct") or {}
    specialists_meta = data.get("selected_specialists") or {}
    val_sp = val_1pct.get("specialists") or {}
    results: dict[str, Any] = {}

    for key, sp_metrics in val_sp.items():
        tf_key = str((specialists_meta.get(key) or {}).get("tf_key") or ("15m" if default_ppy > 5000 else "4h"))
        ppy = PERIODS_PER_YEAR_BY_TF.get(tf_key, default_ppy)
        n_obs = int(sp_metrics.get("n_bars") or int(ppy))
        sr_ann = float(sp_metrics.get("sharpe") or 0.0)
        sr_std_ann = sr_std_per_period * math.sqrt(ppy)
        results[f"specialist:{key}"] = evaluate_summary_sharpe_significance(
            sr_annualized=sr_ann,
            n_obs=n_obs,
            n_trials=n_trials,
            sr_std_annualized=sr_std_ann,
            periods_per_year=ppy,
        )

    blend = val_1pct.get("static_equal_blend") or {}
    if blend:
        n_obs = int(blend.get("n_bars") or int(default_ppy))
        sr_ann = float(blend.get("sharpe") or 0.0)
        sr_std_ann = sr_std_per_period * math.sqrt(default_ppy)
        results["static_equal_blend"] = evaluate_summary_sharpe_significance(
            sr_annualized=sr_ann,
            n_obs=n_obs,
            n_trials=n_trials,
            sr_std_annualized=sr_std_ann,
            periods_per_year=default_ppy,
        )

    return {
        "stage": stage,
        "summary_path": str(summary_path),
        "n_trials": n_trials,
        "trial_sample_count": len(trial_pairs),
        "sr_std_per_period_across_trials": round(sr_std_per_period, 6),
        "note": "Read-only backfill uses Gaussian moments (skew=0, raw_kurtosis=3.0) because summary.json does not store raw bar-return arrays.",
        "entities": results,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Backfill DSR / multiple-testing significance audit on summary.json reports.")
    parser.add_argument("--audit", nargs="+", required=True, help="One or more summary.json paths to audit.")
    parser.add_argument("--json", action="store_true", help="Emit JSON output instead of Markdown tables.")
    args = parser.parse_args()

    audits = [audit_summary_file(Path(p)) for p in args.audit]
    if args.json:
        print(json.dumps(audits, indent=2))
        return

    for audit in audits:
        print(f"\n=== {audit['stage']} ({audit['summary_path']}) ===")
        print(
            f"n_trials={audit['n_trials']} | trial_sample_count={audit['trial_sample_count']} | "
            f"sr_std_per_period={audit['sr_std_per_period_across_trials']:.6f}"
        )
        print(f"Note: {audit['note']}\n")
        rows = list(audit["entities"].items())
        for line in format_dsr_markdown_table(rows):
            print(line)


if __name__ == "__main__":
    main()

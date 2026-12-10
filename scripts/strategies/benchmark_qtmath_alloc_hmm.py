#!/usr/bin/env python3
"""Offline qtmath Portfolio Shrinkage & Causal HMM Regime Benchmark (Train -> 2024 Val Only).

Strict guardrails:
  - 100% CPU-only Python, zero LLM calls, zero edits to Rust `regime_router.rs`.
  - Fits Ledoit-Wolf covariance shrinkage and 3-state Gaussian HMM strictly on
    `2022–2023 Train` (`2022-06-15..2023-12-31`).
  - Evaluates strictly out-of-sample on `2024 Val` (`2024-01-03..2024-12-31`).
  - NEVER touches or reads `2025 Sealed Test`.
"""

from __future__ import annotations

from collections import Counter
from datetime import datetime, timezone
import gzip
import json
import math
from pathlib import Path
import shutil
import sqlite3
import sys
from typing import Any

import numpy as np
import qtmath as qm

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.strategies import alpha_hunt_stage_a_v2 as v2  # noqa: E402

BUCKETS = ("trend", "expansion", "chop", "crash")
BARS_PER_YEAR_4H = 2190.0
SANDBOX = Path("/tmp/xvn-qtmath-bench")
V3_SUMMARY_PATH = ROOT / "reports" / "alpha-hunt-stage-a-v3" / "summary.json"
REPORT_DIR = ROOT / "reports" / "qtmath-benchmarks"


def _ts_epoch(raw: str) -> float:
    return datetime.fromisoformat(raw.strip().replace("Z", "+00:00")).timestamp()


def init_train_val_sandbox(xvn_home: Path, env: dict[str, str], xvn_bin: str) -> dict[str, str]:
    """Initialize an isolated $XVN_HOME with ONLY Train and 2024 Val scenarios (no 2025 Sealed Test)."""
    if xvn_home.exists():
        shutil.rmtree(xvn_home)
    xvn_home.mkdir(parents=True, exist_ok=True)
    cfg_dir = xvn_home / "config"
    cfg_dir.mkdir(parents=True, exist_ok=True)
    if (ROOT / "config" / "default.toml").is_file():
        shutil.copy2(ROOT / "config" / "default.toml", cfg_dir / "default.toml")
    v2.run_xvn(["init"], env, xvn_bin)

    src_db = Path.home() / ".xvn" / "xvn.db"
    dst_db = xvn_home / "xvn.db"
    if not src_db.is_file():
        raise FileNotFoundError(f"Missing cached bar DB at {src_db}")

    with sqlite3.connect(f"file:{src_db}?mode=ro", uri=True) as src, sqlite3.connect(dst_db) as dst:
        rows = src.execute(
            "SELECT cache_key, asset, granularity, window_start, window_end, data_source, fetched_at, bar_count, bars_blob, compression "
            "FROM bars_cache WHERE asset IN ('BTC/USD', 'ETH/USD', 'SOL/USD')"
        ).fetchall()
        dst.executemany(
            "INSERT OR IGNORE INTO bars_cache (cache_key, asset, granularity, window_start, window_end, data_source, fetched_at, bar_count, bars_blob, compression) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            rows,
        )
        dst.commit()

    scenarios: dict[str, str] = {}
    for key in ("train", "val"):
        start, end = v2.SPLITS[key]
        warmup = "40" if key == "train" else "120"
        _, sc, _ = v2.run_xvn(
            [
                "scenario",
                "create",
                "--name",
                f"qtmath_{key}",
                "--from",
                start,
                "--to",
                end,
                "--maker-bps",
                "2",
                "--taker-bps",
                "5",
                "--slippage",
                "linear:2",
                "--warmup-bars",
                warmup,
                "--json",
            ],
            env,
            xvn_bin,
        )
        scenarios[key] = sc["id"]
    return scenarios


def load_btc_4h_closes(db_path: Path, start_date: str, end_date: str) -> tuple[list[str], np.ndarray]:
    """Load deduplicated chronological BTC/USD 4Hour close prices strictly inside [start_date, end_date]."""
    start_ts = _ts_epoch(f"{start_date}T00:00:00+00:00")
    end_ts = _ts_epoch(f"{end_date}T23:59:59+00:00")

    by_ts: dict[float, tuple[str, float]] = {}
    with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True) as conn:
        rows = conn.execute(
            "SELECT bars_blob, compression FROM bars_cache WHERE asset='BTC/USD' AND granularity='4Hour'"
        ).fetchall()
        for blob, comp in rows:
            raw = gzip.decompress(blob) if comp == "gzip" else blob
            for line in raw.decode("utf-8").splitlines():
                line = line.strip()
                if not line:
                    continue
                bar = json.loads(line)
                t_str = str(bar["t"])
                ep = _ts_epoch(t_str)
                if start_ts <= ep <= end_ts:
                    by_ts[ep] = (t_str, float(bar["c"]))

    ordered = [by_ts[ep] for ep in sorted(by_ts)]
    timestamps = [t for t, _ in ordered]
    closes = np.asarray([c for _, c in ordered], dtype=float)
    return timestamps, closes


def series_to_matrix(series_data: dict[str, Any], buckets: tuple[str, ...] = BUCKETS) -> tuple[list[str], np.ndarray]:
    """Convert `scale_series` output into `(timestamps, (T, K) return matrix)`."""
    all_ts: list[str] = list(series_data["all_ts"])
    ret_series = series_data["ret_series"]
    mat = np.column_stack(
        [np.asarray([ret_series.get(b, {}).get(ts, 0.0) for ts in all_ts], dtype=float) for b in buckets]
    )
    return all_ts, mat


def count_state_transitions(states: list[str] | np.ndarray) -> tuple[int, float]:
    """Count regime switches and average dwell length in bars."""
    seq = list(states)
    if not seq:
        return 0, 0.0
    switches = sum(1 for i in range(1, len(seq)) if seq[i] != seq[i - 1])
    runs = switches + 1
    return switches, round(len(seq) / runs, 2)


def router_bar_regimes(all_ts: list[str], router_report: dict[str, Any]) -> list[str]:
    """Expand sparse `regime_router.rs` transition log into a per-bar active regime list on `all_ts`."""
    transitions = sorted(router_report.get("transitions") or [], key=lambda t: _ts_epoch(t["timestamp"]))
    trans_epochs = [_ts_epoch(t["timestamp"]) for t in transitions]
    active = transitions[0].get("from_regime", "chop") if transitions else "chop"
    t_idx = 0
    out: list[str] = []
    for ts in all_ts:
        ts_sec = _ts_epoch(ts)
        while t_idx < len(transitions) and trans_epochs[t_idx] <= ts_sec:
            active = str(transitions[t_idx]["to_regime"])
            t_idx += 1
        out.append(active)
    return out


def align_hmm_probs_causally(
    val_ts: list[str],
    btc_ret_ts: list[str],
    hmm_probs: np.ndarray,
    init_probs: np.ndarray,
) -> np.ndarray:
    """Align causal HMM filtered probabilities to `val_ts` using only timestamps <= `t`."""
    btc_epochs = np.asarray([_ts_epoch(t) for t in btc_ret_ts], dtype=float)
    aligned = np.zeros((len(val_ts), hmm_probs.shape[1]), dtype=float)
    for i, ts in enumerate(val_ts):
        ep = _ts_epoch(ts)
        idx = int(np.searchsorted(btc_epochs, ep, side="right")) - 1
        aligned[i] = hmm_probs[idx] if idx >= 0 else init_probs
    return aligned


def run_benchmark() -> dict[str, Any]:
    if not V3_SUMMARY_PATH.is_file():
        raise FileNotFoundError(f"Missing v3 summary at {V3_SUMMARY_PATH}")
    v3_summary = json.loads(V3_SUMMARY_PATH.read_text(encoding="utf-8"))
    specialists = v3_summary["selected_specialists"]
    selected_router = v3_summary["track4_router_calibration"]["selected_router"]

    xvn_bin = v2.resolve_xvn_bin()
    env = v2.sandbox_env(SANDBOX)
    REPORT_DIR.mkdir(parents=True, exist_ok=True)
    tmp_strats = SANDBOX / "strategy_files"

    try:
        scenarios = init_train_val_sandbox(SANDBOX, env, xvn_bin)
        tmp_strats.mkdir(parents=True, exist_ok=True)
        applied_ids: set[str] = set()

        train_run_ids: dict[str, str] = {}
        val_run_ids: dict[str, str] = {}
        for bucket in BUCKETS:
            sp = specialists[bucket]
            sid = sp["strategy_id"]
            b_tr = v2.build_bundle(
                sid,
                sp["family"],
                sp["tf_key"],
                ["BTC/USD", "ETH/USD"],
                sp["exec_mode"],
                sp["exit_variant"],
                sl_pct=float(sp["sl_pct"]),
            )
            tr_res = v2.apply_and_eval(b_tr, scenarios["train"], tmp_strats, env, xvn_bin, applied_ids)
            train_run_ids[bucket] = tr_res["run_id"]

            b_val = v2.build_bundle(
                f"{sid}_v",
                sp["family"],
                sp["tf_key"],
                ["BTC/USD", "ETH/USD", "SOL/USD"],
                sp["exec_mode"],
                sp["exit_variant"],
                sl_pct=float(sp["sl_pct"]),
            )
            val_res = v2.apply_and_eval(b_val, scenarios["val"], tmp_strats, env, xvn_bin, applied_ids)
            val_run_ids[bucket] = val_res["run_id"]

            # Also register route for regime_router.rs evaluation on Val
            weights = {"trend": 0.85, "expansion": 0.80, "chop": 0.65, "crash": 0.50}
            v2.run_xvn(
                ["regime-router", "set-route", bucket, "--strategy", sid, "--weight", str(weights[bucket]), "--enabled", "true", "--json"],
                env,
                xvn_bin,
            )

        # Frozen 1.0% equity-at-risk scaling
        sc_1pct = v2.compute_sizing_scales(specialists, 0.01, lev_cap=3.0)
        s_train = v2.scale_series(SANDBOX, train_run_ids, sc_1pct)
        s_val = v2.scale_series(SANDBOX, val_run_ids, sc_1pct)

        train_ts, train_returns = series_to_matrix(s_train, BUCKETS)
        val_ts, val_returns = series_to_matrix(s_val, BUCKETS)

        # ------------------------------------------------------------------
        # 1. Ledoit-Wolf Shrinkage vs. Static Equal-Weight Blend (Train -> Val)
        # ------------------------------------------------------------------
        sigma_sample_train = qm.linear_algebra.covariance_matrix(train_returns)
        sigma_lw, lw_delta = qm.linear_algebra.ledoit_wolf_covariance(train_returns)
        cond_sample = float(qm.linear_algebra.condition_number(sigma_sample_train))
        cond_lw = float(qm.linear_algebra.condition_number(sigma_lw))

        w_lw_unconstrained = np.asarray(qm.linear_algebra.min_variance_weights(sigma_lw), dtype=float)
        w_lw_clipped = np.clip(w_lw_unconstrained, 0.0, None)
        w_lw_long_only = w_lw_clipped / float(w_lw_clipped.sum()) if float(w_lw_clipped.sum()) > 0 else np.full(4, 0.25)
        w_equal = np.full(4, 0.25, dtype=float)

        sigma_val = qm.linear_algebra.covariance_matrix(val_returns)
        eq_val_rets = (val_returns @ w_equal).tolist()
        lw_val_rets = (val_returns @ w_lw_long_only).tolist()
        lw_uncon_val_rets = (val_returns @ w_lw_unconstrained).tolist()

        eq_metrics = v2.metrics_from_bar_returns(eq_val_rets, bars_per_year=BARS_PER_YEAR_4H)
        lw_metrics = v2.metrics_from_bar_returns(lw_val_rets, bars_per_year=BARS_PER_YEAR_4H)
        lw_uncon_metrics = v2.metrics_from_bar_returns(lw_uncon_val_rets, bars_per_year=BARS_PER_YEAR_4H)

        eq_vol_bar = float(qm.linear_algebra.portfolio_volatility(w_equal, sigma_val))
        lw_vol_bar = float(qm.linear_algebra.portfolio_volatility(w_lw_long_only, sigma_val))
        lw_uncon_vol_bar = float(qm.linear_algebra.portfolio_volatility(w_lw_unconstrained, sigma_val))

        shrinkage_section = {
            "train_bars": int(train_returns.shape[0]),
            "val_bars": int(val_returns.shape[0]),
            "ledoit_wolf_delta": round(float(lw_delta), 6),
            "train_sample_condition_number": round(cond_sample, 4),
            "train_lw_condition_number": round(cond_lw, 4),
            "weights_equal": {b: round(float(w_equal[i]), 6) for i, b in enumerate(BUCKETS)},
            "weights_lw_min_var_unconstrained": {b: round(float(w_lw_unconstrained[i]), 6) for i, b in enumerate(BUCKETS)},
            "weights_lw_min_var_long_only": {b: round(float(w_lw_long_only[i]), 6) for i, b in enumerate(BUCKETS)},
            "val_eval": {
                "static_equal_weight": {
                    **eq_metrics,
                    "portfolio_vol_per_bar": round(eq_vol_bar, 6),
                    "portfolio_vol_annualized": round(eq_vol_bar * math.sqrt(BARS_PER_YEAR_4H), 6),
                },
                "lw_min_var_long_only": {
                    **lw_metrics,
                    "portfolio_vol_per_bar": round(lw_vol_bar, 6),
                    "portfolio_vol_annualized": round(lw_vol_bar * math.sqrt(BARS_PER_YEAR_4H), 6),
                },
                "lw_min_var_unconstrained": {
                    **lw_uncon_metrics,
                    "portfolio_vol_per_bar": round(lw_uncon_vol_bar, 6),
                    "portfolio_vol_annualized": round(lw_uncon_vol_bar * math.sqrt(BARS_PER_YEAR_4H), 6),
                },
            },
        }

        # ------------------------------------------------------------------
        # 2. Causal Gaussian HMM vs. Rule-Based regime_router.rs (Train -> Val)
        # ------------------------------------------------------------------
        db_path = SANDBOX / "xvn.db"
        btc_tr_ts, btc_tr_closes = load_btc_4h_closes(db_path, v2.SPLITS["train"][0], v2.SPLITS["train"][1])
        btc_val_ts, btc_val_closes = load_btc_4h_closes(db_path, v2.SPLITS["val"][0], v2.SPLITS["val"][1])

        btc_train_rets = np.asarray(qm.log_returns(btc_tr_closes), dtype=float)
        btc_val_rets = np.asarray(qm.log_returns(btc_val_closes), dtype=float)
        btc_val_ret_ts = btc_val_ts[1:]

        P, means, stds, train_ll = qm.research.fit_gaussian_hmm(btc_train_rets, n_states=3, seed=42)
        P_arr = np.asarray(P, dtype=float)
        means_arr = np.asarray(means, dtype=float)
        stds_arr = np.asarray(stds, dtype=float)
        durations = np.asarray(qm.research.expected_duration(P_arr), dtype=float)
        stat_dist = np.asarray(qm.research.stationary_distribution(P_arr), dtype=float)

        # Label states purely from Train volatility ordering (0=low_vol, 1=mid_vol, 2=high_vol_crash)
        order_by_vol = [int(i) for i in np.argsort(stds_arr)]
        state_labels = {
            order_by_vol[0]: "low_vol",
            order_by_vol[1]: "mid_vol",
            order_by_vol[2]: "high_vol_crash",
        }
        crash_state = order_by_vol[2]

        # Strictly causal forward filtering P(s_t | r_1..r_t) on 2024 Val
        val_hmm_probs = np.asarray(qm.research.hmm_filter(btc_val_rets, P_arr, means_arr, stds_arr), dtype=float)
        aligned_probs = align_hmm_probs_causally(val_ts, btc_val_ret_ts, val_hmm_probs, stat_dist)

        hmm_hard_states = [state_labels[int(np.argmax(row))] for row in aligned_probs]
        hmm_crash_prob_series = aligned_probs[:, crash_state]
        hmm_transitions, hmm_avg_dwell = count_state_transitions(hmm_hard_states)
        hmm_crash_switches, hmm_crash_dwell = count_state_transitions(["crash" if s == "high_vol_crash" else "non_crash" for s in hmm_hard_states])

        # Apply frozen Train-calibrated router thresholds & evaluate regime_router.rs on 2024 Val
        v2.run_xvn(
            [
                "regime-router",
                "set-thresholds",
                "--trend-adx",
                "22.0",
                "--expansion-vol-pct",
                "72.0",
                "--crash-vol-pct",
                str(selected_router["crash_vol_pct"]),
                "--crash-drawdown-pct",
                str(selected_router["crash_drawdown_pct"]),
                "--drawdown-window-bars",
                str(selected_router["drawdown_window_bars"]),
                "--min-dwell-bars",
                str(selected_router["min_dwell_bars"]),
                "--crash-cash-floor-pct",
                "0.5",
                "--transition-policy",
                str(selected_router["transition_policy"]),
                "--json",
            ],
            env,
            xvn_bin,
        )
        _, val_router_eval, _ = v2.run_xvn(
            ["regime-router", "evaluate", "--scenario", scenarios["val"], "--asset", "BTC/USD", "--capital", "10000", "--json"],
            env,
            xvn_bin,
        )
        router_regimes = router_bar_regimes(val_ts, val_router_eval)
        router_transitions, router_avg_dwell = count_state_transitions(router_regimes)
        router_crash_switches, router_crash_dwell = count_state_transitions(["crash" if r == "crash" else "non_crash" for r in router_regimes])

        router_is_crash = np.asarray([1.0 if r == "crash" else 0.0 for r in router_regimes], dtype=float)
        hmm_is_crash = np.asarray([1.0 if s == "high_vol_crash" else 0.0 for s in hmm_hard_states], dtype=float)
        agreement_crash = float(np.mean(router_is_crash == hmm_is_crash))

        # Check mean HMM P(crash) during router=crash vs router!=crash bars
        mean_p_crash_when_router_crash = float(np.mean(hmm_crash_prob_series[router_is_crash > 0.5])) if np.any(router_is_crash > 0.5) else 0.0
        mean_p_crash_when_router_non_crash = float(np.mean(hmm_crash_prob_series[router_is_crash < 0.5])) if np.any(router_is_crash < 0.5) else 0.0

        # Evaluate router portfolio vs. causal HMM risk-tilted blend on 2024 Val
        router_val_metrics = v2.eval_routed_portfolio(s_val, val_router_eval, str(selected_router["transition_policy"]))
        router_grad_metrics = v2.eval_routed_portfolio(s_val, val_router_eval, "gradual_rebalance")

        # Causal HMM soft defensive tilt (no Val-tuned hyperparameters):
        # weight on `crash` = p_crash; remaining (1 - p_crash) split equally across trend/expansion/chop.
        hmm_tilted_rets: list[float] = []
        for i in range(len(val_ts)):
            p_c = float(np.clip(hmm_crash_prob_series[i], 0.0, 1.0))
            w_other = (1.0 - p_c) / 3.0
            w_bar = np.asarray([w_other, w_other, w_other, p_c], dtype=float)
            hmm_tilted_rets.append(float(val_returns[i] @ w_bar))
        hmm_tilted_metrics = v2.metrics_from_bar_returns(hmm_tilted_rets, bars_per_year=BARS_PER_YEAR_4H)

        hmm_state_summary = []
        for idx in order_by_vol:
            hmm_state_summary.append(
                {
                    "state_index": idx,
                    "label": state_labels[idx],
                    "train_mean_log_ret": round(float(means_arr[idx]), 6),
                    "train_std_log_ret": round(float(stds_arr[idx]), 6),
                    "train_ann_vol": round(float(stds_arr[idx] * math.sqrt(BARS_PER_YEAR_4H)), 4),
                    "self_transition_prob": round(float(P_arr[idx, idx]), 4),
                    "expected_duration_bars": round(float(durations[idx]), 2),
                    "stationary_share_pct": round(float(stat_dist[idx] * 100.0), 2),
                    "val_argmax_share_pct": round(float(np.mean([s == state_labels[idx] for s in hmm_hard_states]) * 100.0), 2),
                }
            )

        hmm_section = {
            "train_btc_4h_bars": int(btc_train_rets.size),
            "val_btc_4h_bars": int(btc_val_rets.size),
            "train_log_likelihood": round(float(train_ll), 4),
            "transition_matrix": [[round(float(x), 6) for x in row] for row in P_arr],
            "states": hmm_state_summary,
            "val_transition_comparison": {
                "hmm_3state_total_transitions": hmm_transitions,
                "hmm_3state_avg_dwell_bars": hmm_avg_dwell,
                "hmm_crash_binary_transitions": hmm_crash_switches,
                "hmm_crash_binary_avg_dwell_bars": hmm_crash_dwell,
                "hmm_val_crash_pct": round(float(np.mean(hmm_is_crash) * 100.0), 2),
                "regime_router_total_transitions": router_transitions,
                "regime_router_avg_dwell_bars": router_avg_dwell,
                "regime_router_crash_binary_transitions": router_crash_switches,
                "regime_router_crash_binary_avg_dwell_bars": router_crash_dwell,
                "regime_router_val_crash_pct": round(float(np.mean(router_is_crash) * 100.0), 2),
                "regime_router_distribution": dict(Counter(router_regimes)),
                "crash_state_agreement_pct": round(agreement_crash * 100.0, 2),
                "mean_hmm_p_crash_during_router_crash": round(mean_p_crash_when_router_crash, 4),
                "mean_hmm_p_crash_during_router_non_crash": round(mean_p_crash_when_router_non_crash, 4),
            },
            "val_portfolio_comparison": {
                "regime_router_calibrated": router_val_metrics,
                "regime_router_gradual_rebalance": router_grad_metrics,
                "causal_hmm_defensive_tilt": hmm_tilted_metrics,
            },
        }

        summary = {
            "benchmark": "qtmath-alloc-hmm",
            "generated_at": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
            "llm_calls": 0,
            "sealed_test_touched": False,
            "splits": {"train": v2.SPLITS["train"], "val": v2.SPLITS["val"]},
            "bars_per_year": BARS_PER_YEAR_4H,
            "shrinkage_vs_equal_weight": shrinkage_section,
            "causal_hmm_vs_regime_router": hmm_section,
        }
        (REPORT_DIR / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

        # Write Markdown report
        eq_v = shrinkage_section["val_eval"]["static_equal_weight"]
        lw_v = shrinkage_section["val_eval"]["lw_min_var_long_only"]
        lw_u = shrinkage_section["val_eval"]["lw_min_var_unconstrained"]
        tc = hmm_section["val_transition_comparison"]

        md = [
            "# `qtmath` Offline Portfolio Shrinkage & Causal HMM Benchmark (Train -> 2024 Val Only)",
            "",
            "- **LLM Calls:** `0` | **2025 Sealed Test Touched:** `False`",
            f"- **Train Window (Fit):** `{v2.SPLITS['train'][0]} .. {v2.SPLITS['train'][1]}` (`{shrinkage_section['train_bars']}` aligned bars, `{hmm_section['train_btc_4h_bars']}` BTC 4h return bars)",
            f"- **Val Window (OOS Eval):** `{v2.SPLITS['val'][0]} .. {v2.SPLITS['val'][1]}` (`{shrinkage_section['val_bars']}` aligned bars, `{hmm_section['val_btc_4h_bars']}` BTC 4h return bars)",
            "",
            "## 1. Ledoit-Wolf Shrinkage vs. Static Equal-Weight Blend (`qtmath.level03_linear_algebra`)",
            "",
            f"- **Train Shrinkage Intensity (`delta`):** `{shrinkage_section['ledoit_wolf_delta']:.4f}`",
            f"- **Matrix Condition Number (`kappa`):** Sample `{shrinkage_section['train_sample_condition_number']:.2f}` -> Ledoit-Wolf `{shrinkage_section['train_lw_condition_number']:.2f}`",
            f"- **Frozen Train Weights (Long-Only Min-Var):** `{json.dumps(shrinkage_section['weights_lw_min_var_long_only'])}`",
            f"- **Frozen Train Weights (Unconstrained Min-Var):** `{json.dumps(shrinkage_section['weights_lw_min_var_unconstrained'])}`",
            "",
            "| Allocation (Fit on Train, 1.0% Sizing) | 2024 Val Ret% | 2024 Val Sharpe | 2024 Val Max DD% | 2024 Val Ann Vol |",
            "|---|---:|---:|---:|---:|",
            f"| Static Equal-Weight Blend | {eq_v['return_pct']:.2f}% | {eq_v['sharpe']:.2f} | {eq_v['drawdown_pct']:.2f}% | {eq_v['portfolio_vol_annualized'] * 100.0:.2f}% |",
            f"| Ledoit-Wolf Min-Var (Long-Only) | {lw_v['return_pct']:.2f}% | {lw_v['sharpe']:.2f} | {lw_v['drawdown_pct']:.2f}% | {lw_v['portfolio_vol_annualized'] * 100.0:.2f}% |",
            f"| Ledoit-Wolf Min-Var (Unconstrained) | {lw_uncon_metrics['return_pct']:.2f}% | {lw_uncon_metrics['sharpe']:.2f} | {lw_uncon_metrics['drawdown_pct']:.2f}% | {lw_u['portfolio_vol_annualized'] * 100.0:.2f}% |",
            "",
            "## 2. Causal 3-State Gaussian HMM vs. Rule-Based `regime_router.rs` (`qtmath.level10_research_ml`)",
            "",
            f"- **Train EM Log-Likelihood:** `{hmm_section['train_log_likelihood']:.2f}` (strictly causal forward filter `hmm_filter` on `2024 Val`, never Viterbi/smoothed)",
            "",
            "| State | Label | Train Mean (4h) | Train Std (4h) | Train Ann Vol | Self-Trans `P_ii` | Expected Duration (Bars) | Train Stationary % | Val Filtered % |",
            "|---:|---|---:|---:|---:|---:|---:|---:|---:|",
        ]
        for st in hmm_state_summary:
            md.append(
                f"| {st['state_index']} | `{st['label']}` | {st['train_mean_log_ret']:.6f} | {st['train_std_log_ret']:.6f} | "
                f"{st['train_ann_vol'] * 100.0:.1f}% | {st['self_transition_prob']:.4f} | {st['expected_duration_bars']:.1f} | "
                f"{st['stationary_share_pct']:.1f}% | {st['val_argmax_share_pct']:.1f}% |"
            )

        md.extend(
            [
                "",
                "### Regime Stability & Whipsaw Comparison (`2024 Val`)",
                "",
                "| Detector | Total Transitions | Avg Dwell (Bars) | Crash-State Transitions | Crash Avg Dwell (Bars) | Val Crash % |",
                "|---|---:|---:|---:|---:|---:|",
                f"| Causal 3-State HMM (`hmm_filter`) | {tc['hmm_3state_total_transitions']} | {tc['hmm_3state_avg_dwell_bars']:.1f} | {tc['hmm_crash_binary_transitions']} | {tc['hmm_crash_binary_avg_dwell_bars']:.1f} | {tc['hmm_val_crash_pct']:.2f}% |",
                f"| Rule-Based `regime_router.rs` | {tc['regime_router_total_transitions']} | {tc['regime_router_avg_dwell_bars']:.1f} | {tc['regime_router_crash_binary_transitions']} | {tc['regime_router_crash_binary_avg_dwell_bars']:.1f} | {tc['regime_router_val_crash_pct']:.2f}% |",
                "",
                f"- **Crash Agreement (`hmm_filter` vs `regime_router`):** `{tc['crash_state_agreement_pct']:.2f}%` | `E[P(crash) | router=crash] = {tc['mean_hmm_p_crash_during_router_crash']:.4f}` vs `E[P(crash) | router!=crash] = {tc['mean_hmm_p_crash_during_router_non_crash']:.4f}`",
                "",
                "### Out-of-Sample `2024 Val` Portfolio Comparison (1.0% Sizing)",
                "",
                "| Regime / Allocation Method | 2024 Val Ret% | 2024 Val Sharpe | 2024 Val Max DD% |",
                "|---|---:|---:|---:|",
                f"| Static Equal-Weight Blend (Baseline) | {eq_v['return_pct']:.2f}% | {eq_v['sharpe']:.2f} | {eq_v['drawdown_pct']:.2f}% |",
                f"| Causal HMM Defensive Tilt (`p_crash` -> `crash`) | {hmm_tilted_metrics['return_pct']:.2f}% | {hmm_tilted_metrics['sharpe']:.2f} | {hmm_tilted_metrics['drawdown_pct']:.2f}% |",
                f"| Rule-Based `regime_router` (`{selected_router['transition_policy']}`) | {router_val_metrics['return_pct']:.2f}% | {router_val_metrics['sharpe']:.2f} | {router_val_metrics['drawdown_pct']:.2f}% |",
                f"| Rule-Based `regime_router` (`gradual_rebalance`) | {router_grad_metrics['return_pct']:.2f}% | {router_grad_metrics['sharpe']:.2f} | {router_grad_metrics['drawdown_pct']:.2f}% |",
            ]
        )

        (REPORT_DIR / "REPORT.md").write_text("\n".join(md) + "\n", encoding="utf-8")
        print(f"Wrote {REPORT_DIR / 'REPORT.md'} and {REPORT_DIR / 'summary.json'}")
        return summary
    finally:
        shutil.rmtree(SANDBOX, ignore_errors=True)


if __name__ == "__main__":
    run_benchmark()

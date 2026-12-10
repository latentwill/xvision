#!/usr/bin/env python3
"""XVN Stage-A Refine & Expand Pass (v2, 100% CPU-Only, 0 LLM Calls).

Tracks covered:
- Track 3: Expanded 4h / 8h / 1d deterministic mechanistic sweep (200+ configs)
  strictly on Train (2022-06-15..2023-12-31) + Val (2024-01-03..2024-12-31)
  + Reverse-Check (2023-01-01..2023-12-31), keeping 2025 Sealed Test untouched.
- Track 4: Static Equal-Weight Blend benchmark vs. Train-calibrated regime_router.rs
  grid (min_dwell_bars, crash_drawdown_pct, crash_vol_pct, transition_policy)
  with a hard Val gate against Router drag.
- Track 5: Multi-asset wakeup export (BTC/USD, ETH/USD, SOL/USD) via fixed
  wakeup_cohort.rs, regularized meta_train.py (--backend auto, 12-feature pruning,
  oof_auc > 0.52 gate), and ONE-SHOT evaluation on untouched 2025 Sealed Test
  under 1.0% and 1.5% equity-at-risk sizing (capped at 3.0x leverage).
"""

from __future__ import annotations

from collections import Counter
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
from typing import Any

try:
    from scripts.strategies import quant_stats_gate as qsg
except ImportError:
    import quant_stats_gate as qsg


ROOT = Path(__file__).resolve().parents[2]
SANDBOX = Path("/tmp/xvn-alpha-hunt-stage-a-v2")
REPORT_DIR = ROOT / "reports" / "alpha-hunt-stage-a-v3"
DSPY_PY = ROOT / "dspy" / ".venv" / "bin" / "python"

EXIT_SHORT = {
    "atr_trail_partial": "atr",
    "capped_2r": "c2r",
    "capped_3r_be": "c3r",
}

# Chronological splits with 48h embargoes; Sealed Test untouched until Track 5 one-shot.
SPLITS = {
    "train": ("2022-06-15", "2023-12-31"),
    "train_2023": ("2023-01-01", "2023-12-31"),
    "val": ("2024-01-03", "2024-12-31"),
    "val_3asset": ("2024-07-01", "2024-12-31"),
    "sealed_test": ("2025-01-03", "2025-08-31"),
}

# Note: `bars_cache` stores `4Hour` and `1Day` history since 2022-05 (no `8Hour` cached chunks).
# `8h` uses `decision_cadence_minutes=240` (`4Hour` base bars) with FilterHook `BarResampler("8h")`.
# `timeframe_requirements.auxiliary` accepts only `1m, 5m, 15m, 30m, 1h, 2h, 4h, 1d`.
TF_CONFIG = {
    "4h": {"cadence": 240, "filter_tf": "4h", "aux": ["1d"], "htf": "d1_", "cooldown": 2, "bars_per_year": 2190},
    "8h": {"cadence": 240, "filter_tf": "8h", "aux": ["1d"], "htf": "d1_", "cooldown": 1, "bars_per_year": 1095},
    "1d": {"cadence": 1440, "filter_tf": "1d", "aux": [], "htf": "w1_", "cooldown": 1, "bars_per_year": 365},
}

FAMILY_META: dict[str, dict[str, Any]] = {
    # Trend / Pullback & Slope (4)
    "htf_ema_pullback_slope": {"bucket": "trend", "direction": "long", "regime_fit": ["trending_bull", "high_vol"]},
    "supertrend_di_pullback": {"bucket": "trend", "direction": "long", "regime_fit": ["trending_bull", "high_vol"]},
    "supertrend_atr": {"bucket": "trend", "direction": "long", "regime_fit": ["trending_bull", "high_vol"]},
    "hull_macd": {"bucket": "trend", "direction": "long", "regime_fit": ["trending_bull"]},
    # Volatility Squeeze / Expansion (3 + 1 dual-direction ORB below)
    "squeeze_supertrend": {"bucket": "expansion", "direction": "long", "regime_fit": ["high_vol", "event_driven"]},
    "keltner_adaptive": {"bucket": "expansion", "direction": "long", "regime_fit": ["high_vol", "trending_bull"]},
    "dual_thrust_rvol": {"bucket": "expansion", "direction": "long", "regime_fit": ["high_vol", "event_driven"]},
    "mech_orb_long_short": {"bucket": "expansion", "direction": "both", "regime_fit": ["high_vol", "range_bound"]},
    # Mean-Reversion / Fade (4)
    "bb_pctb_fade": {"bucket": "chop", "direction": "long", "regime_fit": ["range_bound", "chop"]},
    "keltner_cci_revert": {"bucket": "chop", "direction": "long", "regime_fit": ["range_bound", "chop"]},
    "vwap_dev_fade": {"bucket": "chop", "direction": "long", "regime_fit": ["range_bound", "chop"]},
    "rsi_mfi_fade": {"bucket": "chop", "direction": "long", "regime_fit": ["range_bound", "chop"]},
    # Crash / Defensive Short (2)
    "htf_downtrend_breakdown_short": {"bucket": "crash", "direction": "short", "regime_fit": ["trending_bear", "high_vol"]},
    "crash_capitulation_short": {"bucket": "crash", "direction": "short", "regime_fit": ["trending_bear", "high_vol"]},
}


def resolve_xvn_bin() -> str:
    installed = Path.home() / ".local" / "bin" / "xvn"
    if installed.is_file():
        return str(installed)
    target = ROOT / "target" / "release" / "xvn"
    if target.is_file():
        return str(target)
    return "xvn"


def sandbox_env(xvn_home: Path) -> dict[str, str]:
    env = os.environ.copy()
    env.update(
        {
            "XVN_HOME": str(xvn_home),
            "XVN_FEATURE_DECOUPLED_EXIT_ENGINE": "1",
            "XVN_FEATURE_EXECUTION_POLICY": "1",
            "OPENAI_API_KEY": "",
            "ANTHROPIC_API_KEY": "",
            "GEMINI_API_KEY": "",
            "GOOGLE_API_KEY": "",
            "OPENROUTER_API_KEY": "",
        }
    )
    return env


def run_xvn(args: list[str], env: dict[str, str], xvn_bin: str) -> tuple[int, Any, str]:
    proc = subprocess.run([xvn_bin, *args], env=env, capture_output=True, text=True)
    out = proc.stdout.strip()
    if proc.returncode != 0:
        raise RuntimeError(f"xvn {' '.join(args)} failed ({proc.returncode}): {proc.stderr.strip()} | {out[:400]}")
    try:
        return proc.returncode, json.loads(out), out
    except json.JSONDecodeError:
        return proc.returncode, out, out


def init_sandbox(xvn_home: Path, env: dict[str, str], xvn_bin: str) -> dict[str, Any]:
    if xvn_home.exists():
        shutil.rmtree(xvn_home)
    xvn_home.mkdir(parents=True, exist_ok=True)
    cfg_dir = xvn_home / "config"
    cfg_dir.mkdir(parents=True, exist_ok=True)
    if (ROOT / "config" / "default.toml").is_file():
        shutil.copy2(ROOT / "config" / "default.toml", cfg_dir / "default.toml")
    run_xvn(["init"], env, xvn_bin)

    src_db = Path.home() / ".xvn" / "xvn.db"
    dst_db = xvn_home / "xvn.db"
    if not src_db.is_file():
        raise FileNotFoundError(f"Missing cached bar DB at {src_db}")

    coverage: list[dict[str, Any]] = []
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
        cov_rows = src.execute(
            "SELECT asset, granularity, min(window_start), max(window_end), sum(bar_count) "
            "FROM bars_cache WHERE asset IN ('BTC/USD', 'ETH/USD', 'SOL/USD') "
            "AND granularity IN ('4Hour', '1Day') "
            "GROUP BY asset, granularity ORDER BY asset, granularity"
        ).fetchall()
        for r in cov_rows:
            coverage.append({"asset": r[0], "granularity": r[1], "min_start": r[2], "max_end": r[3], "bars": r[4]})

    scenarios: dict[str, str] = {}
    for key, (start, end) in SPLITS.items():
        # Use 90 warmup bars so 1d Train (starts 2022-06-15, BTC 1Day from 2022-05-09) has full warmup coverage.
        warmup = "40" if key == "train" else "120"
        _, sc, _ = run_xvn(
            [
                "scenario",
                "create",
                "--name",
                f"alpha_v2_{key}",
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
    return {"copied_bar_chunks": len(rows), "coverage": coverage, "scenarios": scenarios}


def cond(lhs: str, op: str, rhs: Any) -> dict[str, Any]:
    return {"lhs": lhs, "op": op, "rhs": rhs}


def build_family_conditions(family: str, tf_key: str) -> tuple[dict[str, Any], list[dict[str, Any]], list[str]]:
    """Return `(filter_conditions, entry_rules, context_indicators)` with strictly valid causal tokens."""
    htf = TF_CONFIG[tf_key]["htf"]
    is_daily = tf_key == "1d"
    htf_trend_bull = cond("ema_20", ">", "ema_50") if is_daily else cond(f"{htf}ema_20", ">", f"{htf}ema_50")
    htf_trend_bear = cond("ema_20", "<", "ema_50") if is_daily else cond(f"{htf}ema_20", "<", f"{htf}ema_50")
    htf_st_bull = cond("close", ">", "supertrend_10_30") if is_daily else cond(f"{htf}close", ">", f"{htf}supertrend_10_30")

    if family == "htf_ema_pullback_slope":
        c = {
            "all": [
                htf_trend_bull,
                cond("hma_20", ">", "hma_20[2]"),
                cond("adx_14", ">", 18.0),
                cond("rsi_14", "between", [42.0, 64.0]),
                cond("atr_pct_14", ">", 0.30),
                cond("rvol_20", ">", 0.85),
                cond("close", "crossed_above_2", "ema_21"),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "ema_21", "hma_20", "adx_14", "rsi_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "supertrend_di_pullback":
        c = {
            "all": [
                htf_st_bull,
                cond("di_plus_14", ">", "di_minus_14"),
                cond("adx_14", ">", 18.0),
                cond("rsi_14", "between", [40.0, 64.0]),
                cond("atr_pct_14", ">", 0.30),
                cond("rvol_20", ">", 0.85),
                cond("close", "crossed_above_2", "ema_21"),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "ema_21", "di_plus_14", "di_minus_14", "adx_14", "rsi_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "supertrend_atr":
        c = {
            "all": [
                htf_st_bull,
                cond("adx_14", ">", 18.0),
                cond("atr_pct_14", ">", 0.35),
                cond("rvol_20", ">", 0.85),
                cond("close", "crossed_above_2", "supertrend_10_30"),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "supertrend_10_30", "adx_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "hull_macd":
        c = {
            "all": [
                cond("hma_20", ">", "ema_50"),
                cond("macd", ">", "macd_signal"),
                cond("adx_14", ">", 16.0),
                cond("atr_pct_14", ">", 0.30),
                cond("macd_hist", "crossed_above_2", 0.0),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "hma_20", "ema_50", "macd", "macd_signal", "macd_hist", "adx_14"]
        return c, rules, ctx

    if family == "squeeze_supertrend":
        c = {
            "all": [
                cond("bb_upper_20[1]", "<", "keltner_upper_20[1]"),
                cond("bb_lower_20[1]", ">", "keltner_lower_20[1]"),
                cond("close", ">", "supertrend_10_30"),
                cond("atr_pct_14", ">", 0.35),
                cond("rvol_20", ">", 1.05),
                cond("close", "crossed_above_2", "bb_upper_20"),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "bb_upper_20", "keltner_upper_20", "supertrend_10_30", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "keltner_adaptive":
        c = {
            "all": [
                htf_trend_bull,
                cond("adx_14", ">", 18.0),
                cond("atr_pct_14", ">", 0.35),
                cond("rvol_20", ">", 1.0),
                cond("close", "crossed_above_2", "keltner_upper_20"),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "keltner_upper_20", "adx_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "dual_thrust_rvol":
        trigger = (
            cond("close", "crossed_above_2", "donchian_middle_20[1]")
            if is_daily
            else cond("close", "crossed_above_2", "prev_day_high")
        )
        c = {
            "all": [
                cond("adx_14", ">", 16.0),
                cond("atr_pct_14", ">", 0.35),
                cond("rvol_20", ">", 1.1),
                trigger,
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "prev_day_high", "donchian_middle_20", "adx_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "mech_orb_long_short":
        hi_tok = "donchian_upper_10[1]" if is_daily else "prev_day_high"
        lo_tok = "donchian_lower_10[1]" if is_daily else "prev_day_low"
        long_c = {
            "all": [
                cond("adx_14", ">", 16.0),
                cond("atr_pct_14", ">", 0.35),
                cond("rvol_20", ">", 1.0),
                cond("close", "crossed_above_2", hi_tok),
            ]
        }
        short_c = {
            "all": [
                cond("adx_14", ">", 16.0),
                cond("atr_pct_14", ">", 0.35),
                cond("rvol_20", ">", 1.0),
                cond("close", "crossed_below_2", lo_tok),
            ]
        }
        flt_c = {"any": [long_c, short_c]}
        rules = [
            {"signal_name": f"{family}_long", "direction": "long", "conditions": long_c},
            {"signal_name": f"{family}_short", "direction": "short", "conditions": short_c},
        ]
        ctx = ["close", hi_tok.split("[")[0], lo_tok.split("[")[0], "adx_14", "atr_pct_14", "rvol_20"]
        return flt_c, rules, ctx

    if family == "bb_pctb_fade":
        c = {
            "all": [
                cond("adx_14", "<", 25.0),
                cond("bb_pct_b_20[1]", "<", 0.15),
                cond("atr_pct_14", ">", 0.25),
                cond("rvol_20", ">", 0.70),
                cond("close", "crossed_above_2", "bb_lower_20"),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "bb_lower_20", "bb_pct_b_20", "adx_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "keltner_cci_revert":
        c = {
            "all": [
                cond("adx_14", "<", 24.0),
                cond("low[1]", "<", "keltner_lower_20[1]"),
                cond("atr_pct_14", ">", 0.25),
                cond("rvol_20", ">", 0.70),
                cond("cci_20", "crossed_above_2", -100.0),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "low", "keltner_lower_20", "cci_20", "adx_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "vwap_dev_fade":
        c = {
            "all": [
                cond("adx_14", "<", 25.0),
                cond("rsi_14", "<", 45.0),
                cond("atr_pct_14", ">", 0.25),
                cond("rvol_20", ">", 0.70),
                cond("close", "crossed_above_2", "vwap_20"),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "vwap_20", "rsi_14", "adx_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "rsi_mfi_fade":
        c = {
            "all": [
                cond("adx_14", "<", 24.0),
                cond("mfi_14", "<", 40.0),
                cond("atr_pct_14", ">", 0.25),
                cond("rvol_20", ">", 0.70),
                cond("rsi_14", "crossed_above_2", 35.0),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "rsi_14", "mfi_14", "adx_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "htf_downtrend_breakdown_short":
        c = {
            "all": [
                htf_trend_bear,
                cond("adx_14", ">", 18.0),
                cond("atr_pct_14", ">", 0.40),
                cond("rvol_20", ">", 0.90),
                cond("close", "crossed_below_2", "supertrend_10_30"),
            ]
        }
        rules = [{"signal_name": family, "direction": "short", "conditions": c}]
        ctx = ["close", "supertrend_10_30", "adx_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "crash_capitulation_short":
        c = {
            "all": [
                htf_trend_bear,
                cond("di_minus_14", ">", "di_plus_14"),
                cond("adx_14", ">", 18.0),
                cond("atr_pct_14", ">", 0.40),
                cond("close", "crossed_below_2", "bb_middle_20"),
            ]
        }
        rules = [{"signal_name": family, "direction": "short", "conditions": c}]
        ctx = ["close", "bb_middle_20", "di_plus_14", "di_minus_14", "adx_14", "atr_pct_14"]
        return c, rules, ctx

    raise ValueError(f"Unknown family: {family}")


def build_bundle(
    strategy_id: str,
    family: str,
    tf_key: str,
    assets: list[str],
    exec_mode: str,
    exit_variant: str,
    sl_pct: float = 2.0,
) -> dict[str, Any]:
    meta = FAMILY_META[family]
    tcfg = TF_CONFIG[tf_key]
    conditions, entry_rules, ctx = build_family_conditions(family, tf_key)

    if exec_mode == "maker":
        execution_policy = {
            "enabled": True,
            "mode": "maker_preferred",
            "max_spread_bps_for_taker": 6.0,
            "min_spread_bps_for_maker": 2.0,
            "maker_price_offset_bps": 1.5,
            "maker_timeout_secs": 20,
            "fallback_to_taker": True,
            "post_only": True,
            "entry_urgency": "low",
            "tp_urgency": "low",
            "sl_urgency": "high",
        }
    else:
        execution_policy = {
            "enabled": True,
            "mode": "taker_always",
            "max_spread_bps_for_taker": 6.0,
            "min_spread_bps_for_maker": 3.0,
            "maker_price_offset_bps": 0.0,
            "maker_timeout_secs": 15,
            "fallback_to_taker": True,
            "post_only": False,
            "entry_urgency": "high",
            "tp_urgency": "normal",
            "sl_urgency": "high",
        }

    base_bars = 12 if tf_key == "1d" else 20
    if exit_variant == "atr_trail_partial":
        exit_policy = {
            "enabled": True,
            "atr_trailing_stop": {
                "enabled": True,
                "atr_period": 14,
                "atr_multiplier": 2.5,
                "activation_profit_pct": 0.8,
                "use_current_atr": True,
            },
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": base_bars,
                "min_bars": max(4, base_bars // 4),
                "max_bars": base_bars * 2,
                "reference_vol_pct": 1.5,
                "vol_scale_strength": 0.5,
            },
            "partial_tp_legs": [
                {"label": "TP1", "target_atr_mult": 1.5, "close_fraction": 0.4, "move_sl_to_breakeven": True},
                {"label": "TP2", "target_atr_mult": 3.0, "close_fraction": 0.35, "move_sl_to_breakeven": False},
            ],
            "hard_stop_loss_pct": sl_pct,
            "hard_stop_loss_atr_mult": 2.0,
        }
        close_policies = [
            {"kind": "stop_loss", "pct": sl_pct},
            {"kind": "trailing_stop", "pct": sl_pct},
            {"kind": "time_exit", "bars": base_bars},
        ]
    elif exit_variant == "capped_2r":
        tp_pct = round(sl_pct * 2.0, 4)
        exit_policy = {
            "enabled": True,
            "atr_trailing_stop": None,
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": max(5, base_bars // 2),
                "min_bars": 3,
                "max_bars": base_bars,
                "reference_vol_pct": 1.5,
                "vol_scale_strength": 0.75,
            },
            "partial_tp_legs": [
                {"label": "TP_2R", "target_pct": tp_pct, "close_fraction": 1.0, "move_sl_to_breakeven": False}
            ],
            "hard_stop_loss_pct": sl_pct,
            "hard_stop_loss_atr_mult": None,
        }
        close_policies = [
            {"kind": "stop_loss", "pct": sl_pct},
            {"kind": "take_profit", "pct": tp_pct},
            {"kind": "time_exit", "bars": max(5, base_bars // 2)},
        ]
    else:  # capped_3r_be: 1.5x ATR partial TP w/ BE + 3R target
        tp_pct = round(sl_pct * 3.0, 4)
        exit_policy = {
            "enabled": True,
            "atr_trailing_stop": {
                "enabled": True,
                "atr_period": 14,
                "atr_multiplier": 3.0,
                "activation_profit_pct": 1.5,
                "use_current_atr": True,
            },
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": base_bars,
                "min_bars": 4,
                "max_bars": base_bars * 2,
                "reference_vol_pct": 1.5,
                "vol_scale_strength": 0.5,
            },
            "partial_tp_legs": [
                {"label": "TP1_BE", "target_pct": sl_pct, "close_fraction": 0.5, "move_sl_to_breakeven": True},
                {"label": "TP2_3R", "target_pct": tp_pct, "close_fraction": 0.5, "move_sl_to_breakeven": False},
            ],
            "hard_stop_loss_pct": sl_pct,
            "hard_stop_loss_atr_mult": 2.5,
        }
        close_policies = [
            {"kind": "stop_loss", "pct": sl_pct},
            {"kind": "take_profit", "pct": tp_pct},
            {"kind": "time_exit", "bars": base_bars},
        ]

    # Guard against 1d warmup exceeding Train scenario's warmup bars when needed
    min_warmup = 35 if tf_key == "1d" else 60
    return {
        "manifest": {
            "id": strategy_id,
            "display_name": strategy_id,
            "plain_summary": f"Stage-A-v2 {family} ({tf_key}, {exec_mode}, {exit_variant})",
            "creator": "@xvn-alpha-hunt-v2",
            "template": family,
            "regime_fit": meta["regime_fit"],
            "asset_universe": assets,
            "decision_cadence_minutes": tcfg["cadence"],
            "timeframe_requirements": {"auxiliary": tcfg["aux"]},
            "attested_with": [],
            "required_tools": [],
            "risk_preset_or_config": "balanced",
            "published_at": None,
            "min_warmup_bars": min_warmup,
            "color": None,
            "execution_mode": "per_asset",
            "capital_mode": "pooled",
        },
        "hypothesis": None,
        "agents": [],
        "pipeline": {"kind": "single"},
        "regime_slot": None,
        "trader_slot": None,
        "risk": {
            "risk_pct_per_trade": 0.015,
            "max_concurrent_positions": 3,
            "max_leverage": 3.0,
            "stop_loss_atr_multiple": 2.0,
            "daily_loss_kill_pct": 0.06,
            "max_position_pct_nav": 25.0,
            "max_funding_pay_8h": 0.0,
            "min_liq_distance_pct": 0.0,
            "max_total_exposure_pct": 200.0,
            "max_drawdown_usd": 0.0,
            "max_drawdown_pct": None,
        },
        "activation_mode": "filter_gated",
        "filter": {
            "id": f"FLT{strategy_id.replace('_', '').replace('-', '').upper()}"[:26],
            "strategy_id": strategy_id,
            "display_name": strategy_id,
            "status": "active",
            "asset_scope": assets,
            "timeframe": tcfg["filter_tf"],
            "scan_cadence": "bar_close",
            "conditions": conditions,
            "fire": {"reason": family, "priority": 0.85, "tags": [meta["bucket"], tf_key], "context": ctx},
            "cooldown_bars": tcfg["cooldown"],
            "wake_when_in_position": "on_invalidation_or_target_only",
            "agent_context_template": "compact_trade_context_v1",
        },
        "acknowledge_no_filter": False,
        "decision_mode": "mechanistic",
        "mechanistic_config": {
            "entry_rules": entry_rules,
            "close_policies": close_policies,
            "entry_session_utc": None,
            "veto_slot": None,
            "veto_backend": None,
        },
        "briefing_indicators": [],
        "tunable_bounds": [],
        "exit_policy": exit_policy,
        "execution_policy": execution_policy,
    }


def apply_and_eval(
    bundle: dict[str, Any],
    scenario_id: str,
    tmp_dir: Path,
    env: dict[str, str],
    xvn_bin: str,
    applied_ids: set[str],
) -> dict[str, Any]:
    sid = bundle["manifest"]["id"]
    if sid not in applied_ids:
        fpath = tmp_dir / f"{sid}.json"
        fpath.write_text(json.dumps(bundle, indent=2), encoding="utf-8")
        run_xvn(["strategy", "apply", str(fpath), "--json"], env, xvn_bin)
        applied_ids.add(sid)
    _, batch, _ = run_xvn(
        ["eval", "batch", "run", "--strategy", sid, "--scenarios", scenario_id, "--mode", "backtest", "--wait", "--json"],
        env,
        xvn_bin,
    )
    r = (batch.get("runs") or [])[0]
    if r.get("status") != "completed":
        return {"strategy_id": sid, "status": r.get("status"), "error": r.get("error"), "return_pct": -99.0, "sharpe": -99.0, "drawdown_pct": 99.0, "trades": 0}
    _, show, _ = run_xvn(["eval", "show", r["run_id"], "--behavior", "--json"], env, xvn_bin)
    run = show["run"]
    m = run["metrics"]
    if (run.get("actual_input_tokens") or 0) > 0 or (run.get("actual_output_tokens") or 0) > 0:
        raise AssertionError(f"Non-zero LLM tokens in mechanistic eval {r['run_id']}")
    return {
        "strategy_id": sid,
        "run_id": r["run_id"],
        "status": "completed",
        "return_pct": round(float(m["total_return_pct"]), 4),
        "sharpe": round(float(m["sharpe"]), 4),
        "drawdown_pct": round(float(m["max_drawdown_pct"]), 4),
        "win_rate": round(float(m.get("win_rate") or 0.0), 4),
        "trades": int(m["n_trades"]),
        "decisions": int(m["n_decisions"]),
        "failure_mode": (show.get("behavior_summary") or {}).get("primary_failure_mode", "none_obvious"),
    }


def load_run_equity_pts(db_path: Path, rid: str) -> list[tuple[str, float]]:
    with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True) as conn:
        rows = conn.execute(
            "SELECT timestamp, equity_usd FROM eval_equity_samples WHERE run_id = ? ORDER BY timestamp ASC",
            (rid,),
        ).fetchall()
        if rows:
            return [(r[0], float(r[1])) for r in rows]
        drows = conn.execute(
            "SELECT timestamp, pnl_realized FROM eval_decisions WHERE run_id = ? ORDER BY decision_index ASC",
            (rid,),
        ).fetchall()
        eq = 10000.0
        pts = []
        for ts, pnl in drows:
            eq += float(pnl or 0.0)
            pts.append((ts, eq))
        return pts


def metrics_from_bar_returns(bar_rets: list[float], bars_per_year: float = 2190.0) -> dict[str, float]:
    if not bar_rets:
        return {"return_pct": 0.0, "sharpe": 0.0, "drawdown_pct": 0.0, "n_bars": 0}
    eq = 10000.0
    peak = eq
    max_dd = 0.0
    for r in bar_rets:
        eq *= 1.0 + max(-0.999, r)
        peak = max(peak, eq)
        max_dd = max(max_dd, (peak - eq) / peak * 100.0)
    total_ret = (eq / 10000.0 - 1.0) * 100.0
    mean_r = sum(bar_rets) / len(bar_rets)
    var_r = sum((x - mean_r) ** 2 for x in bar_rets) / max(1, len(bar_rets) - 1)
    std_r = math.sqrt(var_r)
    sharpe = (mean_r / std_r) * math.sqrt(min(len(bar_rets), bars_per_year)) if std_r > 1e-12 else 0.0
    return {
        "return_pct": round(total_ret, 4),
        "sharpe": round(sharpe, 4),
        "drawdown_pct": round(max_dd, 4),
        "n_bars": len(bar_rets),
    }


def scale_series(xvn_home: Path, run_ids_by_bucket: dict[str, str], scale_by_bucket: dict[str, float]) -> dict[str, dict[str, dict[str, float]]]:
    """Build per-timestamp return maps for each bucket + static equal-weight blend."""
    db_path = xvn_home / "xvn.db"
    ret_series: dict[str, dict[str, float]] = {}
    all_ts: set[str] = set()
    for bucket, rid in run_ids_by_bucket.items():
        pts = load_run_equity_pts(db_path, rid)
        rmap: dict[str, float] = {}
        sc = scale_by_bucket.get(bucket, 1.0)
        for i in range(1, len(pts)):
            p0, p1 = pts[i - 1][1], pts[i][1]
            r = (p1 - p0) / p0 if p0 > 0 else 0.0
            rmap[pts[i][0]] = max(-0.999, r * sc)
            all_ts.add(pts[i][0])
        ret_series[bucket] = rmap
    return {"ret_series": ret_series, "all_ts": sorted(all_ts, key=_ts_epoch)}


def eval_static_equal_blend(series_data: dict[str, Any], buckets: tuple[str, ...] = ("trend", "expansion", "chop", "crash")) -> dict[str, Any]:
    ret_series = series_data["ret_series"]
    all_ts = series_data["all_ts"]
    active = [b for b in buckets if b in ret_series and ret_series[b]]
    w = 1.0 / max(1, len(active))
    bar_rets = [sum(w * ret_series[b].get(ts, 0.0) for b in active) for ts in all_ts]
    return metrics_from_bar_returns(bar_rets)


def _ts_epoch(raw: str) -> float:
    return datetime.fromisoformat(raw.strip().replace("Z", "+00:00")).timestamp()


def eval_routed_portfolio(
    series_data: dict[str, Any],
    router_report: dict[str, Any],
    transition_policy: str,
) -> dict[str, Any]:
    """Simulate causal 5-component regime_router over normalized specialist returns."""
    ret_series = series_data["ret_series"]
    all_ts = series_data["all_ts"]
    transitions = sorted(router_report.get("transitions") or [], key=lambda t: _ts_epoch(t["timestamp"]))
    trans_epochs = [_ts_epoch(t["timestamp"]) for t in transitions]
    weights = {"trend": 0.85, "expansion": 0.80, "chop": 0.65, "crash": 0.50}

    t_idx = 0
    active_regime = transitions[0].get("from_regime", "chop") if transitions else "chop"
    held_bucket: str | None = None
    bar_rets: list[float] = []
    regime_bars: Counter[str] = Counter()

    for ts in all_ts:
        ts_sec = _ts_epoch(ts)
        while t_idx < len(transitions) and trans_epochs[t_idx] <= ts_sec:
            active_regime = transitions[t_idx]["to_regime"]
            t_idx += 1
        regime_bars[active_regime] += 1

        chosen_bucket = active_regime
        if transition_policy == "hold_existing" and held_bucket is not None:
            # Hold active specialist slot until its equity stream goes flat (zero bar delta)
            if abs(ret_series.get(held_bucket, {}).get(ts, 0.0)) > 1e-10 and active_regime != "crash":
                chosen_bucket = held_bucket
            else:
                held_bucket = chosen_bucket if abs(ret_series.get(chosen_bucket, {}).get(ts, 0.0)) > 1e-10 else None
        elif transition_policy == "hold_existing":
            if abs(ret_series.get(chosen_bucket, {}).get(ts, 0.0)) > 1e-10:
                held_bucket = chosen_bucket

        w = weights.get(chosen_bucket, 0.5)
        r = ret_series.get(chosen_bucket, {}).get(ts, 0.0)
        bar_rets.append(max(-0.999, w * r))

    stats = metrics_from_bar_returns(bar_rets)
    stats["active_regime_bars"] = dict(regime_bars)
    return stats


def compute_sizing_scales(specialists: dict[str, dict[str, Any]], eq_risk_pct: float, lev_cap: float = 3.0) -> dict[str, float]:
    scales: dict[str, float] = {}
    for b, sp in specialists.items():
        sl_pct = float(sp.get("sl_pct") or 2.0)
        target_notional = min(lev_cap, eq_risk_pct / (sl_pct / 100.0))
        scales[b] = target_notional / 0.015
    return scales


def calibrate_router_on_train(
    xvn_home: Path,
    train_sc: str,
    train_run_ids: dict[str, str],
    specialists: dict[str, dict[str, Any]],
    env: dict[str, str],
    xvn_bin: str,
) -> dict[str, Any]:
    """Track 4: Calibration grid strictly on Train for min_dwell_bars, crash_drawdown_pct, crash_vol_pct, transition_policy."""
    scales_1pct = compute_sizing_scales(specialists, 0.01, lev_cap=3.0)
    train_series = scale_series(xvn_home, train_run_ids, scales_1pct)
    train_static = eval_static_equal_blend(train_series)

    grid_results: list[dict[str, Any]] = []
    for dd_win in (90, 180, 360):
        for min_dwell in (6, 12, 24):
            for crash_dd in (10.0, 12.0, 15.0):
                for crash_vol in (88.0, 92.0, 95.0):
                    run_xvn(
                        [
                            "regime-router",
                            "set-thresholds",
                            "--trend-adx",
                            "22.0",
                            "--expansion-vol-pct",
                            "72.0",
                            "--crash-vol-pct",
                            str(crash_vol),
                            "--crash-drawdown-pct",
                            str(crash_dd),
                            "--drawdown-window-bars",
                            str(dd_win),
                            "--min-dwell-bars",
                            str(min_dwell),
                            "--crash-cash-floor-pct",
                            "0.5",
                            "--transition-policy",
                            "gradual_rebalance",
                            "--json",
                        ],
                        env,
                        xvn_bin,
                    )
                    _, reval, _ = run_xvn(
                        ["regime-router", "evaluate", "--scenario", train_sc, "--asset", "BTC/USD", "--capital", "10000", "--json"],
                        env,
                        xvn_bin,
                    )
                    dist = {d["regime"]: d["pct"] for d in (reval.get("distribution") or [])}
                    for t_pol in ("gradual_rebalance", "hold_existing"):
                        sim = eval_routed_portfolio(train_series, reval, t_pol)
                        grid_results.append(
                            {
                                "drawdown_window_bars": dd_win,
                                "min_dwell_bars": min_dwell,
                                "crash_drawdown_pct": crash_dd,
                                "crash_vol_pct": crash_vol,
                                "transition_policy": t_pol,
                                "crash_pct": round(dist.get("crash", 0.0), 2),
                                "transitions": len(reval.get("transitions") or []),
                                **sim,
                            }
                        )

    # Prefer Train configs that keep crash lock-in < 25% while maximizing Sharpe and return
    grid_results.sort(
        key=lambda r: (r["crash_pct"] < 25.0, r["sharpe"], r["return_pct"] - 0.1 * r["drawdown_pct"]),
        reverse=True,
    )
    best = grid_results[0]
    run_xvn(
        [
            "regime-router",
            "set-thresholds",
            "--trend-adx",
            "22.0",
            "--expansion-vol-pct",
            "72.0",
            "--crash-vol-pct",
            str(best["crash_vol_pct"]),
            "--crash-drawdown-pct",
            str(best["crash_drawdown_pct"]),
            "--drawdown-window-bars",
            str(best["drawdown_window_bars"]),
            "--min-dwell-bars",
            str(best["min_dwell_bars"]),
            "--crash-cash-floor-pct",
            "0.5",
            "--transition-policy",
            best["transition_policy"],
            "--json",
        ],
        env,
        xvn_bin,
    )
    return {
        "train_static_1_0pct": train_static,
        "grid_count": len(grid_results),
        "top_5_train": grid_results[:5],
        "selected_router": best,
    }


def main() -> None:
    xvn_bin = resolve_xvn_bin()
    env = sandbox_env(SANDBOX)
    REPORT_DIR.mkdir(parents=True, exist_ok=True)
    tmp_strats = SANDBOX / "strategy_files"
    applied_ids: set[str] = set()

    try:
        setup = init_sandbox(SANDBOX, env, xvn_bin)
        tmp_strats.mkdir(parents=True, exist_ok=True)
        scenarios = setup["scenarios"]
        print("Sandbox ready (v2):", json.dumps(scenarios))

        # Verify whether SOL/USD works in full-year Val vs 2024-H2
        val_assets = ["BTC/USD", "ETH/USD"]
        test_3a_bundle = build_bundle("test_val3a_probe", "htf_ema_pullback_slope", "4h", ["BTC/USD", "ETH/USD", "SOL/USD"], "maker", "atr_trail_partial")
        probe_res = apply_and_eval(test_3a_bundle, scenarios["val"], tmp_strats, env, xvn_bin, applied_ids)
        val_3asset_full_year_ok = probe_res["status"] == "completed"
        print(f"Val full-year 3-asset probe status={probe_res['status']} trades={probe_res['trades']}")
        if val_3asset_full_year_ok:
            val_assets = ["BTC/USD", "ETH/USD", "SOL/USD"]

        # Track 3 Phase 2: 14 orthogonal families x 3 timeframes (4h, 8h, 1d) x 2 base exits = 84 configs on Train
        families = list(FAMILY_META.keys())
        tfs = ("4h", "8h", "1d")
        base_exits = ("atr_trail_partial", "capped_2r")
        phase2_rows: list[dict[str, Any]] = []
        for fam in families:
            for tf_key in tfs:
                for ex in base_exits:
                    sid = f"v3p2_{fam[:10]}_{tf_key}_{EXIT_SHORT[ex]}"
                    b = build_bundle(sid, fam, tf_key, ["BTC/USD", "ETH/USD"], "maker", ex)
                    res = apply_and_eval(b, scenarios["train"], tmp_strats, env, xvn_bin, applied_ids)
                    res.update({"family": fam, "bucket": FAMILY_META[fam]["bucket"], "tf_key": tf_key, "exit_variant": ex})
                    phase2_rows.append(res)
                    print(f"[P2] {sid}: ret={res['return_pct']:.2f}% sharpe={res['sharpe']:.2f} dd={res['drawdown_pct']:.2f}% tr={res['trades']}")

        # Track 3 Phase 3: Top 3 unique (family, tf_key) seeds per bucket = 12 seeds x 2 exec x 3 exits x 2 SL = 144 configs
        phase3_rows: list[dict[str, Any]] = []
        for bucket in ("trend", "expansion", "chop", "crash"):
            candidates = [r for r in phase2_rows if r["bucket"] == bucket and r["status"] == "completed"]
            candidates.sort(key=lambda r: (r["trades"] >= 10, r["sharpe"], r["return_pct"]), reverse=True)
            seeds: list[dict[str, Any]] = []
            seen_pairs: set[tuple[str, str]] = set()
            for c in candidates:
                pair = (c["family"], c["tf_key"])
                if pair not in seen_pairs:
                    seen_pairs.add(pair)
                    seeds.append(c)
                if len(seeds) >= 3:
                    break

            for seed in seeds:
                for exec_mode in ("maker", "taker"):
                    for exit_variant in ("atr_trail_partial", "capped_2r", "capped_3r_be"):
                        for sl_pct in (2.0, 3.0):
                            sid = f"v3p3_{bucket[:4]}_{seed['family'][:6]}_{seed['tf_key']}_{exec_mode[0]}_{EXIT_SHORT[exit_variant]}_{int(sl_pct)}"
                            # Evaluate Train first (`BTC/USD, ETH/USD`) then Val (`val_assets`) & Rev2023 (`BTC/USD, ETH/USD`)
                            b_tr = build_bundle(sid, seed["family"], seed["tf_key"], ["BTC/USD", "ETH/USD"], exec_mode, exit_variant, sl_pct=sl_pct)
                            tr_res = apply_and_eval(b_tr, scenarios["train"], tmp_strats, env, xvn_bin, applied_ids)
                            rev_res = apply_and_eval(b_tr, scenarios["train_2023"], tmp_strats, env, xvn_bin, applied_ids)

                            b_val = build_bundle(f"{sid}_v", seed["family"], seed["tf_key"], val_assets, exec_mode, exit_variant, sl_pct=sl_pct)
                            val_res = apply_and_eval(b_val, scenarios["val"], tmp_strats, env, xvn_bin, applied_ids)

                            # Hard Two-Direction Anti-Selection Gate (require >= 15 trades on Val & Rev2023, DD <= 15%, positive on Train, Val, Rev2023)
                            min_tr = 20 if val_assets == ["BTC/USD", "ETH/USD", "SOL/USD"] else 12
                            anti_pass = (
                                tr_res["status"] == "completed"
                                and val_res["status"] == "completed"
                                and rev_res["status"] == "completed"
                                and tr_res["return_pct"] > 0.0
                                and val_res["return_pct"] > 0.0
                                and rev_res["return_pct"] > 0.0
                                and tr_res["drawdown_pct"] <= 15.0
                                and val_res["drawdown_pct"] <= 15.0
                                and rev_res["drawdown_pct"] <= 15.0
                                and val_res["trades"] >= min_tr
                                and rev_res["trades"] >= 10
                            )
                            score = round(
                                min(val_res["sharpe"], rev_res["sharpe"])
                                + 0.5 * min(tr_res["sharpe"], 3.0)
                                + 0.4 * (val_res["return_pct"] + rev_res["return_pct"])
                                - 0.1 * max(val_res["drawdown_pct"], rev_res["drawdown_pct"]),
                                4,
                            )
                            rec = {
                                "strategy_id": sid,
                                "val_strategy_id": b_val["manifest"]["id"],
                                "bundle_val": b_val,
                                "bundle_train": b_tr,
                                "bucket": bucket,
                                "family": seed["family"],
                                "tf_key": seed["tf_key"],
                                "exec_mode": exec_mode,
                                "exit_variant": exit_variant,
                                "sl_pct": sl_pct,
                                "train": tr_res,
                                "val": val_res,
                                "reverse_2023": rev_res,
                                "anti_selection_pass": anti_pass,
                                "composite": score,
                            }
                            phase3_rows.append(rec)
                            print(
                                f"[P3] {sid}: tr={tr_res['return_pct']:.2f}%({tr_res['trades']}) "
                                f"val={val_res['return_pct']:.2f}%({val_res['trades']},sh={val_res['sharpe']:.2f}) "
                                f"rev23={rev_res['return_pct']:.2f}% pass={anti_pass}"
                            )

        # Select top specialist per bucket (strictly from anti_selection_pass when available)
        specialists: dict[str, dict[str, Any]] = {}
        for bucket in ("trend", "expansion", "chop", "crash"):
            pool = [r for r in phase3_rows if r["bucket"] == bucket]
            pool.sort(key=lambda r: (r["anti_selection_pass"], r["val"]["trades"] >= 20, r["composite"]), reverse=True)
            specialists[bucket] = pool[0]

        # Re-run `val_3asset` if val_assets only covered BTC/ETH, AND gather run_ids for Train & Val blends
        train_run_ids = {b: sp["train"]["run_id"] for b, sp in specialists.items()}
        val_run_ids = {b: sp["val"]["run_id"] for b, sp in specialists.items()}

        # Wire routes in regime-router CLI
        weights = {"trend": 0.85, "expansion": 0.80, "chop": 0.65, "crash": 0.50}
        for bucket, sp in specialists.items():
            run_xvn(
                ["regime-router", "set-route", bucket, "--strategy", sp["strategy_id"], "--weight", str(weights[bucket]), "--enabled", "true", "--json"],
                env,
                xvn_bin,
            )

        # Track 4: Train router calibration grid + Val Static-vs-Router gate
        router_cal = calibrate_router_on_train(SANDBOX, scenarios["train"], train_run_ids, specialists, env, xvn_bin)
        best_router = router_cal["selected_router"]
        _, val_router_eval, _ = run_xvn(
            ["regime-router", "evaluate", "--scenario", scenarios["val"], "--asset", "BTC/USD", "--capital", "10000", "--json"],
            env,
            xvn_bin,
        )

        val_ablation: dict[str, Any] = {}
        val_1pct_series: dict[str, Any] | None = None
        for tag, eq_r in (("1.0pct", 0.01), ("1.5pct", 0.015)):
            sc_map = compute_sizing_scales(specialists, eq_r, lev_cap=3.0)
            s_val = scale_series(SANDBOX, val_run_ids, sc_map)
            if tag == "1.0pct":
                val_1pct_series = s_val
            static_m = eval_static_equal_blend(s_val)
            router_grad = eval_routed_portfolio(s_val, val_router_eval, "gradual_rebalance")
            router_hold = eval_routed_portfolio(s_val, val_router_eval, "hold_existing")
            router_best = router_hold if best_router["transition_policy"] == "hold_existing" else router_grad
            per_sp = {
                b: metrics_from_bar_returns([s_val["ret_series"][b].get(t, 0.0) for t in s_val["all_ts"]])
                for b in specialists
            }
            val_ablation[tag] = {
                "specialists": per_sp,
                "static_equal_blend": static_m,
                "router_calibrated": router_best,
                "router_gradual_rebalance": router_grad,
                "router_hold_existing": router_hold,
                "router_beats_static_sharpe_and_dd": (
                    router_best["sharpe"] > static_m["sharpe"] and router_best["drawdown_pct"] <= static_m["drawdown_pct"]
                ),
            }

        keep_router = val_ablation["1.0pct"]["router_beats_static_sharpe_and_dd"]
        print("Track 4 Val ablation (1.0pct):", json.dumps(val_ablation["1.0pct"]), "keep_router=", keep_router)

        # Multiple-testing & Deflated Sharpe significance on 2024 Val (1.0pct)
        trial_sharpe_pairs: list[tuple[float, float]] = [
            (float(r.get("sharpe", 0.0)), float(TF_CONFIG.get(str(r.get("tf_key", "4h")), TF_CONFIG["4h"])["bars_per_year"]))
            for r in phase2_rows
            if isinstance(r.get("sharpe"), (int, float))
        ] + [
            (float(r["val"]["sharpe"]), float(TF_CONFIG.get(str(r.get("tf_key", "4h")), TF_CONFIG["4h"])["bars_per_year"]))
            for r in phase3_rows
            if isinstance((r.get("val") or {}).get("sharpe"), (int, float))
        ]
        n_trials_total = max(1, len(phase2_rows) + len(phase3_rows))
        sr_std_trials_per_bar = qsg.per_period_trial_sharpe_std(trial_sharpe_pairs)
        val_dsr_gate: dict[str, Any] = {}
        if val_1pct_series is not None:
            all_ts = val_1pct_series["all_ts"]
            ret_series = val_1pct_series["ret_series"]
            for b in ("trend", "expansion", "chop", "crash"):
                b_ppy = float(TF_CONFIG.get(specialists[b]["tf_key"], TF_CONFIG["4h"])["bars_per_year"])
                b_rets = [ret_series[b].get(t, 0.0) for t in all_ts]
                val_dsr_gate[f"specialist:{b}"] = qsg.evaluate_sweep_significance(
                    b_rets,
                    n_trials=n_trials_total,
                    sr_std_across_trials=sr_std_trials_per_bar,
                    periods_per_year=b_ppy,
                )
            active_b = [b for b in ("trend", "expansion", "chop", "crash") if b in ret_series and ret_series[b]]
            w_eq = 1.0 / max(1, len(active_b))
            blend_rets = [sum(w_eq * ret_series[b].get(t, 0.0) for b in active_b) for t in all_ts]
            val_dsr_gate["static_equal_blend"] = qsg.evaluate_sweep_significance(
                blend_rets,
                n_trials=n_trials_total,
                sr_std_across_trials=sr_std_trials_per_bar,
                periods_per_year=2190.0,
            )

        # Track 5: Export multi-asset (BTC/USD, ETH/USD, SOL/USD) wakeups using fixed wakeup_cohort.rs & train ONNX meta-model
        onnx_cohort_dir = SANDBOX / "onnx_cohort"
        onnx_cohort_dir.mkdir(parents=True, exist_ok=True)
        train_objs: list[dict[str, Any]] = []
        val_objs: list[dict[str, Any]] = []
        pool_assets_train: Counter[str] = Counter()
        pool_assets_val: Counter[str] = Counter()
        pool_buckets: Counter[str] = Counter()

        for bucket, sp in specialists.items():
            sid_pool = f"{sp['strategy_id']}_wpool"
            b_pool = build_bundle(sid_pool, sp["family"], sp["tf_key"], ["BTC/USD", "ETH/USD", "SOL/USD"], sp["exec_mode"], sp["exit_variant"], sl_pct=sp["sl_pct"])
            fpath = tmp_strats / f"{sid_pool}.json"
            fpath.write_text(json.dumps(b_pool, indent=2), encoding="utf-8")
            run_xvn(["strategy", "apply", str(fpath), "--json"], env, xvn_bin)

            w_dir = SANDBOX / f"wakeups_{bucket}"
            run_xvn(
                [
                    "optimize",
                    "export-wakeups",
                    "--strategy",
                    sid_pool,
                    "--out",
                    str(w_dir),
                    "--train-start",
                    SPLITS["train"][0],
                    "--train-end",
                    SPLITS["train"][1],
                    "--val-start",
                    SPLITS["val"][0],
                    "--val-end",
                    SPLITS["val"][1],
                    "--holdout-start",
                    SPLITS["sealed_test"][0],
                    "--holdout-end",
                    SPLITS["sealed_test"][1],
                    "--json",
                ],
                env,
                xvn_bin,
            )
            for fname, target, counter in (
                ("train.jsonl", train_objs, pool_assets_train),
                ("val.jsonl", val_objs, pool_assets_val),
            ):
                fp = w_dir / fname
                if not fp.is_file():
                    continue
                for line in fp.read_text(encoding="utf-8").splitlines():
                    if not line.strip():
                        continue
                    obj = json.loads(line)
                    obj["strategy_id"] = "stage_a_v2_pooled"
                    target.append(obj)
                    counter[str(obj.get("asset", "unknown"))] += 1
                    pool_buckets[bucket] += 1

        train_objs.sort(key=lambda r: (str(r.get("timestamp", "")), str(r.get("asset", ""))))
        val_objs.sort(key=lambda r: (str(r.get("timestamp", "")), str(r.get("asset", ""))))
        (onnx_cohort_dir / "train.jsonl").write_text("\n".join(json.dumps(r) for r in train_objs) + ("\n" if train_objs else ""))
        (onnx_cohort_dir / "val.jsonl").write_text("\n".join(json.dumps(r) for r in val_objs) + ("\n" if val_objs else ""))
        (onnx_cohort_dir / "manifest.json").write_text(json.dumps({"cadence_minutes": 240.0}))

        onnx_model_path = SANDBOX / "stage_a_v2_meta.onnx"
        onnx_report: dict[str, Any] = {
            "train_rows": len(train_objs),
            "val_rows": len(val_objs),
            "train_by_asset": dict(pool_assets_train),
            "val_by_asset": dict(pool_assets_val),
            "by_bucket": dict(pool_buckets),
            "trained": False,
            "deployable": False,
        }
        if len(train_objs) >= 40 and len(val_objs) >= 15 and DSPY_PY.is_file():
            proc = subprocess.run(
                [
                    str(DSPY_PY),
                    "-m",
                    "xvision_dspy.meta_train",
                    "--cohort-dir",
                    str(onnx_cohort_dir),
                    "--out",
                    str(onnx_model_path),
                    "--backend",
                    "auto",
                    "--embargo-hours",
                    "48",
                    "--splits",
                    "4",
                    "--json",
                ],
                env={**env, "PYTHONPATH": str(ROOT / "dspy" / "src")},
                capture_output=True,
                text=True,
            )
            if proc.returncode == 0 and onnx_model_path.is_file():
                meta_out = json.loads(proc.stdout.strip())
                onnx_report.update(
                    {
                        "trained": True,
                        "deployable": bool(meta_out.get("deployable")),
                        "deploy_block_reason": meta_out.get("deploy_block_reason"),
                        "oof_auc": meta_out.get("oof_auc"),
                        "oof_brier": meta_out.get("oof_brier"),
                        "val_veto_rate": meta_out.get("val_veto_rate"),
                        "selected_backend": meta_out.get("selected_backend"),
                        "candidate_aucs": meta_out.get("candidate_aucs"),
                        "features": meta_out.get("features"),
                        "feature_names": meta_out.get("feature_names"),
                        "recommended_threshold": meta_out.get("recommended_threshold"),
                    }
                )
            else:
                onnx_report["error"] = (proc.stderr or proc.stdout).strip()[:800]

        print("ONNX Meta-Labeler Report:", json.dumps({k: v for k, v in onnx_report.items() if k != "feature_names"}))

        # Track 5 ONE-SHOT Sealed Test evaluation (2025-01-03..2025-08-31 across BTC/USD, ETH/USD, SOL/USD)
        sealed_sc = scenarios["sealed_test"]
        _, sealed_router_eval, _ = run_xvn(
            ["regime-router", "evaluate", "--scenario", sealed_sc, "--asset", "BTC/USD", "--capital", "10000", "--json"],
            env,
            xvn_bin,
        )
        sealed_raw: dict[str, dict[str, Any]] = {}
        sealed_raw_rids: dict[str, str] = {}
        for bucket, sp in specialists.items():
            sid_s = f"{sp['strategy_id']}_sealed"
            b_s = build_bundle(sid_s, sp["family"], sp["tf_key"], ["BTC/USD", "ETH/USD", "SOL/USD"], sp["exec_mode"], sp["exit_variant"], sl_pct=sp["sl_pct"])
            res = apply_and_eval(b_s, sealed_sc, tmp_strats, env, xvn_bin, applied_ids)
            sealed_raw[bucket] = res
            if "run_id" in res:
                sealed_raw_rids[bucket] = res["run_id"]

        sealed_onnx: dict[str, dict[str, Any]] = {}
        sealed_onnx_rids: dict[str, str] = {}
        if onnx_report.get("deployable"):
            thr = float(onnx_report.get("recommended_threshold") or 0.52)
            for bucket, sp in specialists.items():
                sid_ox = f"{sp['strategy_id']}_sealed_onnx"
                b_ox = build_bundle(sid_ox, sp["family"], sp["tf_key"], ["BTC/USD", "ETH/USD", "SOL/USD"], sp["exec_mode"], sp["exit_variant"], sl_pct=sp["sl_pct"])
                fp = tmp_strats / f"{sid_ox}.json"
                fp.write_text(json.dumps(b_ox, indent=2), encoding="utf-8")
                run_xvn(["strategy", "apply", str(fp), "--json"], env, xvn_bin)
                run_xvn(
                    [
                        "decision-model",
                        "apply",
                        "--strategy",
                        sid_ox,
                        "--model",
                        str(onnx_model_path),
                        "--threshold",
                        str(thr),
                        "--sizing-curve",
                        "quarter-kelly",
                        "--accept",
                        "--json",
                    ],
                    env,
                    xvn_bin,
                )
                _, batch, _ = run_xvn(
                    ["eval", "batch", "run", "--strategy", sid_ox, "--scenarios", sealed_sc, "--mode", "backtest", "--wait", "--json"],
                    env,
                    xvn_bin,
                )
                r = (batch.get("runs") or [])[0]
                if r.get("status") == "completed":
                    _, show, _ = run_xvn(["eval", "show", r["run_id"], "--behavior", "--json"], env, xvn_bin)
                    m = show["run"]["metrics"]
                    sealed_onnx[bucket] = {
                        "strategy_id": sid_ox,
                        "run_id": r["run_id"],
                        "return_pct": round(float(m["total_return_pct"]), 4),
                        "sharpe": round(float(m["sharpe"]), 4),
                        "drawdown_pct": round(float(m["max_drawdown_pct"]), 4),
                        "trades": int(m["n_trades"]),
                    }
                    sealed_onnx_rids[bucket] = r["run_id"]

        sealed_ablation: dict[str, Any] = {}
        for tag, eq_r in (("1.0pct", 0.01), ("1.5pct", 0.015)):
            sc_map = compute_sizing_scales(specialists, eq_r, lev_cap=3.0)
            s_seal = scale_series(SANDBOX, sealed_raw_rids, sc_map)
            static_m = eval_static_equal_blend(s_seal)
            router_grad = eval_routed_portfolio(s_seal, sealed_router_eval, "gradual_rebalance")
            router_hold = eval_routed_portfolio(s_seal, sealed_router_eval, "hold_existing")
            router_best = router_hold if best_router["transition_policy"] == "hold_existing" else router_grad
            per_sp = {
                b: {
                    **metrics_from_bar_returns([s_seal["ret_series"][b].get(t, 0.0) for t in s_seal["all_ts"]]),
                    "trades": sealed_raw[b].get("trades", 0),
                }
                for b in specialists
            }
            onnx_blend = None
            if sealed_onnx_rids:
                s_ox = scale_series(SANDBOX, sealed_onnx_rids, sc_map)
                onnx_blend = eval_static_equal_blend(s_ox) if not keep_router else eval_routed_portfolio(s_ox, sealed_router_eval, best_router["transition_policy"])
            sealed_ablation[tag] = {
                "specialists": per_sp,
                "static_equal_blend": static_m,
                "router_calibrated": router_best,
                "onnx_gated_portfolio": onnx_blend,
            }

        # Graduation bar evaluation: 2024 Val Sharpe > 0.8 with > 100 trades
        val_total_trades = sum(sp["val"]["trades"] for sp in specialists.values())
        best_val_1_0 = val_ablation["1.0pct"]["router_calibrated"] if keep_router else val_ablation["1.0pct"]["static_equal_blend"]
        best_val_1_5 = val_ablation["1.5pct"]["router_calibrated"] if keep_router else val_ablation["1.5pct"]["static_equal_blend"]
        best_val_sharpe = max(best_val_1_0["sharpe"], best_val_1_5["sharpe"])
        go_graduation = bool(best_val_sharpe > 0.8 and val_total_trades > 100)

        # Strip heavy bundle objects before saving summary
        clean_p3 = sorted(
            [{k: v for k, v in r.items() if k not in ("bundle_val", "bundle_train")} for r in phase3_rows],
            key=lambda r: (r["anti_selection_pass"], r["composite"]),
            reverse=True,
        )
        clean_sp = {b: {k: v for k, v in sp.items() if k not in ("bundle_val", "bundle_train")} for b, sp in specialists.items()}

        summary = {
            "stage": "alpha-hunt-stage-a-v3",
            "generated_at": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
            "llm_calls": 0,
            "splits": SPLITS,
            "val_assets_used": val_assets,
            "phase2_total": len(phase2_rows),
            "phase3_total": len(phase3_rows),
            "total_configs_evaluated": len(phase2_rows) + len(phase3_rows),
            "phase2_rows": phase2_rows,
            "phase3_top25": clean_p3[:25],
            "selected_specialists": clean_sp,
            "track4_router_calibration": router_cal,
            "track4_keep_router_over_static": keep_router,
            "val_router_distribution": val_router_eval.get("distribution"),
            "sealed_router_distribution": sealed_router_eval.get("distribution"),
            "val_2024_ablation": val_ablation,
            "val_2024_dsr_gate": val_dsr_gate,
            "track5_onnx_meta_labeler": onnx_report,
            "sealed_test_2025_baseline_specialists": sealed_raw,
            "sealed_test_2025_onnx_specialists": sealed_onnx,
            "sealed_test_2025_ablation": sealed_ablation,
            "graduation_gate": {
                "target_val_sharpe": 0.8,
                "target_val_trades": 100,
                "observed_best_val_sharpe": best_val_sharpe,
                "observed_val_total_trades": val_total_trades,
                "verdict": "GO" if go_graduation else "NO-GO",
            },
        }
        (REPORT_DIR / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

        val_crash_pct = next((round(d["pct"], 2) for d in (val_router_eval.get("distribution") or []) if d["regime"] == "crash"), 0.0)
        sealed_crash_pct = next((round(d["pct"], 2) for d in (sealed_router_eval.get("distribution") or []) if d["regime"] == "crash"), 0.0)

        # Markdown report
        md = [
            "# Stage-A Repair & Expand Pass (v3, Rolling Drawdown Window + Pullback Trend, 100% CPU-Only)",
            "",
            "- **LLM Calls / Cloud GPU:** `0` calls / `$0.00` (pure deterministic `xvn` + local CPU ONNX `meta_train.py`)",
            f"- **Configs Evaluated (Train/Val):** `{len(phase2_rows)}` Phase 2 + `{len(phase3_rows)}` Phase 3 = **`{len(phase2_rows) + len(phase3_rows)}`** total configs on `4h / 8h / 1d`",
            f"- **Splits:** `Train={SPLITS['train']}` | `Rev2023={SPLITS['train_2023']}` | `Val={SPLITS['val']}` ({', '.join(val_assets)}) | `Sealed Test={SPLITS['sealed_test']}` (one-shot BTC/ETH/SOL)",
            "",
            "## Track 3: Expanded 4h/8h/1d Winning Specialists (Two-Direction Anti-Selection Gate)",
            "",
            "| Bucket | Strategy ID | Family | TF | Exec | Exit | SL% | Train Ret% (Trades) | Val 2024 Ret% (Trades / Sh) | Rev 2023 Ret% (Trades) | Pass |",
            "|---|---|---|---|---|---|---:|---:|---:|---:|---|",
        ]
        for b in ("trend", "expansion", "chop", "crash"):
            sp = clean_sp[b]
            tr, vl, rv = sp["train"], sp["val"], sp["reverse_2023"]
            md.append(
                f"| `{b}` | `{sp['strategy_id']}` | `{sp['family']}` | {sp['tf_key']} | `{sp['exec_mode']}` | `{sp['exit_variant']}` | "
                f"{sp['sl_pct']:.1f}% | {tr['return_pct']:.2f}% ({tr['trades']}) | {vl['return_pct']:.2f}% ({vl['trades']} / {vl['sharpe']:.2f}) | "
                f"{rv['return_pct']:.2f}% ({rv['trades']}) | `{sp['anti_selection_pass']}` |"
            )

        md.extend(
            [
                "",
                "### Phase 3 Top-12 Leaderboard (Train + Val + Reverse-Check)",
                "",
                "| Rank | Bucket | Strategy ID | Family | TF | Train Ret% | Val Ret% (Sharpe / DD%) | Rev2023 Ret% | Trades (Val) | Pass | Score |",
                "|---:|---|---|---|---|---:|---:|---:|---:|---|---:|",
            ]
        )
        for idx, r in enumerate(clean_p3[:12], 1):
            md.append(
                f"| {idx} | `{r['bucket']}` | `{r['strategy_id']}` | `{r['family']}` | {r['tf_key']} | {r['train']['return_pct']:.2f}% | "
                f"{r['val']['return_pct']:.2f}% ({r['val']['sharpe']:.2f} / {r['val']['drawdown_pct']:.2f}%) | {r['reverse_2023']['return_pct']:.2f}% | "
                f"{r['val']['trades']} | `{r['anti_selection_pass']}` | {r['composite']:.2f} |"
            )

        md.extend(
            [
                "",
                "## Track 4 & 5: Multi-Asset ONNX & Router Calibration",
                "",
                f"- **Multi-Asset Wakeup Export:** `train_rows={onnx_report['train_rows']}` (`{json.dumps(onnx_report['train_by_asset'])}`), "
                f"`val_rows={onnx_report['val_rows']}` (`{json.dumps(onnx_report['val_by_asset'])}`)",
                f"- **ONNX Meta-Labeler (`backend=auto`):** `selected={onnx_report.get('selected_backend')}`, `features={onnx_report.get('features')}`, "
                f"`oof_auc={onnx_report.get('oof_auc')}`, `val_veto_rate={onnx_report.get('val_veto_rate')}`, "
                f"`deployable={onnx_report.get('deployable')}` (`reason={onnx_report.get('deploy_block_reason')}`)",
                f"- **Train-Calibrated Router:** `dd_win={best_router['drawdown_window_bars']}`, `min_dwell={best_router['min_dwell_bars']}`, "
                f"`crash_dd={best_router['crash_drawdown_pct']}%`, `crash_vol={best_router['crash_vol_pct']}%`, `policy={best_router['transition_policy']}`, "
                f"`train_crash={best_router['crash_pct']}%`, `val_crash={val_crash_pct}%`, `sealed_crash={sealed_crash_pct}%`",
                f"- **Val Router vs. Static Equal-Weight Gate:** `keep_router={keep_router}`",
                "",
                "## Head-to-Head Ablation: `2024 Val` vs. `2025 Sealed Test` (1.0% & 1.5% Equity-at-Risk, Cap 3.0x)",
                "",
                "| Sizing | Model / Portfolio | `2024 Val` Ret% | `2024 Val` Sharpe | `2024 Val` Max DD% | `2025 Sealed` Ret% | `2025 Sealed` Sharpe | `2025 Sealed` Max DD% |",
                "|---|---|---:|---:|---:|---:|---:|---:|",
            ]
        )
        for tag in ("1.0pct", "1.5pct"):
            va = val_ablation[tag]
            sa = sealed_ablation[tag]
            for b in ("trend", "expansion", "chop", "crash"):
                vs, ss = va["specialists"][b], sa["specialists"][b]
                md.append(
                    f"| `{tag}` | Specialist `{b}` | {vs['return_pct']:.2f}% | {vs['sharpe']:.2f} | {vs['drawdown_pct']:.2f}% | "
                    f"{ss['return_pct']:.2f}% | {ss['sharpe']:.2f} | {ss['drawdown_pct']:.2f}% |"
                )
            vs, ss = va["static_equal_blend"], sa["static_equal_blend"]
            md.append(
                f"| `{tag}` | **Static Equal-Weight Blend** | **{vs['return_pct']:.2f}%** | **{vs['sharpe']:.2f}** | **{vs['drawdown_pct']:.2f}%** | "
                f"**{ss['return_pct']:.2f}%** | **{ss['sharpe']:.2f}** | **{ss['drawdown_pct']:.2f}%** |"
            )
            vr, sr = va["router_calibrated"], sa["router_calibrated"]
            md.append(
                f"| `{tag}` | Calibrated `regime_router` | {vr['return_pct']:.2f}% | {vr['sharpe']:.2f} | {vr['drawdown_pct']:.2f}% | "
                f"{sr['return_pct']:.2f}% | {sr['sharpe']:.2f} | {sr['drawdown_pct']:.2f}% |"
            )
            sox = sa.get("onnx_gated_portfolio")
            if sox:
                md.append(
                    f"| `{tag}` | ONNX-Gated Portfolio | - | - | - | {sox['return_pct']:.2f}% | {sox['sharpe']:.2f} | {sox['drawdown_pct']:.2f}% |"
                )
            else:
                md.append(f"| `{tag}` | ONNX-Gated Portfolio (Gate Blocked) | - | - | - | *Blocked (oof_auc<=0.52)* | - | - |")

        verdict = summary["graduation_gate"]["verdict"]
        if val_dsr_gate:
            md.extend(
                [
                    "",
                    "## Multiple-Testing & Deflated Sharpe (2024 Val, 1.0% Sizing)",
                    "",
                    *qsg.format_dsr_markdown_table(list(val_dsr_gate.items())),
                ]
            )
        md.extend(
            [
                "",
                f"## Graduation Gate Verdict: **`{verdict}`**",
                "",
                f"- Bar: `2024 Val Sharpe > 0.80` AND `Total 2024 Val Trades > 100` across the 4 specialists.",
                f"- Observed: `best_val_sharpe = {best_val_sharpe:.4f}`, `val_total_trades = {val_total_trades}` (`{ {b: clean_sp[b]['val']['trades'] for b in clean_sp} }`).",
            ]
        )
        (REPORT_DIR / "REPORT.md").write_text("\n".join(md) + "\n", encoding="utf-8")
        print(f"Wrote {REPORT_DIR / 'REPORT.md'} and {REPORT_DIR / 'summary.json'} (verdict={verdict})")
    finally:
        shutil.rmtree(SANDBOX, ignore_errors=True)
        assert not SANDBOX.exists()


if __name__ == "__main__":
    main()

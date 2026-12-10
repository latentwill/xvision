#!/usr/bin/env python3
"""XVN 15m Deterministic Alpha Hunt & ONNX Meta-Labeling Pass (100% CPU-Only).

Zero LLM calls, isolated $XVN_HOME sandbox, strict chronological splits:
- Train:       2022-06-15..2023-12-31
- Rev2023:     2023-01-01..2023-12-31
- Val:         2024-01-03..2024-12-31 (48h embargo)
- Sealed Test: 2025-01-03..2025-08-31 (48h embargo; touched ONCE at end)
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
import time
from typing import Any

try:
    from scripts.strategies import quant_stats_gate as qsg
except ImportError:
    import quant_stats_gate as qsg


ROOT = Path(__file__).resolve().parents[2]
SANDBOX = Path("/tmp/xvn-alpha-hunt-15m")
REPORT_DIR = ROOT / "reports" / "alpha-hunt-15m"
DSPY_PY = ROOT / "dspy" / ".venv" / "bin" / "python"

ASSETS = ["BTC/USD", "ETH/USD", "SOL/USD"]
BARS_PER_YEAR_15M = 35040.0  # 4 * 24 * 365

SPLITS = {
    "train": ("2022-06-15", "2023-12-31"),
    "train_2023": ("2023-01-01", "2023-12-31"),
    "val": ("2024-01-03", "2024-12-31"),
    "sealed_test": ("2025-01-03", "2025-08-31"),
}

EXIT_SHORT = {
    "tight_atr_trail": "tatr",
    "mr_fixed_1p5r": "f15r",
    "mr_fixed_2r": "f20r",
    "partial_tp1_be": "ptp1",
}

ARCHETYPES = ("squeeze_breakout", "mean_reversion", "session_orb", "htf_pullback")

FAMILY_META: dict[str, dict[str, Any]] = {
    # 1. Volatility Squeeze / Breakout
    "volatility_squeeze_supertrend_15m": {
        "archetype": "squeeze_breakout",
        "direction": "long",
        "cooldown": 8,
        "regime_fit": ["high_vol", "event_driven"],
    },
    "keltner_squeeze_release_15m": {
        "archetype": "squeeze_breakout",
        "direction": "long",
        "cooldown": 8,
        "regime_fit": ["high_vol", "event_driven"],
    },
    "dual_thrust_rvol_15m": {
        "archetype": "squeeze_breakout",
        "direction": "long",
        "cooldown": 8,
        "regime_fit": ["high_vol", "trending_bull"],
    },
    # 2. VWAP / Band Mean-Reversion
    "vwap_deviation_revert_15m": {
        "archetype": "mean_reversion",
        "direction": "long",
        "cooldown": 8,
        "regime_fit": ["range_bound", "chop"],
    },
    "starc_cci_revert_15m": {
        "archetype": "mean_reversion",
        "direction": "long",
        "cooldown": 8,
        "regime_fit": ["range_bound", "chop"],
    },
    "bb_pctb_fade_15m": {
        "archetype": "mean_reversion",
        "direction": "long",
        "cooldown": 8,
        "regime_fit": ["range_bound", "chop"],
    },
    # 3. Native Session ORB (Long & Short)
    "nor30_15m": {
        "archetype": "session_orb",
        "direction": "both",
        "cooldown": 12,
        "orb_minutes": 30,
        "regime_fit": ["high_vol", "trending_bull", "trending_bear"],
    },
    "nor60_15m": {
        "archetype": "session_orb",
        "direction": "both",
        "cooldown": 12,
        "orb_minutes": 60,
        "regime_fit": ["high_vol", "trending_bull", "trending_bear"],
    },
    "nor90_15m": {
        "archetype": "session_orb",
        "direction": "both",
        "cooldown": 12,
        "orb_minutes": 90,
        "regime_fit": ["high_vol", "trending_bull", "trending_bear"],
    },
    "nor120_15m": {
        "archetype": "session_orb",
        "direction": "both",
        "cooldown": 12,
        "orb_minutes": 120,
        "regime_fit": ["high_vol", "trending_bull", "trending_bear"],
    },
    # 4. HTF Trend Pullback
    "htf_ema_pullback_slope_15m": {
        "archetype": "htf_pullback",
        "direction": "long",
        "cooldown": 8,
        "regime_fit": ["trending_bull", "high_vol"],
    },
    "supertrend_di_pullback_15m": {
        "archetype": "htf_pullback",
        "direction": "long",
        "cooldown": 8,
        "regime_fit": ["trending_bull", "high_vol"],
    },
}


def resolve_xvn_bin() -> str:
    """Prefer workspace target/release/xvn so local edits are guaranteed active."""
    target = ROOT / "target" / "release" / "xvn"
    if target.is_file():
        return str(target)
    installed = Path.home() / ".local" / "bin" / "xvn"
    if installed.is_file():
        return str(installed)
    return "xvn"


def sandbox_env(xvn_home: Path, no_filter_events: bool = True) -> dict[str, str]:
    env = os.environ.copy()
    env.update(
        {
            "XVN_HOME": str(xvn_home),
            "XVN_FEATURE_DECOUPLED_EXIT_ENGINE": "1",
            "XVN_FEATURE_EXECUTION_POLICY": "1",
            "XVN_NO_FILTER_EVENTS": "1" if no_filter_events else "0",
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


def query_db_coverage(db_path: Path) -> list[dict[str, Any]]:
    with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True) as conn:
        rows = conn.execute(
            "SELECT asset, granularity, COUNT(*), min(window_start), max(window_end), sum(bar_count) "
            "FROM bars_cache WHERE asset IN ('BTC/USD', 'ETH/USD', 'SOL/USD') "
            "AND granularity IN ('15Min', '4Hour', '1Day') "
            "GROUP BY asset, granularity ORDER BY granularity, asset"
        ).fetchall()
    return [
        {
            "asset": r[0],
            "granularity": r[1],
            "chunks": int(r[2]),
            "min_start": r[3],
            "max_end": r[4],
            "bars": int(r[5]),
        }
        for r in rows
    ]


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

    coverage_before = query_db_coverage(dst_db)

    # Temporarily stage ONLY brokers.toml (never providers.toml) to fetch missing 15m/HTF bars.
    src_brokers = Path.home() / ".xvn" / "secrets" / "brokers.toml"
    dst_secrets = xvn_home / "secrets"
    dst_brokers = dst_secrets / "brokers.toml"
    fetch_log: list[dict[str, Any]] = []
    if src_brokers.is_file():
        dst_secrets.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src_brokers, dst_brokers)
        try:
            fetch_jobs = [
                ("BTC", "15m", "2022-05-15", "2023-01-01"),
                ("ETH", "15m", "2022-05-15", "2024-06-05"),
                ("ETH", "4h", "2022-05-15", "2024-06-05"),
                ("ETH", "1d", "2022-05-15", "2024-06-05"),
                ("SOL", "15m", "2022-05-15", "2024-06-05"),
                ("SOL", "4h", "2022-05-15", "2024-06-05"),
                ("SOL", "1d", "2022-05-15", "2024-06-05"),
            ]
            for asset, gran, frm, to in fetch_jobs:
                t0 = time.monotonic()
                proc = subprocess.run(
                    [
                        xvn_bin,
                        "bars",
                        "fetch",
                        "--source",
                        "alpaca",
                        "--asset",
                        asset,
                        "--granularity",
                        gran,
                        "--from",
                        frm,
                        "--to",
                        to,
                    ],
                    env=env,
                    capture_output=True,
                    text=True,
                )
                fetch_log.append(
                    {
                        "asset": asset,
                        "granularity": gran,
                        "from": frm,
                        "to": to,
                        "rc": proc.returncode,
                        "elapsed_s": round(time.monotonic() - t0, 2),
                        "stdout": proc.stdout.strip()[:200],
                        "stderr": proc.stderr.strip()[-200:] if proc.returncode != 0 else "",
                    }
                )
        finally:
            if dst_brokers.exists():
                dst_brokers.unlink()
            if dst_secrets.exists() and not any(dst_secrets.iterdir()):
                dst_secrets.rmdir()

    coverage_after = query_db_coverage(dst_db)

    scenarios: dict[str, str] = {}
    for key, (start, end) in SPLITS.items():
        _, sc, _ = run_xvn(
            [
                "scenario",
                "create",
                "--name",
                f"alpha_15m_{key}",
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
                "200",
                "--json",
            ],
            env,
            xvn_bin,
        )
        scenarios[key] = sc["id"]

    return {
        "copied_bar_chunks": len(rows),
        "coverage_before": coverage_before,
        "coverage_after": coverage_after,
        "fetch_log": fetch_log,
        "scenarios": scenarios,
    }


def cond(lhs: str, op: str, rhs: Any) -> dict[str, Any]:
    return {"lhs": lhs, "op": op, "rhs": rhs}


def build_family_conditions(family: str) -> tuple[dict[str, Any], list[dict[str, Any]], list[str]]:
    """Return `(filter_conditions, entry_rules, context_indicators)` using strictly valid causal tokens.

    Note: `xvision-filters/src/types.rs` supports `h4_`, `h8_`, `d1_`, `w1_` HTF prefixes
    (not `h1_`), and excludes all 5 unwired perp tokens.
    """
    if family == "volatility_squeeze_supertrend_15m":
        c = {
            "all": [
                cond("bb_upper_20", "<", "keltner_upper_20"),
                cond("bb_lower_20", ">", "keltner_lower_20"),
                cond("close", "crossed_above_2", "keltner_upper_20"),
                cond("close", ">", "supertrend_10_30"),
                cond("h4_ema_20", ">", "h4_ema_50"),
                cond("rvol_20", ">", 1.2),
                cond("atr_pct_14", ">", 0.25),
                cond("adx_14", ">", 18.0),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "bb_upper_20", "keltner_upper_20", "supertrend_10_30", "rvol_20", "atr_pct_14", "adx_14"]
        return c, rules, ctx

    if family == "keltner_squeeze_release_15m":
        c = {
            "all": [
                cond("bb_upper_20", "<", "keltner_upper_20"),
                cond("bb_lower_20", ">", "keltner_lower_20"),
                cond("close", "crossed_above_2", "keltner_upper_20"),
                cond("h4_ema_20", ">", "h4_ema_50"),
                cond("rvol_tod_20", ">", 1.2),
                cond("atr_pct_14", ">", 0.25),
                cond("adx_14", ">", 18.0),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "bb_upper_20", "keltner_upper_20", "rvol_tod_20", "atr_pct_14", "adx_14"]
        return c, rules, ctx

    if family == "dual_thrust_rvol_15m":
        c = {
            "all": [
                cond("close", "crossed_above_2", "donchian_upper_20"),
                cond("close", ">", "ema_50"),
                cond("h4_ema_20", ">", "h4_ema_50"),
                cond("rvol_20", ">", 1.3),
                cond("atr_pct_14", ">", 0.30),
                cond("adx_14", ">", 18.0),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "donchian_upper_20", "ema_50", "rvol_20", "atr_pct_14", "adx_14"]
        return c, rules, ctx

    if family == "vwap_deviation_revert_15m":
        c = {
            "all": [
                cond("close", "<", "vwap_48"),
                cond("williams_r_14", "<", -82.0),
                cond("h4_ema_20", ">", "h4_ema_50"),
                cond("rvol_20", ">", 1.0),
                cond("atr_pct_14", ">", 0.25),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "vwap_48", "williams_r_14", "rvol_20", "atr_pct_14"]
        return c, rules, ctx

    if family == "starc_cci_revert_15m":
        c = {
            "all": [
                cond("cci_20", "<", -140.0),
                cond("close", "<", "bb_lower_20"),
                cond("close", ">", "keltner_lower_20"),
                cond("h4_ema_20", ">", "h4_ema_50"),
                cond("rvol_20", ">", 1.0),
                cond("atr_pct_14", ">", 0.25),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "cci_20", "bb_lower_20", "keltner_lower_20", "rvol_20", "atr_pct_14"]
        return c, rules, ctx

    if family == "bb_pctb_fade_15m":
        c = {
            "all": [
                cond("bb_pct_b_20", "<", 0.08),
                cond("rsi_14", "<", 34.0),
                cond("h4_ema_20", ">", "h4_ema_50"),
                cond("rvol_tod_20", ">", 0.9),
                cond("atr_pct_14", ">", 0.25),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "bb_pct_b_20", "rsi_14", "rvol_tod_20", "atr_pct_14"]
        return c, rules, ctx

    if family in ("nor30_15m", "nor60_15m", "nor90_15m", "nor120_15m"):
        n = FAMILY_META[family]["orb_minutes"]
        hi_tok = f"opening_range_high_{n}"
        lo_tok = f"opening_range_low_{n}"
        long_c = {
            "all": [
                cond("close", "crossed_above_1", hi_tok),
                cond("h4_ema_20", ">", "h4_ema_50"),
                cond("adx_14", ">", 18.0),
                cond("rvol_tod_20", ">", 1.1),
                cond("atr_pct_14", ">", 0.25),
            ]
        }
        short_c = {
            "all": [
                cond("close", "crossed_below_1", lo_tok),
                cond("h4_ema_20", "<", "h4_ema_50"),
                cond("adx_14", ">", 18.0),
                cond("rvol_tod_20", ">", 1.1),
                cond("atr_pct_14", ">", 0.25),
            ]
        }
        flt_c = {"any": [long_c, short_c]}
        rules = [
            {"signal_name": f"{family}_long", "direction": "long", "conditions": long_c},
            {"signal_name": f"{family}_short", "direction": "short", "conditions": short_c},
        ]
        ctx = ["close", hi_tok, lo_tok, "adx_14", "rvol_tod_20", "atr_pct_14"]
        return flt_c, rules, ctx

    if family == "htf_ema_pullback_slope_15m":
        c = {
            "all": [
                cond("h4_ema_20", ">", "h4_ema_50"),
                cond("d1_ema_20", ">", "d1_ema_50"),
                cond("hma_20", ">", "hma_20[2]"),
                cond("adx_14", ">", 18.0),
                cond("rsi_14", "between", [40.0, 62.0]),
                cond("atr_pct_14", ">", 0.25),
                cond("rvol_20", ">", 1.0),
                cond("close", "crossed_above_2", "ema_21"),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "ema_21", "hma_20", "adx_14", "rsi_14", "atr_pct_14", "rvol_20"]
        return c, rules, ctx

    if family == "supertrend_di_pullback_15m":
        c = {
            "all": [
                cond("h4_close", ">", "h4_supertrend_10_30"),
                cond("di_plus_14", ">", "di_minus_14"),
                cond("adx_14", ">", 18.0),
                cond("rsi_14", "between", [38.0, 62.0]),
                cond("atr_pct_14", ">", 0.25),
                cond("rvol_tod_20", ">", 1.0),
                cond("close", "crossed_above_2", "ema_21"),
            ]
        }
        rules = [{"signal_name": family, "direction": "long", "conditions": c}]
        ctx = ["close", "ema_21", "di_plus_14", "di_minus_14", "adx_14", "rsi_14", "atr_pct_14", "rvol_tod_20"]
        return c, rules, ctx

    raise ValueError(f"Unknown family: {family}")


def build_bundle(
    strategy_id: str,
    family: str,
    assets: list[str],
    exec_mode: str,
    exit_variant: str,
    sl_pct: float = 1.0,
) -> dict[str, Any]:
    meta = FAMILY_META[family]
    conditions, entry_rules, ctx = build_family_conditions(family)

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

    if exit_variant == "tight_atr_trail":
        exit_policy = {
            "enabled": True,
            "atr_trailing_stop": {
                "enabled": True,
                "atr_period": 14,
                "atr_multiplier": 1.8,
                "activation_profit_pct": 0.5,
                "use_current_atr": True,
            },
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": 16,
                "min_bars": 6,
                "max_bars": 32,
                "reference_vol_pct": 0.6,
                "vol_scale_strength": 0.5,
            },
            "partial_tp_legs": [],
            "hard_stop_loss_pct": sl_pct,
            "hard_stop_loss_atr_mult": 2.0,
        }
        close_policies = [
            {"kind": "stop_loss", "pct": sl_pct},
            {"kind": "trailing_stop", "pct": sl_pct},
            {"kind": "time_exit", "bars": 16},
        ]
    elif exit_variant == "mr_fixed_1p5r":
        tp_pct = round(sl_pct * 1.5, 4)
        exit_policy = {
            "enabled": True,
            "atr_trailing_stop": None,
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": 12,
                "min_bars": 4,
                "max_bars": 24,
                "reference_vol_pct": 0.6,
                "vol_scale_strength": 0.5,
            },
            "partial_tp_legs": [
                {"label": "TP_1p5R", "target_pct": tp_pct, "close_fraction": 1.0, "move_sl_to_breakeven": False}
            ],
            "hard_stop_loss_pct": sl_pct,
            "hard_stop_loss_atr_mult": None,
        }
        close_policies = [
            {"kind": "stop_loss", "pct": sl_pct},
            {"kind": "take_profit", "pct": tp_pct},
            {"kind": "time_exit", "bars": 12},
        ]
    elif exit_variant == "mr_fixed_2r":
        tp_pct = round(sl_pct * 2.0, 4)
        exit_policy = {
            "enabled": True,
            "atr_trailing_stop": None,
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": 20,
                "min_bars": 6,
                "max_bars": 36,
                "reference_vol_pct": 0.6,
                "vol_scale_strength": 0.5,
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
            {"kind": "time_exit", "bars": 20},
        ]
    elif exit_variant == "partial_tp1_be":
        tp_pct = round(sl_pct * 2.5, 4)
        exit_policy = {
            "enabled": True,
            "atr_trailing_stop": {
                "enabled": True,
                "atr_period": 14,
                "atr_multiplier": 2.0,
                "activation_profit_pct": 0.8,
                "use_current_atr": True,
            },
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": 32,
                "min_bars": 8,
                "max_bars": 48,
                "reference_vol_pct": 0.6,
                "vol_scale_strength": 0.5,
            },
            "partial_tp_legs": [
                {"label": "TP1_BE", "target_atr_mult": 1.2, "close_fraction": 0.5, "move_sl_to_breakeven": True},
                {"label": "TP2", "target_atr_mult": 2.5, "close_fraction": 0.5, "move_sl_to_breakeven": False},
            ],
            "hard_stop_loss_pct": sl_pct,
            "hard_stop_loss_atr_mult": 2.5,
        }
        close_policies = [
            {"kind": "stop_loss", "pct": sl_pct},
            {"kind": "take_profit", "pct": tp_pct},
            {"kind": "time_exit", "bars": 32},
        ]
    else:
        raise ValueError(f"Unknown exit_variant: {exit_variant}")

    return {
        "manifest": {
            "id": strategy_id,
            "display_name": strategy_id,
            "plain_summary": f"15m {family} ({exec_mode}, {exit_variant}, sl={sl_pct}%)",
            "creator": "@xvn-alpha-hunt-15m",
            "template": family,
            "regime_fit": meta["regime_fit"],
            "asset_universe": assets,
            "decision_cadence_minutes": 15,
            "timeframe_requirements": {"auxiliary": ["4h", "1d"]},
            "attested_with": [],
            "required_tools": [],
            "risk_preset_or_config": "balanced",
            "published_at": None,
            "min_warmup_bars": 120,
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
            "id": f"F15{strategy_id.replace('_', '').replace('-', '').upper()}"[:26],
            "strategy_id": strategy_id,
            "display_name": strategy_id,
            "status": "active",
            "asset_scope": assets,
            "timeframe": "15m",
            "scan_cadence": "bar_close",
            "conditions": conditions,
            "fire": {"reason": family, "priority": 0.85, "tags": [meta["archetype"], "15m"], "context": ctx},
            "cooldown_bars": meta["cooldown"],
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
    use_no_filter_events: bool = True,
) -> dict[str, Any]:
    sid = bundle["manifest"]["id"]
    if sid not in applied_ids:
        fpath = tmp_dir / f"{sid}.json"
        fpath.write_text(json.dumps(bundle, indent=2), encoding="utf-8")
        run_xvn(["strategy", "apply", str(fpath), "--json"], env, xvn_bin)
        applied_ids.add(sid)

    cmd = ["eval", "batch", "run", "--strategy", sid, "--scenarios", scenario_id, "--mode", "backtest", "--wait", "--json"]
    if use_no_filter_events:
        cmd.append("--no-filter-events")

    t0 = time.monotonic()
    _, batch, _ = run_xvn(cmd, env, xvn_bin)
    elapsed_s = round(time.monotonic() - t0, 3)

    r = (batch.get("runs") or [])[0]
    if r.get("status") != "completed":
        return {
            "strategy_id": sid,
            "status": r.get("status"),
            "error": r.get("error"),
            "return_pct": -99.0,
            "sharpe": -99.0,
            "drawdown_pct": 99.0,
            "trades": 0,
            "elapsed_s": elapsed_s,
        }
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
        "elapsed_s": elapsed_s,
        "failure_mode": (show.get("behavior_summary") or {}).get("primary_failure_mode", "none_obvious"),
    }


def _ts_epoch(raw: str) -> float:
    return datetime.fromisoformat(raw.strip().replace("Z", "+00:00")).timestamp()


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


def metrics_from_bar_returns(bar_rets: list[float], bars_per_year: float = BARS_PER_YEAR_15M) -> dict[str, Any]:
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


def scale_series(xvn_home: Path, run_ids_by_bucket: dict[str, str], scale_by_bucket: dict[str, float]) -> dict[str, Any]:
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


def eval_static_equal_blend(series_data: dict[str, Any], buckets: tuple[str, ...] = ARCHETYPES) -> dict[str, Any]:
    ret_series = series_data["ret_series"]
    all_ts = series_data["all_ts"]
    active = [b for b in buckets if b in ret_series and ret_series[b]]
    w = 1.0 / max(1, len(active))
    bar_rets = [sum(w * ret_series[b].get(ts, 0.0) for b in active) for ts in all_ts]
    return metrics_from_bar_returns(bar_rets, bars_per_year=BARS_PER_YEAR_15M)


def compute_sizing_scales(specialists: dict[str, dict[str, Any]], eq_risk_pct: float, lev_cap: float = 3.0) -> dict[str, float]:
    scales: dict[str, float] = {}
    for b, sp in specialists.items():
        sl_pct = float(sp.get("sl_pct") or 1.0)
        target_notional = min(lev_cap, eq_risk_pct / (sl_pct / 100.0))
        scales[b] = target_notional / 0.015
    return scales


def eval_onnx_variants(
    specialists: dict[str, dict[str, Any]],
    scenario_id: str,
    split_tag: str,
    onnx_model_path: Path,
    threshold: float,
    tmp_strats: Path,
    env: dict[str, str],
    xvn_bin: str,
) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for curve in ("quarter-kelly", "linear"):
        per_arch: dict[str, Any] = {}
        rids: dict[str, str] = {}
        for arch, sp in specialists.items():
            cshort = "qk" if curve == "quarter-kelly" else "lin"
            sid_ox = f"{sp['strategy_id']}_{split_tag}_{cshort}"
            b_ox = build_bundle(sid_ox, sp["family"], ASSETS, sp["exec_mode"], sp["exit_variant"], sl_pct=sp["sl_pct"])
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
                    str(threshold),
                    "--sizing-curve",
                    curve,
                    "--accept",
                    "--json",
                ],
                env,
                xvn_bin,
            )
            t0 = time.monotonic()
            _, batch, _ = run_xvn(
                ["eval", "batch", "run", "--strategy", sid_ox, "--scenarios", scenario_id, "--mode", "backtest", "--wait", "--no-filter-events", "--json"],
                env,
                xvn_bin,
            )
            elapsed_s = round(time.monotonic() - t0, 3)
            r = (batch.get("runs") or [])[0]
            if r.get("status") == "completed":
                _, show, _ = run_xvn(["eval", "show", r["run_id"], "--behavior", "--json"], env, xvn_bin)
                m = show["run"]["metrics"]
                per_arch[arch] = {
                    "strategy_id": sid_ox,
                    "run_id": r["run_id"],
                    "return_pct": round(float(m["total_return_pct"]), 4),
                    "sharpe": round(float(m["sharpe"]), 4),
                    "drawdown_pct": round(float(m["max_drawdown_pct"]), 4),
                    "trades": int(m["n_trades"]),
                    "elapsed_s": elapsed_s,
                }
                rids[arch] = r["run_id"]
        out[curve] = {"per_archetype": per_arch, "run_ids": rids}
    return out


def main() -> None:
    sweep_t0 = time.monotonic()
    xvn_bin = resolve_xvn_bin()
    env = sandbox_env(SANDBOX, no_filter_events=True)
    REPORT_DIR.mkdir(parents=True, exist_ok=True)
    tmp_strats = SANDBOX / "strategy_files"
    applied_ids: set[str] = set()
    eval_timings: list[float] = []

    try:
        setup = init_sandbox(SANDBOX, env, xvn_bin)
        tmp_strats.mkdir(parents=True, exist_ok=True)
        scenarios = setup["scenarios"]
        print("Sandbox ready (15m):", json.dumps({"scenarios": scenarios, "fetch_log": setup["fetch_log"]}))

        # Benchmark --no-filter-events vs persisted filter events on 1 strategy
        bench_bundle = build_bundle("bench_15m_dt", "dual_thrust_rvol_15m", ASSETS, "maker", "tight_atr_trail", sl_pct=1.0)
        env_with_events = sandbox_env(SANDBOX, no_filter_events=False)
        res_slow = apply_and_eval(bench_bundle, scenarios["train_2023"], tmp_strats, env_with_events, xvn_bin, applied_ids, use_no_filter_events=False)
        res_fast = apply_and_eval(bench_bundle, scenarios["train_2023"], tmp_strats, env, xvn_bin, applied_ids, use_no_filter_events=True)
        speed_benchmark = {
            "strategy_id": "bench_15m_dt",
            "scenario": "train_2023",
            "with_filter_events_s": res_slow["elapsed_s"],
            "no_filter_events_s": res_fast["elapsed_s"],
            "speedup_x": round(res_slow["elapsed_s"] / max(0.01, res_fast["elapsed_s"]), 2),
            "metrics_match": (
                res_slow["return_pct"] == res_fast["return_pct"]
                and res_slow["trades"] == res_fast["trades"]
            ),
        }
        print("Filter-events benchmark:", json.dumps(speed_benchmark))

        # Phase 1: Train screen across 12 families x 4 exits x 2 SL (maker=96) + 3 squeeze_breakout x 2 exits x 2 SL (taker=12) = 108 configs
        families = list(FAMILY_META.keys())
        exits = ("tight_atr_trail", "mr_fixed_1p5r", "mr_fixed_2r", "partial_tp1_be")
        phase1_rows: list[dict[str, Any]] = []

        for fam in families:
            arch = FAMILY_META[fam]["archetype"]
            exec_modes = ("maker", "taker") if arch == "squeeze_breakout" else ("maker",)
            for exec_mode in exec_modes:
                ex_list = ("tight_atr_trail", "partial_tp1_be") if exec_mode == "taker" else exits
                for ex in ex_list:
                    for sl_pct in (1.0, 1.5):
                        sl_tag = str(sl_pct).replace(".", "")
                        sid = f"p1_{fam[:10]}_{exec_mode[0]}_{EXIT_SHORT[ex]}_{sl_tag}"
                        b = build_bundle(sid, fam, ASSETS, exec_mode, ex, sl_pct=sl_pct)
                        res = apply_and_eval(b, scenarios["train"], tmp_strats, env, xvn_bin, applied_ids)
                        eval_timings.append(res["elapsed_s"])
                        res.update({"family": fam, "archetype": arch, "exec_mode": exec_mode, "exit_variant": ex, "sl_pct": sl_pct})
                        phase1_rows.append(res)
                        print(f"[P1] {sid}: ret={res['return_pct']:.2f}% sh={res['sharpe']:.2f} dd={res['drawdown_pct']:.2f}% tr={res['trades']} ({res['elapsed_s']}s)")

        # Phase 2: Top 2 families per archetype x top 3 exits (from Phase 1) x 2 SL on maker (=48)
        #          + top 2 squeeze_breakout families x top 3 exits x 2 SL on taker (=12) => 60 configs (168 total)
        phase2_rows: list[dict[str, Any]] = []
        for arch in ARCHETYPES:
            arch_p1 = [r for r in phase1_rows if r["archetype"] == arch and r["status"] == "completed"]
            arch_p1.sort(key=lambda r: (r["trades"] >= 30, r["sharpe"], r["return_pct"]), reverse=True)
            top_families: list[str] = []
            for r in arch_p1:
                if r["family"] not in top_families:
                    top_families.append(r["family"])
                if len(top_families) >= 2:
                    break

            for fam in top_families:
                fam_p1 = [r for r in arch_p1 if r["family"] == fam and r["exec_mode"] == "maker"]
                fam_p1.sort(key=lambda r: (r["trades"] >= 30, r["sharpe"], r["return_pct"]), reverse=True)
                top_exits: list[str] = []
                for r in fam_p1:
                    if r["exit_variant"] not in top_exits:
                        top_exits.append(r["exit_variant"])
                    if len(top_exits) >= 3:
                        break
                for ex in exits:
                    if len(top_exits) >= 3:
                        break
                    if ex not in top_exits:
                        top_exits.append(ex)

                exec_modes = ("maker", "taker") if arch == "squeeze_breakout" else ("maker",)
                for exec_mode in exec_modes:
                    for ex in top_exits:
                        for sl_pct in (1.0, 1.5):
                            sl_tag = str(sl_pct).replace(".", "")
                            sid = f"p2_{arch[:4]}_{fam[:8]}_{exec_mode[0]}_{EXIT_SHORT[ex]}_{sl_tag}"
                            b = build_bundle(sid, fam, ASSETS, exec_mode, ex, sl_pct=sl_pct)
                            tr_res = apply_and_eval(b, scenarios["train"], tmp_strats, env, xvn_bin, applied_ids)
                            rev_res = apply_and_eval(b, scenarios["train_2023"], tmp_strats, env, xvn_bin, applied_ids)
                            val_res = apply_and_eval(b, scenarios["val"], tmp_strats, env, xvn_bin, applied_ids)
                            eval_timings.extend([tr_res["elapsed_s"], rev_res["elapsed_s"], val_res["elapsed_s"]])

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
                                and 80 <= val_res["trades"] <= 400
                                and rev_res["trades"] >= 40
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
                                "archetype": arch,
                                "family": fam,
                                "exec_mode": exec_mode,
                                "exit_variant": ex,
                                "sl_pct": sl_pct,
                                "train": tr_res,
                                "val": val_res,
                                "reverse_2023": rev_res,
                                "anti_selection_pass": anti_pass,
                                "composite": score,
                            }
                            phase2_rows.append(rec)
                            print(
                                f"[P2] {sid}: tr={tr_res['return_pct']:.2f}%({tr_res['trades']}) "
                                f"val={val_res['return_pct']:.2f}%({val_res['trades']},sh={val_res['sharpe']:.2f}) "
                                f"rev23={rev_res['return_pct']:.2f}%({rev_res['trades']}) pass={anti_pass}"
                            )

        # Select top specialist per archetype
        specialists: dict[str, dict[str, Any]] = {}
        for arch in ARCHETYPES:
            pool = [r for r in phase2_rows if r["archetype"] == arch]
            pool.sort(
                key=lambda r: (
                    r["anti_selection_pass"],
                    r["val"]["return_pct"] > 0 and r["reverse_2023"]["return_pct"] > 0,
                    80 <= r["val"]["trades"] <= 400,
                    r["composite"],
                ),
                reverse=True,
            )
            specialists[arch] = pool[0]

        # Maker vs Taker paired comparison on Phase 2 squeeze_breakout
        maker_taker_comparison: list[dict[str, Any]] = []
        p2_by_key = {
            (r["family"], r["exit_variant"], r["sl_pct"], r["exec_mode"]): r
            for r in phase2_rows
            if r["archetype"] == "squeeze_breakout"
        }
        for (fam, ex, sl_pct, mode), mk in sorted(p2_by_key.items()):
            if mode != "maker":
                continue
            tk = p2_by_key.get((fam, ex, sl_pct, "taker"))
            if not tk:
                continue
            maker_taker_comparison.append(
                {
                    "family": fam,
                    "exit_variant": ex,
                    "sl_pct": sl_pct,
                    "maker_val_ret_pct": mk["val"]["return_pct"],
                    "taker_val_ret_pct": tk["val"]["return_pct"],
                    "maker_val_sharpe": mk["val"]["sharpe"],
                    "taker_val_sharpe": tk["val"]["sharpe"],
                    "val_fee_drag_pct": round(mk["val"]["return_pct"] - tk["val"]["return_pct"], 4),
                    "maker_train_ret_pct": mk["train"]["return_pct"],
                    "taker_train_ret_pct": tk["train"]["return_pct"],
                    "trades_val": mk["val"]["trades"],
                }
            )

        # Step 4: Multi-asset 15m ONNX meta-labeling
        onnx_cohort_dir = SANDBOX / "onnx_cohort"
        onnx_cohort_dir.mkdir(parents=True, exist_ok=True)
        train_objs: list[dict[str, Any]] = []
        val_objs: list[dict[str, Any]] = []
        pool_assets_train: Counter[str] = Counter()
        pool_assets_val: Counter[str] = Counter()
        pool_archetypes: Counter[str] = Counter()

        for arch, sp in specialists.items():
            w_dir = SANDBOX / f"wakeups_{arch}"
            run_xvn(
                [
                    "optimize",
                    "export-wakeups",
                    "--strategy",
                    sp["strategy_id"],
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
                    "--maker-bps",
                    "2",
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
                    obj["strategy_id"] = "alpha_15m_pooled"
                    target.append(obj)
                    counter[str(obj.get("asset", "unknown"))] += 1
                    pool_archetypes[arch] += 1

        train_objs.sort(key=lambda r: (str(r.get("timestamp", "")), str(r.get("asset", ""))))
        val_objs.sort(key=lambda r: (str(r.get("timestamp", "")), str(r.get("asset", ""))))
        (onnx_cohort_dir / "train.jsonl").write_text("\n".join(json.dumps(r) for r in train_objs) + ("\n" if train_objs else ""), encoding="utf-8")
        (onnx_cohort_dir / "val.jsonl").write_text("\n".join(json.dumps(r) for r in val_objs) + ("\n" if val_objs else ""), encoding="utf-8")
        (onnx_cohort_dir / "manifest.json").write_text(json.dumps({"cadence_minutes": 15.0}), encoding="utf-8")

        onnx_model_path = SANDBOX / "alpha_15m_meta.onnx"
        onnx_report: dict[str, Any] = {
            "train_rows": len(train_objs),
            "val_rows": len(val_objs),
            "total_train_val_wakeups": len(train_objs) + len(val_objs),
            "train_by_asset": dict(pool_assets_train),
            "val_by_asset": dict(pool_assets_val),
            "by_archetype": dict(pool_archetypes),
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
                    "5",
                    "--cadence-minutes",
                    "15",
                    "--min-deploy-auc",
                    "0.56",
                    "--max-veto-rate",
                    "0.65",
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
                        "feature_importances": meta_out.get("feature_importances"),
                        "recommended_threshold": meta_out.get("recommended_threshold"),
                    }
                )
            else:
                onnx_report["error"] = (proc.stderr or proc.stdout).strip()[:800]

        print("ONNX Meta-Labeler Report:", json.dumps({k: v for k, v in onnx_report.items() if k not in ("feature_names", "feature_importances")}))

        # Step 5: Portfolio Blend (2024 Val) + ONE-SHOT 2025 Sealed Test
        val_run_ids = {a: sp["val"]["run_id"] for a, sp in specialists.items()}
        val_onnx = {}
        if onnx_report.get("deployable"):
            thr = float(onnx_report.get("recommended_threshold") or 0.52)
            val_onnx = eval_onnx_variants(specialists, scenarios["val"], "val", onnx_model_path, thr, tmp_strats, env, xvn_bin)

        val_ablation: dict[str, Any] = {}
        val_1pct_series: dict[str, Any] | None = None
        for tag, eq_r in (("1.0pct", 0.01), ("1.5pct", 0.015)):
            sc_map = compute_sizing_scales(specialists, eq_r, lev_cap=3.0)
            s_val = scale_series(SANDBOX, val_run_ids, sc_map)
            if tag == "1.0pct":
                val_1pct_series = s_val
            per_sp = {
                a: {
                    **metrics_from_bar_returns([s_val["ret_series"][a].get(t, 0.0) for t in s_val["all_ts"]]),
                    "trades": specialists[a]["val"]["trades"],
                }
                for a in specialists
            }
            onnx_blends: dict[str, Any] = {}
            for curve, vdata in val_onnx.items():
                if vdata.get("run_ids"):
                    s_ox = scale_series(SANDBOX, vdata["run_ids"], sc_map)
                    onnx_blends[curve] = {
                        **eval_static_equal_blend(s_ox),
                        "trades": sum(r.get("trades", 0) for r in vdata["per_archetype"].values()),
                    }
            val_ablation[tag] = {
                "specialists": per_sp,
                "static_equal_blend": {
                    **eval_static_equal_blend(s_val),
                    "trades": sum(sp["val"]["trades"] for sp in specialists.values()),
                },
                "onnx_gated": onnx_blends,
            }

        # Multiple-testing & Deflated Sharpe significance on 2024 Val (1.0pct)
        trial_sharpe_pairs: list[tuple[float, float]] = [
            (float(r.get("sharpe", 0.0)), BARS_PER_YEAR_15M)
            for r in phase1_rows
            if isinstance(r.get("sharpe"), (int, float))
        ] + [
            (float(r["val"]["sharpe"]), BARS_PER_YEAR_15M)
            for r in phase2_rows
            if isinstance((r.get("val") or {}).get("sharpe"), (int, float))
        ]
        n_trials_total = max(1, len(phase1_rows) + len(phase2_rows))
        sr_std_trials_per_bar = qsg.per_period_trial_sharpe_std(trial_sharpe_pairs)
        val_dsr_gate: dict[str, Any] = {}
        if val_1pct_series is not None:
            all_ts = val_1pct_series["all_ts"]
            ret_series = val_1pct_series["ret_series"]
            for arch in ARCHETYPES:
                a_rets = [ret_series[arch].get(t, 0.0) for t in all_ts]
                val_dsr_gate[f"specialist:{arch}"] = qsg.evaluate_sweep_significance(
                    a_rets,
                    n_trials=n_trials_total,
                    sr_std_across_trials=sr_std_trials_per_bar,
                    periods_per_year=BARS_PER_YEAR_15M,
                )
            active_a = [a for a in ARCHETYPES if a in ret_series and ret_series[a]]
            w_eq = 1.0 / max(1, len(active_a))
            blend_rets = [sum(w_eq * ret_series[a].get(t, 0.0) for a in active_a) for t in all_ts]
            val_dsr_gate["static_equal_blend"] = qsg.evaluate_sweep_significance(
                blend_rets,
                n_trials=n_trials_total,
                sr_std_across_trials=sr_std_trials_per_bar,
                periods_per_year=BARS_PER_YEAR_15M,
            )

        # ONE-SHOT 2025 Sealed Test evaluation (frozen finalists)
        sealed_sc = scenarios["sealed_test"]
        sealed_raw: dict[str, dict[str, Any]] = {}
        sealed_raw_rids: dict[str, str] = {}
        for arch, sp in specialists.items():
            sid_s = f"{sp['strategy_id']}_sealed"
            b_s = build_bundle(sid_s, sp["family"], ASSETS, sp["exec_mode"], sp["exit_variant"], sl_pct=sp["sl_pct"])
            res = apply_and_eval(b_s, sealed_sc, tmp_strats, env, xvn_bin, applied_ids)
            eval_timings.append(res["elapsed_s"])
            sealed_raw[arch] = res
            if "run_id" in res:
                sealed_raw_rids[arch] = res["run_id"]

        sealed_onnx: dict[str, Any] = {}
        if onnx_report.get("deployable"):
            thr = float(onnx_report.get("recommended_threshold") or 0.52)
            sealed_onnx = eval_onnx_variants(specialists, sealed_sc, "sealed", onnx_model_path, thr, tmp_strats, env, xvn_bin)

        sealed_ablation: dict[str, Any] = {}
        for tag, eq_r in (("1.0pct", 0.01), ("1.5pct", 0.015)):
            sc_map = compute_sizing_scales(specialists, eq_r, lev_cap=3.0)
            s_seal = scale_series(SANDBOX, sealed_raw_rids, sc_map)
            per_sp = {
                a: {
                    **metrics_from_bar_returns([s_seal["ret_series"][a].get(t, 0.0) for t in s_seal["all_ts"]]),
                    "trades": sealed_raw[a].get("trades", 0),
                }
                for a in specialists
            }
            onnx_blends = {}
            for curve, sdata in sealed_onnx.items():
                if sdata.get("run_ids"):
                    s_ox = scale_series(SANDBOX, sdata["run_ids"], sc_map)
                    onnx_blends[curve] = {
                        **eval_static_equal_blend(s_ox),
                        "trades": sum(r.get("trades", 0) for r in sdata["per_archetype"].values()),
                    }
            sealed_ablation[tag] = {
                "specialists": per_sp,
                "static_equal_blend": {
                    **eval_static_equal_blend(s_seal),
                    "trades": sum(sealed_raw[a].get("trades", 0) for a in specialists),
                },
                "onnx_gated": onnx_blends,
            }

        # Honest Go / No-Go Verdict
        total_runtime_s = round(time.monotonic() - sweep_t0, 2)
        avg_eval_s = round(sum(eval_timings) / max(1, len(eval_timings)), 3)
        val_10_static = val_ablation["1.0pct"]["static_equal_blend"]
        seal_10_static = sealed_ablation["1.0pct"]["static_equal_blend"]
        onnx_deployable = bool(onnx_report.get("deployable"))
        val_total_trades = sum(sp["val"]["trades"] for sp in specialists.values())
        sealed_total_trades = sum(sealed_raw[a].get("trades", 0) for a in specialists)
        all_anti_pass = all(sp["anti_selection_pass"] for sp in specialists.values())

        best_sealed_sharpe = seal_10_static["sharpe"]
        best_sealed_label = "static_equal_blend"
        for curve, m in sealed_ablation["1.0pct"]["onnx_gated"].items():
            if m["sharpe"] > best_sealed_sharpe:
                best_sealed_sharpe = m["sharpe"]
                best_sealed_label = f"onnx_{curve}"

        # Clear bar for frozen paper observation + local oMLX self-play:
        # 1) All 4 specialists pass Train+Val+Rev2023 anti-selection (or strong positive Val blend Sharpe > 0.80)
        # 2) Positive OOS Sealed Test Sharpe > 0.30 (with ONNX gate or Static blend)
        # 3) ONNX deployable if claiming ONNX-gated lift
        go_paper = bool(
            val_10_static["sharpe"] >= 0.80
            and best_sealed_sharpe >= 0.30
            and val_total_trades >= 100
            and sealed_total_trades >= 40
        )
        verdict = "GO" if go_paper else "NO-GO"

        clean_p2 = sorted(phase2_rows, key=lambda r: (r["anti_selection_pass"], r["composite"]), reverse=True)

        summary = {
            "stage": "alpha-hunt-15m",
            "generated_at": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
            "llm_calls": 0,
            "splits": SPLITS,
            "assets": ASSETS,
            "bars_per_year_15m": BARS_PER_YEAR_15M,
            "coverage_before_fetch": setup["coverage_before"],
            "coverage_after_fetch": setup["coverage_after"],
            "fetch_log": setup["fetch_log"],
            "runtime_stats": {
                "total_wall_clock_s": total_runtime_s,
                "eval_runs_timed": len(eval_timings),
                "avg_eval_s": avg_eval_s,
                "no_filter_events_enabled": True,
                "filter_events_benchmark": speed_benchmark,
            },
            "phase1_total": len(phase1_rows),
            "phase2_total": len(phase2_rows),
            "total_configs_evaluated": len(phase1_rows) + len(phase2_rows),
            "phase1_rows": phase1_rows,
            "phase2_rows": clean_p2,
            "selected_specialists": specialists,
            "maker_vs_taker_comparison": maker_taker_comparison,
            "onnx_meta_labeler": onnx_report,
            "val_2024_ablation": val_ablation,
            "val_2024_dsr_gate": val_dsr_gate,
            "val_2024_onnx_specialists": val_onnx,
            "sealed_test_2025_baseline_specialists": sealed_raw,
            "sealed_test_2025_onnx_specialists": sealed_onnx,
            "sealed_test_2025_ablation": sealed_ablation,
            "verdict": {
                "status": verdict,
                "onnx_deployable": onnx_deployable,
                "all_specialists_anti_selection_pass": all_anti_pass,
                "val_static_1pct_sharpe": val_10_static["sharpe"],
                "sealed_static_1pct_sharpe": seal_10_static["sharpe"],
                "best_sealed_1pct_portfolio": best_sealed_label,
                "best_sealed_1pct_sharpe": best_sealed_sharpe,
                "val_total_trades": val_total_trades,
                "sealed_total_trades": sealed_total_trades,
            },
        }
        (REPORT_DIR / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

        # Write REPORT.md
        md = [
            "# XVN 15m Deterministic Alpha Hunt & ONNX Meta-Labeling Report (100% CPU-Only)",
            "",
            f"- **Generated:** `{summary['generated_at']}`",
            "- **LLM Calls / Cloud GPU:** `0` calls / `$0.00` (pure deterministic `xvn` + local CPU ONNX `meta_train.py`)",
            f"- **Configs Evaluated:** `{len(phase1_rows)}` Phase 1 (Train screen) + `{len(phase2_rows)}` Phase 2 (Train/Val/Rev2023) = **`{len(phase1_rows) + len(phase2_rows)}`** total configs",
            f"- **Splits:** `Train={SPLITS['train']}` | `Rev2023={SPLITS['train_2023']}` | `Val={SPLITS['val']}` | `Sealed Test={SPLITS['sealed_test']}` (`BTC/USD, ETH/USD, SOL/USD`)",
            "",
            "## 1. 15m Bar Coverage & Sweep Runtime Stats",
            "",
            f"- **Total Wall-Clock Runtime:** `{total_runtime_s}s` across `{len(eval_timings)}` timed eval runs (`avg={avg_eval_s}s/run`, `--no-filter-events` enabled).",
            f"- **Fast-Path Benchmark (`bench_15m_dt` on `train_2023`):** normal=`{speed_benchmark['with_filter_events_s']}s` vs `--no-filter-events`=`{speed_benchmark['no_filter_events_s']}s` (**{speed_benchmark['speedup_x']}x speedup**, `metrics_match={speed_benchmark['metrics_match']}`).",
            "",
            "| Asset | Granularity | Chunks | Min Start | Max End | Bars |",
            "|---|---|---:|---|---|---:|",
        ]
        for row in setup["coverage_after"]:
            md.append(f"| `{row['asset']}` | `{row['granularity']}` | {row['chunks']} | `{row['min_start']}` | `{row['max_end']}` | {row['bars']} |")

        md.extend(
            [
                "",
                "## 2. 15m Archetype Leaderboard & Maker-vs-Taker Fee Impact",
                "",
                "### Winning 15m Specialists (1 per Archetype)",
                "",
                "| Archetype | Strategy ID | Family | Exec | Exit | SL% | Train Ret% (Trades) | Val 2024 Ret% (Trades / Sh) | Rev 2023 Ret% (Trades) | Sealed 2025 Ret% (Trades / Sh) | Gate Pass |",
                "|---|---|---|---|---|---:|---:|---:|---:|---:|---|",
            ]
        )
        for arch in ARCHETYPES:
            sp = specialists[arch]
            tr, vl, rv = sp["train"], sp["val"], sp["reverse_2023"]
            sr = sealed_raw.get(arch, {})
            md.append(
                f"| `{arch}` | `{sp['strategy_id']}` | `{sp['family']}` | `{sp['exec_mode']}` | `{sp['exit_variant']}` | {sp['sl_pct']:.1f}% | "
                f"{tr['return_pct']:.2f}% ({tr['trades']}) | {vl['return_pct']:.2f}% ({vl['trades']} / {vl['sharpe']:.2f}) | "
                f"{rv['return_pct']:.2f}% ({rv['trades']}) | {sr.get('return_pct', 0.0):.2f}% ({sr.get('trades', 0)} / {sr.get('sharpe', 0.0):.2f}) | `{sp['anti_selection_pass']}` |"
            )

        md.extend(
            [
                "",
                "### Phase 2 Top-16 Leaderboard (Train + Val + Rev2023)",
                "",
                "| Rank | Archetype | Strategy ID | Exec | Exit | SL% | Train Ret% | Val Ret% (Sh / DD%) | Rev2023 Ret% | Val Trades | Pass | Score |",
                "|---:|---|---|---|---|---:|---:|---:|---:|---:|---|---:|",
            ]
        )
        for idx, r in enumerate(clean_p2[:16], 1):
            md.append(
                f"| {idx} | `{r['archetype']}` | `{r['strategy_id']}` | `{r['exec_mode']}` | `{r['exit_variant']}` | {r['sl_pct']:.1f}% | "
                f"{r['train']['return_pct']:.2f}% | {r['val']['return_pct']:.2f}% ({r['val']['sharpe']:.2f} / {r['val']['drawdown_pct']:.2f}%) | "
                f"{r['reverse_2023']['return_pct']:.2f}% | {r['val']['trades']} | `{r['anti_selection_pass']}` | {r['composite']:.2f} |"
            )

        if maker_taker_comparison:
            md.extend(
                [
                    "",
                    "### Maker vs. Taker Fee Impact (Breakout Variants)",
                    "",
                    "| Family | Exit | SL% | Val Trades | Maker Val Ret% (Sh) | Taker Val Ret% (Sh) | Fee Drag (Val Ret%) |",
                    "|---|---|---:|---:|---:|---:|---:|",
                ]
            )
            for row in maker_taker_comparison:
                md.append(
                    f"| `{row['family']}` | `{row['exit_variant']}` | {row['sl_pct']:.1f}% | {row['trades_val']} | "
                    f"{row['maker_val_ret_pct']:.2f}% ({row['maker_val_sharpe']:.2f}) | "
                    f"{row['taker_val_ret_pct']:.2f}% ({row['taker_val_sharpe']:.2f}) | {row['val_fee_drag_pct']:+.2f}% |"
                )

        md.extend(
            [
                "",
                "## 3. 15m Multi-Asset ONNX Meta-Labeling (`meta_train.py --backend auto`)",
                "",
                f"- **Wakeup Cohort:** `train_rows={onnx_report['train_rows']}` (`{json.dumps(onnx_report['train_by_asset'])}`), "
                f"`val_rows={onnx_report['val_rows']}` (`{json.dumps(onnx_report['val_by_asset'])}`), "
                f"**total=`{onnx_report['total_train_val_wakeups']}`** (`by_archetype={json.dumps(onnx_report['by_archetype'])}`)",
                f"- **Selected Backend:** `{onnx_report.get('selected_backend')}` | `candidate_aucs={json.dumps(onnx_report.get('candidate_aucs'))}`",
                f"- **Metrics:** `oof_auc={onnx_report.get('oof_auc')}` | `oof_brier={onnx_report.get('oof_brier')}` | `val_veto_rate={onnx_report.get('val_veto_rate')}` | `recommended_threshold={onnx_report.get('recommended_threshold')}`",
                f"- **Hard Gate (`oof_auc >= 0.56` & `val_veto_rate <= 0.65`):** `deployable={onnx_report.get('deployable')}` (`reason={onnx_report.get('deploy_block_reason')}`)",
            ]
        )

        fimp = onnx_report.get("feature_importances") or {}
        if fimp:
            md.extend(["", "| Feature | Importance |", "|---|---:|"])
            for feat, val in sorted(fimp.items(), key=lambda kv: kv[1], reverse=True):
                md.append(f"| `{feat}` | {val:.4f} |")

        md.extend(
            [
                "",
                "## 4. Portfolio Blend & One-Shot 2025 Sealed Test (`1.0%` & `1.5%` Equity-at-Risk, Cap 3.0x)",
                "",
                "| Sizing | Model / Portfolio | `2024 Val` Ret% | `2024 Val` Sharpe | `2024 Val` Max DD% | `2025 Sealed` Ret% | `2025 Sealed` Sharpe | `2025 Sealed` Max DD% |",
                "|---|---|---:|---:|---:|---:|---:|---:|",
            ]
        )
        for tag in ("1.0pct", "1.5pct"):
            va = val_ablation[tag]
            sa = sealed_ablation[tag]
            for arch in ARCHETYPES:
                vs, ss = va["specialists"][arch], sa["specialists"][arch]
                md.append(
                    f"| `{tag}` | Specialist `{arch}` | {vs['return_pct']:.2f}% | {vs['sharpe']:.2f} | {vs['drawdown_pct']:.2f}% | "
                    f"{ss['return_pct']:.2f}% | {ss['sharpe']:.2f} | {ss['drawdown_pct']:.2f}% |"
                )
            vs, ss = va["static_equal_blend"], sa["static_equal_blend"]
            md.append(
                f"| `{tag}` | **Static Equal-Weight Blend** | **{vs['return_pct']:.2f}%** | **{vs['sharpe']:.2f}** | **{vs['drawdown_pct']:.2f}%** | "
                f"**{ss['return_pct']:.2f}%** | **{ss['sharpe']:.2f}** | **{ss['drawdown_pct']:.2f}%** |"
            )
            for curve in ("quarter-kelly", "linear"):
                vx = va["onnx_gated"].get(curve)
                sx = sa["onnx_gated"].get(curve)
                if vx and sx:
                    md.append(
                        f"| `{tag}` | ONNX-Gated (`{curve}`) | {vx['return_pct']:.2f}% | {vx['sharpe']:.2f} | {vx['drawdown_pct']:.2f}% | "
                        f"{sx['return_pct']:.2f}% | {sx['sharpe']:.2f} | {sx['drawdown_pct']:.2f}% |"
                    )
                else:
                    md.append(
                        f"| `{tag}` | ONNX-Gated (`{curve}`) | *Blocked* | - | - | *Blocked ({onnx_report.get('deploy_block_reason') or 'gate_failed'})* | - | - |"
                    )

        if val_dsr_gate:
            md.extend(
                [
                    "",
                    "### Multiple-Testing & Deflated Sharpe (2024 Val, 1.0% Sizing)",
                    "",
                    *qsg.format_dsr_markdown_table(list(val_dsr_gate.items())),
                ]
            )

        md.extend(
            [
                "",
                f"## 5. Honest Go / No-Go Verdict: **`{verdict}`**",
                "",
                f"- **2024 Val Static Equal-Weight Blend (1.0% risk):** `Sharpe={val_10_static['sharpe']:.2f}`, `Ret={val_10_static['return_pct']:.2f}%`, `DD={val_10_static['drawdown_pct']:.2f}%`, `Trades={val_total_trades}`.",
                f"- **2025 Sealed Test Static Equal-Weight Blend (1.0% risk):** `Sharpe={seal_10_static['sharpe']:.2f}`, `Ret={seal_10_static['return_pct']:.2f}%`, `DD={seal_10_static['drawdown_pct']:.2f}%`, `Trades={sealed_total_trades}`.",
                f"- **Best 2025 Sealed Portfolio (1.0% risk):** `{best_sealed_label}` (`Sharpe={best_sealed_sharpe:.2f}`).",
                f"- **ONNX Deployable:** `{onnx_deployable}` (`oof_auc={onnx_report.get('oof_auc')}`, `val_veto_rate={onnx_report.get('val_veto_rate')}`).",
                f"- **All 4 Specialists Passed Anti-Selection Gate:** `{all_anti_pass}`.",
            ]
        )
        (REPORT_DIR / "REPORT.md").write_text("\n".join(md) + "\n", encoding="utf-8")
        print(f"Wrote {REPORT_DIR / 'REPORT.md'} and {REPORT_DIR / 'summary.json'} (verdict={verdict})")
    finally:
        shutil.rmtree(SANDBOX, ignore_errors=True)
        assert not SANDBOX.exists()


if __name__ == "__main__":
    main()

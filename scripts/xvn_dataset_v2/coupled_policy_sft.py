#!/usr/bin/env python3
"""v2.2 Coupled Strategy-Policy Synthesis generator & mechanical schema validator.

Generates mechanically validated bundles pairing:
  1. Entry Filter (causal HTF + xvision-indicators tokens)
  2. Decoupled `exit_policy` (ExitPolicyConfig)
  3. Venue-aware `execution_policy` (ExecutionPolicyConfig)
  4. Portfolio `regime_router` route binding (`trend | chop | crash | expansion`)
"""
from __future__ import annotations

import json
import math
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
V1_DIR = ROOT / "scripts" / "xvn_dataset"
if str(V1_DIR) not in sys.path:
    sys.path.insert(0, str(V1_DIR))

from common import (  # noqa: E402
    contains_retired_pattern,
    find_secret_hits,
    sanitize_messages,
    validate_no_causal_leakage,
)

VALID_REGIMES = ("trend", "chop", "crash", "expansion")
VALID_EXECUTION_MODES = ("auto", "maker_preferred", "taker_always", "maker_only")
VALID_URGENCIES = ("low", "normal", "high", "emergency")
VALID_OPERATORS = {
    ">",
    "<",
    ">=",
    "<=",
    "==",
    "crosses_above",
    "crosses_below",
    "between",
}
VALID_INDICATORS = {
    "open",
    "high",
    "low",
    "close",
    "volume",
    "ema",
    "sma",
    "wma",
    "rsi",
    "atr",
    "atr_pct",
    "roc",
    "adx",
    "di_plus",
    "di_minus",
    "macd_line",
    "macd_signal",
    "macd_hist",
    "bb_upper",
    "bb_middle",
    "bb_lower",
    "bb_width",
    "bb_pct_b",
    "donchian_upper",
    "donchian_middle",
    "donchian_lower",
    "rvol",
    "vwap",
}

COUPLED_SYSTEM_PROMPT = (
    "You are an Xvision v2.2 Strategy-Policy Architect. Given a market regime, asset universe, "
    "and execution goal, emit a single mechanically valid JSON bundle containing `filter` "
    "(causal xvision-filters DSL), `exit_policy` (ExitPolicyConfig), `execution_policy` "
    "(ExecutionPolicyConfig), and `regime_router_binding` (`regime`, `strategy_id`, `target_weight`, "
    "`cli_command`). Never use future/lookahead keys."
)


def _is_valid_indicator_token(tok: Any) -> bool:
    if isinstance(tok, (int, float)):
        return math.isfinite(float(tok))
    if isinstance(tok, list) and len(tok) == 2:
        return all(isinstance(x, (int, float)) and math.isfinite(float(x)) for x in tok)
    if not isinstance(tok, str) or not tok.strip():
        return False
    s = tok.strip().lower()
    if s in VALID_INDICATORS:
        return True
    parts = s.rsplit("_", 1)
    if len(parts) == 2 and parts[0] in VALID_INDICATORS and parts[1].isdigit():
        period = int(parts[1])
        return 2 <= period <= 500
    return False


def validate_coupled_bundle(bundle: dict[str, Any]) -> list[str]:
    """Strictly validate a Coupled Strategy-Policy bundle against Rust engine contracts."""
    errors: list[str] = []
    if not isinstance(bundle, dict):
        return ["bundle must be a JSON object"]

    # 1. Causal leakage & hygiene (filter/execution rules must never hold future/outcome/target_* keys)
    try:
        for section in ("filter", "execution_policy"):
            if section in bundle:
                validate_no_causal_leakage(bundle[section], section)
    except Exception as exc:
        errors.append(f"causal_leakage: {exc}")

    raw_text = json.dumps(bundle)
    if contains_retired_pattern(raw_text):
        errors.append("contains retired symbol/pattern")
    if find_secret_hits(raw_text):
        errors.append("contains secret/PII pattern")

    # 2. Filter DSL validation
    flt = bundle.get("filter")
    if not isinstance(flt, dict):
        errors.append("missing `filter` object")
    else:
        for req in ("id", "strategy_id", "asset_scope", "timeframe", "conditions"):
            if not flt.get(req):
                errors.append(f"filter.{req} is required")
        conds = flt.get("conditions")
        if not isinstance(conds, dict) or not any(k in conds for k in ("all", "any")):
            errors.append("filter.conditions must contain `all` or `any`")
        else:
            for key in ("all", "any"):
                if key not in conds:
                    continue
                items = conds[key]
                if not isinstance(items, list) or not items:
                    errors.append(f"filter.conditions.{key} must be a non-empty list")
                    continue
                for idx, item in enumerate(items):
                    if not isinstance(item, dict):
                        errors.append(f"filter.conditions.{key}[{idx}] must be an object")
                        continue
                    op = item.get("op")
                    if op not in VALID_OPERATORS:
                        errors.append(f"invalid operator '{op}' at {key}[{idx}]")
                    if not _is_valid_indicator_token(item.get("lhs")):
                        errors.append(f"invalid lhs '{item.get('lhs')}' at {key}[{idx}]")
                    if not _is_valid_indicator_token(item.get("rhs")):
                        errors.append(f"invalid rhs '{item.get('rhs')}' at {key}[{idx}]")

    # 3. ExitPolicyConfig validation
    ep = bundle.get("exit_policy")
    if not isinstance(ep, dict):
        errors.append("missing `exit_policy` object")
    else:
        trail = ep.get("atr_trailing_stop")
        if isinstance(trail, dict):
            if int(trail.get("atr_period", 0)) < 2:
                errors.append("exit_policy.atr_trailing_stop.atr_period must be >= 2")
            if float(trail.get("atr_multiplier", 0.0)) <= 0.0:
                errors.append("exit_policy.atr_trailing_stop.atr_multiplier must be > 0")
        te = ep.get("vol_adjusted_time_exit")
        if isinstance(te, dict):
            min_b = int(te.get("min_bars", 0))
            base_b = int(te.get("base_bars", 0))
            max_b = int(te.get("max_bars", 0))
            if not (1 <= min_b <= base_b <= max_b):
                errors.append("vol_adjusted_time_exit must satisfy 1 <= min_bars <= base_bars <= max_bars")
            if float(te.get("reference_vol_pct", 0.0)) <= 0.0:
                errors.append("vol_adjusted_time_exit.reference_vol_pct must be > 0")
        legs = ep.get("partial_tp_legs", [])
        if not isinstance(legs, list):
            errors.append("partial_tp_legs must be a list")
        else:
            sum_frac = 0.0
            for idx, leg in enumerate(legs):
                cf = float(leg.get("close_fraction", 0.0))
                if not (0.0 < cf <= 1.0):
                    errors.append(f"partial_tp_legs[{idx}].close_fraction must be in (0, 1]")
                sum_frac += cf
                if leg.get("target_pct") is None and leg.get("target_atr_mult") is None:
                    errors.append(f"partial_tp_legs[{idx}] needs target_pct or target_atr_mult")
            if sum_frac > 1.0 + 1e-6:
                errors.append(f"partial_tp_legs close_fraction sum ({sum_frac:.3f}) exceeds 1.0")

    # 4. ExecutionPolicyConfig validation
    xp = bundle.get("execution_policy")
    if not isinstance(xp, dict):
        errors.append("missing `execution_policy` object")
    else:
        if xp.get("mode") not in VALID_EXECUTION_MODES:
            errors.append(f"invalid execution_policy.mode '{xp.get('mode')}'")
        for u_field in ("entry_urgency", "tp_urgency", "sl_urgency"):
            if xp.get(u_field) not in VALID_URGENCIES:
                errors.append(f"invalid execution_policy.{u_field} '{xp.get(u_field)}'")
        min_m = float(xp.get("min_spread_bps_for_maker", 0.0))
        max_t = float(xp.get("max_spread_bps_for_taker", 0.0))
        if min_m < 0.0 or max_t < min_m:
            errors.append("execution_policy spread bounds invalid")

    # 5. Regime Router binding validation
    rb = bundle.get("regime_router_binding")
    if not isinstance(rb, dict):
        errors.append("missing `regime_router_binding` object")
    else:
        if rb.get("regime") not in VALID_REGIMES:
            errors.append(f"invalid regime '{rb.get('regime')}'")
        w = float(rb.get("target_weight", -1.0))
        if not (0.0 <= w <= 1.0):
            errors.append("regime_router_binding.target_weight must be in [0, 1]")
        cmd = str(rb.get("cli_command", ""))
        if not cmd.startswith("xvn regime-router set-route "):
            errors.append("regime_router_binding.cli_command must invoke `xvn regime-router set-route`")

    return errors


_REGIME_TEMPLATES: list[dict[str, Any]] = [
    {
        "regime": "trend",
        "archetype": "causal_htf_trend_breakout",
        "weight": 0.85,
        "timeframe": "1h",
        "cooldown_bars": 8,
        "conditions": {
            "all": [
                {"lhs": "adx_14", "op": ">=", "rhs": 22.0},
                {"lhs": "close", "op": ">", "rhs": "ema_50"},
                {"lhs": "ema_21", "op": ">", "rhs": "ema_50"},
                {"lhs": "atr_pct_14", "op": ">", "rhs": 0.35},
            ]
        },
        "context": ["close", "adx_14", "ema_21", "ema_50", "atr_pct_14"],
        "exit_policy": {
            "enabled": True,
            "atr_trailing_stop": {
                "enabled": True,
                "atr_period": 14,
                "atr_multiplier": 2.6,
                "activation_profit_pct": 0.8,
                "use_current_atr": True,
            },
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": 36,
                "min_bars": 12,
                "max_bars": 72,
                "reference_vol_pct": 1.0,
                "vol_scale_strength": 0.75,
            },
            "partial_tp_legs": [
                {
                    "label": "TP1_runner_lock",
                    "target_atr_mult": 2.0,
                    "close_fraction": 0.35,
                    "move_sl_to_breakeven": True,
                }
            ],
            "hard_stop_loss_pct": 3.0,
            "hard_stop_loss_atr_mult": 2.2,
            "opportunity_cost_check_bars": 12,
            "opportunity_cost_min_progress_pct": 0.25,
        },
        "execution_policy": {
            "enabled": True,
            "mode": "auto",
            "max_spread_bps_for_taker": 6.0,
            "min_spread_bps_for_maker": 3.0,
            "maker_price_offset_bps": 1.5,
            "maker_timeout_secs": 15,
            "fallback_to_taker": True,
            "post_only": True,
            "entry_urgency": "normal",
            "tp_urgency": "low",
            "sl_urgency": "high",
        },
        "goal": "Capture sustained directional momentum with ATR trailing stops and adaptive maker/taker entry.",
    },
    {
        "regime": "chop",
        "archetype": "bollinger_mean_reversion_maker",
        "weight": 0.50,
        "timeframe": "15m",
        "cooldown_bars": 12,
        "conditions": {
            "all": [
                {"lhs": "adx_14", "op": "<", "rhs": 20.0},
                {"lhs": "bb_pct_b_20", "op": "<", "rhs": 0.15},
                {"lhs": "rsi_14", "op": "<", "rhs": 35.0},
                {"lhs": "rvol_20", "op": ">", "rhs": 0.9},
            ]
        },
        "context": ["close", "adx_14", "bb_pct_b_20", "bb_middle_20", "rsi_14", "rvol_20"],
        "exit_policy": {
            "enabled": True,
            "atr_trailing_stop": None,
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": 16,
                "min_bars": 6,
                "max_bars": 32,
                "reference_vol_pct": 0.9,
                "vol_scale_strength": 0.6,
            },
            "partial_tp_legs": [
                {
                    "label": "TP1_mean_revert",
                    "target_pct": 1.1,
                    "close_fraction": 0.5,
                    "move_sl_to_breakeven": True,
                },
                {
                    "label": "TP2_upper_band",
                    "target_pct": 2.1,
                    "close_fraction": 0.5,
                    "move_sl_to_breakeven": False,
                },
            ],
            "hard_stop_loss_pct": 1.8,
            "hard_stop_loss_atr_mult": 1.5,
            "opportunity_cost_check_bars": 6,
            "opportunity_cost_min_progress_pct": 0.2,
        },
        "execution_policy": {
            "enabled": True,
            "mode": "maker_preferred",
            "max_spread_bps_for_taker": 4.0,
            "min_spread_bps_for_maker": 1.5,
            "maker_price_offset_bps": 2.0,
            "maker_timeout_secs": 25,
            "fallback_to_taker": True,
            "post_only": True,
            "entry_urgency": "low",
            "tp_urgency": "low",
            "sl_urgency": "high",
        },
        "goal": "Fade range-bound extremes via post-only maker limits, multi-leg partial TPs, and breakeven locking.",
    },
    {
        "regime": "expansion",
        "archetype": "donchian_volatility_breakout",
        "weight": 0.95,
        "timeframe": "1h",
        "cooldown_bars": 6,
        "conditions": {
            "all": [
                {"lhs": "close", "op": "crosses_above", "rhs": "donchian_upper_20"},
                {"lhs": "adx_14", "op": ">=", "rhs": 24.0},
                {"lhs": "rvol_20", "op": ">", "rhs": 1.4},
                {"lhs": "macd_hist", "op": ">", "rhs": 0.0},
            ]
        },
        "context": ["close", "donchian_upper_20", "adx_14", "rvol_20", "macd_hist", "atr_pct_14"],
        "exit_policy": {
            "enabled": True,
            "atr_trailing_stop": {
                "enabled": True,
                "atr_period": 14,
                "atr_multiplier": 3.0,
                "activation_profit_pct": 1.2,
                "use_current_atr": True,
            },
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": 28,
                "min_bars": 10,
                "max_bars": 64,
                "reference_vol_pct": 1.4,
                "vol_scale_strength": 0.85,
            },
            "partial_tp_legs": [
                {
                    "label": "TP1_expansion_trim",
                    "target_atr_mult": 2.2,
                    "close_fraction": 0.30,
                    "move_sl_to_breakeven": True,
                }
            ],
            "hard_stop_loss_pct": 3.5,
            "hard_stop_loss_atr_mult": 2.4,
            "opportunity_cost_check_bars": 8,
            "opportunity_cost_min_progress_pct": 0.4,
        },
        "execution_policy": {
            "enabled": True,
            "mode": "auto",
            "max_spread_bps_for_taker": 8.0,
            "min_spread_bps_for_maker": 4.0,
            "maker_price_offset_bps": 1.0,
            "maker_timeout_secs": 10,
            "fallback_to_taker": True,
            "post_only": True,
            "entry_urgency": "high",
            "tp_urgency": "low",
            "sl_urgency": "emergency",
        },
        "goal": "Enter high-velocity breakouts aggressively while scaling out with volatility-scaled time exits and trailing ATR stops.",
    },
    {
        "regime": "crash",
        "archetype": "defensive_flush_bounce_or_flat",
        "weight": 0.25,
        "timeframe": "15m",
        "cooldown_bars": 24,
        "conditions": {
            "all": [
                {"lhs": "rsi_14", "op": "<", "rhs": 22.0},
                {"lhs": "bb_pct_b_20", "op": "<", "rhs": 0.0},
                {"lhs": "rvol_20", "op": ">", "rhs": 2.0},
                {"lhs": "atr_pct_14", "op": ">", "rhs": 1.2},
            ]
        },
        "context": ["close", "rsi_14", "bb_pct_b_20", "rvol_20", "atr_pct_14", "di_minus_14"],
        "exit_policy": {
            "enabled": True,
            "atr_trailing_stop": {
                "enabled": True,
                "atr_period": 10,
                "atr_multiplier": 1.6,
                "activation_profit_pct": 0.5,
                "use_current_atr": True,
            },
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": 10,
                "min_bars": 4,
                "max_bars": 18,
                "reference_vol_pct": 2.0,
                "vol_scale_strength": 1.0,
            },
            "partial_tp_legs": [
                {
                    "label": "TP1_snapback",
                    "target_pct": 1.5,
                    "close_fraction": 0.65,
                    "move_sl_to_breakeven": True,
                }
            ],
            "hard_stop_loss_pct": 1.5,
            "hard_stop_loss_atr_mult": 1.2,
            "opportunity_cost_check_bars": 4,
            "opportunity_cost_min_progress_pct": 0.3,
        },
        "execution_policy": {
            "enabled": True,
            "mode": "maker_only",
            "max_spread_bps_for_taker": 3.0,
            "min_spread_bps_for_maker": 1.0,
            "maker_price_offset_bps": 3.5,
            "maker_timeout_secs": 20,
            "fallback_to_taker": False,
            "post_only": True,
            "entry_urgency": "low",
            "tp_urgency": "normal",
            "sl_urgency": "emergency",
        },
        "goal": "Strict crash-regime capital preservation: passive maker-only flush bids, tight hard stops, and rapid snapback de-risking.",
    },
]

_ASSET_VARIANTS = [
    ["BTC/USD"],
    ["ETH/USD"],
    ["SOL/USD"],
    ["BTC/USD", "ETH/USD"],
    ["BTC/USD", "ETH/USD", "SOL/USD"],
]


def generate_coupled_policy_sft_rows(target_count: int = 160) -> list[dict[str, Any]]:
    """Synthesize and mechanically validate Coupled Strategy-Policy SFT rows."""
    rows: list[dict[str, Any]] = []
    idx = 0
    while len(rows) < target_count:
        tpl = _REGIME_TEMPLATES[idx % len(_REGIME_TEMPLATES)]
        assets = _ASSET_VARIANTS[(idx // len(_REGIME_TEMPLATES)) % len(_ASSET_VARIANTS)]
        variant_num = idx // (len(_REGIME_TEMPLATES) * len(_ASSET_VARIANTS))
        tf = tpl["timeframe"] if variant_num % 2 == 0 else ("4h" if tpl["timeframe"] == "1h" else "30m")

        strat_id = f"{tpl['archetype']}-{tpl['regime']}-{tf}-v{variant_num + 1}"
        # Slightly vary weight / cooldown across variants while respecting regime bounds
        weight = round(max(0.10, min(0.98, tpl["weight"] - (variant_num % 3) * 0.05)), 2)
        cooldown = max(2, tpl["cooldown_bars"] + (variant_num % 3) * 2)

        ep = json.loads(json.dumps(tpl["exit_policy"]))
        xp = json.loads(json.dumps(tpl["execution_policy"]))
        conds = json.loads(json.dumps(tpl["conditions"]))

        bundle = {
            "filter": {
                "id": f"01FLT{tpl['regime'].upper()}{idx:06d}",
                "strategy_id": strat_id,
                "display_name": f"{tpl['archetype']} ({tpl['regime']} {tf})",
                "status": "active",
                "asset_scope": assets,
                "timeframe": tf,
                "scan_cadence": "bar_close",
                "cooldown_bars": cooldown,
                "wake_when_in_position": "on_invalidation_or_target_only",
                "agent_context_template": "compact_trade_context_v1",
                "conditions": conds,
                "fire": {
                    "reason": tpl["archetype"],
                    "priority": 0.8,
                    "tags": [tpl["regime"], tpl["archetype"]],
                    "context": tpl["context"],
                },
            },
            "exit_policy": ep,
            "execution_policy": xp,
            "regime_router_binding": {
                "regime": tpl["regime"],
                "strategy_id": strat_id,
                "target_weight": weight,
                "enabled": True,
                "cli_command": (
                    f"xvn regime-router set-route {tpl['regime']} "
                    f"--strategy {strat_id} --weight {weight:.2f} --enabled true"
                ),
            },
        }

        errs = validate_coupled_bundle(bundle)
        if errs:
            raise ValueError(f"Generated invalid coupled bundle {strat_id}: {errs}")

        user_prompt = (
            f"Design a complete v2.2 Coupled Strategy-Policy bundle for the `{tpl['regime']}` regime "
            f"trading {', '.join(assets)} on {tf} bars.\n"
            f"Objective: {tpl['goal']}\n"
            f"Return JSON with `filter`, `exit_policy`, `execution_policy`, and `regime_router_binding`."
        )
        reasoning = (
            f"Regime `{tpl['regime']}` calls for `{tpl['archetype']}`: pairing causal `{tf}` "
            f"indicators with `execution_policy.mode={xp['mode']}` (post_only={xp['post_only']}) "
            f"and regime-matched exit physics, bound to `xvn regime-router set-route {tpl['regime']}` "
            f"at weight {weight:.2f}."
        )
        rows.append(
            {
                "id": f"v22:coupled_policy:{idx:04d}",
                "track": "strategy_dsl_sft",
                "subtrack": "coupled_policy_synthesis_v22",
                "regime": tpl["regime"],
                "source": "coupled_policy_factory_v22",
                "reasoning_effort": "low",
                "messages": sanitize_messages(
                    [
                        {"role": "system", "content": COUPLED_SYSTEM_PROMPT},
                        {"role": "user", "content": user_prompt},
                        {
                            "role": "assistant",
                            "reasoning_content": reasoning,
                            "content": json.dumps(bundle, indent=2),
                        },
                    ]
                ),
            }
        )
        idx += 1
    return rows


if __name__ == "__main__":
    sample = generate_coupled_policy_sft_rows(8)
    print(f"Generated and validated {len(sample)} coupled policy bundles.")

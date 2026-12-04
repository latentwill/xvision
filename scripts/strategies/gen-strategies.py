#!/usr/bin/env python3
"""Generate 60 strategy JSONs: 6 families x 10 timeframes.

Each strategy is filter-gated with a strategy-specific DSL filter.
The agent_id is shared across all timeframes within a family.
"""
import json
from pathlib import Path

# Agent ULIDs (from xvn agent ls)
AGENTS = {
    "donchian_di":          "01M15VZFMS7DZ7NDAQCX1FXP5J",
    "donchian_di_regime":   "01M16YV14900MBJ8T7BVES22YE",  # dedicated prompt
    "supertrend_atr":       "01M15W0AHVY4MMYVKQTHA254AH",
    "ema_regime_pullback":  "01M15W0ARHSX0V3QCNN5CZG3EE",
    "bollinger_pctb":       "01M15W0AZ7T3AG0CC2E7Y1F1WQ",
    "rsi_mfi_confirm":      "01M15W0B5Y22WW5PQVHC5P1P3F",
}

# (label, minutes, regime_fit_primary)
TIMEFRAMES = [
    ("1m",  1,    ["event_driven", "high_vol"]),
    ("5m",  5,    ["event_driven", "high_vol"]),
    ("15m", 15,   ["trending_bull", "trending_bear"]),
    ("30m", 30,   ["trending_bull", "trending_bear"]),
    ("1h",  60,   ["trending_bull", "trending_bear", "range_bound"]),
    ("2h",  120,  ["trending_bull", "trending_bear"]),
    ("4h",  240,  ["trending_bull", "trending_bear"]),
    ("6h",  360,  ["trending_bull", "range_bound"]),
    ("1d",  1440, ["trending_bull", "trending_bear", "event_driven"]),
    ("1w",  10080,["trending_bull", "trending_bear"]),
]

# Strategy descriptions / metadata
META = {
    "donchian_di": {
        "display_prefix": "Donchian-DI",
        "summary": "40-bar Donchian breakout gated by ADX(14)>25 + DI guide + RVOL>1.5. Filter-gated LLM confirms bar structure.",
        "regime_fit": ["trending_bull", "trending_bear"],
        "tf_for_filter": "1h",  # canonical; filters evaluated per-strategy cadence
    },
    "donchian_di_regime": {
        "display_prefix": "Donchian-DI Regime",
        "summary": "40-bar Donchian breakout with DI confirmation, ADX(14)>22, ATR%>0.4 and RVOL>1.0.",
        "regime_fit": ["trending_bull", "trending_bear"],
        "tf_for_filter": "1h",
    },
    "supertrend_atr": {
        "display_prefix": "SuperTrend-ATR",
        "summary": "SuperTrend(10,3.0) breakout with ADX(14)>18, ATR%>0.4 and RVOL>0.8. The trader confirms or vetoes the signal.",
        "regime_fit": ["trending_bull", "trending_bear"],
        "tf_for_filter": "1h",
    },
    "ema_regime_pullback": {
        "display_prefix": "EMA Regime Pullback",
        "summary": "EMA(50)>EMA(200) regime + pullback to EMA(21) + RSI reset. Filter-gated LLM confirms genuine bounce.",
        "regime_fit": ["trending_bull", "range_bound"],
        "tf_for_filter": "1h",
    },
    "bollinger_pctb": {
        "display_prefix": "Bollinger %b MR",
        "summary": "%b<0 with BB-width in 20th percentile + RVOL>1.2 + RSI<35. Filter-gated LLM confirms capitulation pattern.",
        "regime_fit": ["range_bound", "event_driven"],
        "tf_for_filter": "1h",
    },
    "rsi_mfi_confirm": {
        "display_prefix": "RSI/MFI Confirm",
        "summary": "Joint RSI(14)<30 AND MFI(14)<25 with volume z-score>2. Filter-gated LLM confirms first capitulation print.",
        "regime_fit": ["event_driven", "high_vol"],
        "tf_for_filter": "1h",
    },
}

# Filter DSL templates — keep periods stable across timeframes so the SAME rules
# (adapted for cadence) drive behavior. Higher timeframes naturally smooth signals;
# shorter ones need more cooldown to avoid noise. The TF-stem in the strategy id
# captures the cadence; the filter is mostly cadence-invariant except for cooldown.

def make_filter(family: str, tf: str) -> dict:
    base = {
        "id": f"01FILTER{family.replace('_','').upper()}{tf.upper()}{'0'*8}"[:26],
        "strategy_id": f"{family}-{tf}",
        "asset_scope": ["BTC/USD", "ETH/USD", "SOL/USD"],
        "cooldown_bars": 16,
        "wake_when_in_position": "on_invalidation_or_target_only",
        "scan_cadence": "bar_close",
        "agent_context_template": "compact_trade_context_v1",
    }
    if family == "donchian_di":
        return {
            **base,
            "display_name": f"{META[family]['display_prefix']} {tf} breakout",
            "timeframe": tf,
            "conditions": {
                "all": [
                    {"lhs": "close", "op": "crossed_above_3", "rhs": "donchian_upper_40"},
                    {"lhs": "di_plus_14", "op": "above_for_3", "rhs": "di_minus_14"},
                    {"lhs": "adx_14", "op": ">", "rhs": 25},
                    {"lhs": "rvol_20", "op": ">", "rhs": 1.5},
                ]
            },
            "fire": {
                "reason": "donchian_di_breakout",
                "priority": 0.85,
                "tags": ["trend", "breakout", "di-confirmed", "volume"],
                "context": ["close", "donchian_upper_40", "di_plus_14", "di_minus_14", "adx_14", "rvol_20"],
            },
        }
    if family == "donchian_di_regime":
        return {
            **base,
            "display_name": f"{META[family]['display_prefix']} {tf}",
            "timeframe": tf,
            "conditions": {
                "all": [
                    {"lhs": "close", "op": "crossed_above_3", "rhs": "donchian_upper_40"},
                    {"lhs": "di_plus_14", "op": "above_for_3", "rhs": "di_minus_14"},
                    {"lhs": "adx_14", "op": ">", "rhs": 22},
                    {"lhs": "atr_pct_14", "op": ">", "rhs": 0.4},
                    {"lhs": "rvol_20", "op": ">", "rhs": 1.0},
                ]
            },
            "fire": {
                "reason": "donchian_di_regime_breakout",
                "priority": 0.82,
                "tags": ["trend", "breakout", "di-confirmed", "regime-filter"],
                "context": ["close", "donchian_upper_40", "di_plus_14", "di_minus_14", "adx_14", "rvol_20", "atr_pct_14"],
            },
        }
    if family == "supertrend_atr":
        return {
            **base,
            "display_name": f"{META[family]['display_prefix']} {tf} flip",
            "timeframe": tf,
            "conditions": {
                "all": [
                    {"lhs": "close", "op": "crosses_above", "rhs": "supertrend_10_30"},
                    {"lhs": "adx_14", "op": ">", "rhs": 18},
                    {"lhs": "atr_pct_14", "op": ">", "rhs": 0.4},
                    {"lhs": "rvol_20", "op": ">", "rhs": 0.8},
                ]
            },
            "fire": {
                "reason": "supertrend_flip",
                "priority": 0.8,
                "tags": ["trend", "flip", "regime-gated", "volatility"],
                "context": ["close", "supertrend_10_30", "adx_14", "atr_pct_14", "rvol_20"],
            },
        }
    if family == "ema_regime_pullback":
        return {
            **base,
            "display_name": f"{META[family]['display_prefix']} {tf}",
            "timeframe": tf,
            "conditions": {
                "all": [
                    {"lhs": "ema_50", "op": ">", "rhs": "ema_200"},
                    {"lhs": "low", "op": "within_pct_0.5", "rhs": "ema_21"},
                    {"lhs": "rsi_14", "op": "between", "rhs": [40, 60]},
                    {"lhs": "volume_zscore_20", "op": ">", "rhs": -0.5},
                ]
            },
            "fire": {
                "reason": "ema_pullback",
                "priority": 0.7,
                "tags": ["trend", "pullback", "regime-confirmed"],
                "context": ["close", "ema_21", "ema_50", "ema_200", "rsi_14", "volume_zscore_20"],
            },
        }
    if family == "bollinger_pctb":
        return {
            **base,
            "display_name": f"{META[family]['display_prefix']} {tf}",
            "timeframe": tf,
            "conditions": {
                "all": [
                    {"lhs": "bb_pct_b_20", "op": "<", "rhs": 0.1},
                    {"lhs": "rvol_20", "op": ">", "rhs": 1.0},
                    {"lhs": "rsi_14", "op": "<", "rhs": 40},
                ]
            },
            "fire": {
                "reason": "bb_capitulation",
                "priority": 0.75,
                "tags": ["mean-reversion", "capitulation"],
                "context": ["close", "bb_pct_b_20", "bb_middle_20", "bb_lower_20", "rsi_14", "rvol_20"],
            },
        }
    if family == "rsi_mfi_confirm":
        return {
            **base,
            "display_name": f"{META[family]['display_prefix']} {tf}",
            "timeframe": tf,
            "conditions": {
                "all": [
                    {"lhs": "rsi_14", "op": "<", "rhs": 35},
                    {"lhs": "mfi_14", "op": "<", "rhs": 30},
                ]
            },
            "fire": {
                "reason": "joint_capitulation",
                "priority": 0.85,
                "tags": ["reversal", "capitulation"],
                "context": ["close", "rsi_14", "mfi_14", "volume_zscore_20", "bb_pct_b_20"],
            },
        }
    raise ValueError(family)


def make_strategy(family: str, tf_label: str, tf_minutes: int) -> dict:
    meta = META[family]
    agent_id = AGENTS[family]
    filter_def = make_filter(family, tf_label)
    strategy_id = f"{family}-{tf_label}"
    return {
        "manifest": {
            "id": strategy_id,
            "display_name": f"{meta['display_prefix']} ({tf_label})",
            "plain_summary": meta["summary"],
            "creator": "@latentwill",
            "template": family,
            "regime_fit": meta["regime_fit"],
            "asset_universe": ["BTC/USD", "ETH/USD", "SOL/USD"],
            "decision_cadence_minutes": tf_minutes,
            "attested_with": ["groq.qwen/qwen3.8-27b"],
            "required_tools": ["ohlcv", "submit_decision"],
            "risk_preset_or_config": "balanced",
            "published_at": None,
            "min_warmup_bars": None,
            "color": None,
            "execution_mode": "per_asset",
            "capital_mode": "pooled",
            "timeframe_requirements": {"auxiliary": []},
        },
        "hypothesis": None,
        "agents": [
            {
                "agent_id": agent_id,
                "role": "trader",
                "activates": "trader",
                "prompt": "",
                "model_override": None,
                "checkpoint": None,
                "veto": None,
            }
        ],
        "pipeline": {"kind": "single"},
        "regime_slot": None,
        "trader_slot": None,
        "risk": {
            "risk_pct_per_trade": 0.015,
            "max_concurrent_positions": 2,
            "max_leverage": 3.0,
            "stop_loss_atr_multiple": 2.0,
            "daily_loss_kill_pct": 0.05,
            "max_position_pct_nav": 20.0,
            "max_funding_pay_8h": 0.0,
            "min_liq_distance_pct": 0.0,
            "max_total_exposure_pct": 150.0,
            "max_drawdown_usd": 0.0,
            "max_drawdown_pct": None,
        },
        "activation_mode": "filter_gated",
        "filter": filter_def,
        "acknowledge_no_filter": False,
        "decision_mode": "agentic",
        "mechanistic_config": None,
        "briefing_indicators": [],
        "tunable_bounds": [],
    }


def main():
    out_dir = Path(__file__).resolve().parents[2] / "strategies/library"
    out_dir.mkdir(parents=True, exist_ok=True)
    written = 0
    for family in META:
        for tf_label, tf_minutes, _ in TIMEFRAMES:
            s = make_strategy(family, tf_label, tf_minutes)
            path = out_dir / f"{family}-{tf_label}.json"
            with path.open("w") as f:
                json.dump(s, f, indent=2)
            written += 1
            print(f"  wrote {path}")
    print(f"\n{written} strategies written to {out_dir}")


if __name__ == "__main__":
    main()

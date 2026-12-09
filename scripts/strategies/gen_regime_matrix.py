#!/usr/bin/env python3
"""Deterministic generator for Xvision's regime-bucketed mechanistic strategy library.

Emits 64 strategy JSON bundles (16 orthogonal families x 2 timeframes x 2 execution/exit
profiles) plus MANIFEST.json into strategies/library-regime-v1/.

Every bundle runs in decision_mode = "mechanistic" ($0 LLM cost), uses causal HTF
prefixes when higher-timeframe alignment is required, and pairs a filter_gated
ConditionTree with decoupled exit_policy and execution_policy engines.
"""

from __future__ import annotations

import json
import shutil
from dataclasses import dataclass
from pathlib import Path
from typing import Any

ASSETS = ["BTC/USD", "ETH/USD", "SOL/USD"]

TIMEFRAMES: dict[str, dict[str, Any]] = {
    "1h": {
        "minutes": 60,
        "cooldown_bars": 6,
        "htf_prefix": "h4_",
        "htf_aux": "4h",
        "passive_bars": {"base": 48, "min": 12, "max": 96},
        "urgent_bars": {"base": 24, "min": 6, "max": 48},
    },
    "4h": {
        "minutes": 240,
        "cooldown_bars": 3,
        "htf_prefix": "d1_",
        "htf_aux": "1d",
        "passive_bars": {"base": 24, "min": 6, "max": 48},
        "urgent_bars": {"base": 12, "min": 4, "max": 24},
    },
}

REGIME_META: dict[str, dict[str, Any]] = {
    "trend": {
        "regime_fit": ["trending_bull", "trending_bear"],
        "avoid_regime": ["chop", "range_bound"],
        "risk_preset": "balanced",
        "risk_pct_per_trade": 0.015,
        "max_leverage": 3.0,
        "priority": 0.85,
    },
    "expansion": {
        "regime_fit": ["high_vol", "event_driven"],
        "avoid_regime": ["low_vol", "chop"],
        "risk_preset": "balanced",
        "risk_pct_per_trade": 0.015,
        "max_leverage": 3.0,
        "priority": 0.82,
    },
    "chop": {
        "regime_fit": ["range_bound", "chop"],
        "avoid_regime": ["trending_bull", "trending_bear", "event_driven"],
        "risk_preset": "balanced",
        "risk_pct_per_trade": 0.015,
        "max_leverage": 3.0,
        "priority": 0.78,
    },
    "crash": {
        "regime_fit": ["trending_bear", "high_vol", "event_driven"],
        "avoid_regime": ["low_vol", "range_bound"],
        "risk_preset": "conservative",
        "risk_pct_per_trade": 0.01,
        "max_leverage": 2.0,
        "priority": 0.88,
    },
}


@dataclass(frozen=True)
class FamilySpec:
    regime_bucket: str
    family: str
    display_name: str
    direction: str
    uses_htf: bool
    summary: str
    statement: str
    tags: list[str]
    tight_stop: bool = False


FAMILIES: list[FamilySpec] = [
    # ── trend (4 families) ────────────────────────────────────────────────────
    FamilySpec(
        regime_bucket="trend",
        family="trend_htf_pullback",
        display_name="Trend HTF Pullback",
        direction="long",
        uses_htf=True,
        summary="Causal HTF EMA(21)>EMA(50) alignment with ADX(14)>20, RSI reset, and cross above EMA(21).",
        statement="Enter trend continuations when causal HTF trend is bullish, ADX confirms trend strength, and price reclaims EMA(21) after a mid-band pullback.",
        tags=["trend", "htf-aligned", "pullback", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="trend",
        family="trend_hma_slope",
        display_name="Trend HMA Slope",
        direction="long",
        uses_htf=True,
        summary="Causal HTF close>EMA(50) with rising HMA(21) slope, ADX(14)>20, and HMA(9) cross above EMA(21).",
        statement="Capture accelerating trend legs when causal HTF price holds above EMA(50) and fast HMA crosses above EMA(21) with positive HMA slope and volume support.",
        tags=["trend", "hma", "slope", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="trend",
        family="trend_donchian_di",
        display_name="Trend Donchian-DI",
        direction="long",
        uses_htf=True,
        summary="Causal HTF EMA(20)>EMA(50) with ADX(14)>20, DI+>DI- persistence, and 20-bar Donchian breakout.",
        statement="Follow directional breakouts aligned with causal HTF EMA trend when DI+ leads DI- and price breaks the 20-bar Donchian high on elevated RVOL.",
        tags=["trend", "donchian", "di-confirmed", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="trend",
        family="trend_supertrend_adx",
        display_name="Trend SuperTrend-ADX",
        direction="long",
        uses_htf=True,
        summary="Causal HTF SuperTrend bullish alignment, ADX(14)>20, RVOL>1.0, and SuperTrend(10,3.0) cross.",
        statement="Join confirmed directional moves when both causal HTF SuperTrend and base-timeframe SuperTrend flip bullish under ADX(14)>20.",
        tags=["trend", "supertrend", "adx", "mechanistic"],
    ),
    # ── expansion (4 families) ────────────────────────────────────────────────
    FamilySpec(
        regime_bucket="expansion",
        family="expansion_squeeze_release",
        display_name="Expansion Squeeze Release",
        direction="long",
        uses_htf=False,
        summary="Prior-bar BB(20) inside Keltner(20) squeeze releasing via close cross above BB upper with RVOL>1.3.",
        statement="Trade volatility expansion out of BB-inside-KC compression as price breaks above the upper Bollinger band with elevated relative volume.",
        tags=["expansion", "squeeze", "breakout", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="expansion",
        family="expansion_donchian_prevday_rvol",
        display_name="Expansion Prev-Day Breakout",
        direction="long",
        uses_htf=False,
        summary="Prev-day high breakout above Donchian midline gated by ADX(14)>18, ATR%>0.4, and RVOL>1.6.",
        statement="Capture high-participation range expansions when price breaks above the prior day high with strong RVOL and positive trend impulse.",
        tags=["expansion", "prev-day", "rvol-spike", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="expansion",
        family="expansion_atr_impulse",
        display_name="Expansion ATR Impulse",
        direction="long",
        uses_htf=False,
        summary="Rising ATR%(14)>ATR%(50) volatility expansion with ROC(10)>0.5, volume Z-score>1.0, and MACD hist>0 cross.",
        statement="Enter early volatility-expansion impulses when short-term ATR% exceeds baseline ATR% and MACD histogram crosses above zero on above-average volume.",
        tags=["expansion", "atr-expansion", "impulse", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="expansion",
        family="expansion_vwap_breakout",
        display_name="Expansion VWAP Breakout",
        direction="long",
        uses_htf=False,
        summary="EMA(20)>EMA(50) bias with ADX(14)>18, RVOL>1.3, and close crossing above rolling VWAP(20).",
        statement="Ride institutional participation breakouts when price reclaims and expands above rolling VWAP(20) on strong relative volume.",
        tags=["expansion", "vwap", "breakout", "mechanistic"],
    ),
    # ── chop (4 families) ─────────────────────────────────────────────────────
    FamilySpec(
        regime_bucket="chop",
        family="chop_vwap_fade",
        display_name="Chop VWAP Fade",
        direction="long",
        uses_htf=False,
        summary="Low-ADX (ADX<20) VWAP(20) discount fade triggered by RSI(14) crossing back above 32.",
        statement="Fade downside extensions below VWAP(20) during range-bound ADX<20 regimes when RSI(14) turns up through 32 with minimum liquidity.",
        tags=["chop", "mean-reversion", "vwap-fade", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="chop",
        family="chop_band_reclaim",
        display_name="Chop Band Reclaim",
        direction="long",
        uses_htf=False,
        summary="Low-ADX (ADX<20) prior-bar Keltner lower breach reclaiming BB(20) lower band on steady RVOL.",
        statement="Enter range mean-reversions after price sweeps below Keltner lower band and closes back inside the lower Bollinger band under ADX<20.",
        tags=["chop", "mean-reversion", "band-reclaim", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="chop",
        family="chop_rsi_mfi_fade",
        display_name="Chop RSI/MFI Fade",
        direction="long",
        uses_htf=False,
        summary="Low-ADX (ADX<20) joint MFI(14)<30 exhaustion with volume Z-score>0.2 and RSI(14) cross above 30.",
        statement="Fade joint momentum and money-flow exhaustion in low-ADX chop regimes when RSI(14) reclaims 30 alongside active volume.",
        tags=["chop", "mean-reversion", "rsi-mfi", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="chop",
        family="chop_cci_reversion",
        display_name="Chop CCI Reversion",
        direction="long",
        uses_htf=False,
        summary="Low-ADX (ADX<20) stretched BB %b<0.25 reversion triggered by CCI(20) crossing above -120.",
        statement="Mean-revert extreme CCI(20) dislocations in range-bound ADX<20 conditions as CCI hooks back above -120.",
        tags=["chop", "mean-reversion", "cci", "mechanistic"],
    ),
    # ── crash (4 families) ────────────────────────────────────────────────────
    FamilySpec(
        regime_bucket="crash",
        family="crash_breakdown_short",
        display_name="Crash Breakdown Short",
        direction="short",
        uses_htf=True,
        summary="Causal HTF bearish close<EMA(50), ADX(14)>25, DI->DI+, ATR%>0.7, RVOL>1.5, Donchian lower breakdown.",
        statement="Short high-volatility structural breakdowns when causal HTF trend is bearish, DI- dominates, and price breaks the 20-bar Donchian low on heavy RVOL.",
        tags=["crash", "short", "breakdown", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="crash",
        family="crash_capitulation_bounce",
        display_name="Crash Capitulation Bounce",
        direction="long",
        uses_htf=False,
        summary="High-ATR (>0.9%) capitulation with RVOL>2.0, MFI(14)<25, and RSI(14) crossing back above 25.",
        statement="Capture sharp reflexive bounces from high-volume panic flushes once RSI(14) reclaims 25 after extreme MFI exhaustion.",
        tags=["crash", "capitulation", "rvol-bounce", "mechanistic"],
    ),
    FamilySpec(
        regime_bucket="crash",
        family="crash_extreme_stretch_counter",
        display_name="Crash Extreme Stretch Counter",
        direction="long",
        uses_htf=False,
        summary="High-vol (ATR%>0.8) BB lower band reclaim with volume Z-score>1.5 and tight 1.2% hard stop.",
        statement="Trade extreme downside band dislocations during crash volatility using a tight 1.2% hard stop and lower-band reclaim trigger.",
        tags=["crash", "counter-trend", "tight-stop", "mechanistic"],
        tight_stop=True,
    ),
    FamilySpec(
        regime_bucket="crash",
        family="crash_defensive_hedge",
        display_name="Crash Defensive Hedge",
        direction="short",
        uses_htf=True,
        summary="Causal HTF EMA(20)<EMA(50) bearish hedge gated by ADX(14)>22, ATR%>0.6, RVOL>1.3, SuperTrend breakdown.",
        statement="Deploy a defensive short hedge when causal HTF EMAs turn bearish and base-timeframe price breaks below SuperTrend(10,3.0) with high volatility.",
        tags=["crash", "short", "hedge", "mechanistic"],
    ),
]


def cond(lhs: str, op: str, rhs: Any) -> dict[str, Any]:
    return {"lhs": lhs, "op": op, "rhs": rhs}


def build_conditions(family: str, htf: str) -> tuple[dict[str, Any], list[str], str]:
    """Return (ConditionTree, context_indicators, fire_reason) for a family."""
    builders: dict[str, tuple[list[dict[str, Any]], list[str], str]] = {
        "trend_htf_pullback": (
            [
                cond(f"{htf}ema_21", ">", f"{htf}ema_50"),
                cond("adx_14", ">", 20.0),
                cond("atr_pct_14", ">", 0.35),
                cond("rvol_20", ">", 1.0),
                cond("rsi_14", "between", [42.0, 65.0]),
                cond("close", "crossed_above_2", "ema_21"),
            ],
            ["close", "ema_21", f"{htf}ema_21", f"{htf}ema_50", "adx_14", "rsi_14", "atr_pct_14", "rvol_20"],
            "trend_htf_pullback_reclaim",
        ),
        "trend_hma_slope": (
            [
                cond(f"{htf}close", ">", f"{htf}ema_50"),
                cond("adx_14", ">", 20.0),
                cond("hma_21", "slope_gt_3", 0.0),
                cond("atr_pct_14", ">", 0.35),
                cond("volume_zscore_20", ">", 0.0),
                cond("hma_9", "crossed_above_2", "ema_21"),
            ],
            ["close", "hma_9", "hma_21", "ema_21", f"{htf}close", f"{htf}ema_50", "adx_14", "atr_pct_14", "volume_zscore_20"],
            "trend_hma_slope_cross",
        ),
        "trend_donchian_di": (
            [
                cond(f"{htf}ema_20", ">", f"{htf}ema_50"),
                cond("adx_14", ">", 20.0),
                cond("di_plus_14", "above_for_2", "di_minus_14"),
                cond("atr_pct_14", ">", 0.4),
                cond("rvol_20", ">", 1.2),
                cond("close", "crossed_above_2", "donchian_upper_20"),
            ],
            ["close", "donchian_upper_20", "di_plus_14", "di_minus_14", f"{htf}ema_20", f"{htf}ema_50", "adx_14", "atr_pct_14", "rvol_20"],
            "trend_donchian_di_breakout",
        ),
        "trend_supertrend_adx": (
            [
                cond(f"{htf}close", ">", f"{htf}supertrend_10_30"),
                cond("adx_14", ">", 20.0),
                cond("atr_pct_14", ">", 0.4),
                cond("rvol_20", ">", 1.0),
                cond("close", "crossed_above_2", "supertrend_10_30"),
            ],
            ["close", "supertrend_10_30", f"{htf}close", f"{htf}supertrend_10_30", "adx_14", "atr_pct_14", "rvol_20"],
            "trend_supertrend_adx_flip",
        ),
        "expansion_squeeze_release": (
            [
                cond("bb_upper_20[1]", "<", "keltner_upper_20[1]"),
                cond("bb_lower_20[1]", ">", "keltner_lower_20[1]"),
                cond("atr_pct_14", ">", 0.35),
                cond("rvol_20", ">", 1.3),
                cond("close", "crossed_above_2", "bb_upper_20"),
            ],
            ["close", "bb_upper_20", "bb_lower_20", "keltner_upper_20", "keltner_lower_20", "atr_pct_14", "rvol_20"],
            "expansion_squeeze_release",
        ),
        "expansion_donchian_prevday_rvol": (
            [
                cond("close", ">", "donchian_middle_20"),
                cond("adx_14", ">", 18.0),
                cond("atr_pct_14", ">", 0.4),
                cond("rvol_20", ">", 1.6),
                cond("close", "crossed_above_2", "prev_day_high"),
            ],
            ["close", "prev_day_high", "donchian_middle_20", "adx_14", "atr_pct_14", "rvol_20"],
            "expansion_prev_day_rvol_breakout",
        ),
        "expansion_atr_impulse": (
            [
                cond("atr_pct_14", ">", "atr_pct_50"),
                cond("roc_10", ">", 0.5),
                cond("atr_pct_14", ">", 0.5),
                cond("volume_zscore_20", ">", 1.0),
                cond("macd_hist", "crossed_above_2", 0.0),
            ],
            ["close", "atr_pct_14", "atr_pct_50", "roc_10", "macd_hist", "volume_zscore_20"],
            "expansion_atr_macd_impulse",
        ),
        "expansion_vwap_breakout": (
            [
                cond("ema_20", ">", "ema_50"),
                cond("adx_14", ">", 18.0),
                cond("atr_pct_14", ">", 0.35),
                cond("rvol_20", ">", 1.3),
                cond("close", "crossed_above_2", "vwap_20"),
            ],
            ["close", "vwap_20", "ema_20", "ema_50", "adx_14", "atr_pct_14", "rvol_20"],
            "expansion_vwap_breakout",
        ),
        "chop_vwap_fade": (
            [
                cond("adx_14", "<", 20.0),
                cond("close", "<", "vwap_20"),
                cond("atr_pct_14", ">", 0.25),
                cond("rvol_20", ">", 0.8),
                cond("rsi_14", "crossed_above_2", 32.0),
            ],
            ["close", "vwap_20", "adx_14", "rsi_14", "atr_pct_14", "rvol_20"],
            "chop_vwap_deviation_fade",
        ),
        "chop_band_reclaim": (
            [
                cond("adx_14", "<", 20.0),
                cond("low[1]", "<", "keltner_lower_20[1]"),
                cond("atr_pct_14", ">", 0.25),
                cond("rvol_20", ">", 0.9),
                cond("close", "crossed_above_2", "bb_lower_20"),
            ],
            ["close", "low", "bb_lower_20", "keltner_lower_20", "adx_14", "atr_pct_14", "rvol_20"],
            "chop_lower_band_reclaim",
        ),
        "chop_rsi_mfi_fade": (
            [
                cond("adx_14", "<", 20.0),
                cond("mfi_14", "<", 30.0),
                cond("atr_pct_14", ">", 0.25),
                cond("volume_zscore_20", ">", 0.2),
                cond("rsi_14", "crossed_above_2", 30.0),
            ],
            ["close", "rsi_14", "mfi_14", "adx_14", "atr_pct_14", "volume_zscore_20"],
            "chop_rsi_mfi_exhaustion_fade",
        ),
        "chop_cci_reversion": (
            [
                cond("adx_14", "<", 20.0),
                cond("bb_pct_b_20", "<", 0.25),
                cond("atr_pct_14", ">", 0.25),
                cond("rvol_20", ">", 0.8),
                cond("cci_20", "crossed_above_2", -120.0),
            ],
            ["close", "cci_20", "bb_pct_b_20", "adx_14", "atr_pct_14", "rvol_20"],
            "chop_cci_extreme_reversion",
        ),
        "crash_breakdown_short": (
            [
                cond(f"{htf}close", "<", f"{htf}ema_50"),
                cond("adx_14", ">", 25.0),
                cond("di_minus_14", ">", "di_plus_14"),
                cond("atr_pct_14", ">", 0.7),
                cond("rvol_20", ">", 1.5),
                cond("close", "crossed_below_2", "donchian_lower_20"),
            ],
            ["close", "donchian_lower_20", f"{htf}close", f"{htf}ema_50", "adx_14", "di_minus_14", "di_plus_14", "atr_pct_14", "rvol_20"],
            "crash_momentum_breakdown",
        ),
        "crash_capitulation_bounce": (
            [
                cond("atr_pct_14", ">", 0.9),
                cond("mfi_14", "<", 25.0),
                cond("rvol_20", ">", 2.0),
                cond("rsi_14", "crossed_above_2", 25.0),
            ],
            ["close", "rsi_14", "mfi_14", "atr_pct_14", "rvol_20"],
            "crash_capitulation_rvol_bounce",
        ),
        "crash_extreme_stretch_counter": (
            [
                cond("atr_pct_14", ">", 0.8),
                cond("bb_pct_b_20", "<", 0.05),
                cond("volume_zscore_20", ">", 1.5),
                cond("close", "crossed_above_2", "bb_lower_20"),
            ],
            ["close", "bb_lower_20", "bb_pct_b_20", "atr_pct_14", "volume_zscore_20"],
            "crash_extreme_stretch_reclaim",
        ),
        "crash_defensive_hedge": (
            [
                cond(f"{htf}ema_20", "<", f"{htf}ema_50"),
                cond("adx_14", ">", 22.0),
                cond("atr_pct_14", ">", 0.6),
                cond("rvol_20", ">", 1.3),
                cond("close", "crossed_below_2", "supertrend_10_30"),
            ],
            ["close", "supertrend_10_30", f"{htf}ema_20", f"{htf}ema_50", "adx_14", "atr_pct_14", "rvol_20"],
            "crash_defensive_trend_hedge",
        ),
    }
    items, context, reason = builders[family]
    return {"all": items}, context, reason


def build_execution_policy(profile: str) -> dict[str, Any]:
    if profile == "passive_runner":
        return {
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
    if profile == "urgent_capped":
        return {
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
    raise ValueError(f"unknown profile: {profile}")


def build_exit_policies(spec: FamilySpec, tf: str, profile: str) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    tf_cfg = TIMEFRAMES[tf]
    if profile == "passive_runner":
        bars = tf_cfg["passive_bars"]
        hard_sl_pct = 1.2 if spec.tight_stop else 3.0
        hard_sl_atr = 1.25 if spec.tight_stop else 2.0
        trail_atr = 1.5 if spec.tight_stop else 2.5
        trail_pct = 1.5 if spec.tight_stop else 2.5
        exit_policy = {
            "enabled": True,
            "atr_trailing_stop": {
                "enabled": True,
                "atr_period": 14,
                "atr_multiplier": trail_atr,
                "activation_profit_pct": 0.6 if spec.tight_stop else 1.0,
                "use_current_atr": True,
            },
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": bars["base"],
                "min_bars": bars["min"],
                "max_bars": bars["max"],
                "reference_vol_pct": 1.0,
                "vol_scale_strength": 0.5,
            },
            "partial_tp_legs": [
                {
                    "label": "TP1",
                    "target_atr_mult": 1.5,
                    "close_fraction": 0.4,
                    "move_sl_to_breakeven": True,
                },
                {
                    "label": "TP2",
                    "target_atr_mult": 3.0,
                    "close_fraction": 0.35,
                    "move_sl_to_breakeven": False,
                },
            ],
            "hard_stop_loss_pct": hard_sl_pct,
            "hard_stop_loss_atr_mult": hard_sl_atr,
        }
        close_policies = [
            {"kind": "stop_loss", "pct": hard_sl_pct},
            {"kind": "trailing_stop", "pct": trail_pct},
            {"kind": "time_exit", "bars": bars["base"]},
        ]
        return exit_policy, close_policies

    if profile == "urgent_capped":
        bars = tf_cfg["urgent_bars"]
        hard_sl_pct = 1.2 if spec.tight_stop else 2.0
        target_pct = round(hard_sl_pct * 2.0, 4)
        exit_policy = {
            "enabled": True,
            "atr_trailing_stop": None,
            "vol_adjusted_time_exit": {
                "enabled": True,
                "base_bars": bars["base"],
                "min_bars": bars["min"],
                "max_bars": bars["max"],
                "reference_vol_pct": 1.0,
                "vol_scale_strength": 0.75,
            },
            "partial_tp_legs": [
                {
                    "label": "TP_2R",
                    "target_pct": target_pct,
                    "close_fraction": 1.0,
                    "move_sl_to_breakeven": False,
                }
            ],
            "hard_stop_loss_pct": hard_sl_pct,
            "hard_stop_loss_atr_mult": None,
        }
        close_policies = [
            {"kind": "stop_loss", "pct": hard_sl_pct},
            {"kind": "take_profit", "pct": target_pct},
            {"kind": "time_exit", "bars": bars["base"]},
        ]
        return exit_policy, close_policies

    raise ValueError(f"unknown profile: {profile}")


def make_filter_id(strategy_id: str) -> str:
    stem = strategy_id.replace("_", "").replace("-", "").upper()
    return f"FLT{stem}"[:26]


def build_strategy(spec: FamilySpec, tf: str, profile: str) -> dict[str, Any]:
    tf_cfg = TIMEFRAMES[tf]
    regime_cfg = REGIME_META[spec.regime_bucket]
    strategy_id = f"{spec.family}-{tf}-{profile}"
    auxiliary = [tf_cfg["htf_aux"]] if spec.uses_htf else []

    conditions, context, fire_reason = build_conditions(spec.family, tf_cfg["htf_prefix"])
    execution_policy = build_execution_policy(profile)
    exit_policy, close_policies = build_exit_policies(spec, tf, profile)

    profile_label = "Passive Runner" if profile == "passive_runner" else "Urgent Capped"
    exit_summary = (
        "ATR trailing stop with multi-leg partial TP and breakeven SL shift."
        if profile == "passive_runner"
        else "Fixed 2:1 R:R stop/target with volatility-adjusted time exit."
    )

    return {
        "manifest": {
            "id": strategy_id,
            "display_name": f"{spec.display_name} ({tf}, {profile_label})",
            "plain_summary": f"[{spec.regime_bucket}] {spec.summary} Exit: {exit_summary}",
            "creator": "@xvision",
            "template": spec.family,
            "regime_fit": regime_cfg["regime_fit"],
            "asset_universe": ASSETS,
            "decision_cadence_minutes": tf_cfg["minutes"],
            "timeframe_requirements": {"auxiliary": auxiliary},
            "attested_with": [],
            "required_tools": [],
            "risk_preset_or_config": regime_cfg["risk_preset"],
            "published_at": None,
            "min_warmup_bars": 60,
            "color": None,
            "execution_mode": "per_asset",
            "capital_mode": "pooled",
        },
        "hypothesis": {
            "family": spec.family,
            "statement": spec.statement,
            "target_regime": regime_cfg["regime_fit"],
            "avoid_regime": regime_cfg["avoid_regime"],
            "asset_assumptions": ["liquid_perps", "multi_asset"],
            "timeframe_preferred": tf,
            "entry_logic": [f"{spec.direction} on {fire_reason}"],
            "exit_logic": [exit_summary],
            "risk_logic": {
                "max_trade_frequency": "medium",
                "no_direct_flips": True,
            },
        },
        "agents": [],
        "pipeline": {"kind": "single"},
        "regime_slot": None,
        "trader_slot": None,
        "risk": {
            "risk_pct_per_trade": regime_cfg["risk_pct_per_trade"],
            "max_concurrent_positions": 2,
            "max_leverage": regime_cfg["max_leverage"],
            "stop_loss_atr_multiple": 1.25 if spec.tight_stop else 2.0,
            "daily_loss_kill_pct": 0.05,
            "max_position_pct_nav": 20.0,
            "max_funding_pay_8h": 0.0,
            "min_liq_distance_pct": 0.0,
            "max_total_exposure_pct": 150.0,
            "max_drawdown_usd": 0.0,
            "max_drawdown_pct": None,
        },
        "activation_mode": "filter_gated",
        "filter": {
            "id": make_filter_id(strategy_id),
            "strategy_id": strategy_id,
            "display_name": f"{spec.display_name} {tf} {profile}",
            "status": "active",
            "asset_scope": ASSETS,
            "timeframe": tf,
            "scan_cadence": "bar_close",
            "conditions": conditions,
            "fire": {
                "reason": fire_reason,
                "priority": regime_cfg["priority"],
                "tags": spec.tags + [spec.regime_bucket, profile],
                "context": context,
            },
            "cooldown_bars": tf_cfg["cooldown_bars"],
            "wake_when_in_position": "on_invalidation_or_target_only",
            "agent_context_template": "compact_trade_context_v1",
        },
        "acknowledge_no_filter": False,
        "decision_mode": "mechanistic",
        "mechanistic_config": {
            "entry_rules": [
                {
                    "signal_name": fire_reason,
                    "direction": spec.direction,
                    "conditions": conditions,
                }
            ],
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


def main() -> None:
    repo_root = Path(__file__).resolve().parents[2]
    out_dir = repo_root / "strategies" / "library-regime-v1"
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    profiles = ["passive_runner", "urgent_capped"]
    manifest_entries: list[dict[str, str]] = []
    counts_by_regime: dict[str, int] = {k: 0 for k in REGIME_META}

    for spec in FAMILIES:
        for tf in TIMEFRAMES:
            for profile in profiles:
                strategy = build_strategy(spec, tf, profile)
                strategy_id = strategy["manifest"]["id"]
                filename = f"{strategy_id}.json"
                path = out_dir / filename
                path.write_text(json.dumps(strategy, indent=2) + "\n")

                counts_by_regime[spec.regime_bucket] += 1
                manifest_entries.append(
                    {
                        "id": strategy_id,
                        "file": filename,
                        "regime_bucket": spec.regime_bucket,
                        "family": spec.family,
                        "timeframe": tf,
                        "profile": profile,
                        "direction": spec.direction,
                    }
                )

    manifest = {
        "version": "1.0",
        "decision_mode": "mechanistic",
        "timeframes": list(TIMEFRAMES.keys()),
        "profiles": profiles,
        "total_bundles": len(manifest_entries),
        "counts_by_regime": counts_by_regime,
        "bundles": manifest_entries,
    }
    (out_dir / "MANIFEST.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"Generated {len(manifest_entries)} bundles into {out_dir}")


if __name__ == "__main__":
    main()

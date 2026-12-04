from __future__ import annotations

import json
import math
from typing import Any, Literal

from .schema import WakeupRecord


def parse_veto_decision(
    action: Any,
    size_mult: Any,
    max_size_mult: float = 1.0,
) -> tuple[Literal["take", "veto"], float]:
    """Apply the Rust veto slot's JSON field types, defaults and thresholds."""
    action_norm = action.strip().lower() if isinstance(action, str) else "take"
    if isinstance(size_mult, bool) or not isinstance(size_mult, (float, int)):
        mult = 1.0
    elif isinstance(size_mult, float) and not math.isfinite(size_mult):
        mult = 1.0
    else:
        mult = size_mult
    mult = max(0.0, min(max_size_mult, mult))
    if action_norm in {"veto", "skip", "reject", "hold", "false", "0"} or mult <= 0.05:
        return ("veto", 0.0)
    return ("take", mult)


def score_cohort_decisions(
    records: list[WakeupRecord],
    decisions: list[tuple[str, float]],
    drawdown_penalty: float = 0.5,
) -> float:
    """Portfolio-level net return minus drawdown penalty across sequential wakeups."""
    cumulative = 0.0
    peak = 0.0
    max_dd = 0.0
    for rec, (action, mult) in zip(records, decisions, strict=True):
        weight = mult if action == "take" else 0.0
        cumulative += rec.outcome.net_return_pct * weight
        peak = max(peak, cumulative)
        max_dd = max(max_dd, peak - cumulative)
    return cumulative - drawdown_penalty * max_dd


def wakeup_dspy_metric(example: Any, pred: Any, trace: Any = None) -> float:
    """Per-example metric compatible with DSPy BootstrapFewShot / MIPROv2 / GEPA."""
    net = float(getattr(example, "net_return_pct", 0.0))
    action, size_mult = parse_veto_decision(
        getattr(pred, "action", "take"),
        getattr(pred, "size_mult", 1.0),
    )
    if action == "veto":
        # Reward avoiding losing trades; mild opportunity penalty for skipping winners.
        score = abs(net) * 0.5 if net < 0.0 else -net * 0.25
    else:
        score = net * size_mult
    # Bootstrap uses truthiness for traced demos; negative rewards are truthy, too.
    return score if trace is None else score > 0.0


def evaluate_module_on_records(module: Any, records: list[WakeupRecord]) -> float:
    decisions: list[tuple[str, float]] = []
    for rec in records:
        pred = module(
            direction=rec.direction,
            signal_name=rec.signal_name,
            features_json=json.dumps(rec.features, sort_keys=True),
        )
        decisions.append(
            parse_veto_decision(
                getattr(pred, "action", "take"),
                getattr(pred, "size_mult", 1.0),
            )
        )
    return score_cohort_decisions(records, decisions)

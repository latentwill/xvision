from __future__ import annotations

import json
import math
from typing import Any, Literal

from pydantic import BaseModel, Field, FiniteFloat, field_validator

FORBIDDEN_FEATURE_PREFIXES: tuple[str, ...] = (
    "next_bar_open",
    "future_",
    "forward_",
    "outcome",
    "exit_",
    "target_",
)


def validate_causal_features(obj: Any, prefix: str = "") -> Any:
    """Reject future/post-entry leakage and numbers that cannot be sent as JSON."""
    if isinstance(obj, dict):
        for key, value in obj.items():
            key_lower = str(key).strip().lower()
            for forbidden in FORBIDDEN_FEATURE_PREFIXES:
                if key_lower == forbidden or key_lower.startswith(forbidden):
                    path = f"{prefix}.{key}" if prefix else str(key)
                    raise ValueError(
                        f"causal feature violation: forbidden key '{path}' matched '{forbidden}'"
                    )
            validate_causal_features(value, f"{prefix}.{key}" if prefix else str(key))
    elif isinstance(obj, list):
        for idx, item in enumerate(obj):
            validate_causal_features(item, f"{prefix}[{idx}]")
    elif isinstance(obj, float) and not math.isfinite(obj):
        raise ValueError(f"non-finite feature at '{prefix}'")
    return obj


class WakeupOutcome(BaseModel):
    net_return_pct: FiniteFloat
    gross_return_pct: FiniteFloat
    exit_reason: str
    bars_held: int = Field(ge=0)
    won: bool
    maker_filled_legs: int | None = None
    partial_exits: int | None = None


class WakeupRecord(BaseModel):
    strategy_id: str
    asset: str
    timestamp: str
    direction: Literal["long", "short"]
    signal_name: str = "entry"
    features: dict[str, Any]
    outcome: WakeupOutcome
    onnx_p_win: float | None = None
    boundary_reason: str | None = None

    @field_validator("features")
    @classmethod
    def _must_be_causal(cls, value: dict[str, Any]) -> dict[str, Any]:
        validate_causal_features(value)
        return value


class VetoDemo(BaseModel):
    direction: Literal["long", "short"]
    signal_name: str
    features_json: str
    action: Literal["take", "veto"]
    size_mult: float = Field(ge=0.0, le=2.0)
    rationale: str = ""

    @field_validator("features_json")
    @classmethod
    def _causal_json_object(cls, value: str) -> str:
        try:
            features = json.loads(value)
        except json.JSONDecodeError as exc:
            raise ValueError(f"invalid features JSON: {exc.msg}") from exc
        if not isinstance(features, dict):
            raise ValueError("demo features_json must contain a JSON object")
        validate_causal_features(features)
        # Serialize the object we validated: raw JSON can contain shadowed keys
        # that disappear during parsing but would still enter the runtime prompt.
        return json.dumps(features, sort_keys=True, allow_nan=False)


class CompiledVetoArtifact(BaseModel):
    schema_version: int = 1
    strategy_id: str
    optimizer: str
    model: str
    instruction: str
    demos: list[VetoDemo] = Field(default_factory=list)
    train_score: FiniteFloat
    val_score: FiniteFloat
    baseline_val_score: FiniteFloat
    train_count: int = Field(ge=0)
    val_count: int = Field(ge=0)
    compiled_at: str
    feature_keys: list[str] = Field(default_factory=list)

    @field_validator("instruction")
    @classmethod
    def _nonblank_instruction(cls, value: str) -> str:
        if not value.strip():
            raise ValueError("compiled artifact instruction must not be empty")
        return value

from __future__ import annotations

from typing import Any, Literal
from pydantic import BaseModel, Field, field_validator

FORBIDDEN_FEATURE_PREFIXES: tuple[str, ...] = (
    "next_bar_open",
    "future_",
    "forward_",
    "outcome",
    "exit_",
    "target_",
)


def validate_causal_features(obj: Any, prefix: str = "") -> Any:
    """Reject any key that looks like future/post-entry leakage."""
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
    return obj


class WakeupOutcome(BaseModel):
    net_return_pct: float
    gross_return_pct: float
    exit_reason: str
    bars_held: int = Field(ge=0)
    won: bool


class WakeupRecord(BaseModel):
    strategy_id: str
    asset: str
    timestamp: str
    direction: Literal["long", "short"]
    signal_name: str = "entry"
    features: dict[str, Any]
    outcome: WakeupOutcome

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


class CompiledVetoArtifact(BaseModel):
    schema_version: int = 1
    strategy_id: str
    optimizer: str
    model: str
    instruction: str
    demos: list[VetoDemo] = Field(default_factory=list)
    train_score: float
    val_score: float
    baseline_val_score: float
    train_count: int
    val_count: int
    compiled_at: str
    feature_keys: list[str] = Field(default_factory=list)

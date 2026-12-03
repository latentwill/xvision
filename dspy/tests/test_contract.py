"""Wire-contract tests: no DSPy runtime, model, provider credentials or cohort DB."""

import json
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from xvision_dspy.metric import parse_veto_decision, score_cohort_decisions, wakeup_dspy_metric
from xvision_dspy.schema import CompiledVetoArtifact, VetoDemo, WakeupRecord


@pytest.mark.parametrize(("raw", "cap", "expected"), [
    ('{"action":false,"size_mult":0.4}', 1.0, ("take", 0.4)),
    ('{"action":" FaLsE ","size_mult":1}', 1.0, ("veto", 0.0)),
    ('{"size_mult":"0"}', 0.8, ("take", 0.8)),
    ('{"size_mult":false}', 2.0, ("take", 1.0)),
    ('{"size_mult":0.05}', 1.0, ("veto", 0.0)),
    ('{"size_mult":0.051}', 1.0, ("take", 0.051)),
])
def test_veto_slot_uses_json_types_and_runtime_bounds(raw, cap, expected):
    fields = json.loads(raw)
    assert parse_veto_decision(fields.get("action"), fields.get("size_mult"), cap) == expected


@pytest.mark.parametrize("size", [float("inf"), float("-inf"), float("nan")])
def test_nonfinite_size_uses_unit_sizing_not_maximum_or_veto(size):
    assert parse_veto_decision("take", size, 2.0) == ("take", 1.0)


@pytest.mark.parametrize("features, problem", [
    ('{"bars":[{"Future_Close": 23}]}', r"bars\[0\]\.Future_Close"),
    ('[1, 2]', "object"),
    ('{"close":', "JSON"),
    ('{"bars":[1e999]}', r"bars\[0\]"),
])
def test_runtime_demo_requires_one_causal_json_object(features, problem):
    with pytest.raises(ValidationError, match=problem):
        VetoDemo(direction="long", signal_name="entry", features_json=features,
                 action="take", size_mult=1.0)


def test_artifact_keeps_embedded_demo_json_as_wire_string():
    artifact = CompiledVetoArtifact.model_validate_json(json.dumps({
        "schema_version": 1, "strategy_id": "strat-a", "model": "model", "optimizer": "bootstrap",
        "instruction": "Evaluate causal indicators.", "train_score": 1, "val_score": 0.5,
        "baseline_val_score": 0, "train_count": 2, "val_count": 1, "compiled_at": "2026-12-01",
        "demos": [{"direction": "short", "signal_name": "rsi", "features_json": '{"rsi": 80}',
                   "action": "veto", "size_mult": 0}],
    }))
    demo = json.loads(artifact.model_dump_json())["demos"][0]
    assert json.loads(demo["features_json"]) == {"rsi": 80}
    assert demo["action"] == "veto" and demo["size_mult"] == 0


def _record() -> dict:
    return {"strategy_id": "alpha", "asset": "BTC/USD", "timestamp": "2025-01-01T00:00:00Z",
            "direction": "long", "signal_name": "entry", "features": {"close": 2.0},
            "outcome": {"net_return_pct": -2.0, "gross_return_pct": -1.9, "exit_reason": "stop_loss",
                        "bars_held": 2, "won": False}}


@pytest.mark.parametrize("section,key", [("features", "close"), ("outcome", "net_return_pct")])
def test_nonfinite_cohort_data_cannot_reach_the_prompt_or_score(section, key):
    data = _record()
    data[section][key] = float("nan")
    with pytest.raises(ValidationError, match=key):
        WakeupRecord.model_validate_json(json.dumps(data))


def test_cohort_score_does_not_silently_drop_unscored_losses():
    loss = WakeupRecord.model_validate(_record())
    with pytest.raises(ValueError):
        score_cohort_decisions([loss], [])


def test_bootstrap_rejects_loss_making_trace_while_evaluation_keeps_signed_score():
    loss = SimpleNamespace(net_return_pct=-2.0)
    take = SimpleNamespace(action="take", size_mult=1.0)
    assert wakeup_dspy_metric(loss, take) == -2.0
    assert not wakeup_dspy_metric(loss, take, trace=[])
    assert wakeup_dspy_metric(loss, SimpleNamespace(action="veto", size_mult=0.0), trace=[])


def test_embedded_demo_json_cannot_smuggle_shadowed_future_features():
    demo = VetoDemo(direction="short", signal_name="entry", action="veto", size_mult=0.0,
                    features_json='{"bars":{"future_close":9},"bars":{"close":5}}')
    assert json.loads(demo.features_json) == {"bars": {"close": 5}}
    assert "future_close" not in demo.features_json

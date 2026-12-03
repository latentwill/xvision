from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import dspy
import pytest

from xvision_dspy.compile import compile_cohort
from xvision_dspy.metric import parse_veto_decision, score_cohort_decisions
from xvision_dspy.schema import CompiledVetoArtifact, WakeupRecord


class _StaticJsonTestEngine:
    """DSPy 3.5 lm15 Engine returning deterministic ChatAdapter blocks."""

    def __init__(self) -> None:
        self.calls = 0

    def complete(self, request: dspy.lm15.Request) -> dspy.lm15.Response:
        self.calls += 1
        text = str(request.messages)
        if '"rsi_14": 62.0' in text:
            action, mult, rationale = "take", 1.0, "Favorable closed-bar RSI regime"
        else:
            action, mult, rationale = "veto", 0.0, "Weak regime filtered out"
        body = json.dumps({"action": action, "size_mult": mult, "rationale": rationale})
        return dspy.lm15.Response(
            id=None,
            model=request.model,
            message=dspy.lm15.Message.assistant(body),
            finish_reason="stop",
            usage=dspy.lm15.Usage(),
        )


class StaticJsonTestLM(dspy.BaseLM):
    """Test-only BaseLM backed by a deterministic in-process Engine."""

    def __init__(self) -> None:
        self._test_engine = _StaticJsonTestEngine()
        super().__init__(model="test/static-veto", engine=self._test_engine, cache=False)

    @property
    def calls(self) -> int:
        return self._test_engine.calls


def _make_record(ts: str, rsi: float, net_ret: float) -> dict[str, Any]:
    return {
        "strategy_id": "strat-test-01",
        "asset": "BTC/USD",
        "timestamp": ts,
        "direction": "long",
        "signal_name": "rsi_entry",
        "features": {
            "close": 50000.0,
            "rsi_14": rsi,
            "atr_pct_14": 1.4,
            "ema_21_dist_pct": 0.8 if rsi > 50 else -1.2,
        },
        "outcome": {
            "net_return_pct": net_ret,
            "gross_return_pct": net_ret + 0.1,
            "exit_reason": "take_profit" if net_ret > 0 else "stop_loss",
            "bars_held": 4,
            "won": net_ret > 0,
        },
    }


def test_wakeup_record_rejects_future_leak_keys() -> None:
    bad = _make_record("2025-01-01T00:00:00Z", 55.0, 1.2)
    bad["features"]["next_bar_open"] = 50100.0
    with pytest.raises(ValueError, match="next_bar_open"):
        WakeupRecord.model_validate(bad)

    bad_future = _make_record("2025-01-01T00:00:00Z", 55.0, 1.2)
    bad_future["features"]["future_high"] = 51000.0
    with pytest.raises(ValueError, match="future_"):
        WakeupRecord.model_validate(bad_future)


def test_metric_and_parse_bounds() -> None:
    assert parse_veto_decision("TAKE", 3.5, max_size_mult=1.0) == ("take", 1.0)
    assert parse_veto_decision("veto", 0.8) == ("veto", 0.0)
    assert parse_veto_decision("take", 0.01) == ("veto", 0.0)

    r_win = WakeupRecord.model_validate(_make_record("2025-01-01T00:00:00Z", 62.0, 2.0))
    r_loss = WakeupRecord.model_validate(_make_record("2025-01-01T01:00:00Z", 28.0, -1.5))
    baseline_score = score_cohort_decisions([r_win, r_loss], [("take", 1.0), ("take", 1.0)])
    veto_score = score_cohort_decisions([r_win, r_loss], [("take", 1.0), ("veto", 0.0)])
    assert veto_score > baseline_score


def test_compile_cohort_never_reads_holdout_and_produces_artifact(tmp_path: Path) -> None:
    cohort_dir = tmp_path / "cohort"
    cohort_dir.mkdir()
    train_rows = [
        _make_record("2025-01-01T00:00:00Z", 62.0, 1.8),
        _make_record("2025-01-02T00:00:00Z", 28.0, -1.4),
        _make_record("2025-01-03T00:00:00Z", 62.0, 1.5),
        _make_record("2025-01-04T00:00:00Z", 28.0, -1.1),
    ]
    val_rows = [
        _make_record("2025-02-01T00:00:00Z", 62.0, 2.1),
        _make_record("2025-02-02T00:00:00Z", 28.0, -1.6),
    ]
    (cohort_dir / "train.jsonl").write_text(
        "\n".join(json.dumps(r) for r in train_rows) + "\n",
        encoding="utf-8",
    )
    (cohort_dir / "val.jsonl").write_text(
        "\n".join(json.dumps(r) for r in val_rows) + "\n",
        encoding="utf-8",
    )
    # Poison holdout.jsonl with intentionally corrupt content: compile_cohort must NEVER read it!
    (cohort_dir / "holdout.jsonl").write_text("{CORRUPT_HOLDOUT_MUST_NOT_BE_READ\n", encoding="utf-8")

    out_path = tmp_path / "artifact.json"
    lm = StaticJsonTestLM()
    artifact = compile_cohort(
        cohort_dir=cohort_dir,
        out_path=out_path,
        model_name="test/static-veto",
        optimizer_name="bootstrap",
        lm=lm,
        max_demos=2,
    )
    assert out_path.exists()
    loaded = CompiledVetoArtifact.model_validate_json(out_path.read_text(encoding="utf-8"))
    assert loaded.strategy_id == "strat-test-01"
    assert loaded.train_count == 4
    assert loaded.val_count == 2
    assert artifact.instruction
    assert lm.calls > 0

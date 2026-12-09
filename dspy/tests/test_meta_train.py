from __future__ import annotations

from datetime import datetime, timedelta, timezone
import json
from pathlib import Path

import numpy as np
from onnxruntime import InferenceSession
import pytest

from xvision_dspy.meta_train import (
    DEFAULT_EMBARGO_HOURS,
    extract_feature_matrix,
    purged_walk_forward_splits,
    train_meta_model,
)
from xvision_dspy.schema import WakeupOutcome, WakeupRecord


def _make_synthetic_cohort(cohort_dir: Path, n_records: int = 120) -> list[WakeupRecord]:
    # Space records every 4 hours so 120 records span ~20 days (> 48h embargo per fold).
    t0 = datetime(2025, 1, 1, tzinfo=timezone.utc)
    records: list[WakeupRecord] = []
    for i in range(n_records):
        ts = t0 + timedelta(hours=4 * i)
        rsi = 25.0 + float((i * 13) % 55)
        ema_dist = -2.0 + float((i % 9) * 0.5)
        won = rsi < 52.0 and ema_dist > -0.5
        net_ret = 1.2 if won else -0.8
        rec = WakeupRecord(
            strategy_id="test_strat",
            asset="BTC/USD",
            timestamp=ts.isoformat(),
            direction="long" if i % 2 == 0 else "short",
            signal_name="ma_cross",
            features={
                "close": 50000.0 + float(i * 10),
                "rsi_14": rsi,
                "ema_21_dist_pct": ema_dist,
                "atr_pct_14": 1.4,
                "hour_utc": ts.hour,
            },
            outcome=WakeupOutcome(
                net_return_pct=net_ret,
                gross_return_pct=net_ret + 0.1,
                exit_reason="take_profit" if won else "stop_loss",
                bars_held=4,
                won=won,
            ),
        )
        records.append(rec)

    cohort_dir.mkdir(parents=True, exist_ok=True)
    split_idx = int(n_records * 0.75)
    (cohort_dir / "train.jsonl").write_text(
        "\n".join(r.model_dump_json() for r in records[:split_idx]) + "\n",
        encoding="utf-8",
    )
    (cohort_dir / "val.jsonl").write_text(
        "\n".join(r.model_dump_json() for r in records[split_idx:]) + "\n",
        encoding="utf-8",
    )
    return records


def test_purged_walk_forward_enforces_48h_embargo():
    t0 = 1_700_000_000.0
    timestamps = [t0 + i * 4 * 3600.0 for i in range(180)]
    holds = [2 * 3600.0] * len(timestamps)
    splits = purged_walk_forward_splits(
        timestamps_sec=timestamps,
        n_splits=5,
        embargo_hours=DEFAULT_EMBARGO_HOURS,
        hold_durations_sec=holds,
    )
    assert len(splits) == 5
    for tr, va in splits:
        max_tr = max(timestamps[i] for i in tr)
        min_va = min(timestamps[i] for i in va)
        assert min_va - max_tr >= 48.0 * 3600.0
        for i in tr:
            assert timestamps[i] + holds[i] <= min_va


def test_extract_feature_matrix_rejects_leakage_keys():
    rec = WakeupRecord.model_construct(
        strategy_id="s",
        asset="BTC/USD",
        timestamp="2025-01-01T00:00:00+00:00",
        direction="long",
        signal_name="ma",
        features={"close": 100.0, "future_ret": 5.0},
        outcome=WakeupOutcome(
            net_return_pct=1.0,
            gross_return_pct=1.1,
            exit_reason="tp",
            bars_held=1,
            won=True,
        ),
    )
    with pytest.raises(ValueError, match="causal feature violation"):
        extract_feature_matrix([rec])


@pytest.mark.parametrize("backend", ["lightgbm", "xgboost"])
def test_train_meta_model_exports_valid_onnx(tmp_path: Path, backend: str):
    cohort_dir = tmp_path / "cohort"
    _make_synthetic_cohort(cohort_dir, n_records=150)
    out_onnx = tmp_path / f"meta_{backend}.onnx"

    res = train_meta_model(
        cohort_dir=cohort_dir,
        out_path=out_onnx,
        backend=backend,  # type: ignore[arg-type]
        embargo_hours=48.0,
        n_splits=4,
    )

    assert res.model_path.is_file()
    assert res.meta_path.is_file()
    meta = json.loads(res.meta_path.read_text(encoding="utf-8"))
    assert meta["embargo_hours"] == 48.0
    assert meta["model_type"] == backend
    assert "direction_long" in meta["feature_names"]
    assert "rsi_14" in meta["feature_names"]

    sess = InferenceSession(str(res.model_path), providers=["CPUExecutionProvider"])
    input_name = sess.get_inputs()[0].name
    sample = np.zeros((3, len(meta["feature_names"])), dtype=np.float32)
    outputs = sess.run(None, {input_name: sample})
    probs = np.asarray(outputs[1], dtype=np.float32)
    assert probs.shape == (3, 2)
    assert np.all((probs >= 0.0) & (probs <= 1.0))

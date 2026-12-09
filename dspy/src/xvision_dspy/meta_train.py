"""Tabular meta-labeling trainer with Purged Walk-Forward CV (48h embargo) and ONNX export.

Implements Marcos López de Prado's Meta-Labeling architecture for Stage-B
mechanistic wakeup filtering:
- Stage A (Rust mechanistic filter) chooses direction (Long / Short).
- Stage B (LightGBM / XGBoost exported to ONNX for <1ms Rust `ort` inference)
  predicts calibrated P(win) in [0, 1] from strictly causal closed-bar features.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime, timezone
import json
import math
from pathlib import Path
import sys
from typing import Any, Literal

import numpy as np
from onnxruntime import InferenceSession
from onnxmltools import convert_lightgbm, convert_xgboost
from onnxmltools.convert.common.data_types import FloatTensorType
from sklearn.metrics import brier_score_loss, roc_auc_score

from .compile import load_cohort_jsonl
from .schema import WakeupRecord, validate_causal_features

DEFAULT_EMBARGO_HOURS = 48.0


@dataclass(frozen=True)
class MetaTrainResult:
    model_path: Path
    meta_path: Path
    strategy_id: str
    model_type: str
    feature_names: list[str]
    embargo_hours: float
    n_splits: int
    train_count: int
    oof_count: int
    oof_auc: float | None
    oof_brier: float | None
    recommended_threshold: float
    trained_at: str


def _parse_iso_ts_sec(raw: str) -> float:
    normalized = raw.strip()
    if normalized.endswith("Z"):
        normalized = normalized[:-1] + "+00:00"
    dt = datetime.fromisoformat(normalized)
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=timezone.utc)
    return dt.timestamp()


def purged_walk_forward_splits(
    timestamps_sec: list[float],
    n_splits: int = 5,
    embargo_hours: float = DEFAULT_EMBARGO_HOURS,
    hold_durations_sec: list[float] | None = None,
    min_train: int = 10,
    min_val: int = 5,
) -> list[tuple[list[int], list[int]]]:
    """Chronological Purged Walk-Forward CV splits with an embargo gap.

    For each fold k in 1..n_splits:
      - validation block = chronological chunk k
      - training pool = chronological chunks 0..k
      - purge any training sample whose holding period overlaps [val_start, val_end]
      - embargo any training sample within `embargo_hours` before `val_start`
    """
    n = len(timestamps_sec)
    if n_splits < 2:
        raise ValueError(f"n_splits must be >= 2, got {n_splits}")
    if embargo_hours < 0:
        raise ValueError(f"embargo_hours must be >= 0, got {embargo_hours}")
    if hold_durations_sec is not None and len(hold_durations_sec) != n:
        raise ValueError("hold_durations_sec length must match timestamps_sec")

    order = sorted(range(n), key=lambda i: timestamps_sec[i])
    n_blocks = n_splits + 1
    if n < n_blocks * min_val:
        raise ValueError(
            f"insufficient samples ({n}) for {n_splits} walk-forward folds (need >= {n_blocks * min_val})"
        )

    blocks: list[list[int]] = []
    for b in range(n_blocks):
        start = (b * n) // n_blocks
        end = ((b + 1) * n) // n_blocks
        blocks.append(order[start:end])

    embargo_sec = embargo_hours * 3600.0
    splits: list[tuple[list[int], list[int]]] = []
    for k in range(1, n_blocks):
        val_idx = blocks[k]
        if len(val_idx) < min_val:
            raise ValueError(f"fold {k} has {len(val_idx)} validation samples (< {min_val})")
        val_start = min(timestamps_sec[i] for i in val_idx)
        cutoff = val_start - embargo_sec

        train_idx: list[int] = []
        for prev_b in range(k):
            for idx in blocks[prev_b]:
                ts = timestamps_sec[idx]
                if ts > cutoff:
                    continue
                if hold_durations_sec is not None and (ts + max(0.0, hold_durations_sec[idx])) > val_start:
                    continue
                train_idx.append(idx)

        if len(train_idx) < min_train:
            raise ValueError(
                f"fold {k} has only {len(train_idx)} training samples after {embargo_hours:.1f}h "
                f"embargo & purging (need >= {min_train})"
            )
        splits.append((train_idx, val_idx))

    return splits


def extract_feature_matrix(
    records: list[WakeupRecord],
    feature_names: list[str] | None = None,
) -> tuple[np.ndarray, np.ndarray, list[str]]:
    """Build deterministic causal float32 matrix X and binary label vector y."""
    if not records:
        raise ValueError("cannot extract features from 0 records")

    for rec in records:
        validate_causal_features(rec.features)

    if feature_names is None:
        numeric_keys: set[str] = set()
        for rec in records:
            for key, val in rec.features.items():
                if isinstance(val, (int, float, bool)) and not isinstance(val, bool):
                    if math.isfinite(float(val)):
                        numeric_keys.add(key)
                elif isinstance(val, bool):
                    numeric_keys.add(key)
        feature_names = ["direction_long"] + sorted(numeric_keys)

    n = len(records)
    d = len(feature_names)
    X = np.full((n, d), np.nan, dtype=np.float32)
    y = np.zeros(n, dtype=np.int64)

    for row_idx, rec in enumerate(records):
        y[row_idx] = 1 if (rec.outcome.won or rec.outcome.net_return_pct > 0.0) else 0
        for col_idx, name in enumerate(feature_names):
            if name == "direction_long":
                X[row_idx, col_idx] = 1.0 if rec.direction == "long" else 0.0
                continue
            raw = rec.features.get(name)
            if raw is None and name.startswith("filter_"):
                raw = rec.features.get(name[len("filter_") :])
            if isinstance(raw, bool):
                X[row_idx, col_idx] = 1.0 if raw else 0.0
            elif isinstance(raw, (int, float)):
                fval = float(raw)
                if math.isfinite(fval):
                    X[row_idx, col_idx] = np.float32(fval)

    return X, y, feature_names


def _make_estimator(backend: Literal["lightgbm", "xgboost"], n_samples: int, seed: int) -> Any:
    if backend == "lightgbm":
        from lightgbm import LGBMClassifier

        return LGBMClassifier(
            n_estimators=min(120, max(25, n_samples // 3)),
            learning_rate=0.05,
            num_leaves=15,
            max_depth=4,
            min_child_samples=max(5, min(20, n_samples // 15)),
            subsample=0.8,
            colsample_bytree=0.8,
            random_state=seed,
            verbose=-1,
        )
    if backend == "xgboost":
        from xgboost import XGBClassifier

        return XGBClassifier(
            n_estimators=min(120, max(25, n_samples // 3)),
            learning_rate=0.05,
            max_depth=4,
            min_child_weight=3,
            subsample=0.8,
            colsample_bytree=0.8,
            eval_metric="logloss",
            random_state=seed,
            n_jobs=1,
        )
    raise ValueError(f"unsupported backend '{backend}'; choose lightgbm|xgboost")


def _export_to_onnx(
    model: Any,
    backend: Literal["lightgbm", "xgboost"],
    n_features: int,
    out_path: Path,
) -> None:
    initial_types = [("float_input", FloatTensorType([None, n_features]))]
    if backend == "lightgbm":
        onnx_model = convert_lightgbm(
            model,
            initial_types=initial_types,
            target_opset=15,
            zipmap=False,
        )
    else:
        onnx_model = convert_xgboost(
            model,
            initial_types=initial_types,
            target_opset=15,
        )
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(onnx_model.SerializeToString())


def _verify_onnx_inference(onnx_path: Path, sample_row: np.ndarray) -> float:
    sess = InferenceSession(str(onnx_path), providers=["CPUExecutionProvider"])
    input_name = sess.get_inputs()[0].name
    outputs = sess.run(None, {input_name: sample_row.reshape(1, -1).astype(np.float32)})
    if len(outputs) < 2:
        probs = np.asarray(outputs[0], dtype=np.float32)
    else:
        probs = np.asarray(outputs[1], dtype=np.float32)
    if probs.ndim == 2 and probs.shape[1] >= 2:
        p_win = float(probs[0, 1])
    else:
        p_win = float(probs.reshape(-1)[0])
    if not (0.0 <= p_win <= 1.0) or not math.isfinite(p_win):
        raise RuntimeError(f"ONNX verification failed: invalid probability {p_win}")
    return p_win


def _select_threshold(oof_probs: np.ndarray, oof_returns: np.ndarray) -> float:
    best_thr = 0.52
    best_score = -float("inf")
    for thr in [0.50, 0.52, 0.54, 0.56, 0.58, 0.60, 0.64]:
        mask = oof_probs >= thr
        taken = int(np.sum(mask))
        if taken < 3:
            continue
        selected = oof_returns[mask]
        score = float(np.mean(selected)) * math.sqrt(taken)
        if score > best_score:
            best_score = score
            best_thr = thr
    return best_thr


def train_meta_model(
    cohort_dir: Path,
    out_path: Path,
    backend: Literal["lightgbm", "xgboost"] = "lightgbm",
    embargo_hours: float = DEFAULT_EMBARGO_HOURS,
    n_splits: int = 5,
    cadence_minutes: float | None = None,
    seed: int = 42,
) -> MetaTrainResult:
    """Train a LightGBM/XGBoost meta-labeling model using Purged Walk-Forward CV."""
    train_path = cohort_dir / "train.jsonl"
    val_path = cohort_dir / "val.jsonl"
    records = load_cohort_jsonl(train_path)
    if val_path.exists():
        records.extend(load_cohort_jsonl(val_path))
    if not records:
        raise ValueError(f"no wakeup records found in {cohort_dir}")

    strategy_id = records[0].strategy_id
    for rec in records:
        if rec.strategy_id != strategy_id:
            raise ValueError(
                f"mixed strategy_id in {cohort_dir}: expected '{strategy_id}', got '{rec.strategy_id}'"
            )

    if cadence_minutes is None:
        manifest_path = cohort_dir / "manifest.json"
        if manifest_path.is_file():
            try:
                manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
                cadence_minutes = float(manifest.get("cadence_minutes") or 5.0)
            except Exception:
                cadence_minutes = 5.0
        else:
            cadence_minutes = 5.0

    # Sort chronologically before feature extraction & CV splitting.
    records = sorted(records, key=lambda r: _parse_iso_ts_sec(r.timestamp))
    timestamps_sec = [_parse_iso_ts_sec(r.timestamp) for r in records]
    hold_durations_sec = [float(r.outcome.bars_held) * cadence_minutes * 60.0 for r in records]

    X, y, feature_names = extract_feature_matrix(records)
    returns = np.array([r.outcome.net_return_pct for r in records], dtype=np.float64)

    splits = purged_walk_forward_splits(
        timestamps_sec=timestamps_sec,
        n_splits=n_splits,
        embargo_hours=embargo_hours,
        hold_durations_sec=hold_durations_sec,
    )

    oof_indices: list[int] = []
    oof_probs_list: list[float] = []
    for train_idx, val_idx in splits:
        y_tr = y[train_idx]
        if len(set(y_tr.tolist())) < 2:
            # Degenerate single-class fold: emit base rate without failing CV.
            base_rate = float(np.mean(y_tr))
            oof_indices.extend(val_idx)
            oof_probs_list.extend([base_rate] * len(val_idx))
            continue
        est = _make_estimator(backend, len(train_idx), seed)
        est.fit(X[train_idx], y_tr)
        probs = est.predict_proba(X[val_idx])[:, 1]
        oof_indices.extend(val_idx)
        oof_probs_list.extend(float(p) for p in probs)

    oof_y = y[oof_indices]
    oof_probs = np.array(oof_probs_list, dtype=np.float64)
    oof_returns = returns[oof_indices]

    oof_auc: float | None = None
    if len(set(oof_y.tolist())) >= 2:
        oof_auc = round(float(roc_auc_score(oof_y, oof_probs)), 6)
    oof_brier = round(float(brier_score_loss(oof_y, oof_probs)), 6) if len(oof_y) > 0 else None
    recommended_threshold = _select_threshold(oof_probs, oof_returns)

    if len(set(y.tolist())) < 2:
        raise ValueError(
            "full cohort has only a single outcome class; cannot train binary meta-labeling classifier"
        )
    final_est = _make_estimator(backend, len(records), seed)
    final_est.fit(X, y)

    _export_to_onnx(final_est, backend, X.shape[1], out_path)
    _verify_onnx_inference(out_path, X[0])

    trained_at = datetime.now(timezone.utc).isoformat()
    meta_path = Path(f"{out_path}.meta.json")
    meta_payload = {
        "schema_version": 1,
        "strategy_id": strategy_id,
        "model_type": backend,
        "feature_names": feature_names,
        "embargo_hours": embargo_hours,
        "n_splits": n_splits,
        "oof_auc": oof_auc,
        "oof_brier": oof_brier,
        "recommended_threshold": recommended_threshold,
        "train_count": len(records),
        "oof_count": len(oof_indices),
        "trained_at": trained_at,
    }
    meta_path.write_text(json.dumps(meta_payload, indent=2) + "\n", encoding="utf-8")

    return MetaTrainResult(
        model_path=out_path,
        meta_path=meta_path,
        strategy_id=strategy_id,
        model_type=backend,
        feature_names=feature_names,
        embargo_hours=embargo_hours,
        n_splits=n_splits,
        train_count=len(records),
        oof_count=len(oof_indices),
        oof_auc=oof_auc,
        oof_brier=oof_brier,
        recommended_threshold=recommended_threshold,
        trained_at=trained_at,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="xvision_dspy.meta_train",
        description="Train tabular meta-labeling model (LightGBM/XGBoost -> ONNX) with Purged Walk-Forward CV",
    )
    parser.add_argument("--cohort-dir", type=Path, required=True, help="Directory with train.jsonl (& optional val.jsonl)")
    parser.add_argument("--out", type=Path, required=True, help="Output .onnx model file path")
    parser.add_argument(
        "--backend",
        default="lightgbm",
        choices=["lightgbm", "xgboost"],
        help="Tabular GBDT backend (default: lightgbm)",
    )
    parser.add_argument(
        "--embargo-hours",
        type=float,
        default=DEFAULT_EMBARGO_HOURS,
        help="Purged walk-forward embargo gap in hours (default: 48.0)",
    )
    parser.add_argument("--splits", type=int, default=5, help="Number of walk-forward folds (default: 5)")
    parser.add_argument("--cadence-minutes", type=float, default=None, help="Bar cadence in minutes")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--json", action="store_true", help="Emit summary as JSON")
    args = parser.parse_args(argv)

    try:
        res = train_meta_model(
            cohort_dir=args.cohort_dir,
            out_path=args.out,
            backend=args.backend,
            embargo_hours=args.embargo_hours,
            n_splits=args.splits,
            cadence_minutes=args.cadence_minutes,
            seed=args.seed,
        )
    except (OSError, ValueError, RuntimeError) as exc:
        print(f"{parser.prog}: {exc}", file=sys.stderr)
        return 1

    payload = {
        "model_path": str(res.model_path),
        "meta_path": str(res.meta_path),
        "strategy_id": res.strategy_id,
        "model_type": res.model_type,
        "features": len(res.feature_names),
        "embargo_hours": res.embargo_hours,
        "n_splits": res.n_splits,
        "train_count": res.train_count,
        "oof_count": res.oof_count,
        "oof_auc": res.oof_auc,
        "oof_brier": res.oof_brier,
        "recommended_threshold": res.recommended_threshold,
        "trained_at": res.trained_at,
    }
    if args.json:
        print(json.dumps(payload))
    else:
        print(json.dumps(payload, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())

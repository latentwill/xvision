from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import sys
from typing import Any

import dspy
from pydantic import ValidationError

from .metric import evaluate_module_on_records, parse_veto_decision, wakeup_dspy_metric
from .schema import CompiledVetoArtifact, VetoDemo, WakeupRecord


class VetoSignature(dspy.Signature):
    """Decide whether to TAKE or VETO a causal mechanistic trade entry signal.

    Base the decision strictly on the provided closed-bar indicators and causal context.
    Return action ('take' or 'veto'), position size_mult in [0.0, 1.0], and a concise rationale.
    """

    direction: str = dspy.InputField(desc="Entry direction ('long' or 'short')")
    signal_name: str = dspy.InputField(desc="Mechanistic signal identifier")
    features_json: str = dspy.InputField(desc="JSON object of closed-bar causal market features")
    action: str = dspy.OutputField(desc="Either 'take' or 'veto'")
    size_mult: float = dspy.OutputField(desc="Position size multiplier in [0.0, 1.0]")
    rationale: str = dspy.OutputField(desc="Brief causal justification referencing feature values")


class VetoModule(dspy.Module):
    def __init__(self) -> None:
        super().__init__()
        self.predict = dspy.Predict(VetoSignature)

    def forward(self, direction: str, signal_name: str, features_json: str) -> dspy.Prediction:
        return self.predict(
            direction=direction,
            signal_name=signal_name,
            features_json=features_json,
        )


def load_cohort_jsonl(path: Path, limit: int | None = None) -> list[WakeupRecord]:
    if limit is not None and limit < 1:
        raise ValueError(f"record limit for {path.name} must be positive")
    if not path.exists():
        raise FileNotFoundError(f"cohort file not found: {path}")
    records: list[WakeupRecord] = []
    with path.open("r", encoding="utf-8") as fh:
        for line_no, raw in enumerate(fh, start=1):
            stripped = raw.strip()
            if not stripped:
                continue
            try:
                records.append(WakeupRecord.model_validate_json(stripped))
            except ValidationError as exc:
                raise ValueError(f"{path}:{line_no}: invalid WakeupRecord: {exc}") from exc
            if limit is not None and len(records) >= limit:
                break
    return records


def _to_dspy_examples(records: list[WakeupRecord]) -> list[dspy.Example]:
    examples: list[dspy.Example] = []
    for rec in records:
        ex = dspy.Example(
            direction=rec.direction,
            signal_name=rec.signal_name,
            features_json=json.dumps(rec.features, sort_keys=True),
            net_return_pct=rec.outcome.net_return_pct,
            action="take" if rec.outcome.net_return_pct > 0.0 else "veto",
            size_mult=1.0 if rec.outcome.net_return_pct > 0.0 else 0.0,
            # The outcome supervises the label, not the rationale in a runtime demo.
            rationale="",
        ).with_inputs("direction", "signal_name", "features_json")
        examples.append(ex)
    return examples


def _extract_demos(program: VetoModule) -> list[VetoDemo]:
    raw_demos = program.predict.demos
    out: list[VetoDemo] = []
    for d in raw_demos:
        action, mult = parse_veto_decision(
            getattr(d, "action", "take"),
            getattr(d, "size_mult", 1.0),
        )
        out.append(
            VetoDemo(
                direction=d.direction,
                signal_name=d.signal_name,
                features_json=d.features_json,
                action=action,
                size_mult=mult,
                rationale=str(getattr(d, "rationale", "")),
            )
        )
    return out


def _extract_instruction(program: Any) -> str:
    predict = getattr(program, "predict", program)
    sig = getattr(predict, "signature", None)
    instr = getattr(sig, "instructions", None) or VetoSignature.__doc__ or ""
    return str(instr).strip()


def _gepa_compatible_metric(
    gold: dspy.Example,
    pred: Any,
    trace: Any = None,
    pred_name: str | None = None,
    pred_trace: Any = None,
) -> Any:
    # GEPA always expects the graded reward, even when it supplies a trace.
    score = wakeup_dspy_metric(gold, pred)
    if pred_name is None:
        return score
    net = float(getattr(gold, "net_return_pct", 0.0))
    feedback = (
        f"Outcome was net_return_pct={net:+.3f}%. Score={score:+.3f}. "
        + ("Trade was profitable; taking with size>0 is rewarded." if net > 0 else "Trade lost; vetoing is rewarded.")
    )
    return dspy.Prediction(score=score, feedback=feedback)


def compile_cohort(
    cohort_dir: Path,
    out_path: Path,
    model_name: str,
    optimizer_name: str = "bootstrap",
    lm: Any | None = None,
    api_base: str | None = None,
    api_key_env: str | None = None,
    max_demos: int = 4,
    max_train: int = 64,
    max_val: int = 64,
) -> CompiledVetoArtifact:
    opt_key = optimizer_name.strip().lower()
    if opt_key not in {"bootstrap", "miprov2", "gepa"}:
        raise ValueError(f"unsupported optimizer '{optimizer_name}'; choose bootstrap|miprov2|gepa")
    # The Rust veto slot includes at most six demos in its prompt.
    if not 0 <= max_demos <= 6:
        raise ValueError("max_demos must be between 0 and 6")
    # Strict split invariant: ONLY load train.jsonl and val.jsonl. Never read holdout.jsonl.
    train_records = load_cohort_jsonl(cohort_dir / "train.jsonl", limit=max_train)
    val_records = load_cohort_jsonl(cohort_dir / "val.jsonl", limit=max_val)
    if not train_records:
        raise ValueError(f"train.jsonl in {cohort_dir} has 0 wakeup records")
    if not val_records:
        raise ValueError(f"val.jsonl in {cohort_dir} has 0 wakeup records")
    strategy_id = train_records[0].strategy_id
    for split, records in (("train", train_records), ("val", val_records)):
        for record in records:
            if record.strategy_id != strategy_id:
                raise ValueError(
                    f"{split}.jsonl contains strategy '{record.strategy_id}'; expected '{strategy_id}'"
                )

    if lm is None:
        lm_kwargs: dict[str, Any] = {"temperature": 0.0}
        if api_base:
            lm_kwargs["api_base"] = api_base
        if api_key_env:
            key = os.environ.get(api_key_env, "")
            if not key:
                raise RuntimeError(f"required API key env var '{api_key_env}' is unset/empty")
            lm_kwargs["api_key"] = key
        lm = dspy.LM(model_name, **lm_kwargs)

    baseline = VetoModule()
    with dspy.context(lm=lm):
        baseline_val_score = evaluate_module_on_records(baseline, val_records)
        trainset = _to_dspy_examples(train_records)

        if opt_key == "bootstrap":
            teleprompter = dspy.BootstrapFewShot(
                metric=wakeup_dspy_metric,
                max_bootstrapped_demos=max_demos,
                max_labeled_demos=max_demos,
            )
            compiled = teleprompter.compile(VetoModule(), trainset=trainset)
        elif opt_key == "miprov2":
            valset = _to_dspy_examples(val_records)
            teleprompter = dspy.MIPROv2(
                metric=wakeup_dspy_metric,
                auto="light",
                max_bootstrapped_demos=max_demos,
                max_labeled_demos=max_demos,
            )
            compiled = teleprompter.compile(
                VetoModule(),
                trainset=trainset,
                valset=valset,
                requires_permission_to_run=False,
            )
        else:  # gepa
            gepa_cls = getattr(dspy, "GEPA", None)
            if gepa_cls is None:
                raise RuntimeError("installed dspy version does not expose dspy.GEPA")
            teleprompter = gepa_cls(
                metric=_gepa_compatible_metric,
                auto="light",
                reflection_lm=lm,
                track_stats=False,
            )
            valset = _to_dspy_examples(val_records)
            compiled = teleprompter.compile(
                VetoModule(),
                trainset=trainset,
                valset=valset,
            )

        # Score exactly the demo subset we can export to the runtime slot.
        if len(compiled.predict.demos) > max_demos:
            compiled.predict.demos = compiled.predict.demos[:max_demos]
        train_score = evaluate_module_on_records(compiled, train_records)
        val_score = evaluate_module_on_records(compiled, val_records)

    feature_keys = sorted({k for r in train_records for k in r.features.keys()})
    artifact = CompiledVetoArtifact(
        schema_version=1,
        strategy_id=strategy_id,
        optimizer=opt_key,
        model=model_name,
        instruction=_extract_instruction(compiled),
        demos=_extract_demos(compiled),
        train_score=round(train_score, 6),
        val_score=round(val_score, 6),
        baseline_val_score=round(baseline_val_score, 6),
        train_count=len(train_records),
        val_count=len(val_records),
        compiled_at=datetime.now(timezone.utc).isoformat(),
        feature_keys=feature_keys,
    )
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(artifact.model_dump_json(indent=2) + "\n", encoding="utf-8")
    return artifact


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="xvision_dspy.compile",
        description="Compile a causal Stage-B DSPy veto/sizing module from train+val wakeup cohorts",
    )
    parser.add_argument("--cohort-dir", type=Path, required=True, help="Directory with train.jsonl & val.jsonl")
    parser.add_argument("--out", type=Path, required=True, help="Output CompiledVetoArtifact JSON path")
    parser.add_argument("--model", required=True, help="LiteLLM model string (e.g. gemini/gemini-2.5-flash)")
    parser.add_argument(
        "--optimizer",
        default="bootstrap",
        choices=["bootstrap", "miprov2", "gepa"],
        help="DSPy optimizer backend (default: bootstrap)",
    )
    parser.add_argument("--api-base", default=None, help="Optional custom OpenAI-compat API base URL")
    parser.add_argument("--api-key-env", default=None, help="Optional env var name holding provider API key")
    parser.add_argument("--max-demos", type=int, default=4)
    parser.add_argument("--max-train", type=int, default=64)
    parser.add_argument("--max-val", type=int, default=64)
    args = parser.parse_args(argv)

    try:
        artifact = compile_cohort(
            cohort_dir=args.cohort_dir,
            out_path=args.out,
            model_name=args.model,
            optimizer_name=args.optimizer,
            api_base=args.api_base,
            api_key_env=args.api_key_env,
            max_demos=args.max_demos,
            max_train=args.max_train,
            max_val=args.max_val,
        )
    except (OSError, ValueError, RuntimeError) as exc:
        print(f"{parser.prog}: {exc}", file=sys.stderr)
        return 1
    print(
        json.dumps(
            {
                "artifact": str(args.out),
                "strategy_id": artifact.strategy_id,
                "optimizer": artifact.optimizer,
                "train_count": artifact.train_count,
                "val_count": artifact.val_count,
                "baseline_val_score": artifact.baseline_val_score,
                "val_score": artifact.val_score,
                "demos": len(artifact.demos),
            }
        )
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())

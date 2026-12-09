#!/usr/bin/env python3
"""v2.2 Multi-Modal Dataset Factory orchestrator.

Combines:
  1. Coupled Strategy-Policy Synthesis SFT (`coupled_policy_sft.py`)
  2. Refreshed Dec 9 + v2.2 CLI/API/MCP multi-turn traces (`harvest_cli_v22.py`)
  3. Optional ingested Rust-exported tracks:
     - Dual-track boundary wakeups (`boundary_train.jsonl` / `boundary_val.jsonl`)
     - Regime-Lag & Boundary records (`regime_lag.jsonl`)
     - MAP-Elites + Multi-Lens Judge DPO/PRM pairs (`dpo_pairs.jsonl`)
"""
from __future__ import annotations

import argparse
import json
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
SCRIPT_DIR = Path(__file__).resolve().parent
V1_DIR = ROOT / "scripts" / "xvn_dataset"
for p in (str(SCRIPT_DIR), str(V1_DIR)):
    if p not in sys.path:
        sys.path.insert(0, p)

from common import (  # noqa: E402
    SUBMIT_DECISION_TOOL,
    contains_retired_pattern,
    find_secret_hits,
    sanitize_messages,
    validate_no_causal_leakage,
)
from coupled_policy_sft import generate_coupled_policy_sft_rows  # noqa: E402
from harvest_cli_v22 import CLI_SNAPSHOT_PATH, generate_cli_v22_sft_rows  # noqa: E402


def load_config(path: Path | None = None) -> dict[str, Any]:
    cfg_path = path or (SCRIPT_DIR / "config_v22.json")
    return json.loads(cfg_path.read_text(encoding="utf-8"))


def _read_jsonl(path: Path) -> list[dict[str, Any]]:
    if not path.is_file():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def _write_jsonl(path: Path, rows: list[dict[str, Any]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as fh:
        for row in rows:
            fh.write(json.dumps(row, ensure_ascii=False) + "\n")


def convert_boundary_wakeups(
    wakeups_dir: Path,
    llm_client: Any | None = None,
) -> list[dict[str, Any]]:
    """Convert dual-track `boundary_*.jsonl` wakeups into Qwen4 Stage-B boundary SFT/STaR rows."""
    out: list[dict[str, Any]] = []
    for split_name in ("boundary_train.jsonl", "boundary_val.jsonl", "boundary_holdout.jsonl"):
        src = wakeups_dir / split_name
        for idx, rec in enumerate(_read_jsonl(src)):
            features = rec.get("features") or {}
            validate_no_causal_leakage(features)
            outcome = rec.get("outcome") or {}
            won = bool(outcome.get("won", False))
            action = "take" if won else "veto"
            size_mult = 0.75 if won else 0.0
            reason = rec.get("boundary_reason") or "boundary_wakeup"
            p_win = rec.get("onnx_p_win")
            user_msg = (
                f"Evaluate Stage-B boundary wakeup for `{rec.get('strategy_id')}` on `{rec.get('asset')}` "
                f"at {rec.get('timestamp')} (direction={rec.get('direction')}, signal={rec.get('signal_name')}, "
                f"boundary_reason={reason}, onnx_p_win={p_win}).\n"
                f"Causal Features: {json.dumps(features, sort_keys=True)}"
            )
            thinking = (
                f"Boundary case ({reason}): ONNX p_win={p_win}; causal regime={features.get('regime_active')}, "
                f"adx={features.get('regime_adx')}, vol_pct={features.get('regime_realized_vol_percentile')}."
            )
            if llm_client is not None:
                prompt = (
                    f"{user_msg}\nTarget Stage-B label: action={action}, size_mult={size_mult}.\n"
                    "Write a concise <=50-word causal reasoning trace justifying this Stage-B boundary decision."
                )
                distilled = (llm_client.complete(sample_id=f"v22_bw:{split_name}:{idx}", prompt=prompt) or "").strip()
                if distilled:
                    thinking = distilled[:400]

            row = {
                "id": f"v22:boundary:{split_name}:{idx:05d}",
                "track": "boundary_wakeup_sft",
                "split": split_name.replace("boundary_", "").replace(".jsonl", ""),
                "source": "wakeup_cohort_dual_track",
                "tools": [SUBMIT_DECISION_TOOL],
                "messages": sanitize_messages(
                    [
                        {
                            "role": "system",
                            "content": "You are an Xvision Stage-B Boundary Reasoner evaluating ambiguous ONNX meta-labeling wakeups.",
                        },
                        {"role": "user", "content": user_msg},
                        {
                            "role": "assistant",
                            "reasoning_content": thinking,
                            "content": json.dumps(
                                {
                                    "action": action,
                                    "size_mult": size_mult,
                                    "boundary_reason": reason,
                                }
                            ),
                        },
                    ]
                ),
            }
            out.append(row)
    return out


def convert_regime_lag_records(
    regime_lag_jsonl: Path,
    llm_client: Any | None = None,
) -> list[dict[str, Any]]:
    """Convert Rust-exported `regime_lag.jsonl` into Regime-Boundary Critic SFT rows."""
    out: list[dict[str, Any]] = []
    for idx, rec in enumerate(_read_jsonl(regime_lag_jsonl)):
        causal_features = rec.get("causal_features") or {}
        validate_no_causal_leakage(causal_features)
        lag_kind = rec.get("lag_kind", "aligned")
        action = rec.get("recommended_action", "confirm_router")
        predicted = rec.get("predicted_regime", "chop")
        hindsight = rec.get("hindsight") or {}
        target_regime = hindsight.get("hindsight_regime", predicted)

        thinking = (
            f"Router reported `{predicted}` (dwell={rec.get('dwell_bars')}); "
            f"causal features show adx={causal_features.get('regime_adx')}, "
            f"dd={causal_features.get('regime_drawdown_from_peak_pct')}%, "
            f"vol_pct={causal_features.get('regime_realized_vol_percentile')}. "
            f"Classification={lag_kind} -> {action} (target_regime={target_regime})."
        )
        if llm_client is not None and rec.get("distill_prompt"):
            distilled = (llm_client.complete(sample_id=f"v22_rl:{idx}", prompt=str(rec["distill_prompt"])) or "").strip()
            if distilled:
                thinking = distilled[:500]

        user_msg = (
            f"Asset: {rec.get('asset')} | Timestamp: {rec.get('timestamp')} | Close: {rec.get('close')}\n"
            f"Deterministic Router: {predicted} (raw={rec.get('raw_regime')}, dwell={rec.get('dwell_bars')} bars)\n"
            f"Causal Telemetry: {json.dumps(causal_features, sort_keys=True)}\n"
            "Decide whether to confirm the router, trigger preemptive_crash_bypass, or adjust thresholds."
        )
        out.append(
            {
                "id": f"v22:regime_lag:{idx:05d}",
                "track": "regime_boundary_critic_sft",
                "lag_kind": lag_kind,
                "source": "regime_lag_dataset_rs",
                "messages": sanitize_messages(
                    [
                        {
                            "role": "system",
                            "content": "You are an Xvision Regime-Boundary Critic detecting structural regime shifts where dwell hysteresis lags.",
                        },
                        {"role": "user", "content": user_msg},
                        {
                            "role": "assistant",
                            "reasoning_content": thinking,
                            "content": json.dumps(
                                {
                                    "recommended_action": action,
                                    "target_regime": target_regime,
                                    "lag_kind": lag_kind,
                                }
                            ),
                        },
                    ]
                ),
            }
        )
    return out


def convert_dpo_pairs(dpo_dir: Path) -> list[dict[str, Any]]:
    """Convert Rust-exported `dpo_pairs.jsonl` into Qwen4 DPO/PRM training rows."""
    out: list[dict[str, Any]] = []
    for rec in _read_jsonl(dpo_dir / "dpo_pairs.jsonl"):
        blob = json.dumps(rec, ensure_ascii=False)
        if find_secret_hits(blob) or contains_retired_pattern(blob):
            continue
        out.append(
            {
                "id": f"v22:dpo:{rec.get('pair_id')}",
                "track": "meta_mutator_dpo_prm",
                "source": rec.get("source"),
                "judge_mismatch": bool(rec.get("judge_mismatch", False)),
                "map_elites_cell": rec.get("map_elites_cell"),
                "prompt": [{"role": "user", "content": rec.get("prompt", "")}],
                "chosen": [{"role": "assistant", "content": rec.get("chosen_response", "")}],
                "rejected": [{"role": "assistant", "content": rec.get("rejected_response", "")}],
                "prm_steps": rec.get("prm_steps", []),
            }
        )
    return out


def check_only(cfg: dict[str, Any]) -> dict[str, Any]:
    coupled_sample = generate_coupled_policy_sft_rows(4)
    cli_sample = generate_cli_v22_sft_rows(6)
    return {
        "ok": True,
        "experiment": cfg.get("experiment"),
        "cli_snapshot_exists": CLI_SNAPSHOT_PATH.is_file(),
        "coupled_sample_count": len(coupled_sample),
        "cli_sample_count": len(cli_sample),
        "regimes_covered": sorted({r["regime"] for r in coupled_sample}),
    }


def run_factory(
    cfg: dict[str, Any],
    out_dir: Path,
    wakeups_dir: Path | None = None,
    regime_lag_jsonl: Path | None = None,
    dpo_dir: Path | None = None,
    distill_vertex: bool = False,
) -> dict[str, Any]:
    llm_client = None
    if distill_vertex:
        from deepseek_distill import GeminiClient  # noqa: E402

        llm_client = GeminiClient(
            model=str(cfg.get("llm_model", "google/gemini-3.8-flash")),
            checkpoint_path=out_dir / "checkpoints" / "vertex_cache.jsonl",
            auth_mode="vertex_oauth",
            gcp_project=cfg.get("gcp_project"),
            gcp_account=cfg.get("gcp_account"),
            max_requests=int(cfg.get("max_requests", 2400)),
            max_estimated_usd=float(cfg.get("max_estimated_usd", 8.0)),
            concurrency=int(cfg.get("concurrency", 8)),
        )

    targets = cfg.get("targets") or {}
    coupled_rows = generate_coupled_policy_sft_rows(int(targets.get("coupled_policy_sft", 160)))
    cli_rows = generate_cli_v22_sft_rows(int(targets.get("cli_v22_sft", 80)))
    boundary_rows = convert_boundary_wakeups(wakeups_dir, llm_client) if wakeups_dir else []
    regime_lag_rows = convert_regime_lag_records(regime_lag_jsonl, llm_client) if regime_lag_jsonl else []
    dpo_rows = convert_dpo_pairs(dpo_dir) if dpo_dir else []

    out_dir.mkdir(parents=True, exist_ok=True)
    _write_jsonl(out_dir / "coupled_policy_sft.jsonl", coupled_rows)
    _write_jsonl(out_dir / "xvn_cli_api_mcp_sft.jsonl", cli_rows)
    if boundary_rows:
        _write_jsonl(out_dir / "boundary_wakeups_sft.jsonl", boundary_rows)
    if regime_lag_rows:
        _write_jsonl(out_dir / "regime_boundary_critic_sft.jsonl", regime_lag_rows)
    if dpo_rows:
        _write_jsonl(out_dir / "meta_mutator_dpo_prm.jsonl", dpo_rows)

    manifest = {
        "schema_version": cfg.get("schema_version", 22),
        "experiment": cfg.get("experiment", "qwen4-xvn-dataset-v2.2-factory"),
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "distill_vertex": distill_vertex,
        "counts": {
            "coupled_policy_sft": len(coupled_rows),
            "xvn_cli_api_mcp_sft": len(cli_rows),
            "boundary_wakeups_sft": len(boundary_rows),
            "regime_boundary_critic_sft": len(regime_lag_rows),
            "meta_mutator_dpo_prm": len(dpo_rows),
        },
    }
    (out_dir / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return manifest


def main() -> int:
    parser = argparse.ArgumentParser(description="Run v2.2 multi-modal dataset factory.")
    parser.add_argument("--config", type=Path, default=None)
    parser.add_argument("--out-dir", type=Path, default=None)
    parser.add_argument("--wakeups-dir", type=Path, default=None)
    parser.add_argument("--regime-lag-jsonl", type=Path, default=None)
    parser.add_argument("--dpo-dir", type=Path, default=None)
    parser.add_argument("--check-only", action="store_true")
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--distill-vertex", action="store_true")
    args = parser.parse_args()

    cfg = load_config(args.config)
    if args.check_only:
        print(json.dumps(check_only(cfg), indent=2))
        return 0

    out_dir = args.out_dir or (ROOT / cfg.get("output_dir", "data/qwen4-xvn-dataset-v2.2"))
    distill = bool(args.distill_vertex and not args.offline)
    manifest = run_factory(
        cfg=cfg,
        out_dir=out_dir,
        wakeups_dir=args.wakeups_dir,
        regime_lag_jsonl=args.regime_lag_jsonl,
        dpo_dir=args.dpo_dir,
        distill_vertex=distill,
    )
    print(json.dumps(manifest, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

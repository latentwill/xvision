#!/usr/bin/env python3
"""Mechanical preflight & fire-rate screener for strategies/library-regime-v1/.

Runs every strategy in MANIFEST.json through:
  - Gate A: Schema, mechanistic validation, and scenario warmup check
  - Gate B: Deterministic backtest fire-rate & behavior check ($0 LLM spend)

Outputs:
  - strategies/library-regime-v1/survivors.json
  - strategies/library-regime-v1/preflight_report.md
"""

from __future__ import annotations

import argparse
import json
import math
import os
import subprocess
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

REGIME_BUCKETS = ("trend", "expansion", "chop", "crash")
REJECTION_REASONS = ("survivor", "dead_filter", "fee_churn", "exec_error", "validation_error")


def build_env(xvn_home: str | None) -> dict[str, str]:
    env = os.environ.copy()
    env["XVN_FEATURE_DECOUPLED_EXIT_ENGINE"] = "1"
    env["XVN_FEATURE_EXECUTION_POLICY"] = "1"
    if xvn_home:
        env["XVN_HOME"] = xvn_home
    return env


def run_xvn_json(args: list[str], env: dict[str, str]) -> tuple[int, Any, str]:
    proc = subprocess.run(
        ["xvn", *args],
        env=env,
        capture_output=True,
        text=True,
    )
    payload: Any = None
    out = proc.stdout.strip()
    if out:
        try:
            payload = json.loads(out)
        except json.JSONDecodeError:
            payload = None
    return proc.returncode, payload, proc.stderr.strip()


def select_calibration_scenario(timeframe: str, env: dict[str, str]) -> str:
    """Pick a representative 60-90d BTC/USD scenario with >=60 warmup bars."""
    targets = [2160, 1600] if timeframe == "1h" else [540, 400]
    candidates: list[dict[str, Any]] = []
    for target in targets:
        rc, data, _ = run_xvn_json(
            ["scenario", "select", "--timeframe", timeframe, "--target-decisions", str(target), "--count", "10", "--json"],
            env,
        )
        if rc == 0 and isinstance(data, list) and data:
            candidates = data
            break
    if not candidates:
        raise RuntimeError(f"xvn scenario select returned no candidates for timeframe={timeframe}")

    rc, all_scenarios, _ = run_xvn_json(["scenario", "ls", "--json"], env)
    meta_by_id: dict[str, dict[str, Any]] = {}
    if rc == 0 and isinstance(all_scenarios, list):
        meta_by_id = {s["id"]: s for s in all_scenarios if isinstance(s, dict) and "id" in s}

    def rank_key(item: dict[str, Any]) -> tuple[int, int, int]:
        sid = item["id"]
        meta = meta_by_id.get(sid, {})
        warmup = int(meta.get("warmup_bars") or 0)
        is_canonical = 1 if sid.startswith("crypto-") else 0
        has_warmup = 1 if warmup >= 60 else 0
        return (has_warmup, is_canonical, warmup)

    best = max(candidates, key=rank_key)
    return best["id"]


def assert_mechanistic_bundle(bundle_path: Path) -> None:
    data = json.loads(bundle_path.read_text())
    if data.get("decision_mode") != "mechanistic":
        raise ValueError(f"{bundle_path}: decision_mode must be 'mechanistic', got {data.get('decision_mode')!r}")
    if data.get("agents"):
        raise ValueError(f"{bundle_path}: mechanistic bundle must have empty agents list")
    if data.get("regime_slot") is not None or data.get("trader_slot") is not None:
        raise ValueError(f"{bundle_path}: mechanistic bundle must not define LLM slots")


def gate_a_validate(bundle_path: Path, strategy_id: str, scenario_id: str, env: dict[str, str]) -> str | None:
    """Register bundle and run Gate A validation & warmup checks. Returns error reason or None."""
    rc, _, stderr = run_xvn_json(["strategy", "apply", str(bundle_path), "--json"], env)
    if rc != 0:
        return f"validation_error: apply failed ({stderr})"

    rc, report, stderr = run_xvn_json(
        ["strategy", "validate", strategy_id, "--scenario", scenario_id, "--json"],
        env,
    )
    if not isinstance(report, dict):
        return f"validation_error: invalid validate output ({stderr})"

    errors = report.get("errors") or []
    if errors:
        return f"validation_error: {'; '.join(errors)}"
    if rc != 0:
        return f"validation_error: validate exited {rc} ({stderr})"

    warmup = report.get("warmup_bars")
    expected_decisions = report.get("expected_decisions")
    if not isinstance(warmup, int) or warmup <= 0:
        return f"validation_error: insufficient warmup_bars={warmup!r}"
    if not isinstance(expected_decisions, int) or expected_decisions <= 0:
        return f"validation_error: invalid expected_decisions={expected_decisions!r}"

    warnings = report.get("warnings") or []
    fatal_warnings = [w for w in warnings if "warmup" in w.lower()]
    if fatal_warnings:
        return f"validation_error: {'; '.join(fatal_warnings)}"
    return None


def gate_b_screen(strategy_id: str, scenario_id: str, env: dict[str, str]) -> tuple[str, dict[str, Any]]:
    """Run Gate B backtest & behavior check. Returns (tag, metrics_dict)."""
    rc, batch, stderr = run_xvn_json(
        ["eval", "batch", "run", "--strategy", strategy_id, "--scenarios", scenario_id, "--mode", "backtest", "--wait", "--json"],
        env,
    )
    if rc != 0 or not isinstance(batch, dict):
        return "exec_error", {"detail": f"batch run failed: {stderr}", "tokens": 0, "cost_usd": 0.0}

    runs = batch.get("runs") or []
    if not runs:
        return "exec_error", {"detail": "batch returned no runs", "tokens": 0, "cost_usd": 0.0}

    entry = runs[0]
    run_id = entry.get("run_id")
    if entry.get("status") != "completed" or not run_id:
        return "exec_error", {"detail": entry.get("error") or f"status={entry.get('status')}", "tokens": 0, "cost_usd": 0.0}

    rc, show, stderr = run_xvn_json(["eval", "show", run_id, "--behavior", "--json"], env)
    if rc != 0 or not isinstance(show, dict):
        return "exec_error", {"detail": f"eval show failed: {stderr}", "tokens": 0, "cost_usd": 0.0}

    run = show.get("run") or {}
    behavior = show.get("behavior_summary") or {}
    metrics = run.get("metrics") or {}

    in_tok = int(run.get("actual_input_tokens") or 0)
    out_tok = int(run.get("actual_output_tokens") or 0)
    batch_in = int(entry.get("input_tokens") or 0)
    batch_out = int(entry.get("output_tokens") or 0)
    cost_usd = float(entry.get("cost_usd_estimate") or 0.0)
    total_tokens = in_tok + out_tok + batch_in + batch_out
    if total_tokens > 0 or cost_usd > 0.0:
        raise AssertionError(
            f"Non-zero LLM spend detected for mechanistic strategy {strategy_id}: tokens={total_tokens}, cost_usd={cost_usd}"
        )

    if run.get("status") != "completed":
        return "exec_error", {"detail": run.get("error") or f"run.status={run.get('status')}", "tokens": 0, "cost_usd": 0.0}

    trades = metrics.get("n_trades")
    return_pct = metrics.get("total_return_pct")
    sharpe = metrics.get("sharpe")
    drawdown_pct = metrics.get("max_drawdown_pct")

    if not isinstance(trades, int):
        return "exec_error", {"detail": f"invalid n_trades={trades!r}", "tokens": 0, "cost_usd": 0.0}
    for name, val in (("return_pct", return_pct), ("sharpe", sharpe), ("drawdown_pct", drawdown_pct)):
        if not isinstance(val, (int, float)) or not math.isfinite(float(val)):
            return "exec_error", {"detail": f"non-finite {name}={val!r}", "tokens": 0, "cost_usd": 0.0}

    failure_mode = str(behavior.get("primary_failure_mode") or "unknown")
    payload = {
        "run_id": run_id,
        "trades": trades,
        "return_pct": round(float(return_pct), 4),
        "sharpe": round(float(sharpe), 4),
        "drawdown_pct": round(float(drawdown_pct), 4),
        "failure_mode": failure_mode,
        "tokens": total_tokens,
        "cost_usd": cost_usd,
    }

    if trades < 5:
        return "dead_filter", payload
    if trades > 60:
        return "fee_churn", payload
    return "survivor", payload


def render_report(
    scenarios: dict[str, str],
    total_tested: int,
    counts: dict[str, Counter[str]],
    survivors: dict[str, list[dict[str, Any]]],
    rejected: list[dict[str, Any]],
    total_tokens: int,
    total_cost_usd: float,
) -> str:
    total_survivors = sum(len(v) for v in survivors.values())
    lines = [
        "# Regime Matrix Preflight & Fire-Rate Screening Report",
        "",
        f"- **Calibration Scenarios:** `1h={scenarios['1h']}`, `4h={scenarios['4h']}`",
        f"- **Total Tested:** {total_tested}",
        f"- **Total Survivors (`5 <= trades <= 60`):** {total_survivors}",
        f"- **LLM Spend:** {total_tokens} tokens / ${total_cost_usd:.4f} (100% mechanistic)",
        "",
        "## Summary by Regime Bucket",
        "",
        "| Regime Bucket | Tested | Survivors | `dead_filter` (<5) | `fee_churn` (>60) | `exec_error` | `validation_error` |",
        "|---|---:|---:|---:|---:|---:|---:|",
    ]
    totals: Counter[str] = Counter()
    for bucket in REGIME_BUCKETS:
        c = counts[bucket]
        tested = sum(c.values())
        totals.update(c)
        lines.append(
            f"| `{bucket}` | {tested} | {c['survivor']} | {c['dead_filter']} | {c['fee_churn']} | {c['exec_error']} | {c['validation_error']} |"
        )
    lines.append(
        f"| **Total** | **{total_tested}** | **{totals['survivor']}** | **{totals['dead_filter']}** | **{totals['fee_churn']}** | **{totals['exec_error']}** | **{totals['validation_error']}** |"
    )

    lines.extend(["", "## Ranked Survivors by Regime Bucket"])
    for bucket in REGIME_BUCKETS:
        rows = survivors[bucket]
        lines.extend(["", f"### `{bucket}` ({len(rows)} survivors)"])
        if not rows:
            lines.append("")
            lines.append("_No survivors in this bucket._")
            continue
        lines.extend(
            [
                "",
                "| Strategy ID | TF | Profile | Trades | Return % | Sharpe | Max DD % | Failure Mode |",
                "|---|---|---|---:|---:|---:|---:|---|",
            ]
        )
        for r in rows:
            lines.append(
                f"| `{r['strategy_id']}` | {r['timeframe']} | `{r['profile']}` | {r['trades']} | {r['return_pct']:.2f}% | {r['sharpe']:.2f} | {r['drawdown_pct']:.2f}% | `{r['failure_mode']}` |"
            )

    if rejected:
        lines.extend(
            [
                "",
                "## Pruned Strategies Breakdown",
                "",
                "| Strategy ID | Regime | TF | Reason | Trades | Detail |",
                "|---|---|---|---|---:|---|",
            ]
        )
        for item in rejected:
            trades_str = str(item["trades"]) if item["trades"] is not None else "-"
            lines.append(
                f"| `{item['strategy_id']}` | `{item['regime_bucket']}` | {item['timeframe']} | `{item['reason']}` | {trades_str} | {item['detail']} |"
            )

    lines.append("")
    return "\n".join(lines)


def main() -> None:
    parser = argparse.ArgumentParser(description="Screen library-regime-v1 mechanistic bundles.")
    parser.add_argument("--manifest", default="strategies/library-regime-v1/MANIFEST.json")
    parser.add_argument("--scenario-1h", default=None)
    parser.add_argument("--scenario-4h", default=None)
    parser.add_argument("--out-survivors", default="strategies/library-regime-v1/survivors.json")
    parser.add_argument("--out-report", default="strategies/library-regime-v1/preflight_report.md")
    parser.add_argument("--xvn-home", default=None)
    args = parser.parse_args()

    manifest_path = Path(args.manifest).resolve()
    lib_dir = manifest_path.parent
    manifest = json.loads(manifest_path.read_text())
    bundles: list[dict[str, Any]] = manifest["bundles"]

    env = build_env(args.xvn_home)
    scenarios = {
        "1h": args.scenario_1h or select_calibration_scenario("1h", env),
        "4h": args.scenario_4h or select_calibration_scenario("4h", env),
    }
    print(f"Selected calibration scenarios: 1h={scenarios['1h']}, 4h={scenarios['4h']}")

    counts: dict[str, Counter[str]] = {b: Counter() for b in REGIME_BUCKETS}
    survivors: dict[str, list[dict[str, Any]]] = {b: [] for b in REGIME_BUCKETS}
    rejected: list[dict[str, Any]] = []
    total_tokens = 0
    total_cost_usd = 0.0

    for idx, entry in enumerate(bundles, start=1):
        strategy_id = entry["id"]
        rel_file = entry["file"]
        bucket = entry["regime_bucket"]
        tf = entry["timeframe"]
        scenario_id = scenarios[tf]
        bundle_path = lib_dir / rel_file

        assert_mechanistic_bundle(bundle_path)

        err_a = gate_a_validate(bundle_path, strategy_id, scenario_id, env)
        if err_a is not None:
            counts[bucket]["validation_error"] += 1
            rejected.append(
                {
                    "strategy_id": strategy_id,
                    "regime_bucket": bucket,
                    "timeframe": tf,
                    "reason": "validation_error",
                    "trades": None,
                    "detail": err_a,
                }
            )
            print(f"[{idx}/{len(bundles)}] {strategy_id}: validation_error ({err_a})")
            continue

        tag, metrics = gate_b_screen(strategy_id, scenario_id, env)
        total_tokens += int(metrics.get("tokens", 0))
        total_cost_usd += float(metrics.get("cost_usd", 0.0))
        counts[bucket][tag] += 1

        if tag == "survivor":
            survivors[bucket].append(
                {
                    "strategy_id": strategy_id,
                    "file": rel_file,
                    "family": entry["family"],
                    "timeframe": tf,
                    "profile": entry["profile"],
                    "trades": metrics["trades"],
                    "return_pct": metrics["return_pct"],
                    "sharpe": metrics["sharpe"],
                    "drawdown_pct": metrics["drawdown_pct"],
                    "failure_mode": metrics["failure_mode"],
                }
            )
            print(
                f"[{idx}/{len(bundles)}] {strategy_id}: survivor "
                f"(trades={metrics['trades']}, ret={metrics['return_pct']:.2f}%, sharpe={metrics['sharpe']:.2f})"
            )
        else:
            detail = metrics.get("detail") or (
                f"trades={metrics.get('trades')}, ret={metrics.get('return_pct')}%, sharpe={metrics.get('sharpe')}"
            )
            rejected.append(
                {
                    "strategy_id": strategy_id,
                    "regime_bucket": bucket,
                    "timeframe": tf,
                    "reason": tag,
                    "trades": metrics.get("trades"),
                    "detail": detail,
                }
            )
            print(f"[{idx}/{len(bundles)}] {strategy_id}: {tag} ({detail})")

    for bucket in REGIME_BUCKETS:
        survivors[bucket].sort(key=lambda r: (r["sharpe"], r["return_pct"]), reverse=True)

    out_survivors = Path(args.out_survivors)
    out_report = Path(args.out_report)
    out_survivors.write_text(json.dumps(survivors, indent=2) + "\n")
    report_md = render_report(scenarios, len(bundles), counts, survivors, rejected, total_tokens, total_cost_usd)
    out_report.write_text(report_md)

    print(f"\nWrote {out_survivors} and {out_report}")


if __name__ == "__main__":
    main()

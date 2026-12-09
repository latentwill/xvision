#!/usr/bin/env python3
"""v2.2 CLI/API/MCP multi-turn operator trace harvester grounded in cli_surface_snapshot.json."""
from __future__ import annotations

import json
import shlex
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
V1_DIR = ROOT / "scripts" / "xvn_dataset"
if str(V1_DIR) not in sys.path:
    sys.path.insert(0, str(V1_DIR))

from common import (  # noqa: E402
    contains_retired_pattern,
    find_secret_hits,
    sanitize_messages,
    validate_no_causal_leakage,
)

CLI_SNAPSHOT_PATH = ROOT / "crates" / "xvision-cli" / "tests" / "cli_surface_snapshot.json"

OPERATOR_SYSTEM_PROMPT = (
    "You are an XVN platform operator managing the 3-tier hierarchical stack "
    "(feature flags, 5-component regime router, decoupled exit/execution policies, "
    "ONNX meta-labeling + Vertex AI ADC decision models, and dual-track/DPO dataset exports). "
    "Always verify commands and flags against the live `xvn` CLI surface and API contracts."
)

XVN_RUN_CLI_TOOL = {
    "type": "function",
    "function": {
        "name": "xvn_run_cli",
        "description": "Execute a read-only or state-updating xvn CLI command with structured JSON output.",
        "parameters": {
            "type": "object",
            "properties": {"command": {"type": "string"}},
            "required": ["command"],
        },
    },
}

# Newly added Rust CLI surfaces in this build (pending `UPDATE_CLI_SURFACE=1 cargo test`).
V22_ADDED_SURFACE: dict[tuple[str, ...], set[str]] = {
    ("regime-router", "export-lag-dataset"): {
        "--asset",
        "--granularity",
        "--start",
        "--end",
        "--horizon-bars",
        "--out",
        "--xvn-home",
        "--json",
        "--help",
    },
    ("optimize", "export-dpo-pairs"): {
        "--out",
        "--xvn-home",
        "--json",
        "--help",
    },
}

V22_ADDED_FLAGS: dict[tuple[str, ...], set[str]] = {
    ("optimize", "export-wakeups"): {
        "--onnx-model",
        "--boundary-low",
        "--boundary-high",
        "--maker-bps",
        "--spread-bps",
    },
}


def load_cli_surface(snapshot_path: Path = CLI_SNAPSHOT_PATH) -> dict[tuple[str, ...], set[str]]:
    data = json.loads(snapshot_path.read_text(encoding="utf-8"))
    surface: dict[tuple[str, ...], set[str]] = {}
    for entry in data.get("commands", []):
        path = tuple(entry.get("path") or [])
        if path and "help" not in path:
            surface[path] = set(entry.get("long_flags") or [])
    for path, extra_flags in V22_ADDED_FLAGS.items():
        if path in surface:
            surface[path] = surface[path] | extra_flags
    for path, flags in V22_ADDED_SURFACE.items():
        surface[path] = flags
    return surface


def validate_cli_command(cmd_str: str, surface: dict[tuple[str, ...], set[str]]) -> None:
    """Assert that an `xvn ...` command's subcommand path and `--flags` exist in the CLI surface."""
    tokens = shlex.split(cmd_str.strip())
    if not tokens or tokens[0] != "xvn":
        raise ValueError(f"CLI command must start with `xvn`: {cmd_str}")
    rest = tokens[1:]
    path_tokens: list[str] = []
    idx = 0
    while idx < len(rest) and not rest[idx].startswith("-"):
        candidate = tuple(path_tokens + [rest[idx]])
        if candidate in surface:
            path_tokens.append(rest[idx])
            idx += 1
        elif not path_tokens and any(p[0] == rest[idx] for p in surface):
            path_tokens.append(rest[idx])
            idx += 1
        else:
            break
    path = tuple(path_tokens)
    if path not in surface:
        raise ValueError(f"Unknown CLI subcommand path {path!r} in: {cmd_str}")
    allowed_flags = surface[path]
    for tok in rest[idx:]:
        if tok.startswith("--"):
            flag = tok.split("=", 1)[0]
            if flag not in allowed_flags:
                raise ValueError(f"Unknown flag {flag!r} for `xvn {' '.join(path)}` in: {cmd_str}")


def _trace_specs() -> list[dict[str, Any]]:
    return [
        {
            "key": "features_enable_stack",
            "surface": "features",
            "user": "Check current runtime feature flags and enable `regime_router`, `decoupled_exit_engine`, and `execution_policy`.",
            "steps": [
                {
                    "thinking": "Inspect current feature flag state via `xvn features list --json`.",
                    "command": "xvn features list --json",
                    "output": {
                        "features": {
                            "regime_router": False,
                            "decoupled_exit_engine": False,
                            "execution_policy": False,
                        }
                    },
                },
                {
                    "thinking": "Enable `regime_router` and `decoupled_exit_engine`, then `execution_policy` via `xvn features set`.",
                    "command": "xvn features set regime_router true --json",
                    "output": {"feature": "regime_router", "enabled": True},
                },
            ],
            "final": (
                "Enabled `regime_router` via `xvn features set regime_router true --json`. "
                "Complete the stack with:\n"
                "```bash\n"
                "xvn features set decoupled_exit_engine true --json\n"
                "xvn features set execution_policy true --json\n"
                "xvn features get regime_router --json\n"
                "```\n"
                "Equivalent HTTP endpoint: `PUT /api/settings/features`."
            ),
        },
        {
            "key": "regime_router_configure_eval",
            "surface": "regime-router",
            "user": "Inspect the 5-component regime router, bind `trend` to `trend_btc_1h` at 85% weight, tighten crash drawdown to 8%, and evaluate on `btc_2024_q1`.",
            "steps": [
                {
                    "thinking": "Read current router configuration and route table.",
                    "command": "xvn regime-router show --json",
                    "output": {
                        "feature_enabled": True,
                        "classifier": {"trend_adx_threshold": 22.0, "crash_drawdown_pct": 10.0},
                        "routes": [{"regime": "trend", "strategy_id": None, "target_weight": 0.85}],
                    },
                },
                {
                    "thinking": "Bind the `trend` regime route and update crash drawdown threshold.",
                    "command": "xvn regime-router set-route trend --strategy trend_btc_1h --weight 0.85 --enabled true --json",
                    "output": {"updated": {"regime": "trend", "strategy_id": "trend_btc_1h", "target_weight": 0.85}},
                },
            ],
            "final": (
                "Bound `trend` -> `trend_btc_1h` (`target_weight=0.85`). Next update thresholds and run deterministic evaluation:\n"
                "```bash\n"
                "xvn regime-router set-thresholds --crash-drawdown-pct 8.0 --min-dwell-bars 3 --json\n"
                "xvn regime-router evaluate --scenario btc_2024_q1 --asset BTC/USD --capital 10000 --json\n"
                "```\n"
                "Equivalent HTTP endpoints: `GET/PUT /api/regime-router`, `POST /api/regime-router/evaluate`."
            ),
        },
        {
            "key": "regime_router_lag_export",
            "surface": "regime-router",
            "user": "Export a 48h Regime-Lag & Boundary dataset from cached BTC/USD 1h bars to train the Regime-Boundary Critic.",
            "steps": [
                {
                    "thinking": "Verify router thresholds before generating causal-vs-hindsight diffs.",
                    "command": "xvn regime-router show --json",
                    "output": {"feature_enabled": True, "classifier": {"min_dwell_bars": 3, "crash_drawdown_pct": 10.0}},
                },
                {
                    "thinking": "Run `xvn regime-router export-lag-dataset` over 48-bar horizon.",
                    "command": "xvn regime-router export-lag-dataset --asset BTC/USD --granularity 1h --horizon-bars 48 --out runs/regime-lag-btc --json",
                    "output": {
                        "exported_records": 412,
                        "missed_crash_lag": 46,
                        "chop_whipsaw_false_trend": 118,
                        "missed_expansion_lag": 84,
                        "aligned_controls": 164,
                    },
                },
            ],
            "final": (
                "Exported `runs/regime-lag-btc/regime_lag.jsonl` (412 records: 46 `missed_crash_lag`, "
                "118 `chop_whipsaw_false_trend`, 84 `missed_expansion_lag`, 164 aligned controls) with "
                "strictly causal `causal_features` separated from `hindsight` targets and ready for Vertex AI STaR distillation."
            ),
        },
        {
            "key": "decision_model_onnx_vertex",
            "surface": "decision-model",
            "user": "Check decision-model status, verify local Vertex AI ADC credentials, train a LightGBM ONNX meta-model on exported wakeups, and apply Quarter-Kelly sizing to `strat_trend_01`.",
            "steps": [
                {
                    "thinking": "Inspect current decision model status and Vertex ADC auth.",
                    "command": "xvn decision-model status --json",
                    "output": {"enabled": True, "backend": "onnx", "vertex_adc_available": True},
                },
                {
                    "thinking": "Test Vertex AI ADC connectivity before configuring.",
                    "command": "xvn decision-model test-vertex --location global --model google/gemini-3.8-flash --json",
                    "output": {"ok": True, "auth_source": "adc"},
                },
            ],
            "final": (
                "Vertex AI ADC is healthy. Train the purged walk-forward ONNX meta-model and bind Quarter-Kelly sizing:\n"
                "```bash\n"
                "xvn decision-model train --cohort-dir runs/wakeups-btc --backend lightgbm --embargo-hours 48 --splits 5 --out models/meta/strat_trend_01.onnx --json\n"
                "xvn decision-model apply --strategy strat_trend_01 --model models/meta/strat_trend_01.onnx --sizing-curve quarter_kelly --threshold 0.54 --accept --json\n"
                "xvn decision-model list-models --json\n"
                "```\n"
                "Equivalent HTTP endpoint: `GET/PUT /api/settings/decision-models`."
            ),
        },
        {
            "key": "strategy_decoupled_policies",
            "surface": "strategy",
            "user": "Configure decoupled ATR trailing stop + vol-adjusted time exit and post-only maker-preferred execution policy on `strat_chop_01`.",
            "steps": [
                {
                    "thinking": "Apply decoupled exit policy via `xvn strategy set-exit-policy`.",
                    "command": "xvn strategy set-exit-policy strat_chop_01 --enabled true --atr-period 14 --atr-trail-mult 2.2 --base-time-bars 16 --vol-min-bars 6 --vol-max-bars 32 --vol-strength 0.6 --hard-sl-pct 1.8 --json",
                    "output": {"strategy_id": "strat_chop_01", "exit_policy": {"enabled": True}},
                },
                {
                    "thinking": "Apply passive maker execution policy via `xvn strategy set-execution-policy`.",
                    "command": "xvn strategy set-execution-policy strat_chop_01 --enabled true --mode maker_preferred --min-spread-bps-maker 1.5 --max-spread-bps-taker 4.0 --maker-offset-bps 2.0 --post-only true --fallback-to-taker true --json",
                    "output": {"strategy_id": "strat_chop_01", "execution_policy": {"mode": "maker_preferred", "post_only": True}},
                },
            ],
            "final": (
                "Installed both `exit_policy` and `execution_policy` (`maker_preferred`, `post_only=true`) on `strat_chop_01`. "
                "Equivalent HTTP endpoints: `PUT/DELETE /api/strategy/:id/exit-policy` and `/execution-policy`."
            ),
        },
        {
            "key": "optimize_dual_track_and_dpo",
            "surface": "optimize",
            "user": "Run the dual-track wakeup exporter using our ONNX model to split [0.40, 0.60] boundary cases for Qwen4, then export MAP-Elites + JUDGE_MISMATCH DPO/PRM pairs.",
            "steps": [
                {
                    "thinking": "Export dual-track wakeups with ONNX model boundary routing.",
                    "command": "xvn optimize export-wakeups --strategy strat_trend_01 --out runs/wakeups-dual --onnx-model models/meta/strat_trend_01.onnx --boundary-low 0.40 --boundary-high 0.60 --maker-bps 1.5 --spread-bps 4.0 --fee-bps 35.0 --json",
                    "output": {
                        "train_count": 640,
                        "val_count": 180,
                        "holdout_count": 190,
                        "boundary_train_count": 142,
                        "boundary_val_count": 39,
                        "boundary_holdout_count": 41,
                    },
                },
                {
                    "thinking": "Export MAP-Elites and 3-lens tournament DPO/PRM preference pairs.",
                    "command": "xvn optimize export-dpo-pairs --out runs/dpo-prm-v22 --json",
                    "output": {
                        "total_pairs": 128,
                        "tournament_contrast_pairs": 42,
                        "map_elites_pairs": 64,
                        "judge_mismatch_pairs": 22,
                    },
                },
            ],
            "final": (
                "Dual-track wakeups written to `runs/wakeups-dual` (`train/val/holdout.jsonl` for ONNX, "
                "`boundary_*.jsonl` for Qwen4 STaR/GRPO) and DPO/PRM pairs written to `runs/dpo-prm-v22` "
                "(`dpo_pairs.jsonl`, `prm_traces.jsonl`, `manifest.json`)."
            ),
        },
    ]


def generate_cli_v22_sft_rows(
    target_count: int = 80,
    snapshot_path: Path = CLI_SNAPSHOT_PATH,
) -> list[dict[str, Any]]:
    """Generate validated multi-turn CLI/API/MCP SFT traces covering all Dec 9 + v2.2 surfaces."""
    surface = load_cli_surface(snapshot_path)
    specs = _trace_specs()
    rows: list[dict[str, Any]] = []

    for idx in range(target_count):
        spec = specs[idx % len(specs)]
        msgs: list[dict[str, Any]] = [
            {"role": "system", "content": OPERATOR_SYSTEM_PROMPT},
            {"role": "user", "content": spec["user"]},
        ]
        for s_idx, step in enumerate(spec["steps"]):
            cmd = step["command"]
            validate_cli_command(cmd, surface)
            tc_id = f"call_cli_v22_{idx}_{s_idx}"
            msgs.append(
                {
                    "role": "assistant",
                    "reasoning_content": step["thinking"],
                    "content": "",
                    "tool_calls": [
                        {
                            "id": tc_id,
                            "type": "function",
                            "function": {"name": "xvn_run_cli", "arguments": {"command": cmd}},
                        }
                    ],
                }
            )
            msgs.append(
                {
                    "role": "tool",
                    "tool_call_id": tc_id,
                    "name": "xvn_run_cli",
                    "content": json.dumps(step["output"]),
                }
            )
        # Validate any fenced bash commands in final answer as well
        for line in spec["final"].splitlines():
            stripped = line.strip()
            if stripped.startswith("xvn "):
                validate_cli_command(stripped, surface)

        msgs.append(
            {
                "role": "assistant",
                "reasoning_content": f"Verified `{spec['surface']}` commands against live CLI contract.",
                "content": spec["final"],
            }
        )
        msgs = sanitize_messages(msgs)
        blob = json.dumps(msgs, ensure_ascii=False)
        if find_secret_hits(blob) or contains_retired_pattern(blob):
            raise ValueError(f"CLI trace {spec['key']} failed secret/retired hygiene check")
        validate_no_causal_leakage(msgs)

        rows.append(
            {
                "id": f"v22:cli_api_mcp:{spec['key']}:{idx:04d}",
                "track": "xvn_cli_api_mcp_sft",
                "subtrack": f"cli_{spec['surface']}_v22",
                "source": "cli_surface_snapshot_v22",
                "reasoning_effort": "low",
                "tools": [XVN_RUN_CLI_TOOL],
                "messages": msgs,
            }
        )
    return rows


if __name__ == "__main__":
    sample = generate_cli_v22_sft_rows(6)
    print(f"Harvested and verified {len(sample)} v2.2 CLI operator traces.")

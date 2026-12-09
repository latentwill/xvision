#!/usr/bin/env python3
"""Unit & smoke tests for the v2.2 multi-modal dataset factory."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
ROOT = SCRIPT_DIR.parents[1]
V1_DIR = ROOT / "scripts" / "xvn_dataset"
for p in (str(SCRIPT_DIR), str(V1_DIR)):
    if p not in sys.path:
        sys.path.insert(0, p)

from common import contains_retired_pattern, find_secret_hits, validate_no_causal_leakage  # noqa: E402
from coupled_policy_sft import (  # noqa: E402
    VALID_REGIMES,
    generate_coupled_policy_sft_rows,
    validate_coupled_bundle,
)
from harvest_cli_v22 import generate_cli_v22_sft_rows, load_cli_surface, validate_cli_command  # noqa: E402
from run_v22_factory import check_only, load_config, run_factory  # noqa: E402


class TestV22DatasetFactory(unittest.TestCase):
    def test_coupled_policy_bundles_cover_all_regimes_and_pass_validation(self) -> None:
        rows = generate_coupled_policy_sft_rows(24)
        self.assertEqual(len(rows), 24)
        seen_regimes = set()
        for row in rows:
            self.assertEqual(row["track"], "strategy_dsl_sft")
            seen_regimes.add(row["regime"])
            bundle = json.loads(row["messages"][-1]["content"])
            self.assertEqual(validate_coupled_bundle(bundle), [])
            blob = json.dumps(row)
            self.assertEqual(find_secret_hits(blob), [])
            self.assertFalse(contains_retired_pattern(blob))
            validate_no_causal_leakage(row["messages"])
        self.assertEqual(seen_regimes, set(VALID_REGIMES))

    def test_coupled_validator_rejects_bad_tp_fraction_sum(self) -> None:
        rows = generate_coupled_policy_sft_rows(1)
        bundle = json.loads(rows[0]["messages"][-1]["content"])
        bundle["exit_policy"]["partial_tp_legs"] = [
            {"label": "TP1", "target_pct": 1.0, "close_fraction": 0.7, "move_sl_to_breakeven": True},
            {"label": "TP2", "target_pct": 2.0, "close_fraction": 0.6, "move_sl_to_breakeven": False},
        ]
        errs = validate_coupled_bundle(bundle)
        self.assertTrue(any("exceeds 1.0" in e for e in errs))

    def test_cli_harvester_matches_snapshot_and_covers_new_surfaces(self) -> None:
        surface = load_cli_surface()
        rows = generate_cli_v22_sft_rows(12)
        self.assertEqual(len(rows), 12)
        seen_surfaces = {r["subtrack"] for r in rows}
        self.assertIn("cli_features_v22", seen_surfaces)
        self.assertIn("cli_regime-router_v22", seen_surfaces)
        self.assertIn("cli_decision-model_v22", seen_surfaces)
        self.assertIn("cli_strategy_v22", seen_surfaces)
        self.assertIn("cli_optimize_v22", seen_surfaces)

        with self.assertRaises(ValueError):
            validate_cli_command("xvn regime-router nonexistent-subcmd --json", surface)

    def test_offline_factory_end_to_end_with_ingested_tracks(self) -> None:
        cfg = load_config()
        chk = check_only(cfg)
        self.assertTrue(chk["ok"])
        self.assertTrue(chk["cli_snapshot_exists"])

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            wakeups_dir = tmp_path / "wakeups"
            wakeups_dir.mkdir()
            (wakeups_dir / "boundary_train.jsonl").write_text(
                json.dumps(
                    {
                        "strategy_id": "strat_1",
                        "asset": "BTC/USD",
                        "timestamp": "2025-02-01T00:00:00Z",
                        "direction": "long",
                        "signal_name": "trend_entry",
                        "features": {"close": 95000.0, "regime_active": "chop", "regime_adx": 21.5},
                        "outcome": {"net_return_pct": 1.2, "gross_return_pct": 1.3, "exit_reason": "take_profit", "bars_held": 5, "won": True},
                        "onnx_p_win": 0.51,
                        "boundary_reason": "onnx_uncertainty(p=0.510)",
                    }
                )
                + "\n",
                encoding="utf-8",
            )
            lag_path = tmp_path / "regime_lag.jsonl"
            lag_path.write_text(
                json.dumps(
                    {
                        "asset": "BTC/USD",
                        "timestamp": "2025-02-02T00:00:00Z",
                        "close": 91000.0,
                        "predicted_regime": "chop",
                        "raw_regime": "crash",
                        "dwell_bars": 2,
                        "lag_kind": "missed_crash_lag",
                        "recommended_action": "preemptive_crash_bypass",
                        "causal_features": {"regime_adx": 24.0, "regime_drawdown_from_peak_pct": 9.4},
                        "hindsight": {"hindsight_regime": "crash"},
                    }
                )
                + "\n",
                encoding="utf-8",
            )
            dpo_dir = tmp_path / "dpo"
            dpo_dir.mkdir()
            (dpo_dir / "dpo_pairs.jsonl").write_text(
                json.dumps(
                    {
                        "pair_id": "tc-1",
                        "source": "tournament_judge_mismatch_prm",
                        "judge_mismatch": True,
                        "parent_hash": "aaa",
                        "chosen_hash": "bbb",
                        "rejected_hash": "ccc",
                        "map_elites_cell": "mediumxall_weather",
                        "prompt": "Propose MutationDiff",
                        "chosen_response": "{\"kind\":\"param\"}",
                        "rejected_response": "{\"kind\":\"filter\"}",
                        "prm_steps": [{"step_name": "deterministic_backtest_gate", "label": "pass", "score": 0.5, "detail": "ok"}],
                    }
                )
                + "\n",
                encoding="utf-8",
            )

            out_dir = tmp_path / "out_v22"
            cfg["targets"] = {"coupled_policy_sft": 8, "cli_v22_sft": 6}
            manifest = run_factory(
                cfg=cfg,
                out_dir=out_dir,
                wakeups_dir=wakeups_dir,
                regime_lag_jsonl=lag_path,
                dpo_dir=dpo_dir,
                distill_vertex=False,
            )
            self.assertEqual(manifest["counts"]["coupled_policy_sft"], 8)
            self.assertEqual(manifest["counts"]["xvn_cli_api_mcp_sft"], 6)
            self.assertEqual(manifest["counts"]["boundary_wakeups_sft"], 1)
            self.assertEqual(manifest["counts"]["regime_boundary_critic_sft"], 1)
            self.assertEqual(manifest["counts"]["meta_mutator_dpo_prm"], 1)
            self.assertTrue((out_dir / "manifest.json").is_file())


if __name__ == "__main__":
    unittest.main()

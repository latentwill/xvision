"""Exercise the operator scripts without running xvn or contacting a broker."""
import csv
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import pytest


SCRIPTS = Path(__file__).resolve().parent
RUN_ID = "01M15VZFMS7DZ7NDAQCX1FXP5J"


@pytest.mark.parametrize("status, expected_code", [("completed", 0), ("failed", 1), ("cancelled", 1)])
def test_matrix_reports_terminal_result_from_any_directory(tmp_path, status, expected_code):
    scripts = tmp_path / "project/scripts/strategies"
    scripts.mkdir(parents=True)
    for name in ("run-matrix.sh", "aggregate-results.py"):
        shutil.copy(SCRIPTS / name, scripts)
    # The recorded strategy already exists in the selected XVN_HOME. The only
    # valid invocation is a synchronous backtest, never eval list/get or sleep.
    (tmp_path / "strategies").mkdir()
    (tmp_path / "strategies/rsi-1h.json").touch()
    binary = tmp_path / "xvn"
    binary.write_text('''#!/bin/sh
[ "$*" = "eval run --strategy rsi-1h --scenario window --assets BTC/USD --mode backtest --json" ] || exit 2
printf '%s\\n' 'progress' >&2
printf '%s\\n' "$RESULT"
''')
    binary.chmod(0o755)
    run = {"id": RUN_ID, "agent_id": "rsi-1h", "scenario_id": "window", "status": status,
           "metrics": {"total_return_pct": 0.5, "win_rate": 0.25,
                       "baselines": {"buy_hold": {"return_pct": -150.0}}}}
    env = dict(os.environ, XVN_HOME=str(tmp_path), RESULT=json.dumps(run),
               PATH=f"{tmp_path}{os.pathsep}{os.environ['PATH']}")
    result = subprocess.run(["bash", str(scripts / "run-matrix.sh"), "rsi", "BTC/USD", "1h", "window"],
                            cwd=tmp_path, env=env, capture_output=True, text=True, timeout=5)
    assert result.returncode == expected_code, result.stderr
    results = tmp_path / "project/data/eval-results"
    assert json.loads((results / f"{RUN_ID}.json").read_text()) == run
    meta = json.loads((results / f"{RUN_ID}.meta.json").read_text())
    assert (meta["status"], meta["asset"]) == (status, "BTC/USD")
    subprocess.run([sys.executable, str(scripts / "aggregate-results.py")], cwd=tmp_path, check=True)
    with (results / "summary.csv").open() as f:
        row, = csv.DictReader(f)
    assert (row["strategy"], row["asset"]) == ("rsi", "BTC/USD")
    assert float(row["return_pct"]) == 0.5 and float(row["alpha_vs_bh"]) == 150.5
    assert "+0.50%" in (results / "summary.md").read_text()
    assert "+150.50%" in (results / "summary.md").read_text()

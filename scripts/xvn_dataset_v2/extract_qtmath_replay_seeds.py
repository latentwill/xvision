#!/usr/bin/env python3
"""Extract a curated crypto/perps-relevant `general_replay_sft` seed slice from `qtmath`.

Strictly includes only Levels 2, 3, 5, 8 (excluding CAPM/Fama-French), 9, and 10
formulas relevant to crypto/perps research, execution, risk, and statistical validation.
Excludes Level 6 (Brownian/GBM/Ito), Level 7 (Black-Scholes/Greeks/IV/gamma PnL),
and equity factor models (8.1 CAPM, 8.2 Fama-French 3-factor).
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[2]
PINNED_COMMIT = "d8cea8b1e101533b5ced1e467e85b45cd3213a06"
DEFAULT_FORMULAS_URL = (
    f"https://raw.githubusercontent.com/51bodila/quant-trading-math/{PINNED_COMMIT}/data/formulas.json"
)
DEFAULT_OUT_PATH = ROOT / "data" / "replay_seeds" / "qtmath_v3_seeds.json"

INCLUDED_FORMULA_IDS: tuple[str, ...] = (
    # Level 2: Statistics (standard error, Sharpe t-stat, multiple testing)
    "2.1",
    "2.2",
    "2.5",
    # Level 3: Linear Algebra (covariance, portfolio variance, conditioning, shrinkage)
    "3.1",
    "3.2",
    "3.4",
    "3.5",
    # Level 5: Time Series (log returns, autocorrelation, cointegration/half-life, GARCH)
    "5.1",
    "5.2",
    "5.4",
    "5.5",
    # Level 8: Portfolio & Risk (Sharpe, Kelly, VaR/ES/drawdown — NO CAPM/Fama-French)
    "8.3",
    "8.4",
    "8.5",
    # Level 9: Microstructure & Execution (spread/mid, imbalance, sqrt impact, VWAP/TWAP/shortfall)
    "9.1",
    "9.2",
    "9.3",
    "9.4",
    # Level 10: Research & ML (backtest biases, walk-forward, deflated Sharpe, P/R/F1, HMM)
    "10.1",
    "10.2",
    "10.3",
    "10.4",
    "10.5",
)

LEVEL_TO_QTMATH_MODULE: dict[int, str] = {
    2: "qtmath.level02_statistics",
    3: "qtmath.level03_linear_algebra",
    5: "qtmath.level05_time_series",
    8: "qtmath.level08_portfolio_risk",
    9: "qtmath.level09_microstructure",
    10: "qtmath.level10_research_ml",
}

EXCLUDED_LEVELS = {6, 7}
EXCLUDED_EQUITY_FACTOR_IDS = {"8.1", "8.2"}


def load_formulas(formulas_json: Path | None = None, url: str = DEFAULT_FORMULAS_URL) -> list[dict[str, Any]]:
    if formulas_json is not None:
        return json.loads(formulas_json.read_text(encoding="utf-8"))
    with urlopen(url, timeout=20) as resp:  # noqa: S310
        return json.loads(resp.read().decode("utf-8"))


def filter_crypto_perps_formulas(raw_formulas: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Filter raw `formulas.json` entries to the curated crypto/perps subset."""
    include_set = set(INCLUDED_FORMULA_IDS)
    order_index = {fid: idx for idx, fid in enumerate(INCLUDED_FORMULA_IDS)}

    selected: list[dict[str, Any]] = []
    for entry in raw_formulas:
        fid = str(entry.get("id", "")).strip()
        level = int(entry.get("level", -1))
        if level in EXCLUDED_LEVELS or fid in EXCLUDED_EQUITY_FACTOR_IDS:
            continue
        if fid not in include_set:
            continue
        selected.append(
            {
                "seed_id": f"qtmath:{fid}",
                "formula_id": fid,
                "level": level,
                "level_name": str(entry.get("level_name", "")),
                "formula_name": str(entry.get("formula_name", "")),
                "formula": str(entry.get("formula", "")),
                "means": str(entry.get("means", "")),
                "pays": str(entry.get("pays", "")),
                "interview": str(entry.get("interview", "")),
                "qtmath_module": LEVEL_TO_QTMATH_MODULE[level],
                "prompt_seed": (
                    f"Explain and apply `{entry.get('formula_name', '')}` ({entry.get('formula', '')}) "
                    f"in a crypto perpetuals trading & validation workflow: {entry.get('pays', '')}"
                ),
            }
        )

    selected.sort(key=lambda item: order_index[item["formula_id"]])
    return selected


def build_seed_payload(raw_formulas: list[dict[str, Any]]) -> dict[str, Any]:
    seeds = filter_crypto_perps_formulas(raw_formulas)
    return {
        "source_repo": "51bodila/quant-trading-math",
        "commit_sha": PINNED_COMMIT,
        "target_track": "general_replay_sft",
        "domain": "crypto_perps_research_and_validation",
        "count": len(seeds),
        "included_levels": sorted({s["level"] for s in seeds}),
        "excluded_levels": sorted(EXCLUDED_LEVELS),
        "excluded_formula_ids": sorted(EXCLUDED_EQUITY_FACTOR_IDS),
        "seeds": seeds,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Extract curated crypto/perps replay seeds from qtmath formulas.json.")
    parser.add_argument("--formulas-json", type=Path, default=None, help="Optional local path to qtmath data/formulas.json.")
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT_PATH, help="Output seed JSON path.")
    args = parser.parse_args()

    raw_formulas = load_formulas(args.formulas_json)
    payload = build_seed_payload(raw_formulas)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"Wrote {payload['count']} curated replay seeds to {args.out}")


if __name__ == "__main__":
    main()

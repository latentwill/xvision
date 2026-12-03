#!/usr/bin/env python3
"""Aggregate xvision eval results into a comparison table.

Reads data/eval-results/<run_id>.json files and produces:
- A markdown summary per (strategy, asset, timeframe, scenario)
- A CSV with all metrics for downstream analysis
- Highlights cells with positive gross alpha (return > buy_hold AND sharpe > 0)
"""
import json
import sys
from pathlib import Path
from collections import defaultdict


def load_runs(root: Path):
    runs = []
    for f in sorted(root.glob("*.json")):
        if f.name.endswith(".meta.json"):
            continue
        if f.name == "summary.csv" or f.name == "summary.md":
            continue
        try:
            data = json.loads(f.read_text())
        except json.JSONDecodeError:
            continue
        run = data.get("run") if isinstance(data, dict) and "run" in data else data
        if not isinstance(run, dict) or not run.get("id"):
            continue
        # Look up sidecar metadata for asset
        meta_path = f.with_suffix(".meta.json")
        if meta_path.exists():
            try:
                meta = json.loads(meta_path.read_text())
                run["_asset"] = meta.get("asset", "?")
                run["_tf"] = meta.get("tf", "?")
                run["_family"] = meta.get("strategy", "?").rsplit("-", 1)[0]
            except Exception:
                run["_asset"] = "?"
                run["_tf"] = "?"
                run["_family"] = "?"
        else:
            run["_asset"] = "?"
            run["_tf"] = "?"
            run["_family"] = "?"
        runs.append(run)
    return runs


def main():
    root = Path("data/eval-results")
    if not root.exists():
        print(f"No {root} dir; nothing to aggregate.", file=sys.stderr)
        return 1
    runs = load_runs(root)
    if not runs:
        print("0 runs found.", file=sys.stderr)
        return 1
    print(f"Loaded {len(runs)} runs")

    # Group by (strategy, asset, timeframe, scenario)
    by_cell = defaultdict(list)
    for r in runs:
        sid = r.get("agent_id", "")
        asset = r.get("_asset", "?")
        tf = r.get("_tf", "?")
        family = r.get("_family", sid.rsplit("-", 1)[0] if "-" in sid else sid)
        scenario = r.get("scenario_id", "?")
        cell = (family, tf, asset, scenario)
        by_cell[cell].append(r)

    def fmt_pct(x):
        if x is None: return None
        # Heuristic: if abs(x) > 1, it's already in percent; convert to fraction.
        if abs(x) > 1: x = x / 100.0
        return x

    def ppct(x):
        """Format as percent with 2 decimals."""
        if x is None: return "—"
        v = fmt_pct(x)
        return f"{v:+.2%}"

    # Write CSV
    csv_path = Path("data/eval-results/summary.csv")
    with csv_path.open("w") as f:
        f.write("strategy,tf,asset,scenario,status,return_pct,sharpe,max_dd,win_rate,n_trades,n_decisions,buy_hold_pct,alpha_vs_bh,tokens_in,tokens_out\n")
        for cell in sorted(by_cell.keys()):
            family, tf, asset, scenario = cell
            for r in by_cell[cell]:
                m = r.get("metrics", {}) or {}
                baselines = m.get("baselines", {}) or {}
                bh_raw = (baselines.get("buy_hold") or {}).get("return_pct")
                ret_raw = m.get("total_return_pct")
                bh = fmt_pct(bh_raw)
                ret = fmt_pct(ret_raw)
                alpha = (ret - bh) if (ret is not None and bh is not None) else None
                f.write(",".join([
                    family, tf, asset, scenario,
                    str(r.get("status", "?")),
                    f"{ret:.6f}" if ret is not None else "",
                    f"{m.get('sharpe'):.4f}" if m.get("sharpe") is not None else "",
                    f"{m.get('max_drawdown_pct'):.6f}" if m.get("max_drawdown_pct") is not None else "",
                    f"{m.get('win_rate'):.4f}" if m.get("win_rate") is not None else "",
                    str(m.get("n_trades", "")),
                    str(m.get("n_decisions", "")),
                    f"{bh:.6f}" if bh is not None else "",
                    f"{alpha:.6f}" if alpha is not None else "",
                    str(r.get("actual_input_tokens", "")),
                    str(r.get("actual_output_tokens", "")),
                ]) + "\n")
    print(f"wrote {csv_path}")

    # Markdown summary grouped by strategy
    md_path = Path("data/eval-results/summary.md")
    by_strategy = defaultdict(list)
    for cell, runs_list in by_cell.items():
        family = cell[0]
        by_strategy[family].extend([(cell, r) for r in runs_list])
    with md_path.open("w") as f:
        f.write("# xvision eval summary\n\n")
        f.write(f"Total runs: {len(runs)}\n\n")
        for fam in sorted(by_strategy):
            f.write(f"## {fam}\n\n")
            f.write("| asset | tf | scenario | return | sharpe | buy_hold | alpha | trades | win_rate |\n")
            f.write("|---|---|---|---:|---:|---:|---:|---:|---:|\n")
            for cell, r in sorted(by_strategy[fam], key=lambda x: x[0]):
                family, tf, asset, scenario = cell
                m = r.get("metrics", {}) or {}
                baselines = m.get("baselines", {}) or {}
                bh = fmt_pct((baselines.get("buy_hold") or {}).get("return_pct"))
                ret = fmt_pct(m.get("total_return_pct"))
                alpha = (ret - bh) if (ret is not None and bh is not None) else None
                f.write("| " + " | ".join([
                    asset, tf, scenario,
                    ppct(ret),
                    f"{m.get('sharpe'):.2f}" if m.get("sharpe") is not None else "—",
                    ppct(bh),
                    ppct(alpha),
                    str(m.get("n_trades", "—")),
                    f"{m.get('win_rate'):.2%}" if m.get("win_rate") is not None else "—",
                ]) + " |\n")
            f.write("\n")
    print(f"wrote {md_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

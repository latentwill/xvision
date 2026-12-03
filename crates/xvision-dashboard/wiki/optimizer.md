# Optimizer (Stage A AutoOptimizer + Stage B Python DSPy)

The optimizer evolves trading strategies in two complementary offline stages:

1. **Stage A — Strategy AutoOptimizer (Rust `xvision-engine`):** Multi-generation
   search over deterministic strategies, higher-timeframe filter operands, risk/trailing-stop
   parameters, and agent slots.
2. **Stage B — Causal Wakeup Veto & Sizing Overlay (Python `dspy/`):** Offline
   `dspy` compilation (`BootstrapFewShot`, `MIPROv2`, or `GEPA`) trained on strictly
   causal, chronologically split flat-state entry wakeups (`train < val < holdout`).

Neither `dspy-rs` nor any `DummyLM` / placeholder stub runs on any live or CLI optimizer
path. Legacy local PyTorch GPT-2 (`nanochat`) training is experimental/parked behind
`XVN_ENABLE_LOCAL_TRAINING=1`; `xvn optimize run` and `dspy/` require no local GPU.

---

## Stage A: Multi-Generation Rust AutoOptimizer

```bash
# Default multi-cycle run (5 cycles by default; zero premature zero-keep aborts)
xvn optimize run --strategy <strategy_id> --cycles 5 --experiments-per-cycle 3 --json

# Inspect lineage tree, cycle summary, or candidate diff
xvn optimize log --strategy <strategy_id>
xvn optimize show <cycle_id> --json
xvn optimize diff <experiment_hash> --json

# Promote a winning candidate into the strategy catalog + strategy store
xvn optimize accept <experiment_hash> --json
```

### Core mechanics

- **True compounding multi-generation lineage:** Parent selection queries the
  active leaves for the lineage root (`Gen 0 -> Gen 1 -> Gen 2...`), hydrates the
  chosen leaf's full `StrategySpec` from the content-addressed `BlobStore`, and
  mutates the active frontier rather than resetting to Gen 0 on each cycle.
- **Tunable-space search & local polish:** Mechanistic strategies without an
  explicit `regime_set` undergo one deterministic train-only `local_coordinate_polish`
  (`+-15%` / `+-30%` on up to two numeric parameters) alongside LLM-guided mutations
  across filter thresholds/periods/combinators, risk/trail parameters, and
  higher-timeframe operands (`h4_`, `h8_`, `d1_`, `w1_`, closed-bar `HtfBucketEngine`).
- **Low-trade rescue:** When a baseline produces `0..=3` trades in the train window,
  the mutator targets filter-loosening changes instead of aborting on `min_window_trades`.
- **Anti-overfit acceptance gate:** Candidates must satisfy train + untouched holdout
  constraints (`holdout_min_improvement`, drawdown guard, non-finite guards, realized
  return checks) before `xvn optimize accept` promotes them via the dashboard API
  or CLI (`POST /api/autooptimizer/accept` or `xvn optimize accept`).

---

## Stage B: Real Python `dspy/` Wakeup Veto & Sizing

Stage B adds an optional single-turn causal LLM veto/sizing slot
(`mechanistic_config.veto_slot`) evaluated at `temperature = 0.0` only on flat-to-entry
wakeups:

1. **Export leak-free chronological cohorts (`train < val < holdout`):**

   ```bash
   xvn optimize export-wakeups \
     --strategy <strategy_id> \
     --out ./cohort \
     --train-start 2025-10-01 --train-end 2025-11-15 \
     --val-start 2025-11-16 --val-end 2025-12-01 \
     --holdout-start 2025-12-02 --holdout-end 2025-12-20 \
     --json
   ```

   Only causal bar/indicator/microstructure features are exported (`validate_causal_features`
   rejects `next_bar_open` and future keys); `holdout.jsonl` is never touched by compilation.

2. **Compile instruction + grounded demos with `uv` + `dspy/`:**

   ```bash
   uv run --project dspy python -m xvision_dspy.compile \
     --cohort-dir ./cohort \
     --out ./artifact.json \
     --model openrouter/deepseek/deepseek-chat \
     --api-key-env OPENROUTER_API_KEY \
     --optimizer gepa
   ```

   Supports `bootstrap`, `miprov2`, and `gepa`. Returns exit `1` cleanly if the
   provider/env var is unavailable — never falls back to a fake LM.

3. **Verify on untouched holdout & persist `veto_slot`:**

   ```bash
   xvn optimize apply-dspy \
     --strategy <strategy_id> \
     --artifact ./artifact.json \
     --holdout-start 2025-12-02 \
     --holdout-end 2025-12-20 \
     --accept \
     --json
   ```

   Reports baseline vs `veto_slot`-gated holdout net PnL, Sharpe, max drawdown,
   trade count, and veto rate.

---

## Surfaces & Cross-References

- **CLI:** `xvn optimize {run, grid, ls, log, show, inspect, diff, export, accept, export-wakeups, apply-dspy}`
- **Dashboard:** `/optimizer` (`POST /api/autooptimizer/cycles`, `POST /api/autooptimizer/sessions`, `POST /api/autooptimizer/accept`, SSE `/api/autooptimizer/events`)
- [Agents](/docs?slug=agents) — agent slots & capabilities
- [Optimizer Config](/docs?slug=autooptimizer-config) — `autooptimizer.toml` windows & caps
- [Strategies](/docs?slug=strategies) — filter DSL, HTF operands, mechanistic configs

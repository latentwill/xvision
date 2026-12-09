# Changelog

All notable changes to xvision are documented here. The format is based
on [Keep a Changelog](https://keepachangelog.com). Versioning rules
live in [`docs/VERSIONING.md`](docs/VERSIONING.md): the pre-1.0 MINOR
component is the image-release train (`0.21.0` -> `0.22.0`), while PATCH
is reserved for same-train hotfixes.

Unreleased entries accumulate above the most recent released section.
Each release ships as a Docker image; the version that the running
container reports must match the tag pulled.

## [Unreleased]

## [0.41.0] - 2026-12-09

### Added & Improved

- **Mechanistic Eval Patch (`6d14b03f5`)** — Bypass native LLM provider setup and agent diagnostics for deterministic mechanistic evaluations.
- **Wave 1 — Preflight, Exit Reasons & Scenario Polish** — Unblocked deterministic/ONNX eval preflight without LLM credentials, added full 0.40 exit-reason pills/labels, and resolved scenario clone, settings, and trace edge cases.
- **Wave 2 — 0.40 Telemetry Spans, Microsecond Timing & Optimizer APIs** — Added 6 first-class observability span kinds (`regime.eval`, `filter.deterministic`, `meta.onnx`, `stage_b.veto`, `execution.policy`, `exit.engine`), sub-millisecond `duration_us` recording, fill provenance & Stage-B telemetry persistence (migration `079`), SSE snapshot blob export, and dashboard API endpoints for scenario regime classification/persistence, MAP-Elites archives, 3-Lens Borda tournaments, and ONNX test evaluation.
- **Wave 3 — Strategy, Scenario, Eval, Regime Router & AutoOptimizer UI/UX** — Added interactive `StrategyPipelineStrip`, `SizingCurvePreview`, `RegimeTimelineRibbon` (with HTF router controls and transitions table), `EvalTelemetryDeck` (Stage-B/ONNX funnel, maker/taker split, exit breakdown, baseline deltas), `MapElitesGrid`, `TournamentPanel`, and live telemetry badges in `DecisionsTable`.
- **Wave 4 — Trace Display Overhaul** — Added full 0.40 span taxonomy and Signal Dark category styles, microsecond duration formatting (`formatDurationUs`), Signal Dark structured inspector cards (`OnnxMetaCard` with SVG `P(win)` probability gauge, `StageBVetoCard`, `ExecutionPolicyCard`, `ExitEngineCard`, `RegimeEvalCard`, `FilterDeterministicCard`, `CausalFeatureSnapshotCard`, `DecisionPipelineStepper`, `DecisionOutcomeCard`, and `supervisor_notes`), trace filter presets, quiet-bar folding & windowed slicing in `SpanTree`, `LINEAR | LOG µs` + decision-zoom waterfall in `FlameGraph`, and bi-directional decision↔trace linkage.

## [0.40.0] - 2026-12-09

### Architectural Pivot — Deterministic Core, Targeted LLMs & Causal Dataset Factory

This release formalizes xvision's architectural pivot from per-bar LLM trading
loops to a **deterministic Rust trading core with targeted LLM usage and a
multi-modal causal dataset generation factory**:

- **How LLM usage changed:** LLMs are off the per-bar hot execution path.
  Core indicators (`xvision-indicators`), 5-component portfolio regime routing
  (`RegimeRouterEngine`: Wilder ADX/+DI/-DI, realized-vol percentile, HTF
  slope, peak drawdown, and dwell hysteresis with immediate crash bypass),
  decoupled exit management (`ExitEngine`), and maker/taker execution policy
  (`ExecutionPolicyConfig`) execute deterministically in Rust. Sub-millisecond
  in-process ONNX meta-labeling (`ort` / LightGBM & XGBoost via
  `xvn decision-model`) handles clear signals using calibrated `P(win)` sizing
  curves (`quarter_kelly`, `linear`, `step`). LLMs are now focused on:
  1. **Stage-B boundary escalation:** DSPy veto/sizing or fast Vertex AI /
     native `genai` models invoked only on ambiguous `P(win)` boundary wakeups.
  2. **Offline evolution & multi-lens judging:** strategy mutation, coupled
     policy synthesis, and 3-Lens Borda tournament judging (Risk/Drawdown
     Auditor, Regime Generalization Critic, Execution Friction Skeptic) inside
     a 12-cell MAP-Elites `(trade_frequency × regime_profile)` archive checked
     against deterministic backtest/holdout gates (`JUDGE_MISMATCH` tracking).

### Added

- **5-component Regime Router & Decoupled Exit/Execution Policy Engine** —
  `RegimeRouterEngine` (`xvision-engine::portfolio`), `ExitEngine`,
  `ExecutionPolicyConfig`, runtime feature flags (`xvn features`:
  `regime_router`, `decoupled_exit_engine`, `execution_policy`), dashboard
  `/regime-router` & `/settings/features` routes, and exit/execution authoring
  cards.
- **Fast Decision Models (`xvn decision-model`)** — sub-ms in-process ONNX
  meta-labeling (`ort`) with sidecar `.onnx.meta.json` feature/embargo
  validation, Quarter-Kelly/linear/step sizing curves, and local Google Vertex
  AI ADC/gcloud auth support (`vertex_auth.rs`).
- **MAP-Elites & 3-Lens Tournament Judging** — 12-cell `(trade_frequency ×
  regime_profile)` archive (`map_elites.rs`) paired with specialist Borda judges
  and deterministic holdout verification.
- **Multi-Modal Causal Dataset Generation Factory** —
  - `xvn optimize export-wakeups`: dual-track causal wakeup exporter
    (`--onnx-model`, `--boundary-low`, `--boundary-high`, `--maker-bps`,
    `--spread-bps`) enforcing `validate_causal_features` anti-leakage checks
    and chronological `train`/`val`/`holdout` splits.
  - `xvn regime-router export-lag-dataset`: causal vs 24h–72h hindsight
    `RegimeLagRecord` exporter labeling `missed_crash_lag`,
    `chop_whipsaw_false_trend`, `missed_expansion_lag`,
    `false_crash_overreaction`, and `aligned` controls.
  - `xvn optimize export-dpo-pairs`: automatic DPO preference pairs
    (`dpo_pairs.jsonl`) and step-level PRM traces (`prm_traces.jsonl`) from
    `autooptimizer_tournament_contrasts`, `autooptimizer_map_elites` archive
    contrasts, and `JUDGE_MISMATCH` findings.
  - `scripts/xvn_dataset_v2/run_v22_factory.py`: v2.2 orchestrator combining
    Rust-exported boundary wakeups, regime-lag records, and DPO/PRM pairs with
    coupled strategy-policy SFT and CLI/API/MCP multi-turn traces.

### Changed

- **Hot-path execution & indicators** — extracted unified `xvision-indicators`
  crate and moved regime routing, exit management, and order-type routing to
  deterministic Rust hooks gated by runtime feature flags.
- **CLI & API surfaces** — added `xvn decision-model`, `xvn features`,
  `xvn regime-router`, and expanded `xvn optimize` with `export-dpo-pairs`
  and dual-track `export-wakeups` flags.

### Fixed

- **0.39.0 runtime documentation** — setup examples and the architecture
  diagram describe the in-process Rust `genai` agent runtime; historical
  sidecar plans are marked superseded. Clarified that Node remains needed
  for frontend builds and optional broker adapters, not agent execution.

## [0.39.0] - 2026-12-03

### Added

- **Aster Perps integration** — Aster Perps execution client (`xvision-execution`),
  historical bars & perp feed (`xvision-data`), engine/CLI scenario & live
  venue wiring, and dashboard/UI support.
- **Stage-B Python `dspy/` & causal veto slot** — standalone `dspy/` project
  (`bootstrap`, `miprov2`, `gepa`) with strict leak guards, `xvn optimize
  export-wakeups` & `apply-dspy`, and deterministic `veto_slot` sizing hook in
  the backtest executor.
- **Higher-timeframe closed-bar filters** — non-lookahead `h4_`, `h8_`, `d1_`,
  and `w1_` filter operands in `xvision-filters`.
- **Dashboard & CI security hardening** — Host allowlist & same-origin write
  protection (M-11), loopback-only CLI devmode (M-12), argon2id dashboard
  password & signed login cookie dropping `?token=` (M-13), gitleaks
  secret-scan CI & pre-commit config, and `.dockerignore` build-context
  exclusions (L-16).

### Changed

- **Native Rust `genai` runtime** — retired the `xvision-agentd` Node sidecar
  and `xvision-agent-client` crate; cut over live, eval, replay, and optimizer
  execution to in-process `genai` streaming dispatch (`build_native_ctx` /
  `with_native_runtime`) with Groq shutdown policy enforcement.
- **Deploy image & local build hygiene** — `Dockerfile.deploy` drops the
  `agentd` stage, keeps `apt-get` signature checks enabled (M-14), and copies
  pinned `node:22.23.4-bookworm-slim` for `npx` broker adapters; `scripts/cargo`
  adds Kache support and workspace-local `target-dir`.
- **AutoOptimizer compounding recovery & autoresearch cleanup** — multi-gen
  active-leaf lineage traversal, `xvn optimize accept` flow, deterministic local
  coordinate polish, immediate autoresearch stop termination, and updated ops
  docs/skills.

### Fixed

- **Eval & optimizer parity** — fixed F01 PnL double-counting, mechanistic
  warmup seeding, `InputsPolicy::Causal` next-bar stripping, `OptimizerLogTee`
  fd double-close on shutdown, strategy tool override merging, and loopback
  enforcement for the Impeccable live server (L-18).
- **Pre-existing `[Unreleased]` fixes included in 0.39.0:**
  - **Forward-test accuracy pass** — live runs now report honest win rate /
  realized round-trips (counters were hardcoded zero); `--stale-data-max-age-ms`
  is enforced against wall-clock bar age per its contract;
  `--max-agent-ms` actually cancels the agent and discards the late decision
  instead of flagging after acceptance; Degraded health fires on
  CONSECUTIVE dispatch failures, resetting on success.
- **CLI forward-test launches work** — `xvn eval run --mode fwd` now routes
  through the engine's async `start_run` path (the only surface that builds
  a live executor with venue resolution + warmup) instead of the sync path
  that rejected Forward; strategy cadence drives bar granularity via the
  engine's existing derivation.
- **Honest forward-test reconnect** — `POST /api/eval/runs/:id/reconnect`
  no longer fakes a resume: it rebuilds the portfolio book from persisted
  decisions (reversal/partial/close semantics now match the executor),
  seeds the last equity sample and PK watermarks, and respawns the live
  executor to continue the same ledger. Reconciliation against a
  disconnected run reports `source: expected_only` with an EMPTY broker
  side instead of a fabricated matched snapshot.
- **Eval substrate correctness** — backtest executor: flip PnL no longer
  erases prior realized PnL (entry notional frozen at entry); sizing uses
  marked equity including unrealized PnL; market fills defer to next-bar
  open (lookahead removed); stop/target fills are gap-aware with slippage.
  Baselines and report metrics updated to match (`xvision-eval`).
- **Live deployments list survived the `live`→`fwd` mode rename** — the
  deployments projection filtered `mode = 'live'`, matching no forward-test
  rows written after the rename; now matches both spellings for pre-rename
  rows (`xvision-engine`). The watchdog timeout sweep exempts both too.
- **Run charts tolerate corrupt strategy files** — chart granularity
  resolution falls back to Hour1 when the strategy artifact is unreadable,
  mirroring the asset fallback; old runs can outlive malformed artifacts.
- **Sidecar socket paths fit macOS `SUN_LEN`** — UDS paths longer than the
  104-byte kernel limit now fall back to a short hash-named socket in the
  system temp dir instead of failing every spawn with "path must be shorter
  than SUN_LEN" (`xvision-ipc`).
- **`strategy create --from-file` / atomic create now index the strategy**
  into the search index, so `xvn strategy ls` lists freshly created
  strategies without a manual `strategy reindex`.
- **`bars_cache` migration restored** — migration 010 was declared but never
  executed by `ApiContext::open`, breaking any flow touching the bars cache.
- Stale test scaffolds across engine/CLI/dashboard suites updated to current
  contracts (071 delayed-decision migration, launch-grant tooling, scenario
  asset-free/timeframe-free shape, `live`→`fwd` mode rename, fail-closed
  auth gate, allowlist policy tests, docs review dates).

## [0.38.0] - 2026-07-01

### Fixed

- **Optimizer launch convergence** — `xvn optimize run`, the dashboard launch
  panel, and `POST /api/optimize/run` now share the automated optimizer-cycle
  path. `/api/optimize/run-cycle` remains unregistered, and the legacy
  memory-distillation shortcut is no longer described as the agent/dashboard
  optimizer route.

### Changed

- **Dashboard auth is now opt-in** — the server no longer requires
  `XVN_DASHBOARD_TOKEN` to start on non-loopback binds. By default,
  the dashboard is open. Set a password via Settings → General →
  Dashboard Password to enable authentication. The env var is still
  supported for backward compatibility.
- **Simplified login flow** — the "Start session" two-step gate is
  replaced with a direct password form. No session tokens needed.
- **Settings UI** — new Dashboard Password card on the General settings
  page (set, change, or remove the password).

## [0.37.0] - 2026-06-18

Native PC distribution: `xvn` now ships as a standalone binary for macOS
(arm64 + x86_64), Linux (x86_64-musl), and Windows (x86_64-msvc) — no Docker
required. The SPA dashboard is baked into the binary via rust-embed.

### Added

- **Native binary distribution** — tagged releases build and publish
  per-platform tarballs + SHA256 checksums as GitHub Release assets, and
  auto-update the Homebrew formula (`brew install latentwill/xvision/xvn`).
- **`xvn update`** — self-update command that fetches and installs the latest
  release binary in place.
- `scripts/install.sh` one-line installer and `scripts/smoke-test.sh` for
  post-release verification.
- Marketplace x402 autonomous purchases — self-hosted facilitator + non-custodial
  MCP client on Mantle (#1086, #1089).
- Nanochat Filter Agent — trained GPT2-scale model filter slot + Autoresearcher (#1090).
- Byreal Solana spot trading — gated one-shot swaps and poll-only live marks.

### Changed

- Marketplace network is resolved at runtime from the backend
  (`/api/marketplace/status`); one prebuilt image serves either network.

### Fixed

- Optimizer QA fixes — anti-patterns schema, `response_format` fallback, and
  cross-provider handling (#1096).


## [0.36.0] - 2026-06-15

The first image-release train since the `0.21.0` baseline, covering ~four
weeks and ~259 merged PRs. Highlights below are grouped and condensed;
`git log v0.21.0-baseline..` (or the merged PR titles) has the granular
detail. PR references are representative, not exhaustive.

### Added

**Optimizer (autooptimizer cycle)**
- `xvn optimize run` is the single CLI surface for the overnight cycle; the
  DSPy flywheel runs *inside* the cycle automatically and emits
  `CycleProgressEvent::FlywheelCompiled` (#972).
- Optimizer session-detail page with truthful live-run indication, timeline,
  experiments × regimes heatmap, outcome KPI strip, and blob-diff inspector (#1070).
- Configurable experiments-per-cycle; mutation axes across prompt, filter, and
  DSPy levers; lineage sealing with Merkle root + cycle seal.
- Reliability: 300s timeout for slow OpenAI-compat reasoning models; `run_session`
  survives imperfect model output (#1071, #1075).

**Trace / observability**
- `UnifiedEvent` convergence: agent-run LIVE stream wired onto one event model at
  full inspector fidelity (#1044–#1049).
- Trace dock: nested span tree, model-reasoning taxonomy, deterministic
  filter-firing spans, risk-gate + decision-input + outcome/exit spans, on-chain
  attestation boundary event (#1042).
- Spans + `agent_runs` recorded/finalized for batch, experiment, and sweep eval
  runs; actual prompt + response text recorded for Cline trader calls (#1064, #1066).
- Optimizer cycle visible on the trace surface; candidate eval runs nested under
  their experiment row; full-fidelity trace/flywheel export (#1048, #1050, #1052).

**Mantle marketplace**
- On-chain listing / browse / sell flow on Mantle, with the active network
  resolved from the backend at runtime so one image works on testnet or mainnet (#1065, #1069).
- x402 / EIP-3009 USDC purchase flow; sealed-tier (Lit Protocol) gated strategies
  requiring EIP-191 proof-of-address on import (#979).
- Listing owner management: in-place price edit + My Listings page; mainnet UUPS
  upgrade script for `ListingRegistry.updatePrice` (#1076, #1077).
- On-chain generative art (bitfields engine twins, card renderer); creator
  profile + lineage forest; purchase receipt + share composer; layered data
  selection (subgraph → indexer probe → fixtures).

**Live venues**
- Byreal perps: single-stage agent wiring, native TP/SL brackets, CLMM LP
  open/rebalance/close, funding-aware carry guard, settable credentials (#962, #1000).
- Virtuals Degen Arena (native Hyperliquid perps): settings card, launch
  selector, real-venue standing chips (#1047, #1072).
- Orderly mainnet venue + fuller market coverage; live-deployments contract with
  per-tick capital block streamed over deployment SSE.

**Control Tower / dashboard**
- Control Tower home: readiness strip, since-last-here, nag triage, optimizer
  digest, live reconcile, capital-risk strip (deployed capital · drawdown · daily
  loss buffer), cross-source cost rollup (#983).
- `/live` page with agent-runs list + optimizer digest; experiment detail page (#974).

**Eval engine**
- Live eval mode (`LiveConfig` + `--live-duration`); agentless **Mechanistic
  Strategies** via the `Algorithm` trait; Pine Script ingestion → optimizable
  `Strategy` (#998, #1014).
- Next-bar-open market fills; gap-aware stop/target fills with slippage,
  maker/taker aggressor-side fees, and per-asset fee/slip overrides. Limit
  orders are not filled yet; lookahead-bias prober + `DataManifest` content
  hashing; net-of-inference-cost return metric.
- Episodic memory (Cortex) across agent surfaces; broker-rule circuit-breaker that
  skips unsupported trades instead of aborting the run.

**CLI / UI**
- `xvn migrate` renamed to `xvn init`; first-run tour with honest forward-test vs
  live labeling (#1035); live token-count + cost on running evals; `xvn eval cancel`.
- Settings consolidation, eval PnL split, Signal model dropdown across all model
  pickers, accent-color picker (#969); standard responsive list component across
  list surfaces; first-class Ollama support.

### Changed

- `autoresearcher` → `autooptimizer`/Optimizer rename across Rust modules, SQLite
  tables, HTTP routes, frontend, and MCP types; operator verb consolidated to
  `xvn optimize` (#706, #972).
- Risk unified onto the engine veto path; the legacy `xvision-risk` crate retired (#1038).
- Legacy Intern/Critic roles and the two-stage Rust trader path retired; Cline
  sidecar is now the trader path (#1004).
- `build_seed_context` made the canonical shared seed-context constructor
  (#963, #973, #984).
- Virtuals removed from the live page/lineage strip; Hyperliquid + Orderly
  credentials now settable in Settings (#1079).

### Fixed

- Marketplace: mainnet parity for sell + browse; QA batch (banner, number format,
  x402, search, gen-art label, ⌘K palette) (#1065, #1073).
- Optimizer: cycle concurrency guard, configurable objective, capture-on-interrupt,
  budget-window cancel, prose visibility in the snapshot view.
- Trace dock: filter bar above the TREE/FLAME toggle; prompt/response clamped to
  4 lines with show-more (#1067, #1068).
- Live eval: guard payload build against empty scenarios; only auto-select
  genuinely-live runs into the `/live` viewport (#1078).
- `enabled_models` allowlist validated in dispatch + dashboard; per-asset
  bar-cache key fix; baseline test-rot repaired across engine + CLI suites.

### Removed

- `xvn ab-compare` (`--setups` → `--cycles` migration); the `xvn optimizer`
  top-level verb and standalone DSPy CLI verbs (folded into `xvn optimize`) (#972).
- `mechanical_params` field + `set_mechanical_param` tool from `Strategy` (#1040).
- `xvision-risk` crate (#1038); llama.cpp provider support (Ollama replaces it);
  Virtuals as a live-page venue (#1079).

### Versioning

- Workspace + frontend bumped `0.21.0` → `0.36.0` (image-release train). A
  `0.36.0` bump was committed on 2026-06-12 (`955c3448`) but lost in a later main
  reset; this release restores it. No image had been shipped or tagged at any
  intermediate train number — `0.21.0` was the only previously released version.
- First tagged release (`v0.36.0`) and first GHCR image published from a version
  tag via `.github/workflows/docker.yml`.


## [0.21.0] - 2026-05-18

Baseline version. Twenty-one image-shipping QA waves preceded this entry;
their granular detail lives in `git log` and the merged PR titles.
Establishing the versioning scheme here so every subsequent image
gets its own changelog section.

Notable state at this baseline (high-level snapshot, not exhaustive):

### Added
- Agent CI/CD Phase-1 spec and contract pack (`docs/superpowers/specs/2026-05-18-agent-cicd-control-plane.md`, contracts under `team/contracts/agent-cicd-*.md`).
- V2A onboarding wave: in-app `/docs` route, Driver.js first-run tour, restart-tour affordance.
- Agent-run observability stack (retention modes, blob fetch route in flight, span inspector preview path).
- Eval surface: TradingView lightweight charts, mobile inspector polish, decisions table with positions + PnL columns.
- Alpaca paper crypto: non-fatal broker rejection handling for bracket/short semantics.
- QA-driven hardening across the agent runtime, wizard, eval engine, trace dock.

### Changed
- Trader output action match is now case-insensitive (`"Hold"` → `"hold"`) to keep Qwen 3.6 + similar models in vocabulary.
- Wizard `create_strategy_draft.template` relaxed to optional; templates are reference examples, not required.
- Chat-rail mutations now invalidate the matching list queries across strategies / scenarios / agents / eval-runs.
- macOS scrollbar affordance: `.scrollbar-stable` utility + per-surface opt-in so "more below" is visible.
- Trace dock: resizable handle with persisted height; redundant "Full" button dropped.

### Fixed
- 30-bar scenarios now produce N decisions for N bars (off-by-one fix, pinned with parameterized test).
- Cancelled-run capsule no longer bleeds across routes; delete added to inspector.
- Span streaming indicator preserved against legacy `span.streaming` representations.
- "Estimated bars to fetch: 0" now reacts to the context-bars input.

### Versioning
- Workspace + frontend bumped from `0.1.0` → `0.21.0` to establish the scheme.
- `docs/VERSIONING.md` and `scripts/bump-version.sh` added.
- Workspace `[package].version` is the single source of truth; frontend `package.json` mirrors it; both are bumped atomically by the script.

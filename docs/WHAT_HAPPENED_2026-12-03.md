# Xvision, 2026-12-03: what shipped, what is still on disk

**0.39.0 is already on main. Do not merge the old topic branches again.** The release commit is `e6c51bdb7`; [PR #1177](https://github.com/latentwill/xvision/pull/1177) merged it as `2cc82dd0`. The tag `v0.39.0` resolves to the **merge** commit. The release, tagged merge and unfolded backup `7275cc61` all have tree `8b422293e3bae484181f312f102db4bd5c81ad4b`. Different histories, identical files.

**What needs a decision:** the dirty hosts contain a second strategy/research collection, not a second release. This reconciliation ports two filter changes for the existing library. It leaves the research collection intact and imports no Rust, provider presets, broker settings, model runtimes or operational launchers. Nothing here establishes trading performance or enables a live venue.

## 0.39.0 by subsystem

| Area | What an operator actually got |
|---|---|
| Agent execution | Live slots, eval, replay and optimizer callers moved to in-process Rust `genai` streaming. The engine owns tool dispatch, `submit_decision`, token budgets, observations and trajectory replay. `execute_cline`, the Node `xvision-agentd` service and the Rust `xvision-agent-client` crate were retired, including the deploy-image stage. Node remains for `npx` adapters. Native dispatch carries forward the Groq shutdown; the release removed the stale Groq seed/default. |
| Aster Perps | An EIP-712 signer and broker surface handle quantity/tick/notional rules, fills, one-way mode and reduce-only exits. Historical bars are paginated, public and source-isolated in cache (`aster-historical-v1`); perp data, scenario selection and chart previews use the venue. CLI bars/scenario/live commands, broker settings/test UI and live account/available margin views are wired. Testnet and mainnet are distinct; mainnet requires explicit opt-in. A smoke-test **source file** shipped, not a test run in this investigation. |
| AutoOptimizer, Stage A | New generations select active lineage leaves and reload the actual parent spec from the blob store, rather than repeatedly mutating generation zero. Search adds train-only local parameter polish, low-trade rescue and closed-bar `h4_`, `h8_`, `d1_`, `w1_` filters. Gate/holdout evidence and `xvn optimize accept` support explicit promotion to the strategy store. Autoresearch stop handling and ops docs changed; legacy local training is gated, not required. |
| DSPy, Stage B | `xvn optimize export-wakeups` produces chronological cohorts; `dspy/` compiles on train/validation, not holdout (BootstrapFewShot, MIPROv2 or GEPA). `apply-dspy` compares baseline and candidate on holdout and can attach `mechanistic_config.veto_slot`. The optional backtest hook evaluates flat-to-entry wakeups with causal features at temperature zero, to veto or scale an entry. A failed call falls back to the mechanical action: this is **not** a fail-closed trade safety control. |
| Strategy library | `fbbb6086` contributed six families × ten cadences = **60 bundles**, six prompts and generation/matrix/aggregation scripts. Donchian-DI, Donchian-DI Regime, SuperTrend-ATR, EMA pullback, Bollinger %b and RSI/MFI use mechanical filters before agent adjudication: separate cadence files, not 60 independently validated edges. A historical model attestation is not permission to dispatch to a disabled provider. None of the six additional `library-*` directories in the inventory shipped. |
| Offline-opt and Caveling | Not release features. `scratch/offline-opt/` in the release consists of **two patches and their README**, already present in the parent (`c821ea93`); no new offline optimizer was added to 0.39.0. A previous merge `3f8320b4` had carried scratch reports, code, fixtures and probe data; `01cfed81` intentionally removed 29 paths. Most dirty scratch copies can be recovered from that older commit. The Caveling runner, recorder, training code, workloads and tests exist in the dirty trees; release ignore rules for its venv/output directories are **not** an implementation. |
| Dashboard, build and security | Host allowlisting and same-origin writes; no implicit loopback trust behind proxies; CLI devmode only on loopback binds; Argon2id password verification and signed login cookies replacing URL-token login. The Impeccable local server restricts hosts/origins. Docker retains apt signature checks, copies pinned Node, excludes env files/logs/research from the build context. Gitleaks config, hook and scan workflow ship. Local builds use a workspace target directory and optional Kache wrapper. The integration also scrubbed personal identifiers and an internal triage document. Do not undo the scrub by copying old generators or defaults wholesale. |

[Release changelog](../CHANGELOG.md) also records corrected eval PnL, mechanistic warmup, causal next-bar stripping, optimizer log shutdown and tool overrides. It rolls up earlier work: forward-test start/reconnect and persisted portfolio recovery; realized round trips, timeouts, staleness and consecutive-failure health; next-open/gap-aware fills, equity sizing and baselines; `live`/`fwd` list compatibility, chart fallback, IPC path length, strategy indexing and bars-cache migration. These are release contents, not all new commits on December 3. See the [optimizer guide](../crates/xvision-dashboard/wiki/optimizer.md) for the two-stage workflow.

## How the histories fit together

At inspection, `origin/main..integration/2026-12-03-all` was empty; the two tips also had an empty tree diff. To see the shipped **change**, compare pre-release main `9bd6215d` to `e6c51bdb7`: 403 paths, +25,318 / −26,593 lines. To see **how** it was assembled, inspect `9bd6215d..7275cc61` instead. The topic tips originally branched before main's Groq shutdown at `9bd6215d`.

| Ref inspected | Tip | Commits only on main / only on ref¹ | Paths different from released tree | Decision |
|---|---|---:|---:|---|
| `integration/2026-12-03-all` | `e6c51bdb7` | 1 / 0 | 0 | Folded release; base of this reconciliation. |
| `refactor/rust-genai-replace-cline` | `1330a7da` | 3 / 6 | 239 | Shared strategies plus tool decoupling `07c141b6`, streaming `23dfea92`, slot execution/replay `655b3eb6`, cutover `c40c375e`, sidecar removal. Integrated by `9e071243`, then shutdown guard `e9cfe86a`. |
| `parity/mechanistic-trail-close-peak` | `2f19065f` | 3 / 2 | 364 | Name understates the tip: strategy library `fbbb6086`, then Aster `2f19065f`. Aster integrated at `10767a26`. Earlier parity history is already in main. |
| `feat/dspy-autooptimizer-recovery` | `e85a7e19` | 3 / 3 | 298 | Extends the Aster tip with optimizer, DSPy, filter and cleanup work. Integrated with native runtime at `fe4fb738`. |
| `chore/kache-build-hygiene` | `e5883b37` | 3 / 4 | 291 | Build patch re-applied as `007c3f6a`; stable patch IDs match (`aff4fa2a…`). Do not cherry-pick the old stack. |
| `backup/integration-2026-12-03-unfolded` | `7275cc61` | 2 / 26 | 0 | Preserves topic merges, individual security fixes, privacy cleanup and version bump; the complete tree is already shipped. |

¹ `git rev-list --left-right --count origin/main...<ref>`. The counts describe **ancestry**, not missing features. The folded release itself has one parent: `9bd6215d`.

## Dirty checkouts: decisions before touching either host

| Host / HEAD (both on `parity/mechanistic-trail-close-peak`) | Modified | Deleted | Untracked | Already superseded | Valuable & unmerged at release | Scratch / temp | Total |
|---|---:|---:|---:|---:|---:|---:|---:|
| Mac `2f19065f` (four commits ahead of its parity tracking ref `01cfed81`) | 32 | 0 | 641 | 6 | 637 | 30 | 673 |
| dev `fbbb6086` (strategy library, before Aster) | 154 | 1 | 609 | 143 | 591 | 30 | 764 |

* **627 paths occur in both status listings.** Every shared file had identical bytes, executable bit and status on both machines. No need to choose a winning copy. The 46 Mac-only status entries are experiment records; `experiments/` is ignored on dev. Absence from status does not prove absence from disk.
* **Dev has 137 further entries.** 119 match the release at the same path and mode (including Aster, DSPy, HTF, UI and build files); one deletion matches the release deletion. The other 17 exactly match topic blobs in `e5883b37`, **not** release blobs. For example, dev's optimizer commands add wakeup export/apply, but release rewires optimizer callers for native dispatch; dev's Aster settings routes survive, but release's server/allowlist resolves CLI devmode against the bind address. Its eval cancel path still handles a sidecar signal, and its dispatch context is Cline-based. These are pre-integration versions, not dev-only fixes. Dev lacked the release commit object: its read-only working-file hashes were compared to local Git trees instead of fetching into dev.
* **Ported in this branch: 23 existing paths.** Donchian-DI Regime now requires ADX > 22, ATR% > 0.4 and RVOL > 1.0; SuperTrend-ATR uses ADX > 18, ATR% > 0.4 and RVOL > 0.8. Two prompts, the generator and **20** emitted bundles agree; only filter logic and explanatory text are being reconciled. Release identities, bindings, attestation, sizing and risk settings stay intact. These are edited library examples, not installed strategies; no performance comparison was run.
* **Preserve, do not bulk-import:** 487 additional strategy JSONs (120 FMZ, 100 v2, 30 Gemini, 65 LLM-mined, 100 ORB, 72 ORB2), their prompts, generators, journals and stage results. Local agent IDs, disabled-provider slots, a generator writing into user strategy storage, and research provenance make a directory copy unsafe. The Caveling code is genuine stranded work, but its runtime still references `xvision-agentd` and drives local model processes. Keep the harness and tests together for a separate native-runtime port. A local offline-opt report also has **11 private incident-note lines** beyond its recoverable historical version.
* **Provider and shell changes are mixed.** New non-Groq presets and a 9router settings suggestion are not in the release. The old config/test also reinstates a Groq seed; its Cline token-budget knob, client map and Node proxy routing have no surviving owner. Matrix retries can start another eval and the timeout path writes directly to SQLite. None of these files was copied. No Rust, TOML, env file, shell script or service configuration is part of this salvage.

## Reconcile when ready

1. **Freeze a private copy before any cleanup.** Run this from the Mac with both source checkouts quiescent. It writes outside the checkouts, prints only the backup location and includes the base history, index/working patches and each non-ignored untracked file. Archives can contain private material: never upload them to a PR. Ignored data (for example dev experiment output, credentials, databases and model caches) is deliberately **not** archived by this recipe; back up any needed ignored research separately and privately. Do not use `git clean -x`.

```sh
snapshot='set -eu
umask 077
export GIT_OPTIONAL_LOCKS=0
out=$(mktemp -d "$HOME/xvision-before-reconcile.XXXXXXXX")
git rev-parse HEAD > "$out/HEAD.txt"
git status --porcelain=v1 -z -uall > "$out/status.z"
git bundle create "$out/base.bundle" HEAD
git bundle verify "$out/base.bundle" >/dev/null 2>&1
git diff --binary --full-index --no-ext-diff --cached HEAD > "$out/index.patch"
git diff --binary --full-index --no-ext-diff > "$out/worktree.patch"
git ls-files --others --exclude-standard -z > "$out/untracked.z"
tar -cf "$out/untracked.tar" --null -T "$out/untracked.z"
tar -tf "$out/untracked.tar" >/dev/null
printf "%s\n" "$out"'
(cd "$HOME/Code/xvision" && sh -c "$snapshot") &&
  hc exec --on dev "cd /root/Code/xvision && $snapshot"
```

2. **Review the release and the salvage in isolation**, not in a dirty checkout. This creates a new private directory and branch; it does not update main, integration or either source checkout. If the release ref moved, stop and compare against the pinned SHA rather than replaying the old topic stack.

```sh
review=$(mktemp -d "$HOME/xvision-review.XXXXXXXX") &&
  gh repo clone latentwill/xvision "$review/repo" &&
  cd "$review/repo" &&
  test "$(git rev-parse origin/integration/2026-12-03-all)" = e6c51bdb77a6e574fbb272eaded671ff13ae8613 &&
  git switch -c review/dec03-salvage e6c51bdb7 &&
  git merge --ff-only origin/astra/xvision-reconcile-20261203 &&
  git diff --stat e6c51bdb7 HEAD
```

3. **Resolve remaining valuable entries one family at a time.** For example, in the isolated clone below, inspect the two ORB generations as individual files from the Mac; do not execute a generator or install a strategy. First remove obsolete runtime bindings, confirm engine filter/slot compatibility and review the destination of all writes. Keep the backups and original branches until each valuable entry is deliberately ported or archived. For exact historical scratch copies, compare with the old Git object rather than restoring the whole directory.

```sh
src="$HOME/Code/xvision"
git diff --no-index --stat -- /dev/null "$src/scripts/strategies/gen-orb.py"; # 1 = files differ
git diff --no-index --stat -- /dev/null "$src/scripts/strategies/gen-orb2.py"  # 1 = files differ
git -C "$src" rev-parse 3f8320b4:scratch/offline-opt/run_round2.py
git -C "$src" hash-object --no-filters "$src/scratch/offline-opt/run_round2.py"  # same ID, no -w
```

## File-by-file inventory

One row per distinct relative path. Mac/dev columns are porcelain status against **that host’s HEAD** (`M` modified, `D` deleted, `??` untracked, `—` not in that listing). No staged entries. The disposition is relative to the **released tree**, not to the parity tracking branch. Coverage: `git status --porcelain=v1 -z -uall`, raw Git blob IDs and Git executable modes; ignored files, including secrets, are outside this inventory. No file contents from environment files are reproduced.

**S** = already superseded in 0.39.0 (exact, integrated differently or retired). **V** = valuable & unmerged at the release cut; `V1` alone is ported here, all others remain private review candidates. **J** = scratch / temp / junk safe to discard as a *source change* after backup. No deletion was performed or is required.

| Code | Evidence / action |
|---|---|
| S1 | Release blob **and** Git mode match at this path. |
| S2 | Dev bytes match the pre-integration topic in the branch table; release reconciled native execution, eval or dashboard hardening on top. Do not overwrite. |
| S3 | Deleted on dev and absent from the release: the old worktree-target helper was retired. |
| S4 | Release retired this client/sidecar path; its local-provider or token-budget edit targets the wrong runtime. |
| S5 | Test would require a seeded provider set including disabled Groq. Not a release invariant. |
| S6 | Same bytes as a release filter test fixture (BTC 5m or golden BTC 1h). Do not copy the scratch path. |
| V1 | **Ported here:** the two existing families’ filter gates, generator, prompt text and 20 bundles. Release creator/provider metadata retained. |
| V2 | Provider preset or key-name documentation mixed with pre-shutdown config. Review the non-Groq entries individually; do not copy into defaults. |
| V3 | New 9router model/loopback URL suggestions; not the removed client. Requires a native settings/provider decision. Held; no Rust imported. |
| V4 | Legacy sweep orchestration. Preserve polling/budget ideas, not provider credentials, sidecar management or direct timeout writes to the eval database. |
| V5 | Unreleased research prompt or ORB design brief. Review with the matching family, trigger semantics and a supported provider before publishing. |
| V6 | FMZ/v2 family, generator or notes. Bundles use a local agent binding and historical model attestation; review bindings and strategy provenance together. |
| V7 | Gemini experiment uses alternate local agent IDs; not a portable replacement for the release catalog. |
| V8 | Mined LLM candidates / API-based generator. Check provenance, model binding and filter semantics; do not run the miner to recover these. |
| V9 | ORB mechanical candidate or generator. Even mechanical bundles embed a legacy Groq trader slot; gen-orb can install into user strategy storage and gen-orb2 does so by default. |
| V10 | Caveling experiment harness/config/tests/launcher. Preserve as a unit; runtime is coupled to local inference, process supervision and the retired sidecar. Not a release dependency. |
| V11 | Overnight research pipeline, post-processing or template: keep with its datasets and CLI contracts; do not launch jobs against a live ledger. |
| V12 | Research evidence, mined index, labels or journal. Preserve privately; generated output is not necessarily reproducible. No validation or performance claim. |
| V13 | Experiment environment file. Preserve privately by name only; never stage or print its contents. |
| V14 | Historical scratch report plus an 11-line operator incident addendum not in the historical blob. Preserve privately. |
| V15 | Legacy provider proxy; operator-specific network/credential handling needs review. Not part of native genai. |
| V16 | Independent offline linter, but duplicates an older DSL grammar and lacks release HTF prefixes. Do not make it an authoritative validation gate. |
| J1 | Local assistant preferences or references to them; not project behavior. Retain privately if wanted. |
| J2 | Identical to the same path in historical commit `3f8320b4`; intentionally removed by `01cfed81`. Working copy is dispensable; history remains. |
| J3 | One-line generated family label; no executable strategy or decision instructions. |

<details>
<summary>Ports and other modified Mac files (32 paths)</summary>

| Relative path | Mac | dev | Decision |
|---|---|---|---|
| `.commandcode/taste/taste.md` | M | M | J1 |
| `.env.example` | M | M | V2 |
| `config/default.toml` | M | M | V2 |
| `crates/xvision-agent-client/src/provider_map.rs` | M | M | S4 |
| `crates/xvision-core/src/config.rs` | M | M | S5 |
| `crates/xvision-engine/src/agent/execute_cline.rs` | M | M | S4 |
| `crates/xvision-engine/src/api/settings/providers.rs` | M | M | V3 |
| `prompts/donchian_di_regime.md` | M | M | V1 |
| `prompts/supertrend_atr.md` | M | M | V1 |
| `scripts/strategies/gen-strategies.py` | M | M | V1 |
| `scripts/strategies/run-matrix.sh` | M | M | V4 |
| `strategies/library/donchian_di_regime-15m.json` | M | M | V1 |
| `strategies/library/donchian_di_regime-1d.json` | M | M | V1 |
| `strategies/library/donchian_di_regime-1h.json` | M | M | V1 |
| `strategies/library/donchian_di_regime-1m.json` | M | M | V1 |
| `strategies/library/donchian_di_regime-1w.json` | M | M | V1 |
| `strategies/library/donchian_di_regime-2h.json` | M | M | V1 |
| `strategies/library/donchian_di_regime-30m.json` | M | M | V1 |
| `strategies/library/donchian_di_regime-4h.json` | M | M | V1 |
| `strategies/library/donchian_di_regime-5m.json` | M | M | V1 |
| `strategies/library/donchian_di_regime-6h.json` | M | M | V1 |
| `strategies/library/supertrend_atr-15m.json` | M | M | V1 |
| `strategies/library/supertrend_atr-1d.json` | M | M | V1 |
| `strategies/library/supertrend_atr-1h.json` | M | M | V1 |
| `strategies/library/supertrend_atr-1m.json` | M | M | V1 |
| `strategies/library/supertrend_atr-1w.json` | M | M | V1 |
| `strategies/library/supertrend_atr-2h.json` | M | M | V1 |
| `strategies/library/supertrend_atr-30m.json` | M | M | V1 |
| `strategies/library/supertrend_atr-4h.json` | M | M | V1 |
| `strategies/library/supertrend_atr-5m.json` | M | M | V1 |
| `strategies/library/supertrend_atr-6h.json` | M | M | V1 |
| `xvision-agentd/src/session/provider-model.ts` | M | M | S4 |

</details>

<details>
<summary>Dev-only integration and build files (137 paths)</summary>

| Relative path | Mac | dev | Decision |
|---|---|---|---|
| `.cargo/config.toml` | — | M | S1 |
| `.claude/skills/xvision/autooptimizer-ops/SKILL.md` | — | M | S1 |
| `.claude/skills/xvision/flywheel-ops/SKILL.md` | — | M | S1 |
| `.claude/skills/xvision/memory-ops/SKILL.md` | — | M | S1 |
| `.claude/skills/xvision/skill-fixtures.json` | — | M | S1 |
| `.githooks/pre-commit` | — | M | S1 |
| `.gitignore` | — | M | S1 |
| `README.md` | — | M | S1 |
| `crates/xvision-cli/src/commands/bars.rs` | — | M | S1 |
| `crates/xvision-cli/src/commands/eval/mod.rs` | — | M | S2 |
| `crates/xvision-cli/src/commands/live.rs` | — | M | S1 |
| `crates/xvision-cli/src/commands/live_preflight.rs` | — | M | S1 |
| `crates/xvision-cli/src/commands/optimize.rs` | — | M | S2 |
| `crates/xvision-cli/src/commands/scenario.rs` | — | M | S1 |
| `crates/xvision-dashboard/src/autoresearch_runner.rs` | — | M | S1 |
| `crates/xvision-dashboard/src/cli_jobs/allowlist.rs` | — | M | S2 |
| `crates/xvision-dashboard/src/routes/autooptimizer.rs` | — | M | S1 |
| `crates/xvision-dashboard/src/routes/autooptimizer_cycle.rs` | — | M | S2 |
| `crates/xvision-dashboard/src/routes/autoresearch.rs` | — | M | S1 |
| `crates/xvision-dashboard/src/routes/scenarios.rs` | — | M | S1 |
| `crates/xvision-dashboard/src/routes/settings/brokers.rs` | — | M | S1 |
| `crates/xvision-dashboard/src/server.rs` | — | M | S2 |
| `crates/xvision-dashboard/src/state.rs` | — | M | S2 |
| `crates/xvision-dashboard/tests/cli_jobs_allowlist.rs` | — | M | S2 |
| `crates/xvision-dashboard/tests/flywheel_routes.rs` | — | M | S1 |
| `crates/xvision-dashboard/tests/http.rs` | — | M | S2 |
| `crates/xvision-dashboard/wiki/filter-dsl-catalog.md` | — | M | S1 |
| `crates/xvision-dashboard/wiki/optimizer.md` | — | M | S1 |
| `crates/xvision-data/src/aster_bars.rs` | — | ?? | S1 |
| `crates/xvision-data/src/lib.rs` | — | M | S1 |
| `crates/xvision-data/src/perp_feed.rs` | — | M | S1 |
| `crates/xvision-engine/Cargo.toml` | — | M | S2 |
| `crates/xvision-engine/prompts/autooptimizer/mutator-v1.md` | — | M | S1 |
| `crates/xvision-engine/prompts/autooptimizer/tournament-adversarial-v1.md` | — | M | S1 |
| `crates/xvision-engine/prompts/autooptimizer/tournament-synthesis-v1.md` | — | M | S1 |
| `crates/xvision-engine/src/agent/dispatch_capability.rs` | — | M | S2 |
| `crates/xvision-engine/src/agent/llm.rs` | — | M | S2 |
| `crates/xvision-engine/src/agent/mechanistic_dispatch.rs` | — | M | S1 |
| `crates/xvision-engine/src/agent/pipeline.rs` | — | M | S2 |
| `crates/xvision-engine/src/api/agents.rs` | — | M | S1 |
| `crates/xvision-engine/src/api/chart.rs` | — | M | S1 |
| `crates/xvision-engine/src/api/eval.rs` | — | M | S2 |
| `crates/xvision-engine/src/api/live_broker.rs` | — | M | S1 |
| `crates/xvision-engine/src/api/mod.rs` | — | M | S2 |
| `crates/xvision-engine/src/api/optimize.rs` | — | M | S1 |
| `crates/xvision-engine/src/api/scenario.rs` | — | M | S1 |
| `crates/xvision-engine/src/api/settings/brokers.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/acceptance.rs` | — | ?? | S1 |
| `crates/xvision-engine/src/autooptimizer/anti_pattern.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/canary.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/config.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/cycle.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/dspy_bridge.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/dspy_flywheel.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/dspy_slot.rs` | — | ?? | S1 |
| `crates/xvision-engine/src/autooptimizer/eval_adapter.rs` | — | M | S2 |
| `crates/xvision-engine/src/autooptimizer/evidence.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/gate.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/gepa_eval.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/grid.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/inversion.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/lineage.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/mod.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/mutator.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/parent_policy.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/preflight_cycle.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/program_view.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/random_baseline.rs` | — | M | S2 |
| `crates/xvision-engine/src/autooptimizer/scheduler.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/validator.rs` | — | M | S1 |
| `crates/xvision-engine/src/autooptimizer/wakeup_cohort.rs` | — | ?? | S1 |
| `crates/xvision-engine/src/autoresearch/training_gate.rs` | — | M | S1 |
| `crates/xvision-engine/src/eval/bars.rs` | — | M | S1 |
| `crates/xvision-engine/src/eval/executor/backtest.rs` | — | M | S2 |
| `crates/xvision-engine/src/eval/live_config.rs` | — | M | S1 |
| `crates/xvision-engine/src/eval/scenario.rs` | — | M | S1 |
| `crates/xvision-engine/src/eval/scenario_seed.rs` | — | M | S1 |
| `crates/xvision-engine/src/strategies/mechanistic.rs` | — | M | S1 |
| `crates/xvision-engine/src/strategies/pine_import/map.rs` | — | M | S1 |
| `crates/xvision-engine/src/strategies/validate.rs` | — | M | S1 |
| `crates/xvision-engine/tests/autooptimizer_acceptance.rs` | — | ?? | S1 |
| `crates/xvision-engine/tests/autooptimizer_canary.rs` | — | M | S1 |
| `crates/xvision-engine/tests/autooptimizer_candidate_resilience.rs` | — | M | S1 |
| `crates/xvision-engine/tests/autooptimizer_cycle.rs` | — | M | S1 |
| `crates/xvision-engine/tests/autooptimizer_gate.rs` | — | M | S1 |
| `crates/xvision-engine/tests/bars_cache.rs` | — | M | S1 |
| `crates/xvision-engine/tests/chart_payload.rs` | — | M | S1 |
| `crates/xvision-engine/tests/decisions_count.rs` | — | M | S1 |
| `crates/xvision-engine/tests/eval_paper_pnl_realized.rs` | — | M | S1 |
| `crates/xvision-engine/tests/scenario_api.rs` | — | M | S1 |
| `crates/xvision-execution/src/aster.rs` | — | ?? | S1 |
| `crates/xvision-execution/src/broker_surface.rs` | — | M | S1 |
| `crates/xvision-execution/src/lib.rs` | — | M | S1 |
| `crates/xvision-execution/tests/aster_testnet_smoke.rs` | — | ?? | S1 |
| `crates/xvision-filters/src/indicators.rs` | — | M | S1 |
| `crates/xvision-filters/src/runtime.rs` | — | M | S1 |
| `crates/xvision-filters/src/types.rs` | — | M | S1 |
| `crates/xvision-filters/src/validate.rs` | — | M | S1 |
| `crates/xvision-filters/src/warmup.rs` | — | M | S1 |
| `crates/xvision-filters/tests/validate_codes.rs` | — | M | S1 |
| `crates/xvision-memory/src/store.rs` | — | M | S1 |
| `dspy/pyproject.toml` | — | ?? | S1 |
| `dspy/src/xvision_dspy/__init__.py` | — | ?? | S1 |
| `dspy/src/xvision_dspy/compile.py` | — | ?? | S1 |
| `dspy/src/xvision_dspy/metric.py` | — | ?? | S1 |
| `dspy/src/xvision_dspy/schema.py` | — | ?? | S1 |
| `dspy/tests/test_pipeline.py` | — | ?? | S1 |
| `dspy/uv.lock` | — | ?? | S1 |
| `frontend/web/src/api/chart.test.ts` | — | M | S1 |
| `frontend/web/src/api/chart.ts` | — | M | S1 |
| `frontend/web/src/api/live.ts` | — | M | S1 |
| `frontend/web/src/api/settings.ts` | — | M | S1 |
| `frontend/web/src/api/types.gen/BrokersReport.ts` | — | M | S1 |
| `frontend/web/src/api/types.gen/DataSource.ts` | — | M | S1 |
| `frontend/web/src/api/types.gen/LiveConfigValidationError.ts` | — | M | S1 |
| `frontend/web/src/api/types.gen/Venue.ts` | — | M | S1 |
| `frontend/web/src/components/chart/v2/surfaces/WizardPreviewChartV2Container.test.tsx` | — | M | S1 |
| `frontend/web/src/components/chart/v2/surfaces/WizardPreviewChartV2Container.tsx` | — | M | S1 |
| `frontend/web/src/components/scenario/ScenarioForm.test.tsx` | — | M | S1 |
| `frontend/web/src/components/scenario/ScenarioForm.tsx` | — | M | S1 |
| `frontend/web/src/components/scenario/useBarsFetchJob.ts` | — | M | S1 |
| `frontend/web/src/features/autooptimizer/api.ts` | — | M | S1 |
| `frontend/web/src/features/autooptimizer/screens/StrategyInspector.test.tsx` | — | M | S1 |
| `frontend/web/src/features/autooptimizer/screens/StrategyInspector.tsx` | — | M | S1 |
| `frontend/web/src/features/home/deploy-readiness.test.ts` | — | M | S1 |
| `frontend/web/src/features/live/VenueAccountPanel.test.tsx` | — | M | S1 |
| `frontend/web/src/features/live/VenueAccountPanel.tsx` | — | M | S1 |
| `frontend/web/src/routes/eval-runs.test.tsx` | — | M | S1 |
| `frontend/web/src/routes/home.test.tsx` | — | M | S1 |
| `frontend/web/src/routes/scenarios-detail.test.tsx` | — | M | S1 |
| `frontend/web/src/routes/scenarios-detail.tsx` | — | M | S1 |
| `frontend/web/src/routes/scenarios-new.tsx` | — | M | S1 |
| `frontend/web/src/routes/settings/brokers.test.tsx` | — | M | S1 |
| `frontend/web/src/routes/settings/index.tsx` | — | M | S1 |
| `scripts/cargo` | — | M | S1 |
| `scripts/cargo-disk-guard.sh` | — | M | S1 |
| `scripts/worktree-target.sh` | — | D | S3 |

</details>

<details>
<summary>Untracked research, prompts, scripts and other artifacts (153 paths)</summary>

| Relative path | Mac | dev | Decision |
|---|---|---|---|
| `.claude/tmp/camp-windows.txt` | ?? | ?? | J2 |
| `.claude/tmp/ox-mech-trend-1h-v1.json` | ?? | ?? | J2 |
| `.commandcode/taste/tooling/taste.md` | ?? | ?? | J1 |
| `.commandcode/taste/workflow/taste.md` | ?? | ?? | J1 |
| `.tmp-camp-windows.txt` | ?? | ?? | J2 |
| `data/probes/scenario-window:2024-08-01T00:00:00+00:00:2024-08-31T00:00:00+00:00:alpaca-historical-v1.parquet` | ?? | ?? | J2 |
| `experiments/2026-08-31-overnight-233420-quick/hypothesis.md` | ?? | — | V12 |
| `experiments/2026-08-31-overnight-233422-quick/RESULT.md` | ?? | — | V12 |
| `experiments/2026-08-31-overnight-233422-quick/hypothesis.md` | ?? | — | V12 |
| `experiments/2026-08-31-overnight-233422-quick/stages/stage-0-bars.json` | ?? | — | V12 |
| `experiments/2026-08-31-overnight-233422-quick/stages/stage-1.json` | ?? | — | V12 |
| `experiments/2026-08-31-overnight-233422-quick/stages/stage-2.json` | ?? | — | V12 |
| `experiments/2026-08-31-overnight-233422-quick/stages/stage-3.json` | ?? | — | V12 |
| `experiments/2026-08-31-overnight-233422-quick/stages/stage-4.json` | ?? | — | V12 |
| `experiments/2026-09-03-230206-funnel-5tf/stages/stage-1.json` | ?? | — | V12 |
| `experiments/2026-09-03-230206-funnel-5tf/stages/stage-2.json` | ?? | — | V12 |
| `experiments/2026-09-03-230206-funnel-5tf/stages/stage-3.json` | ?? | — | V12 |
| `experiments/2026-09-03-230206-funnel-5tf/stages/stage-4.json` | ?? | — | V12 |
| `experiments/2026-09-04-004509-funnel-5tf/stages/stage-1.json` | ?? | — | V12 |
| `experiments/2026-09-04-004509-funnel-5tf/stages/stage-2.json` | ?? | — | V12 |
| `experiments/2026-09-04-004509-funnel-5tf/stages/stage-3.json` | ?? | — | V12 |
| `experiments/2026-09-04-004509-funnel-5tf/stages/stage-4.json` | ?? | — | V12 |
| `experiments/2026-09-04-0430-gen2/funding-btcusdt-2023-2025.json` | ?? | — | V12 |
| `experiments/2026-09-04-0430-gen2/g3-labels.json` | ?? | — | V12 |
| `experiments/2026-09-04-0430-gen2/orb-review-gpt-oss-120b.md` | ?? | — | V12 |
| `experiments/2026-09-04-0430-gen2/orb-review-minimax-m3.md` | ?? | — | V12 |
| `experiments/2026-09-04-0430-gen2/orb-sweep.env` | ?? | — | V13 |
| `experiments/2026-09-04-0430-gen2/stage-1.json` | ?? | — | V12 |
| `experiments/2026-09-04-0430-gen2/stage-2.json` | ?? | — | V12 |
| `experiments/TRADING_JOURNAL.md` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/PROGRESS.md` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/REPORT.md` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/PROGRESS.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-00.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-01.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-02.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-03.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-04.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-05.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-06.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-07.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-08.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-09.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-10.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/chunks/chunk-11.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/notes/01-taxonomy.md` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/notes/02-antipattern-audit.md` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/notes/03-candidate-shortlist-raw.json` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/notes/03-candidate-shortlist.md` | ?? | — | V12 |
| `experiments/fmz-mine-2026-08-31/notes/04-portability-matrix.md` | ?? | — | V12 |
| `experiments/fmz-synthesis-2026-08-31/LEADERBOARD.md` | ?? | — | V12 |
| `experiments/fmz-synthesis-2026-08-31/SYNTHESIS.md` | ?? | — | V12 |
| `prompts/atr_rsi_mfi_triple.md` | ?? | ?? | V5 |
| `prompts/bbratchet_squeeze_detente.md` | ?? | ?? | V5 |
| `prompts/cci_bb_breakout.md` | ?? | ?? | V5 |
| `prompts/cci_extreme_fade.md` | ?? | ?? | V5 |
| `prompts/cloud_funding_fade.md` | ?? | ?? | V5 |
| `prompts/donchian_center_revert.md` | ?? | ?? | V5 |
| `prompts/donchian_obv_breakout_funding_flush.md` | ?? | ?? | V5 |
| `prompts/donchian_squeeze_supertrend_pivot.md` | ?? | ?? | V5 |
| `prompts/donchian_volatility_burst.md` | ?? | ?? | V5 |
| `prompts/dual_thrust_rvol.md` | ?? | ?? | V5 |
| `prompts/engulfing_volume_llm.md` | ?? | ?? | V5 |
| `prompts/fisher_chandelier_trend.md` | ?? | ?? | V5 |
| `prompts/funding_basis_breakout.md` | ?? | ?? | V5 |
| `prompts/funding_capitulation_flush.md` | ?? | ?? | V5 |
| `prompts/funding_capitulation_long_trap.md` | ?? | ?? | V5 |
| `prompts/funding_exhaustion_snapback.md` | ?? | ?? | V5 |
| `prompts/funding_flow_reversal.md` | ?? | ?? | V5 |
| `prompts/funding_flow_reversal_bear.md` | ?? | ?? | V5 |
| `prompts/hma_accel_trend.md` | ?? | ?? | V5 |
| `prompts/ichimoku_cloud_break.md` | ?? | ?? | V5 |
| `prompts/ichimoku_cloud_rejection.md` | ?? | ?? | V5 |
| `prompts/ichimoku_energy_shift.md` | ?? | ?? | V5 |
| `prompts/ichimoku_funding_reversal.md` | ?? | ?? | V5 |
| `prompts/ichimoku_reversal_bull.md` | ?? | ?? | J3 |
| `prompts/keltner_hold_adaptive.md` | ?? | ?? | V5 |
| `prompts/keltner_squeeze_release.md` | ?? | ?? | V5 |
| `prompts/kumo_ribbon_trend.md` | ?? | ?? | V5 |
| `prompts/liquidation_vwap_reclaim.md` | ?? | ?? | V5 |
| `prompts/macd_trend_confirm.md` | ?? | ?? | V5 |
| `prompts/momentum_keltner_breakout.md` | ?? | ?? | V5 |
| `prompts/obv_accumulation_pullback.md` | ?? | ?? | V5 |
| `prompts/opening_range_break.md` | ?? | ?? | V5 |
| `prompts/orb_design.md` | ?? | ?? | V5 |
| `prompts/pivot_break_structure.md` | ?? | ?? | V5 |
| `prompts/pivot_supertrend_confluence.md` | ?? | ?? | V5 |
| `prompts/ribbon_macd_hull.md` | ?? | ?? | V5 |
| `prompts/starc_cci_revert.md` | ?? | ?? | V5 |
| `prompts/stoch_rsi_turn.md` | ?? | ?? | V5 |
| `prompts/structure_pivot_volregime_bull_leg.md` | ?? | ?? | V5 |
| `prompts/vol_squeeze_momentum_ignition.md` | ?? | ?? | V5 |
| `prompts/volatility_squeeze_supertrend.md` | ?? | ?? | V5 |
| `prompts/vwap_deviation_revert.md` | ?? | ?? | V5 |
| `prompts/vwap_keltner_squeeze_flow_reversal.md` | ?? | ?? | V5 |
| `scratch/breakdown.py` | ?? | ?? | J2 |
| `scratch/finalists.py` | ?? | ?? | J2 |
| `scratch/lb.py` | ?? | ?? | J2 |
| `scratch/offline-opt/INDICATOR_DEFS.md` | ?? | ?? | J2 |
| `scratch/offline-opt/REPORT.md` | ?? | ?? | J2 |
| `scratch/offline-opt/bars/BTC_USD_5m.csv` | ?? | ?? | S6 |
| `scratch/offline-opt/bars/ETH_USD_5m.csv` | ?? | ?? | J2 |
| `scratch/offline-opt/bars/SOL_USD_5m.csv` | ?? | ?? | J2 |
| `scratch/offline-opt/btc_1h_jan03-08.csv` | ?? | ?? | J2 |
| `scratch/offline-opt/golden-btc-1h.csv` | ?? | ?? | S6 |
| `scratch/offline-opt/pine_eval.json` | ?? | ?? | J2 |
| `scratch/offline-opt/regime2-sweep-REPORT.md` | ?? | ?? | V14 |
| `scratch/offline-opt/results.json` | ?? | ?? | J2 |
| `scratch/offline-opt/rider-free-model-sweep.md` | ?? | ?? | J2 |
| `scratch/offline-opt/run.py` | ?? | ?? | J2 |
| `scratch/offline-opt/run_round2.py` | ?? | ?? | J2 |
| `scratch/offline-opt/zen_strip_proxy.py` | ?? | ?? | J2 |
| `scratch/oos_rank.py` | ?? | ?? | J2 |
| `scratch/pine-hunt/REPORT.md` | ?? | ?? | J2 |
| `scratch/pine-hunt/adv_supertrend.pine` | ?? | ?? | J2 |
| `scratch/pine-hunt/auto_detect_ma_rsi.pine` | ?? | ?? | J2 |
| `scratch/pine-hunt/eval_pine_offline.py` | ?? | ?? | J2 |
| `scratch/pine-hunt/flash_strategy.pine` | ?? | ?? | J2 |
| `scratch/pine-hunt/tf_sweep_results.json` | ?? | ?? | J2 |
| `scratch/pine-hunt/trend_vol_breakout.pine` | ?? | ?? | J2 |
| `scripts/caveling/analysis.py` | ?? | ?? | V10 |
| `scripts/caveling/audit.py` | ?? | ?? | V10 |
| `scripts/caveling/capture.py` | ?? | ?? | V10 |
| `scripts/caveling/causal.py` | ?? | ?? | V10 |
| `scripts/caveling/config.json` | ?? | ?? | V10 |
| `scripts/caveling/run.py` | ?? | ?? | V10 |
| `scripts/caveling/runtime.py` | ?? | ?? | V10 |
| `scripts/caveling/test_causal_runner.py` | ?? | ?? | V10 |
| `scripts/caveling/test_experiment.py` | ?? | ?? | V10 |
| `scripts/caveling/test_proxy.py` | ?? | ?? | V10 |
| `scripts/caveling/test_training.py` | ?? | ?? | V10 |
| `scripts/caveling/test_training_limits.py` | ?? | ?? | V10 |
| `scripts/caveling/test_workloads.py` | ?? | ?? | V10 |
| `scripts/caveling/training.py` | ?? | ?? | V10 |
| `scripts/caveling/workloads.py` | ?? | ?? | V10 |
| `scripts/free-llm-proxy.py` | ?? | ?? | V15 |
| `scripts/overnight/README.md` | ?? | ?? | V11 |
| `scripts/overnight/TRADING_JOURNAL_TEMPLATE.md` | ?? | ?? | V11 |
| `scripts/overnight/mine-fmz.py` | ?? | ?? | V11 |
| `scripts/overnight/run-funnel.sh` | ?? | ?? | V11 |
| `scripts/overnight/run-overnight.sh` | ?? | ?? | V11 |
| `scripts/overnight/stage-1-mechanical.py` | ?? | ?? | V11 |
| `scripts/overnight/stage-2-walkforward.py` | ?? | ?? | V11 |
| `scripts/overnight/stage-4-fwd.py` | ?? | ?? | V11 |
| `scripts/run-caveling-xvn-01.command` | ?? | ?? | V10 |
| `scripts/strategies/collect-results.sh` | ?? | ?? | V11 |
| `scripts/strategies/gen-orb.py` | ?? | ?? | V9 |
| `scripts/strategies/gen-orb2.py` | ?? | ?? | V9 |
| `scripts/strategies/gen-strategies-fmz.py` | ?? | ?? | V6 |
| `scripts/strategies/gen-strategies-llm.py` | ?? | ?? | V8 |
| `scripts/strategies/gen-strategies-v2.py` | ?? | ?? | V6 |
| `scripts/strategies/run-12h-sweep.sh` | ?? | ?? | V4 |
| `scripts/strategies/validate-filters.py` | ?? | ?? | V16 |

</details>

<details>
<summary>Untracked strategy libraries (488 paths)</summary>

| Relative path | Mac | dev | Decision |
|---|---|---|---|
| `strategies/library-fmz/atr_rsi_mfi_triple-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/atr_rsi_mfi_triple-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/atr_rsi_mfi_triple-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/atr_rsi_mfi_triple-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/atr_rsi_mfi_triple-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/atr_rsi_mfi_triple-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/atr_rsi_mfi_triple-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/atr_rsi_mfi_triple-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/atr_rsi_mfi_triple-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/atr_rsi_mfi_triple-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/donchian_center_revert-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/donchian_center_revert-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/donchian_center_revert-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/donchian_center_revert-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/donchian_center_revert-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/donchian_center_revert-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/donchian_center_revert-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/donchian_center_revert-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/donchian_center_revert-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/donchian_center_revert-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/dual_thrust_rvol-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/dual_thrust_rvol-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/dual_thrust_rvol-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/dual_thrust_rvol-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/dual_thrust_rvol-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/dual_thrust_rvol-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/dual_thrust_rvol-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/dual_thrust_rvol-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/dual_thrust_rvol-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/dual_thrust_rvol-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/engulfing_volume_llm-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/engulfing_volume_llm-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/engulfing_volume_llm-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/engulfing_volume_llm-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/engulfing_volume_llm-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/engulfing_volume_llm-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/engulfing_volume_llm-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/engulfing_volume_llm-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/engulfing_volume_llm-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/engulfing_volume_llm-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/fisher_chandelier_trend-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/fisher_chandelier_trend-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/fisher_chandelier_trend-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/fisher_chandelier_trend-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/fisher_chandelier_trend-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/fisher_chandelier_trend-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/fisher_chandelier_trend-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/fisher_chandelier_trend-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/fisher_chandelier_trend-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/fisher_chandelier_trend-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/keltner_hold_adaptive-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/keltner_hold_adaptive-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/keltner_hold_adaptive-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/keltner_hold_adaptive-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/keltner_hold_adaptive-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/keltner_hold_adaptive-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/keltner_hold_adaptive-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/keltner_hold_adaptive-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/keltner_hold_adaptive-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/keltner_hold_adaptive-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/kumo_ribbon_trend-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/kumo_ribbon_trend-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/kumo_ribbon_trend-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/kumo_ribbon_trend-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/kumo_ribbon_trend-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/kumo_ribbon_trend-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/kumo_ribbon_trend-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/kumo_ribbon_trend-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/kumo_ribbon_trend-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/kumo_ribbon_trend-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/momentum_keltner_breakout-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/momentum_keltner_breakout-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/momentum_keltner_breakout-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/momentum_keltner_breakout-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/momentum_keltner_breakout-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/momentum_keltner_breakout-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/momentum_keltner_breakout-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/momentum_keltner_breakout-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/momentum_keltner_breakout-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/momentum_keltner_breakout-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/pivot_supertrend_confluence-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/pivot_supertrend_confluence-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/pivot_supertrend_confluence-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/pivot_supertrend_confluence-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/pivot_supertrend_confluence-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/pivot_supertrend_confluence-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/pivot_supertrend_confluence-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/pivot_supertrend_confluence-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/pivot_supertrend_confluence-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/pivot_supertrend_confluence-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/ribbon_macd_hull-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/ribbon_macd_hull-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/ribbon_macd_hull-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/ribbon_macd_hull-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/ribbon_macd_hull-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/ribbon_macd_hull-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/ribbon_macd_hull-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/ribbon_macd_hull-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/ribbon_macd_hull-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/ribbon_macd_hull-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/starc_cci_revert-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/starc_cci_revert-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/starc_cci_revert-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/starc_cci_revert-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/starc_cci_revert-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/starc_cci_revert-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/starc_cci_revert-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/starc_cci_revert-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/starc_cci_revert-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/starc_cci_revert-6h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/volatility_squeeze_supertrend-15m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/volatility_squeeze_supertrend-1d.json` | ?? | ?? | V6 |
| `strategies/library-fmz/volatility_squeeze_supertrend-1h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/volatility_squeeze_supertrend-1m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/volatility_squeeze_supertrend-1w.json` | ?? | ?? | V6 |
| `strategies/library-fmz/volatility_squeeze_supertrend-2h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/volatility_squeeze_supertrend-30m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/volatility_squeeze_supertrend-4h.json` | ?? | ?? | V6 |
| `strategies/library-fmz/volatility_squeeze_supertrend-5m.json` | ?? | ?? | V6 |
| `strategies/library-fmz/volatility_squeeze_supertrend-6h.json` | ?? | ?? | V6 |
| `strategies/library-gemini/donchian_di-15m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di-1d.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di-1h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di-1m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di-1w.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di-2h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di-30m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di-4h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di-5m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di-6h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di_regime-15m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di_regime-1d.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di_regime-1h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di_regime-1m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di_regime-1w.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di_regime-2h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di_regime-30m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di_regime-4h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di_regime-5m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/donchian_di_regime-6h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/supertrend_atr-15m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/supertrend_atr-1d.json` | ?? | ?? | V7 |
| `strategies/library-gemini/supertrend_atr-1h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/supertrend_atr-1m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/supertrend_atr-1w.json` | ?? | ?? | V7 |
| `strategies/library-gemini/supertrend_atr-2h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/supertrend_atr-30m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/supertrend_atr-4h.json` | ?? | ?? | V7 |
| `strategies/library-gemini/supertrend_atr-5m.json` | ?? | ?? | V7 |
| `strategies/library-gemini/supertrend_atr-6h.json` | ?? | ?? | V7 |
| `strategies/library-llm/bbratchet_squeeze_detente-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/bbratchet_squeeze_detente-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/bbratchet_squeeze_detente-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/bbratchet_squeeze_detente-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/bbratchet_squeeze_detente-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/cci_bb_breakout-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/cci_bb_breakout-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/cci_bb_breakout-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/cci_bb_breakout-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/cci_bb_breakout-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/cloud_funding_fade-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/cloud_funding_fade-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/cloud_funding_fade-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/cloud_funding_fade-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/cloud_funding_fade-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/donchian_obv_breakout_funding_flush-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/donchian_obv_breakout_funding_flush-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/donchian_obv_breakout_funding_flush-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/donchian_obv_breakout_funding_flush-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/donchian_obv_breakout_funding_flush-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_basis_breakout-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_basis_breakout-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_basis_breakout-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_basis_breakout-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_basis_breakout-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_capitulation_flush-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_capitulation_flush-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_capitulation_flush-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_capitulation_flush-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_capitulation_flush-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_flow_reversal-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_flow_reversal-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_flow_reversal-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_flow_reversal-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_flow_reversal-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_flow_reversal_bear-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_flow_reversal_bear-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_flow_reversal_bear-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_flow_reversal_bear-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/funding_flow_reversal_bear-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_cloud_rejection-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_cloud_rejection-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_cloud_rejection-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_cloud_rejection-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_cloud_rejection-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_energy_shift-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_energy_shift-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_energy_shift-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_energy_shift-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_energy_shift-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_funding_reversal-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_funding_reversal-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_funding_reversal-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_funding_reversal-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/ichimoku_funding_reversal-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/structure_pivot_volregime_bull_leg-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/structure_pivot_volregime_bull_leg-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/structure_pivot_volregime_bull_leg-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/structure_pivot_volregime_bull_leg-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/structure_pivot_volregime_bull_leg-4h.json` | ?? | ?? | V8 |
| `strategies/library-llm/vwap_keltner_squeeze_flow_reversal-15m.json` | ?? | ?? | V8 |
| `strategies/library-llm/vwap_keltner_squeeze_flow_reversal-1d.json` | ?? | ?? | V8 |
| `strategies/library-llm/vwap_keltner_squeeze_flow_reversal-1h.json` | ?? | ?? | V8 |
| `strategies/library-llm/vwap_keltner_squeeze_flow_reversal-30m.json` | ?? | ?? | V8 |
| `strategies/library-llm/vwap_keltner_squeeze_flow_reversal-4h.json` | ?? | ?? | V8 |
| `strategies/library-orb/orb_bb_regime-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_bb_regime-long-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_bb_regime-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_bb_regime-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_bb_regime-long-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_bb_regime-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_bb_regime-short-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_bb_regime-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_bb_regime-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_bb_regime-short-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_classic-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_classic-long-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_classic-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_classic-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_classic-long-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_classic-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_classic-short-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_classic-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_classic-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_classic-short-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_gap_flow-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_gap_flow-long-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_gap_flow-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_gap_flow-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_gap_flow-long-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_gap_flow-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_gap_flow-short-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_gap_flow-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_gap_flow-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_gap_flow-short-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_kijun_ignition-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_kijun_ignition-long-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_kijun_ignition-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_kijun_ignition-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_kijun_ignition-long-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_kijun_ignition-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_kijun_ignition-short-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_kijun_ignition-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_kijun_ignition-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_kijun_ignition-short-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_participation-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_participation-long-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_participation-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_participation-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_participation-long-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_participation-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_participation-short-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_participation-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_participation-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_participation-short-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_prev_day-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_prev_day-long-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_prev_day-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_prev_day-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_prev_day-long-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_prev_day-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_prev_day-short-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_prev_day-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_prev_day-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_prev_day-short-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_range_quality-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_range_quality-long-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_range_quality-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_range_quality-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_range_quality-long-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_range_quality-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_range_quality-short-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_range_quality-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_range_quality-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_range_quality-short-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_trend_align-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_trend_align-long-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_trend_align-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_trend_align-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_trend_align-long-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_trend_align-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_trend_align-short-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_trend_align-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_trend_align-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_trend_align-short-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vol_tod-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vol_tod-long-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vol_tod-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vol_tod-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vol_tod-long-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vol_tod-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vol_tod-short-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vol_tod-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vol_tod-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vol_tod-short-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vwap_slope-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vwap_slope-long-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vwap_slope-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vwap_slope-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vwap_slope-long-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vwap_slope-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vwap_slope-short-1d.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vwap_slope-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vwap_slope-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb/orb_vwap_slope-short-5m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-adx-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-adx-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-adx-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-adx-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-adx-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-adx-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-plain-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-plain-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-plain-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-plain-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-plain-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-plain-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-rq-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-rq-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-rq-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-rq-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-rq-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor120-rq-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-adx-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-adx-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-adx-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-adx-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-adx-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-adx-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-plain-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-plain-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-plain-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-plain-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-plain-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-plain-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-rq-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-rq-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-rq-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-rq-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-rq-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor30-rq-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-adx-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-adx-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-adx-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-adx-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-adx-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-adx-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-plain-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-plain-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-plain-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-plain-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-plain-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-plain-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-rq-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-rq-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-rq-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-rq-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-rq-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor60-rq-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-adx-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-adx-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-adx-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-adx-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-adx-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-adx-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-plain-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-plain-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-plain-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-plain-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-plain-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-plain-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-rq-long-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-rq-long-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-rq-long-30m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-rq-short-15m.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-rq-short-1h.json` | ?? | ?? | V9 |
| `strategies/library-orb2/nor90-rq-short-30m.json` | ?? | ?? | V9 |
| `strategies/library-v2/README.md` | ?? | ?? | V6 |
| `strategies/library-v2/cci_extreme_fade-15m.json` | ?? | ?? | V6 |
| `strategies/library-v2/cci_extreme_fade-1d.json` | ?? | ?? | V6 |
| `strategies/library-v2/cci_extreme_fade-1h.json` | ?? | ?? | V6 |
| `strategies/library-v2/cci_extreme_fade-1m.json` | ?? | ?? | V6 |
| `strategies/library-v2/cci_extreme_fade-1w.json` | ?? | ?? | V6 |
| `strategies/library-v2/cci_extreme_fade-2h.json` | ?? | ?? | V6 |
| `strategies/library-v2/cci_extreme_fade-30m.json` | ?? | ?? | V6 |
| `strategies/library-v2/cci_extreme_fade-4h.json` | ?? | ?? | V6 |
| `strategies/library-v2/cci_extreme_fade-5m.json` | ?? | ?? | V6 |
| `strategies/library-v2/cci_extreme_fade-6h.json` | ?? | ?? | V6 |
| `strategies/library-v2/hma_accel_trend-15m.json` | ?? | ?? | V6 |
| `strategies/library-v2/hma_accel_trend-1d.json` | ?? | ?? | V6 |
| `strategies/library-v2/hma_accel_trend-1h.json` | ?? | ?? | V6 |
| `strategies/library-v2/hma_accel_trend-1m.json` | ?? | ?? | V6 |
| `strategies/library-v2/hma_accel_trend-1w.json` | ?? | ?? | V6 |
| `strategies/library-v2/hma_accel_trend-2h.json` | ?? | ?? | V6 |
| `strategies/library-v2/hma_accel_trend-30m.json` | ?? | ?? | V6 |
| `strategies/library-v2/hma_accel_trend-4h.json` | ?? | ?? | V6 |
| `strategies/library-v2/hma_accel_trend-5m.json` | ?? | ?? | V6 |
| `strategies/library-v2/hma_accel_trend-6h.json` | ?? | ?? | V6 |
| `strategies/library-v2/ichimoku_cloud_break-15m.json` | ?? | ?? | V6 |
| `strategies/library-v2/ichimoku_cloud_break-1d.json` | ?? | ?? | V6 |
| `strategies/library-v2/ichimoku_cloud_break-1h.json` | ?? | ?? | V6 |
| `strategies/library-v2/ichimoku_cloud_break-1m.json` | ?? | ?? | V6 |
| `strategies/library-v2/ichimoku_cloud_break-1w.json` | ?? | ?? | V6 |
| `strategies/library-v2/ichimoku_cloud_break-2h.json` | ?? | ?? | V6 |
| `strategies/library-v2/ichimoku_cloud_break-30m.json` | ?? | ?? | V6 |
| `strategies/library-v2/ichimoku_cloud_break-4h.json` | ?? | ?? | V6 |
| `strategies/library-v2/ichimoku_cloud_break-5m.json` | ?? | ?? | V6 |
| `strategies/library-v2/ichimoku_cloud_break-6h.json` | ?? | ?? | V6 |
| `strategies/library-v2/keltner_squeeze_release-15m.json` | ?? | ?? | V6 |
| `strategies/library-v2/keltner_squeeze_release-1d.json` | ?? | ?? | V6 |
| `strategies/library-v2/keltner_squeeze_release-1h.json` | ?? | ?? | V6 |
| `strategies/library-v2/keltner_squeeze_release-1m.json` | ?? | ?? | V6 |
| `strategies/library-v2/keltner_squeeze_release-1w.json` | ?? | ?? | V6 |
| `strategies/library-v2/keltner_squeeze_release-2h.json` | ?? | ?? | V6 |
| `strategies/library-v2/keltner_squeeze_release-30m.json` | ?? | ?? | V6 |
| `strategies/library-v2/keltner_squeeze_release-4h.json` | ?? | ?? | V6 |
| `strategies/library-v2/keltner_squeeze_release-5m.json` | ?? | ?? | V6 |
| `strategies/library-v2/keltner_squeeze_release-6h.json` | ?? | ?? | V6 |
| `strategies/library-v2/macd_trend_confirm-15m.json` | ?? | ?? | V6 |
| `strategies/library-v2/macd_trend_confirm-1d.json` | ?? | ?? | V6 |
| `strategies/library-v2/macd_trend_confirm-1h.json` | ?? | ?? | V6 |
| `strategies/library-v2/macd_trend_confirm-1m.json` | ?? | ?? | V6 |
| `strategies/library-v2/macd_trend_confirm-1w.json` | ?? | ?? | V6 |
| `strategies/library-v2/macd_trend_confirm-2h.json` | ?? | ?? | V6 |
| `strategies/library-v2/macd_trend_confirm-30m.json` | ?? | ?? | V6 |
| `strategies/library-v2/macd_trend_confirm-4h.json` | ?? | ?? | V6 |
| `strategies/library-v2/macd_trend_confirm-5m.json` | ?? | ?? | V6 |
| `strategies/library-v2/macd_trend_confirm-6h.json` | ?? | ?? | V6 |
| `strategies/library-v2/obv_accumulation_pullback-15m.json` | ?? | ?? | V6 |
| `strategies/library-v2/obv_accumulation_pullback-1d.json` | ?? | ?? | V6 |
| `strategies/library-v2/obv_accumulation_pullback-1h.json` | ?? | ?? | V6 |
| `strategies/library-v2/obv_accumulation_pullback-1m.json` | ?? | ?? | V6 |
| `strategies/library-v2/obv_accumulation_pullback-1w.json` | ?? | ?? | V6 |
| `strategies/library-v2/obv_accumulation_pullback-2h.json` | ?? | ?? | V6 |
| `strategies/library-v2/obv_accumulation_pullback-30m.json` | ?? | ?? | V6 |
| `strategies/library-v2/obv_accumulation_pullback-4h.json` | ?? | ?? | V6 |
| `strategies/library-v2/obv_accumulation_pullback-5m.json` | ?? | ?? | V6 |
| `strategies/library-v2/obv_accumulation_pullback-6h.json` | ?? | ?? | V6 |
| `strategies/library-v2/opening_range_break-15m.json` | ?? | ?? | V6 |
| `strategies/library-v2/opening_range_break-1d.json` | ?? | ?? | V6 |
| `strategies/library-v2/opening_range_break-1h.json` | ?? | ?? | V6 |
| `strategies/library-v2/opening_range_break-1m.json` | ?? | ?? | V6 |
| `strategies/library-v2/opening_range_break-1w.json` | ?? | ?? | V6 |
| `strategies/library-v2/opening_range_break-2h.json` | ?? | ?? | V6 |
| `strategies/library-v2/opening_range_break-30m.json` | ?? | ?? | V6 |
| `strategies/library-v2/opening_range_break-4h.json` | ?? | ?? | V6 |
| `strategies/library-v2/opening_range_break-5m.json` | ?? | ?? | V6 |
| `strategies/library-v2/opening_range_break-6h.json` | ?? | ?? | V6 |
| `strategies/library-v2/pivot_break_structure-15m.json` | ?? | ?? | V6 |
| `strategies/library-v2/pivot_break_structure-1d.json` | ?? | ?? | V6 |
| `strategies/library-v2/pivot_break_structure-1h.json` | ?? | ?? | V6 |
| `strategies/library-v2/pivot_break_structure-1m.json` | ?? | ?? | V6 |
| `strategies/library-v2/pivot_break_structure-1w.json` | ?? | ?? | V6 |
| `strategies/library-v2/pivot_break_structure-2h.json` | ?? | ?? | V6 |
| `strategies/library-v2/pivot_break_structure-30m.json` | ?? | ?? | V6 |
| `strategies/library-v2/pivot_break_structure-4h.json` | ?? | ?? | V6 |
| `strategies/library-v2/pivot_break_structure-5m.json` | ?? | ?? | V6 |
| `strategies/library-v2/pivot_break_structure-6h.json` | ?? | ?? | V6 |
| `strategies/library-v2/stoch_rsi_turn-15m.json` | ?? | ?? | V6 |
| `strategies/library-v2/stoch_rsi_turn-1d.json` | ?? | ?? | V6 |
| `strategies/library-v2/stoch_rsi_turn-1h.json` | ?? | ?? | V6 |
| `strategies/library-v2/stoch_rsi_turn-1m.json` | ?? | ?? | V6 |
| `strategies/library-v2/stoch_rsi_turn-1w.json` | ?? | ?? | V6 |
| `strategies/library-v2/stoch_rsi_turn-2h.json` | ?? | ?? | V6 |
| `strategies/library-v2/stoch_rsi_turn-30m.json` | ?? | ?? | V6 |
| `strategies/library-v2/stoch_rsi_turn-4h.json` | ?? | ?? | V6 |
| `strategies/library-v2/stoch_rsi_turn-5m.json` | ?? | ?? | V6 |
| `strategies/library-v2/stoch_rsi_turn-6h.json` | ?? | ?? | V6 |
| `strategies/library-v2/vwap_deviation_revert-15m.json` | ?? | ?? | V6 |
| `strategies/library-v2/vwap_deviation_revert-1d.json` | ?? | ?? | V6 |
| `strategies/library-v2/vwap_deviation_revert-1h.json` | ?? | ?? | V6 |
| `strategies/library-v2/vwap_deviation_revert-1m.json` | ?? | ?? | V6 |
| `strategies/library-v2/vwap_deviation_revert-1w.json` | ?? | ?? | V6 |
| `strategies/library-v2/vwap_deviation_revert-2h.json` | ?? | ?? | V6 |
| `strategies/library-v2/vwap_deviation_revert-30m.json` | ?? | ?? | V6 |
| `strategies/library-v2/vwap_deviation_revert-4h.json` | ?? | ?? | V6 |
| `strategies/library-v2/vwap_deviation_revert-5m.json` | ?? | ?? | V6 |
| `strategies/library-v2/vwap_deviation_revert-6h.json` | ?? | ?? | V6 |

</details>

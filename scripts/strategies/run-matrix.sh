#!/usr/bin/env bash
# Fan out eval runs across (strategy, scenario, asset, timeframe) cells.
# Each synchronous backtest returns a complete Run on stdout; diagnostics go to stderr.
#
# Usage: scripts/strategies/run-matrix.sh <strategies_csv> <assets_csv> <tfs_csv> <scenarios_csv>
# Defaults: 5 families on BTC at 1h across 4 scenarios
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."

STRATEGIES="${1:-donchian_di,supertrend_atr,ema_regime_pullback,bollinger_pctb,rsi_mfi_confirm}"
ASSETS="${2:-BTC}"
TFS="${3:-1h}"
SCENARIOS="${4:-crypto-bull-q1-2025,crypto-bear-q3-2024,crypto-rangebound-q2-2025,flash-crash-aug-2024}"

# Expect the operator's configured provider API key to be exported in the environment.

OUT_DIR="data/eval-results"
LOG_DIR="logs/eval-runs"
mkdir -p "$OUT_DIR" "$LOG_DIR"
result=$(mktemp "$OUT_DIR/.run.XXXXXX")
trap 'rm -f -- "$result"' EXIT

total=0
ok=0
fail=0

IFS=',' read -ra S_ARR <<< "$STRATEGIES"
IFS=',' read -ra A_ARR <<< "$ASSETS"
IFS=',' read -ra T_ARR <<< "$TFS"
IFS=',' read -ra C_ARR <<< "$SCENARIOS"

for fam in "${S_ARR[@]}"; do
  for tf in "${T_ARR[@]}"; do
    sid="${fam}-${tf}"
    # Ensure strategy is registered
    if ! [[ -f "${XVN_HOME:-$HOME/.xvn}/strategies/${sid}.json" ]]; then
      xvn strategy new --from-file "strategies/library/${sid}.json" > /dev/null
    fi
    for asset in "${A_ARR[@]}"; do
      for sc in "${C_ARR[@]}"; do
        total=$((total+1))
        ts=$(date -u +%H%M%S)
        log="$LOG_DIR/${fam}_${tf}_${asset//\//_}_${sc}_${ts}.log"
        echo "[$(date -u +%H:%M:%S)] $total ${sid} ${asset} ${sc}"
        if ! xvn eval run --strategy "$sid" --scenario "$sc" --assets "$asset" \
             --mode backtest --json >"$result" 2>"$log" ||
           ! RID=$(jq -er '.id | select(type == "string" and test("^[0-9A-HJKMNP-TV-Z]{26}$"))' "$result") ||
           ! STATUS=$(jq -er '.status | strings' "$result"); then
          fail=$((fail+1))
          echo "  -> FAIL (invalid or missing run; see $log)" >&2
          continue
        fi
        mv -- "$result" "$OUT_DIR/${RID}.json"
        jq -n --arg run_id "$RID" --arg strategy "$sid" --arg tf "$tf" \
          --arg asset "$asset" --arg scenario "$sc" --arg status "$STATUS" \
          '{ $run_id, $strategy, $tf, $asset, $scenario, $status }' > "$OUT_DIR/${RID}.meta.json"
        if [[ "$STATUS" == "completed" ]]; then
          ok=$((ok+1))
          echo "  -> ok $RID"
        else
          fail=$((fail+1))
          echo "  -> FAIL ($RID: $STATUS)" >&2
        fi
      done
    done
  done
done

echo ""
echo "=== done: $total cells, $ok ok, $fail fail ==="
((fail == 0))

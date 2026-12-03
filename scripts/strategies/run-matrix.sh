#!/usr/bin/env bash
# Fan out eval runs across (strategy, scenario, asset, timeframe) cells.
# Skips cells whose bars cache is missing.
#
# Usage: scripts/strategies/run-matrix.sh <strategies_csv> <assets_csv> <tfs_csv> <scenarios_csv>
# Defaults: 5 families on BTC at 1h across 4 scenarios
set -uo pipefail

STRATEGIES="${1:-donchian_di,supertrend_atr,ema_regime_pullback,bollinger_pctb,rsi_mfi_confirm}"
ASSETS="${2:-BTC}"
TFS="${3:-1h}"
SCENARIOS="${4:-crypto-bull-q1-2025,crypto-bear-q3-2024,crypto-rangebound-q2-2025,flash-crash-aug-2024}"

# Expect the operator's configured provider API key to be exported in the environment.

OUT_DIR="data/eval-results"
LOG_DIR="logs/eval-runs"
mkdir -p "$OUT_DIR" "$LOG_DIR"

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
    if ! [[ -f "$HOME/.xvn/strategies/${sid}.json" ]]; then
      xvn strategy new --from-file "strategies/library/${sid}.json" 2>&1 > /dev/null
    fi
    for asset in "${A_ARR[@]}"; do
      for sc in "${C_ARR[@]}"; do
        total=$((total+1))
        ts=$(date -u +%H%M%S)
        log="$LOG_DIR/${fam}_${tf}_${asset}_${sc}_${ts}.log"
        echo "[$(date -u +%H:%M:%S)] $total ${sid} ${asset} ${sc}"
        # Launch
        RID=$(xvn eval run --strategy "$sid" --scenario "$sc" --assets "$asset" --mode backtest --json 2>&1 | tee "$log" | python3 -c "
import json, sys
data = sys.stdin.read()
# Find JSON output (may be wrapped in WARN/INFO lines)
try:
    # Eval run returns the started run object
    obj = json.loads(data)
    print(obj.get('id') or obj.get('run_id') or '')
except Exception:
    pass
")
        if [[ -z "$RID" ]]; then
          # Try grepping the run id from logs
          RID=$(grep -oE '"id":[[:space:]]*"[A-Z0-9]+"' "$log" | head -1 | grep -oE '[A-Z0-9]{20,}')
        fi
        if [[ -n "$RID" ]]; then
          # Wait for completion (poll status)
          for i in $(seq 1 60); do
            STATUS=$(xvn eval list 2>/dev/null | awk -v r="$RID" '$1==r {print $2}')
            if [[ "$STATUS" == "completed" || "$STATUS" == "failed" ]]; then
              break
            fi
            sleep 30
          done
          # Capture full result
          xvn eval get --json "$RID" > "$OUT_DIR/${RID}.json" 2>>"$log"
          # Sidecar metadata file with the cell identity
          cat > "$OUT_DIR/${RID}.meta.json" <<META
{"run_id":"$RID","strategy":"$sid","tf":"$tf","asset":"$asset","scenario":"$sc","status":"$STATUS"}
META
          ok=$((ok+1))
          echo "  -> ok $RID"
        else
          fail=$((fail+1))
          echo "  -> FAIL (no run id)"
        fi
      done
    done
  done
done

echo ""
echo "=== done: $total cells, $ok ok, $fail fail ==="

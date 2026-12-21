#!/usr/bin/env bash
# tr_sweep_overnight.sh — sequentially launch the TR-param sweep + Hour+ATR
# overnight. Waits for any currently-running backtest to finish before
# starting the first one.
#
# Sequence (after current backtest done):
#   1. run013_check       — H003 slippage stress (already started, just wait)
#   2. run014_hour_atr    — Option A (Hour+ATR filter, FULL 6.5y range)
#   3. run015_tr_22x13    — H010 sweep: smallest TR bar (OOS only)
#   4. run016_tr_30x18    — H010 sweep
#   5. run017_tr_60x35    — H010 sweep
#   6. run018_tr_88x52    — H010 sweep: largest TR bar
#
# Each step:
#   - wait for prior process to exit
#   - launch backtest via bt.sh
#   - record exit time
#
# Total expected wall time: ~10-12h. Should finish by ~08:00 the next morning.

set -uo pipefail   # no -e: we want to continue on individual failures

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"

# Wait helper — polls every 60s until $1 (PID) exits, then returns.
wait_for_pid() {
  local pid="$1"
  while ps -p "$pid" > /dev/null 2>&1; do sleep 60; done
}

# Find currently-running backtest_runner PID (if any).
CURRENT_PID=$(pgrep -n -f "target/release/backtest_runner" || echo "")
if [[ -n "$CURRENT_PID" ]]; then
  echo "[$(date +%H:%M)] Waiting for current backtest PID=$CURRENT_PID..."
  wait_for_pid "$CURRENT_PID"
  echo "[$(date +%H:%M)] Prior backtest finished."
  # Best-effort finalize whichever run was running (run013 most likely)
  sleep 5
  ./scripts/bt/bt.sh finalize run013 2>&1 | tail -2 || true
fi

# Define the sweep queue: id : config
declare -a SWEEP=(
  "run014:services/nautilus_service/config/backtest_hour_atr.toml:Option A Hour+ATR filter FULL 6.5y"
  "run015:services/nautilus_service/config/backtest_tr_22x13.toml:H010 TR sweep 22x13 OOS"
  "run016:services/nautilus_service/config/backtest_tr_30x18.toml:H010 TR sweep 30x18 OOS"
  "run017:services/nautilus_service/config/backtest_tr_60x35.toml:H010 TR sweep 60x35 OOS"
  "run018:services/nautilus_service/config/backtest_tr_88x52.toml:H010 TR sweep 88x52 OOS"
)

for entry in "${SWEEP[@]}"; do
  IFS=':' read -r run_id config_path note <<< "$entry"
  echo ""
  echo "[$(date +%H:%M)] Starting $run_id ($note)"
  ./scripts/bt/bt.sh run "$config_path" --id "$run_id" --note "$note" --allow-dirty 2>&1 | tail -4
  # Get the PID we just launched
  sleep 5
  pid=$(pgrep -n -f "target/release/backtest_runner" || echo "")
  if [[ -z "$pid" ]]; then
    echo "[$(date +%H:%M)] ERROR: $run_id failed to launch, skipping"
    continue
  fi
  wait_for_pid "$pid"
  echo "[$(date +%H:%M)] $run_id finished, finalizing..."
  sleep 5
  ./scripts/bt/bt.sh finalize "$run_id" 2>&1 | tail -2 || echo "[$(date +%H:%M)] finalize $run_id had errors"
done

echo ""
echo "[$(date +%H:%M)] === TR-SWEEP COMPLETE ==="
./scripts/bt/bt.sh status

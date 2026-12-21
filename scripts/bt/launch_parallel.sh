#!/usr/bin/env bash
# launch_parallel.sh — launch N backtests in parallel with a concurrency cap.
#
# Usage:
#   launch_parallel.sh \
#       --ids   run014,run015,run016 \
#       --configs path/a.toml,path/b.toml,path/c.toml \
#       --max-parallel 2 \
#       [--note "..."] [--allow-dirty] [--notes-csv "a;b;c"]
#
# Behaviour:
#   - Pairs ids with configs by position (must be the same length).
#   - Launches via scripts/bt/bt.sh run.
#   - Caps the number of concurrent backtest_runner PIDs at --max-parallel
#     (hard ceiling 3 regardless of what the caller passes — Mac has limited
#     disk/memory and 3 concurrent 2-3h backtests already approaches the
#     contention limit).
#   - Waits for ALL launched runs to finish before returning.
#   - Does NOT finalize — caller is expected to invoke bt.sh finalize
#     per-id after this returns. Keeps roles disjoint.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BT="$REPO_ROOT/scripts/bt/bt.sh"

HARD_CAP=3

ids_csv=""
configs_csv=""
notes_csv=""
note=""
max_parallel=1
allow_dirty=""

while (( "$#" )); do
  case "$1" in
    --ids)           ids_csv="$2";   shift 2 ;;
    --configs)       configs_csv="$2"; shift 2 ;;
    --notes-csv)     notes_csv="$2"; shift 2 ;;
    --note)          note="$2";      shift 2 ;;
    --max-parallel)  max_parallel="$2"; shift 2 ;;
    --allow-dirty)   allow_dirty="--allow-dirty"; shift ;;
    *) echo "unknown arg: $1" >&2; exit 1 ;;
  esac
done

[[ -z "$ids_csv"     ]] && { echo "missing --ids" >&2; exit 1; }
[[ -z "$configs_csv" ]] && { echo "missing --configs" >&2; exit 1; }

IFS=',' read -ra IDS     <<< "$ids_csv"
IFS=',' read -ra CONFIGS <<< "$configs_csv"
IFS=';' read -ra NOTES   <<< "${notes_csv:-}"

if (( ${#IDS[@]} != ${#CONFIGS[@]} )); then
  echo "ABORT: --ids has ${#IDS[@]} entries but --configs has ${#CONFIGS[@]}" >&2
  exit 1
fi

# Clamp max_parallel to HARD_CAP. Loud — the agent prompt warns about this too.
if (( max_parallel > HARD_CAP )); then
  echo "[launch_parallel] WARNING: --max-parallel=$max_parallel clamped to HARD_CAP=$HARD_CAP" >&2
  max_parallel=$HARD_CAP
fi
if (( max_parallel < 1 )); then max_parallel=1; fi

echo "[launch_parallel] launching ${#IDS[@]} run(s) with concurrency=$max_parallel (hard cap $HARD_CAP)"

# Track PIDs we launched, NOT every backtest_runner process (the user may
# have unrelated runs going). We only care about ours.
declare -a OUR_PIDS=()
declare -a OUR_IDS=()

count_alive() {
  local alive=0
  for p in "${OUR_PIDS[@]}"; do
    if ps -p "$p" > /dev/null 2>&1; then alive=$((alive + 1)); fi
  done
  echo $alive
}

wait_for_slot() {
  while (( $(count_alive) >= max_parallel )); do
    sleep 30
  done
}

for i in "${!IDS[@]}"; do
  run_id="${IDS[$i]}"
  cfg="${CONFIGS[$i]}"
  per_note="${NOTES[$i]:-$note}"

  wait_for_slot

  echo "[launch_parallel] $(date +%H:%M) → starting $run_id ($cfg)"
  "$BT" run "$cfg" --id "$run_id" --note "$per_note" $allow_dirty 2>&1 | tail -4

  # Give bt.sh a moment to fork and write the running marker
  sleep 3
  pid=$(python3 -c "
import json, sys
try:
    print(json.load(open('$REPO_ROOT/experiments/runs/$run_id.json'))['pid'])
except Exception as e:
    sys.stderr.write(str(e) + '\n'); sys.exit(1)
")
  if [[ -z "$pid" ]]; then
    echo "[launch_parallel] ERROR: could not read pid for $run_id, skipping" >&2
    continue
  fi
  OUR_PIDS+=("$pid")
  OUR_IDS+=("$run_id")
  echo "[launch_parallel] $run_id pid=$pid"
done

echo "[launch_parallel] all launched. Waiting on ${#OUR_PIDS[@]} pid(s)..."
for i in "${!OUR_PIDS[@]}"; do
  pid="${OUR_PIDS[$i]}"
  rid="${OUR_IDS[$i]}"
  while ps -p "$pid" > /dev/null 2>&1; do sleep 30; done
  echo "[launch_parallel] $(date +%H:%M) ✓ $rid (pid=$pid) exited"
done

echo "[launch_parallel] done. Caller should now run \`bt.sh finalize <id>\` for each."

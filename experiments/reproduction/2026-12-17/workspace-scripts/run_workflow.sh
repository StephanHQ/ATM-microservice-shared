#!/bin/bash
set -euo pipefail

source /Volumes/ATM_project/atm-btc-research/env.sh
bin="$ATM_RESEARCH_ROOT/repo/services/nautilus_service/target/release"
catalog="$ATM_RESEARCH_ROOT/discovery-catalog"
logs="$ATM_RESEARCH_ROOT/logs"
manifest="$catalog/agg_meta/BTCUSD-INVERSE_BYBIT.json"
build_pid=$1
analysis_python=/Volumes/ATM_project/_von_interner_platte_2026-11-14/nautilus_env/bin/python
printf '%s\n' "$$" > "$logs/workflow.pid"

while [[ ! -x "$bin/historical_aggregator" ]] && kill -0 "$build_pid" 2>/dev/null; do
    sleep 15
done
test -x "$bin/historical_aggregator"

if [[ ! -s "$manifest" ]]; then
    "$bin/historical_aggregator" --catalog "$catalog" \
        --instrument-id BTCUSD-INVERSE.BYBIT --start 2019-10-01 --end 2025-01-01 \
        --session-kinds DAILY,4H,RTH,GLOBEX --profile-interval-ms 30000 --price-tick 0.5 \
        > "$logs/aggregation.log" 2>&1
fi
python3 - "$manifest" <<'PY'
import json
import sys

with open(sys.argv[1]) as file:
    manifest = json.load(file)
assert manifest["fsm_hash"] == "587d30d7bc53d31c"
assert manifest["covered_start"] == "2019-10-01"
assert manifest["covered_end"] == "2025-01-01"
PY

while kill -0 "$build_pid" 2>/dev/null; do
    sleep 15
done
test -x "$bin/backtest_runner"

run() {
    bash "$ATM_RESEARCH_ROOT/build/run_experiment.sh" "$@"
}

cctr_sanity=failed
if run run019 'CCTR sanity. Stock config window. Verified Bybit funding.'; then
    cctr_sanity=passed
fi
range_sanity=failed
if run run020 'Range SFP sanity. Stock config window. Verified Bybit funding.' &&
    "$analysis_python" "$ATM_RESEARCH_ROOT/build/range_census_gate.py" \
        "$ATM_RESEARCH_ROOT/outputs/run020" "$logs/run020.log" &&
    PYTHONPATH="$ATM_RESEARCH_ROOT/build/pydeps" "$analysis_python" \
        "$ATM_RESEARCH_ROOT/repo/scripts/audit_sfp_census.py" \
        --census "$ATM_RESEARCH_ROOT/outputs/run020/census" --month 2024-08 \
        > "$logs/range-tape-audit.log" 2>&1; then
    range_sanity=passed
fi

if [[ "$cctr_sanity" == passed ]]; then
    run run021 'CCTR baseline. 2019-10-01 through 2024-12-31 UTC. Verified Bybit funding.'
    python3 "$ATM_RESEARCH_ROOT/build/report_baseline.py" "$ATM_RESEARCH_ROOT/outputs/run021"
else
    echo 'The CCTR sanity run requires investigation before the baseline.' >&2
fi

if [[ "$range_sanity" == passed ]]; then
    run run022 'SFP discovery episode census. Sealed holdout.'
    "$analysis_python" "$ATM_RESEARCH_ROOT/build/range_census_gate.py" \
        "$ATM_RESEARCH_ROOT/outputs/run022" "$logs/run022.log"
else
    echo 'The range sanity census requires investigation before full discovery.' >&2
    exit 1
fi

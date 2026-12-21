#!/bin/bash
set -euo pipefail

source /Volumes/ATM_project/atm-btc-research/env.sh
root=$ATM_RESEARCH_ROOT
analysis_python=/Volumes/ATM_project/_von_interner_platte_2026-11-14/nautilus_env/bin/python
runner="$root/repo-sfp/services/nautilus_service/target/release/backtest_runner"
build_pid=$1
while kill -0 "$build_pid" 2>/dev/null; do sleep 15; done
grep -q 'Finished.*release' "$root/logs/sfp-capture-build.log"
git -C "$root/repo-sfp" diff --binary HEAD | cmp - "$root/sfp-capture.patch"

replay() {
    local stage=$1
    STRATEGY_DEBUG_DIR="$root/outputs/$stage" RUST_LOG='warn,nautilus_trading=warn,nautilus_backtest=warn' \
        "$runner" --config "$root/configs/$stage.toml" --no-resume > "$root/logs/$stage.log" 2>&1
    "$analysis_python" "$root/build/range_census_gate.py" \
        "$root/outputs/$stage" "$root/logs/$stage.log"
}

replay sfp-probe
cmp "$root/outputs/sfp-probe/census-gate.json" "$root/outputs/run020/census-gate.json"
cmp "$root/outputs/sfp-probe"/equity_*.csv "$root/outputs/run020"/equity_*.csv
"$analysis_python" - "$root/outputs/sfp-probe" <<'PY'
from pathlib import Path
import sys
import pandas as pd
import pyarrow.parquet as pq

directory = Path(sys.argv[1])
bars = pd.read_csv(directory / 'debug_range_trading.csv')
assert len(bars) > 18_000
assert bars['ts_ms'].is_monotonic_increasing and bars['ts_ms'].is_unique
census_path, = (directory / 'census').rglob('*.parquet')
census = pq.ParquetFile(census_path).read().to_pandas()
census['ts_ms'] = census['ts_event'] // 1_000_000
joined = census.merge(bars, how='left', on='ts_ms', validate='many_to_one')
assert len(joined) == 358
for column in ('open', 'high', 'low', 'close'):
    assert (joined['bar_' + column] == joined[column]).all(), column
print(f'Bar export verified against all {len(joined)} census records')
PY

discovery_gate="$root/outputs/run022/census-gate.json"
while [[ ! -s "$discovery_gate" ]] && kill -0 67697 2>/dev/null; do sleep 15; done
for attempt in 1 2 3; do
    [[ -s "$discovery_gate" ]] && break
    sleep 10
done
test -s "$discovery_gate"
power=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["can_reach_500_sweep_episodes_per_cell"])' "$discovery_gate")
if [[ "$power" != True ]]; then
    echo 'The census cannot supply 500 sweep episodes per cell. The study stops at the census gate.'
    exit 0
fi

replay sfp-capture
cmp "$root/outputs/sfp-capture/census-gate.json" "$discovery_gate"
cmp "$root/outputs/sfp-capture"/equity_*.csv "$root/outputs/run022"/equity_*.csv
grep -Fq 'Processed 636904167 trade ticks' "$root/logs/sfp-capture.log"
PYTHONPATH="$root/build/pydeps" POLARS_MAX_THREADS=4 OPENBLAS_NUM_THREADS=2 \
    "$analysis_python" "$root/build/sfp_study.py" \
    "$root/outputs/sfp-capture/debug_range_trading.csv" "$root/outputs/sfp-capture"

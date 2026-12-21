#!/bin/bash
set -euo pipefail

source /Volumes/ATM_project/atm-btc-research/env.sh
run_id=$1
note=$2
repo="$ATM_RESEARCH_ROOT/repo"
output="$ATM_RESEARCH_ROOT/outputs/$run_id"
log="$ATM_RESEARCH_ROOT/logs/$run_id.log"
snapshot="$repo/experiments/configs/$run_id.toml"
record="$repo/experiments/runs/$run_id.json"

cd "$repo"
if [[ -s "$record" ]] && python3 -c 'import json, sys; sys.exit(json.load(open(sys.argv[1]))["state"] != "done")' "$record"; then
    echo "$run_id is already finalized."
    exit 0
fi
redis_url=$(python3 -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["output"]["redis_url"])' \
    "$ATM_RESEARCH_ROOT/configs/$run_id.toml")
"$ATM_RESEARCH_ROOT/toolchains/redis-7.4.12/src/redis-cli" -u "$redis_url" ping | grep -qx PONG
if [[ -e exports && ! -L exports ]]; then
    echo 'Expected a disposable exports link in the isolated checkout.' >&2
    exit 1
fi
ln -sfn "$output" exports
if [[ ! -e "$record" ]]; then
    git diff --binary HEAD | cmp - "$ATM_RESEARCH_ROOT/research-replay.patch"
    patch_sha=$(shasum -a 256 "$ATM_RESEARCH_ROOT/research-replay.patch" | awk '{print $1}')
    scripts/bt/bt.sh run "$ATM_RESEARCH_ROOT/configs/$run_id.toml" --id "$run_id" \
        --note "$note Local build and replay repairs SHA256 $patch_sha." --allow-dirty
fi

pid=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["pid"])' "$record")
while ps -p "$pid" -o command= | grep -Fq backtest_runner; do
    sleep 15
done

if [[ ! -s "$log" ]] || ! grep -Fq 'Results written to:' "$log"; then
    echo "$run_id stopped before writing results. See $log" >&2
    exit 1
fi
if ! grep -Fq 'Trade exits written to:' "$log" && ! grep -Eq '^Round-trips:[[:space:]]+0$' "$log"; then
    echo "$run_id stopped before writing trade exits. See $log" >&2
    exit 1
fi

cmp "$snapshot" "$ATM_RESEARCH_ROOT/configs/$run_id.toml"
python3 - "$snapshot" "$log" "$ATM_RESEARCH_ROOT/outputs/discovery-tape-rows.json" <<'PY'
import json
import re
import sys
import tomllib
from pathlib import Path

config = tomllib.loads(Path(sys.argv[1]).read_text())["data"]
log = Path(sys.argv[2]).read_text()
rows = json.loads(Path(sys.argv[3]).read_text())["rows_by_utc_day"]
expected = sum(
    count for day, count in rows.items()
    if config["start_date"] <= day < config["end_date"]
)
processed = re.findall(r"Processed (\d+) trade ticks", log)
assert processed and int(processed[-1]) == expected, (processed, expected)
print(f"Reconciled {expected:,} processed ticks with the tape inventory")
PY
scripts/bt/bt.sh finalize "$run_id"
python3 "$ATM_RESEARCH_ROOT/build/record_csv_stats.py" "$record" "$snapshot"

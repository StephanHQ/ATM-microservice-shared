#!/usr/bin/env bash
# derive_walkfwd_configs.sh — split a base config into train + test configs.
#
# Usage:  derive_walkfwd_configs.sh <base.toml> <run_id_prefix>
#
# Produces two snapshot configs under experiments/configs/:
#   <run_id_prefix>_train.toml  (start=2019-10-01, end=2022-12-31)
#   <run_id_prefix>_test.toml   (start=2023-01-01, end=2024-12-31)
#
# Never later: the trades of 2025 are void, and 2026 is sealed for the final test.
#
# Strict rule: NO parameter changes between train and test. The split is
# purely on the [data] start_date / end_date keys.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
EXP_DIR="$REPO_ROOT/experiments"

base="${1:-}"
prefix="${2:-}"

if [[ -z "$base" || -z "$prefix" ]]; then
  echo "usage: derive_walkfwd_configs.sh <base.toml> <run_id_prefix>" >&2
  exit 1
fi
[[ ! -f "$base" ]] && { echo "base config not found: $base" >&2; exit 1; }

mkdir -p "$EXP_DIR/configs"

derive() {
  local out="$1" start="$2" end="$3"
  python3 - "$base" "$out" "$start" "$end" <<'PYEOF'
import sys, re
base, out, start, end = sys.argv[1:]
text = open(base).read()
text = re.sub(r'^(\s*start_date\s*=\s*)"[^"]*"', f'\\1"{start}"', text, count=1, flags=re.M)
text = re.sub(r'^(\s*end_date\s*=\s*)"[^"]*"',   f'\\1"{end}"',   text, count=1, flags=re.M)
open(out, "w").write(text)
PYEOF
}

train_out="$EXP_DIR/configs/${prefix}_train.toml"
test_out="$EXP_DIR/configs/${prefix}_test.toml"

derive "$train_out" "2019-10-01" "2022-12-31"
derive "$test_out"  "2023-01-01" "2024-12-31"

echo "[walkfwd] train → $train_out"
echo "[walkfwd] test  → $test_out"

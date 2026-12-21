#!/usr/bin/env bash
# derive_asset_configs.sh — derive per-asset configs from a base config.
#
# Usage:  derive_asset_configs.sh <base.toml> <run_id_prefix>
#
# Produces up to 6 configs under experiments/configs/:
#   <prefix>_btc.toml     (BTCUSD-INVERSE.BYBIT,    inverse,   price_tick=0.5)
#   <prefix>_eth.toml     (ETHUSD-INVERSE.BYBIT,    inverse,   price_tick=0.01)
#   <prefix>_sol.toml     (SOLUSDT-LINEAR.BYBIT,    linear,    price_tick=0.0001)
#   <prefix>_bnb.toml     (BNBUSDT-LINEAR.BYBIT,    linear,    price_tick=0.01)
#   <prefix>_doge.toml    (DOGEUSDT-LINEAR.BYBIT,   linear,    price_tick=0.000001)
#   <prefix>_xrp.toml     (XRPUSDT-LINEAR.BYBIT,    linear,    price_tick=0.00001)
#
# Behaviour:
#   - Strategy / risk / execution params come from the base.
#   - Only [instrument].instrument_id, [instrument].product_type, and
#     [aggregator].price_tick are overridden.
#   - Pre-flight: skip an asset (with stderr warning) if its
#     agg_meta/<asset>.json is missing — H002 is blocked-on-aggregator-data
#     and silently launching against a missing catalog wastes 2-3h.
#   - Prints to stdout the comma-separated list of produced config paths
#     (so the orchestrator can pipe straight into launch_parallel.sh).

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
EXP_DIR="$REPO_ROOT/experiments"

base="${1:-}"
prefix="${2:-}"

if [[ -z "$base" || -z "$prefix" ]]; then
  echo "usage: derive_asset_configs.sh <base.toml> <run_id_prefix>" >&2
  exit 1
fi
[[ ! -f "$base" ]] && { echo "base config not found: $base" >&2; exit 1; }
mkdir -p "$EXP_DIR/configs"

# Resolve catalog_path from base config's [data] section. agg_meta lives at
# <catalog_path>/agg_meta/<safe_instrument_id>.json — agg_manifest.rs uses a
# replace('.', '_').replace('-', '_').replace('/', '_') normalization (see
# services/nautilus_service/src/agg_manifest.rs).
CATALOG_PATH=$(awk -F'=' '/^[[:space:]]*catalog_path[[:space:]]*=/ { gsub(/[ "]/, "", $2); print $2; exit }' "$base")
if [[ -z "$CATALOG_PATH" ]]; then
  echo "[asset] WARN: catalog_path not found in $base; falling back to /Volumes/ATM_project/nautilus_catalog" >&2
  CATALOG_PATH="/Volumes/ATM_project/nautilus_catalog"
fi
META_DIR="$CATALOG_PATH/agg_meta"

safe_id() {
  # Mirror agg_manifest.rs: replace . / : with _, leave dashes intact
  echo "$1" | tr '.:/' '___'
}

# slug : instrument_id : product_type : price_tick
ASSETS=(
  "btc:BTCUSD-INVERSE.BYBIT:inverse:0.5"
  "eth:ETHUSD-INVERSE.BYBIT:inverse:0.01"
  "sol:SOLUSDT-LINEAR.BYBIT:linear:0.0001"
  "bnb:BNBUSDT-LINEAR.BYBIT:linear:0.01"
  "doge:DOGEUSDT-LINEAR.BYBIT:linear:0.000001"
  "xrp:XRPUSDT-LINEAR.BYBIT:linear:0.00001"
)

produced=()

for entry in "${ASSETS[@]}"; do
  IFS=':' read -r slug iid ptype ptick <<< "$entry"

  safe=$(safe_id "$iid")
  meta="$META_DIR/$safe.json"
  if [[ ! -f "$meta" ]]; then
    echo "[asset] skip $slug — no catalog meta at $meta" >&2
    continue
  fi

  out="$EXP_DIR/configs/${prefix}_${slug}.toml"
  python3 - "$base" "$out" "$iid" "$ptype" "$ptick" <<'PYEOF'
import sys, re
base, out, iid, ptype, ptick = sys.argv[1:]
text = open(base).read()
# instrument_id (first match only — the only one lives under [instrument])
text = re.sub(r'^(\s*instrument_id\s*=\s*)"[^"]*"', f'\\1"{iid}"',  text, count=1, flags=re.M)
text = re.sub(r'^(\s*product_type\s*=\s*)"[^"]*"',  f'\\1"{ptype}"', text, count=1, flags=re.M)
# price_tick lives under [aggregator]; numeric assignment, not quoted
text = re.sub(r'^(\s*price_tick\s*=\s*)[0-9.eE+\-]+', f'\\g<1>{ptick}', text, count=1, flags=re.M)
open(out, "w").write(text)
PYEOF
  echo "[asset] $slug → $out" >&2
  produced+=("$out")
done

if (( ${#produced[@]} == 0 )); then
  echo "[asset] FATAL: no asset configs produced — all agg_meta missing" >&2
  exit 2
fi

# Emit comma-separated paths on stdout for piping
( IFS=,; echo "${produced[*]}" )

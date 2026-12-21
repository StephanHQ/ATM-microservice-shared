#!/usr/bin/env bash
# view.sh — one-command debug loop for a strategy.
#
#   scripts/bt/view.sh <profile> [--no-backtest]
#
# Reads strategy_profiles.toml to learn (a) which backtest config reproduces the
# profile and (b) that the profile exists. Then, unless --no-backtest:
#   1. builds backtest_runner
#   2. runs the profile's (short, sanity) config, waiting for it to finish
# Finally it points finplot at the profile and relaunches it, so the chart opens
# on the right candles + signals with zero manual control changes.
#
#   --no-backtest   skip build+backtest; just relaunch finplot over whatever is
#                   already in Redis (fast visual-only iteration).

set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
FINPLOT_DIR="$REPO/services/finplot_service"
NAUTILUS_DIR="$REPO/services/nautilus_service"
PROFILES_TOML="$FINPLOT_DIR/strategy_profiles.toml"
STATE_FILE="$REPO/.finplot_local/finplot_state.json"

profile=""
no_backtest=false
while (( "$#" )); do
  case "$1" in
    --no-backtest) no_backtest=true; shift ;;
    -h|--help)
      grep '^#' "$0" | sed 's/^# \?//'; exit 0 ;;
    *) profile="$1"; shift ;;
  esac
done

[[ -z "$profile" ]] && {
  echo "usage: view.sh <profile> [--no-backtest]" >&2
  echo "profiles:" >&2
  python3 -c "import tomllib;print('\n'.join('  '+k for k in tomllib.load(open('$PROFILES_TOML','rb')).get('profiles',{})))" >&2
  exit 1
}

# ── Look up the profile's config from the registry (single source of truth) ──
config_rel="$(python3 - "$PROFILES_TOML" "$profile" <<'PY'
import sys, tomllib
toml, name = sys.argv[1], sys.argv[2]
profs = tomllib.load(open(toml, "rb")).get("profiles", {})
p = profs.get(name)
if p is None:
    sys.stderr.write(f"unknown profile: {name}\nknown: {', '.join(profs)}\n")
    sys.exit(1)
print(p.get("config", ""))
PY
)"

# ── Backtest (unless skipped) ────────────────────────────────────────────────
if [[ "$no_backtest" != true ]]; then
  [[ -z "$config_rel" ]] && { echo "profile '$profile' has no 'config' field; use --no-backtest" >&2; exit 1; }
  config="$NAUTILUS_DIR/$config_rel"
  [[ ! -f "$config" ]] && { echo "config not found: $config" >&2; exit 1; }

  echo "[view] building backtest_runner..."
  (cd "$NAUTILUS_DIR" && cargo build --release --bin backtest_runner)

  echo "[view] running backtest: $config_rel (clears stale Redis streams on start)"
  (cd "$NAUTILUS_DIR" && RUST_LOG="warn,nautilus_trading=warn,nautilus_backtest=warn" \
    ./target/release/backtest_runner --config "$config" --no-resume)
  echo "[view] backtest done."
fi

# ── Point finplot at the profile (app re-applies active_profile on startup) ──
echo "[view] setting active_profile=$profile in $STATE_FILE"
mkdir -p "$(dirname "$STATE_FILE")"
python3 - "$STATE_FILE" "$profile" <<'PY'
import sys, json, os
path, profile = sys.argv[1], sys.argv[2]
state = {}
if os.path.exists(path):
    try: state = json.load(open(path))
    except Exception: state = {}
state["active_profile"] = profile
json.dump(state, open(path, "w"), indent=2)
PY

# ── Relaunch finplot (pkill first — never run two instances) ──────────────────
echo "[view] relaunching finplot..."
pkill -f "python.*app.py" 2>/dev/null || true
sleep 1
cd "$FINPLOT_DIR"
env \
  REDIS_HOST=localhost \
  REDIS_PORT=6379 \
  INDICATOR_CATALOG_URL=http://localhost:8080/catalog \
  INDICATOR_KEY_SERVER=http://localhost:8081 \
  NAUTILUS_CATALOG_PATH=/Volumes/ATM_project/nautilus_catalog \
  UI_STATE_FILE="$STATE_FILE" \
  STRATEGY_DEBUG_DIR="$REPO/.finplot_local" \
  EXPORT_DIR="$REPO/exports" \
  nohup .venv/bin/python src/app.py > /tmp/finplot.log 2>&1 &
sleep 3
osascript -e 'tell application "Python" to activate' 2>/dev/null || true
echo "[view] finplot launched on profile '$profile'. Log: /tmp/finplot.log"

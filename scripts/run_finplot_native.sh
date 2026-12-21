#!/usr/bin/env bash
# Run finplot natively (no VNC, no Docker).
#
# On a Mac this gives full GPU-accelerated Qt rendering — pan/zoom is
# orders of magnitude smoother than the KasmVNC software-rendered path.
# Works against the same Redis the dockerised stack uses (host port 6379).
#
# First run: creates a venv at services/finplot_service/.venv and pip-installs
# the requirements (~2-3 min). Subsequent runs reuse the venv.
#
# Pre-flight (one-time per host):
#   • redis must be reachable on localhost:6379 (the docker-compose redis
#     publishes 6379:6379 by default — `docker compose up -d redis`).
#   • for the orderflow indicators / zones, also have run the relevant
#     backtest at least once so the zone:..., trendreversal:..., signal:...
#     streams exist in Redis.

set -euo pipefail

# Resolve repo root regardless of where the script is invoked from.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
SVC_DIR="${REPO_ROOT}/services/finplot_service"
VENV_DIR="${SVC_DIR}/.venv"

# ── venv bootstrap ───────────────────────────────────────────────────
if [[ ! -d "${VENV_DIR}" ]]; then
    echo "[run_finplot_native] creating venv at ${VENV_DIR}…"
    python3 -m venv "${VENV_DIR}"
fi
# shellcheck disable=SC1091
source "${VENV_DIR}/bin/activate"

# Install requirements only when the requirements file is newer than the
# stamp file we drop after a successful install.
STAMP="${VENV_DIR}/.requirements-installed"
REQ="${SVC_DIR}/requirements.txt"
if [[ ! -f "${STAMP}" ]] || [[ "${REQ}" -nt "${STAMP}" ]]; then
    echo "[run_finplot_native] installing requirements…"
    pip install --quiet --upgrade pip
    pip install --quiet -r "${REQ}"
    touch "${STAMP}"
fi

# ── env wiring for native (host-network) execution ───────────────────
# Redis: dockerised redis publishes 6379:6379 → reach it on localhost.
export REDIS_HOST="${REDIS_HOST:-localhost}"
export REDIS_PORT="${REDIS_PORT:-6379}"

# Persist UI state alongside the repo so it survives venv recreation but
# does not pollute /shared/debug (which is a docker volume mount).
mkdir -p "${REPO_ROOT}/.finplot_local"
export UI_STATE_FILE="${UI_STATE_FILE:-${REPO_ROOT}/.finplot_local/finplot_state.json}"

# Where finplot writes CSV exports.
export EXPORT_DIR="${EXPORT_DIR:-${REPO_ROOT}/exports}"

# Catalog admin URL — used by the strategy panel for strategy descriptors.
# When the dockerised catalog service is up with port 8080 exposed to the
# host, this resolves; otherwise the catalog calls fail gracefully.
export INDICATOR_CATALOG_URL="${INDICATOR_CATALOG_URL:-http://localhost:8080/catalog}"
export ANALYTICS_ADMIN_URL="${ANALYTICS_ADMIN_URL:-http://localhost:8080}"

# Don't try to run in docker-only mode.
unset IN_DOCKER

# ── seed preset state if user wants the H016 audit view by default ───
PRESET_FLAG="${1:-}"
if [[ "${PRESET_FLAG}" == "--preset-h016" ]]; then
    cat > "${UI_STATE_FILE}" <<JSON
{
  "symbol": "BTCUSD",
  "interval": "44x26",
  "candle_source": "trendreversal",
  "lookback": "14d",
  "date_from": "2024-08-01T00:00:00+00:00",
  "date_to":   "2024-08-14T23:59:59+00:00",
  "show_signals": true,
  "show_trades": true,
  "show_tp_sl": true,
  "show_volume": true,
  "auto_refresh": true,
  "initial_equity": 10000.0,
  "active_strategy": "44x26:cctr_zone_fib_tr44x26",
  "indicators": [
    {"id": "cvd",           "params": {},               "pane": "separate", "source": "candles.close", "visible": true, "display_name": "CVD"},
    {"id": "obv",           "params": {},               "pane": "separate", "source": "candles.close", "visible": true, "display_name": "OBV"},
    {"id": "delta",         "params": {},               "pane": "separate", "source": "candles.close", "visible": true, "display_name": "Delta"},
    {"id": "volume",        "params": {},               "pane": "separate", "source": "candles.close", "visible": true, "display_name": "Volume"},
    {"id": "open_interest", "params": {"interval":"5m"},"pane": "separate", "source": "candles.close", "visible": true, "display_name": "OI"},
    {"id": "vwap",          "params": {},               "pane": "overlay",  "source": "candles.close", "visible": true, "display_name": "VWAP"},
    {"id": "avwap",         "params": {},               "pane": "overlay",  "source": "candles.close", "visible": true, "display_name": "AVWAP"}
  ],
  "strategies": [],
  "strategy_param_cache": {}
}
JSON
    echo "[run_finplot_native] preset H016 audit view written to ${UI_STATE_FILE}"
fi

# ── launch ────────────────────────────────────────────────────────────
echo "[run_finplot_native] launching finplot (native Cocoa, no VNC)…"
cd "${SVC_DIR}"
exec python src/app.py

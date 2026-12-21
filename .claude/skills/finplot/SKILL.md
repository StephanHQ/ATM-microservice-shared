---
name: finplot
description: Opens or restarts the finplot chart window with candles, levels, signals and trades of a backtest. Use it when Stephan wants the chart window on the Mac, or when changes to services/finplot_service have to be looked at. For the trades of an idea, or a chart as a page or artifact, use research/chart.py (skill test-idea).
---

# Opening the chart

A native macOS window. Always close the old one first, there must never be two.

```bash
pkill -f "python.*app.py" 2>/dev/null; sleep 1
REPO="$(git rev-parse --show-toplevel)"
cd "$REPO/services/finplot_service"
env \
  REDIS_HOST=localhost \
  REDIS_PORT=6379 \
  INDICATOR_CATALOG_URL=http://localhost:8080/catalog \
  INDICATOR_KEY_SERVER=http://localhost:8081 \
  NAUTILUS_CATALOG_PATH=/Volumes/ATM_project/nautilus_catalog \
  UI_STATE_FILE="$REPO/.finplot_local/finplot_state.json" \
  STRATEGY_DEBUG_DIR="$REPO/.finplot_local" \
  EXPORT_DIR="$REPO/exports" \
  nohup .venv/bin/python src/app.py > /tmp/finplot.log 2>&1 &
sleep 3 && osascript -e 'tell application "Python" to activate'
```

- The first start on a new computer: `bash scripts/run_finplot_native.sh` creates the `.venv` in `services/finplot_service/`.
- `scripts/bt/view.sh <profile>` runs the short backtest of a strategy profile and then opens the chart on it.
- If no window appears, look into `/tmp/finplot.log`. What the window remembers is in `.finplot_local/finplot_state.json`.
- The Docker container `finplot_service` (in the browser at `localhost:6901`) is a separate variant. Don't use it here.

#!/usr/bin/env bash
# Shows GreptimeDB table sizes and per-service DB activity.
# Compatible with bash 3.x (macOS default). Requires curl and python3.
#
# Usage: ./scripts/greptime-perf.sh [--watch [N]]
#   --watch [N]   refresh every N seconds (default 30); Ctrl-C to stop.
#   (no flag)     one-shot output.
#
# Override DB endpoint: GREPTIME_HTTP=http://host:4000 ./scripts/greptime-perf.sh

GREPTIME_HTTP="${GREPTIME_HTTP:-http://localhost:4000}"
LOG_WINDOW="${LOG_WINDOW:-2m}"
WATCH_MODE=0
INTERVAL=30

while [ $# -gt 0 ]; do
  case "$1" in
    --watch|-w)
      WATCH_MODE=1
      if printf '%s' "${2:-}" | grep -qE '^[0-9]+$' 2>/dev/null; then
        INTERVAL="$2"; shift
      fi
      ;;
  esac
  shift
done

# ── Table sizes via GreptimeDB HTTP SQL API ─────────────────────────
table_sizes() {
  local result tmpjson
  result=$(curl -sf -X POST "$GREPTIME_HTTP/v1/sql" \
    -H "Content-Type: application/x-www-form-urlencoded" \
    --data-urlencode "sql=SELECT table_schema, table_name, table_rows FROM INFORMATION_SCHEMA.TABLES WHERE table_schema NOT IN ('information_schema') AND table_rows IS NOT NULL ORDER BY table_rows DESC LIMIT 15" \
    2>/dev/null) || true

  if [ -z "$result" ]; then
    printf "  (GreptimeDB not reachable at %s)\n" "$GREPTIME_HTTP"
    return
  fi

  tmpjson=$(mktemp)
  printf '%s' "$result" > "$tmpjson"
  python3 - "$tmpjson" <<'PYEOF'
import json, sys
with open(sys.argv[1]) as f:
    data = json.load(f)
rows = (data.get("output") or [{}])[0].get("records", {}).get("rows", [])
if not rows:
    print("  (no tables with row counts yet)")
    sys.exit()
print(f"  {'SCHEMA':<22} {'TABLE':<34} {'ROWS':>10}")
print(f"  {'-'*22} {'-'*34} {'-'*10}")
for r in rows:
    schema = str(r[0] or "")
    table  = str(r[1] or "")
    count  = str(r[2]) if r[2] is not None else "?"
    print(f"  {schema:<22} {table:<34} {count:>10}")
PYEOF
  rm -f "$tmpjson"
}

# ── Per-service [greptime] log activity ────────────────────────────
service_activity() {
  local had_any=0
  while IFS= read -r cname; do
    local lines count total_ms
    lines=$(docker logs --since "$LOG_WINDOW" "$cname" 2>&1 | grep '\[greptime\]') || true
    count=$(printf '%s\n' "$lines" | grep -c '\[greptime\]' 2>/dev/null || echo 0)
    [ "${count:-0}" -eq 0 ] && continue
    had_any=1
    total_ms=$(printf '%s\n' "$lines" \
      | grep -oE '[0-9]+ms' | grep -oE '[0-9]+' \
      | python3 -c "import sys; print(sum(int(l) for l in sys.stdin if l.strip()))" 2>/dev/null || echo 0)
    printf "  %-40s  %4d log lines  %6dms cumulative\n" \
      "$cname" "$count" "${total_ms:-0}"
  done < <(docker ps --format '{{.Names}}' 2>/dev/null)
  [ "$had_any" -eq 0 ] && printf "  (no [greptime] log lines in last %s)\n" "$LOG_WINDOW"
}

# ── GreptimeDB Prometheus metric highlights ─────────────────────────
metrics_summary() {
  local m tmpmet
  m=$(curl -sf "$GREPTIME_HTTP/metrics" 2>/dev/null) || true
  if [ -z "$m" ]; then
    printf "  (metrics endpoint not reachable)\n"
    return
  fi
  tmpmet=$(mktemp)
  printf '%s' "$m" > "$tmpmet"
  python3 - "$tmpmet" <<'PYEOF'
import re, sys
with open(sys.argv[1]) as f:
    m = f.read()

def sum_metric(pattern):
    return sum(float(v) for v in re.findall(pattern, m, re.MULTILINE))

write_ops  = sum_metric(r'^greptime_mito_write_stage_elapsed_count\{[^}]*\} ([0-9.]+)')
query_ops  = sum_metric(r'^greptime_query_execute_elapsed_count\{[^}]*\} ([0-9.]+)')
regions    = next(iter(re.findall(r'^greptime_mito_region_count ([0-9.]+)', m, re.MULTILINE)), None)
wal_bytes  = sum_metric(r'^greptime_mito_wal_bytes_written_total\{[^}]*\} ([0-9.]+)')

if write_ops:  print(f"  write stage ops (cumulative):   {int(write_ops):>9,}")
if query_ops:  print(f"  query execute ops (cumulative): {int(query_ops):>9,}")
if regions:    print(f"  active mito regions:            {int(float(regions)):>9,}")
if wal_bytes:  print(f"  WAL bytes written (cumulative): {int(wal_bytes):>9,}")
if not write_ops and not query_ops:
    print("  (no mito/query metrics available yet — DB may be idle)")
PYEOF
  rm -f "$tmpmet"
}

# ── Main ────────────────────────────────────────────────────────────
print_stats() {
  printf "\n\033[1;36m═══ GreptimeDB Perf · %s ═══\033[0m\n" "$(date '+%H:%M:%S')"

  printf "\n\033[1mTable sizes (top 15 by row count):\033[0m\n"
  table_sizes

  printf "\n\033[1mPer-service [greptime] activity (last %s):\033[0m\n" "$LOG_WINDOW"
  service_activity

  printf "\n\033[1mDB-side metrics:\033[0m\n"
  metrics_summary

  printf "\n"
}

if [ "$WATCH_MODE" -eq 1 ]; then
  while true; do
    print_stats
    sleep "$INTERVAL"
  done
else
  print_stats
fi

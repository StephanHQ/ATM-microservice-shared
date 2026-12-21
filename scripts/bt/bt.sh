#!/usr/bin/env bash
# bt.sh — minimal backtest experiment runner. Called by /bt skill.
# Subcommands: run | finalize | archive | index | summarize | status | next-run-id
#
# Output JSON written to experiments/runs/<run_id>.json per WORKFLOW.md schema.
# Result files go to experiments/exports/<run_id>/, see results.py.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
EXP_DIR="$REPO_ROOT/experiments"
LOG_DIR="/tmp/btc_2y_backtest"
NAUTILUS_DIR="$REPO_ROOT/services/nautilus_service"
RESULTS="$REPO_ROOT/scripts/bt/results.py"

mkdir -p "$EXP_DIR/runs" "$EXP_DIR/configs" "$EXP_DIR/analysis" "$EXP_DIR/exports" "$LOG_DIR"

cmd="${1:-}"; shift || true

# ───────────────────────────────────────────────────────────────────
# next_run_id — scans experiments/runs/, returns runNNN with N+1
# ───────────────────────────────────────────────────────────────────
next_run_id() {
  local max=10  # Run10 was the last manual one; start at 11
  shopt -s nullglob
  for f in "$EXP_DIR"/runs/run*.json; do
    local n
    n=$(basename "$f" .json | sed -E 's/run0*([0-9]+).*/\1/')
    if [[ "$n" =~ ^[0-9]+$ ]] && (( n > max )); then max=$n; fi
  done
  printf "run%03d" $((max + 1))
}

# ───────────────────────────────────────────────────────────────────
# parse_stats <log_path> — emits JSON fragment with engine stats
# ───────────────────────────────────────────────────────────────────
parse_stats() {
  local log="$1"
  python3 - "$log" <<'PYEOF'
import re, sys, json
log = open(sys.argv[1]).read()

def grab(pattern, cast=float, default=None):
    m = re.search(pattern, log)
    if not m: return default
    try: return cast(m.group(1).replace(",", ""))
    except: return default

# Engine prints: "Total PnL:            1019730.1765  (after funding)"
stats = {
    "total_pnl_usd":   grab(r"Total PnL:\s+([\-0-9.]+)"),
    "funding_usd":     grab(r"Cum\.Funding:.*?\(([\-0-9.]+) USD\)"),
    "avg_winner_usd":  grab(r"Avg Winner:\s+([\-0-9.]+)"),
    "avg_loser_usd":   grab(r"Avg Loser:\s+([\-0-9.]+)"),
    "max_winner_usd":  grab(r"Max Winner:\s+([\-0-9.]+)"),
    "max_loser_usd":   grab(r"Max Loser:\s+([\-0-9.]+)"),
    "expectancy_usd":  grab(r"Expectancy:\s+([\-0-9.]+)"),
    "round_trips":     grab(r"Round-trips:\s+(\d+)", int),
    "max_dd_usd":      grab(r"Max Drawdown:\s+([\-0-9.]+) USD"),
    "max_dd_pct":      grab(r"Max Drawdown:.*?\(([\-0-9.]+)%\)") ,
    "cagr":            grab(r"CAGR \(BTC\):\s+([\-0-9.]+)"),
    "calmar":          grab(r"Calmar:\s+([\-0-9.]+)"),
    "mark_sl_exits":   grab(r"Mark SL exits:\s+(\d+)", int),
    "liquidations":    grab(r"Liquidations:\s+(\d+)", int),
    "long_ratio":      grab(r"Long Ratio:\s+([\-0-9.]+)"),
}
# Convert dd_pct from "44.02" form to fraction
if stats["max_dd_pct"] is not None:
    stats["max_dd_pct"] = stats["max_dd_pct"] / 100.0

print(json.dumps(stats, indent=2))
PYEOF
}

# ───────────────────────────────────────────────────────────────────
# bt run <config> [--id <id>] [--note "..."] [--allow-dirty]
# ───────────────────────────────────────────────────────────────────
case "$cmd" in
run)
  config_in=""
  run_id=""
  note=""
  allow_dirty=false
  while (( "$#" )); do
    case "$1" in
      --id)          run_id="$2"; shift 2 ;;
      --note)        note="$2"; shift 2 ;;
      --allow-dirty) allow_dirty=true; shift ;;
      *)             config_in="$1"; shift ;;
    esac
  done

  [[ -z "$config_in" ]] && { echo "usage: bt run <config> [--id id] [--note '...']" >&2; exit 1; }
  [[ ! -f "$config_in" ]] && { echo "config not found: $config_in" >&2; exit 1; }

  # Pre-flight: no uncommitted strategy code (same paths as CODE_PATHS in build.rs).
  # Results of the previous run may still be uncommitted, and the config is copied below.
  git_sha=$(git -C "$REPO_ROOT" rev-parse --short HEAD)
  git_dirty=false
  if [[ -n "$(git -C "$NAUTILUS_DIR" status --porcelain -- src build.rs Cargo.toml Cargo.lock ../../shared)" ]]; then
    git_dirty=true
    if [[ "$allow_dirty" != true ]]; then
      echo "ABORT: strategy code has uncommitted edits. Commit or pass --allow-dirty." >&2
      exit 2
    fi
  fi

  # Pre-flight: build. A check alone would let an old program run under the
  # current commit's name. Takes seconds when nothing changed.
  echo "[bt] cargo build --release..."
  (cd "$NAUTILUS_DIR" && cargo build --release --quiet --bin backtest_runner 2>&1 | tail -3)
  # Prints e.g. "nautilus_service 2026-12-19-75035e8 nautilus 0.60.0".
  read -r _ strategy_version _ engine_version \
    <<< "$("$NAUTILUS_DIR/target/release/backtest_runner" --version)"

  # Allocate run_id if not supplied
  [[ -z "$run_id" ]] && run_id=$(next_run_id)
  echo "[bt] run_id=$run_id version=$strategy_version nautilus=$engine_version"

  # Snapshot config
  cfg_snap="$EXP_DIR/configs/$run_id.toml"
  cp "$config_in" "$cfg_snap"

  # Extract asset + period from config
  asset=$(awk -F'=' '/instrument_id/{gsub(/[ "]/,"",$2); print $2; exit}' "$cfg_snap")
  period_start=$(awk -F'=' '/^start_date/{gsub(/[ "]/,"",$2); print $2; exit}' "$cfg_snap")
  period_end=$(awk -F'=' '/^end_date/{gsub(/[ "]/,"",$2); print $2; exit}' "$cfg_snap")

  # [bar_strategy] replaces [strategy] when present.
  section="[strategy]"
  if grep -q '^\[bar_strategy\]' "$cfg_snap"; then section="[bar_strategy]"; fi
  from_section() {
    awk -F'=' -v section="$section" -v key="$1" '
      /^\[/ { inside = (index($0, section) == 1) }
      inside && $1 ~ "^" key "[ ]*$" { split($2, v, "\""); print v[2]; exit }' "$cfg_snap"
  }
  strategy=$(from_section strategy_id)
  label=$(from_section label)

  # Launch
  log="$LOG_DIR/$run_id.log"
  started_at=$(date -u +"%Y-%m-%dT%H:%M:%SZ")
  echo "[bt] launching → $log"

  cd "$NAUTILUS_DIR"
  RUST_LOG="warn,nautilus_trading=warn,nautilus_backtest=warn" \
    nohup ./target/release/backtest_runner --config "$cfg_snap" --no-resume --run-id "$run_id" \
    > "$log" 2>&1 &
  pid=$!
  echo "[bt] pid=$pid"

  # Write a "running" marker JSON so /bt status can see in-flight runs
  cat > "$EXP_DIR/runs/$run_id.json" <<EOF
{
  "run_id": "$run_id",
  "strategy": "$strategy",
  "label": "${label:-$strategy}",
  "strategy_version": "$strategy_version",
  "engine_version": "$engine_version",
  "git_sha": "$git_sha",
  "git_dirty": $git_dirty,
  "config_path": "experiments/configs/$run_id.toml",
  "started_at": "$started_at",
  "asset": "$asset",
  "period_start": "$period_start",
  "period_end": "$period_end",
  "pid": $pid,
  "log_path": "$log",
  "state": "running",
  "note": "$note"
}
EOF
  echo "[bt] running. Use \`/bt finalize $run_id\` once complete to record final stats."
  ;;

# ───────────────────────────────────────────────────────────────────
# bt finalize <run_id> — call AFTER backtest process exits
# Parses stats, archives CSVs, updates JSON to state=done.
# ───────────────────────────────────────────────────────────────────
finalize)
  run_id="${1:-}"
  [[ -z "$run_id" ]] && { echo "usage: bt finalize <run_id>" >&2; exit 1; }

  json="$EXP_DIR/runs/$run_id.json"
  [[ ! -f "$json" ]] && { echo "no run JSON for $run_id" >&2; exit 1; }

  log=$(python3 -c "import json; print(json.load(open('$json'))['log_path'])")
  pid=$(python3 -c "import json; print(json.load(open('$json'))['pid'])")

  # Check process is gone
  if ps -p "$pid" > /dev/null 2>&1; then
    echo "[bt] process $pid still running. Wait for completion." >&2
    exit 3
  fi

  # Determine state from log
  if grep -q "Stats engine:" "$log"; then
    state="done"
  else
    state="crashed"
  fi

  finished_at=$(date -u +"%Y-%m-%dT%H:%M:%SZ")
  # parse_stats emits JSON (with `null` for missing values). Write to a
  # temp file so the python below uses json.load() to read it back as
  # proper Python None — interpolating raw JSON into Python source
  # fails because `null` isn't valid Python.
  stats_tmp="$(mktemp "${TMPDIR:-/tmp}/bt_stats_XXXXXX")"
  trap 'rm -f "$stats_tmp"' EXIT
  parse_stats "$log" > "$stats_tmp"

  # Archive to experiments/exports/<run_id>/. The manifest lists the files of this
  # run; matching by dates would also pick up other strategies. A crashed run has none.
  archive="$EXP_DIR/exports/$run_id"
  manifest=$(sed -n 's/^Run manifest: //p' "$log" | tail -1)
  if [[ -n "$manifest" ]]; then
    python3 "$RESULTS" archive "$manifest"
  fi

  # Compute matching rate (sanity check for MAXLEN trim)
  entries_csv=$(find "$archive" -name "trade_entries_*.csv" 2>/dev/null | head -1 || true)
  match_pct=""
  if [[ -f "$entries_csv" ]]; then
    match_pct=$(awk -F',' 'NR>1{ total++; if ($3 != "") matched++ } END { if (total > 0) printf "%.1f", 100*matched/total }' "$entries_csv")
  fi

  # Rewrite JSON with final state
  match_pct_arg="${match_pct:-None}"
  python3 - <<PYEOF
import json
j = json.load(open("$json"))
j["state"] = "$state"
j["finished_at"] = "$finished_at"
j["stats"] = json.load(open("$stats_tmp"))
j["match_pct"] = $match_pct_arg
j["archive_dir"] = "experiments/exports/$run_id" if "$manifest" else None
import datetime
fmt = "%Y-%m-%dT%H:%M:%SZ"
try:
    secs = (datetime.datetime.strptime(j["finished_at"], fmt)
          - datetime.datetime.strptime(j["started_at"],  fmt)).total_seconds()
    j["wall_seconds"] = int(secs)
except Exception:
    pass
json.dump(j, open("$json","w"), indent=2)
PYEOF

  python3 "$RESULTS" index
  echo "[bt] $run_id finalized. state=$state match=${match_pct:-?}%"
  echo "[bt] commit experiments/ to put the results on GitHub."
  ;;

# ───────────────────────────────────────────────────────────────────
# bt archive <run_id> — keep the results of a run started without bt.sh.
# The run id is printed at the start of the run (adhoc-<time>-<label>).
# ───────────────────────────────────────────────────────────────────
archive)
  run_id="${1:-}"
  [[ -z "$run_id" ]] && { echo "usage: bt archive <run_id>" >&2; exit 1; }
  python3 "$RESULTS" archive "$run_id"
  python3 "$RESULTS" index
  ;;

index)
  python3 "$RESULTS" index
  ;;

# ───────────────────────────────────────────────────────────────────
# bt status — table of all runs newest first
# ───────────────────────────────────────────────────────────────────
next-run-id)
  next_run_id
  ;;

# ───────────────────────────────────────────────────────────────────
# bt summarize <run_id> — Pre-compute CSV summaries for the analyst.
#
# Analyst agent has no Bash and can't crunch multi-MB CSVs, so we land
# a small JSON sidecar at experiments/exports/<run_id>/summary.json
# capturing the rows the analyst needs (per-tier PnL, per-direction
# split, equity drawdown sequence, match_pct).
# ───────────────────────────────────────────────────────────────────
summarize)
  run_id="${1:-}"
  [[ -z "$run_id" ]] && { echo "usage: bt summarize <run_id>" >&2; exit 1; }
  archive="$EXP_DIR/exports/$run_id"
  [[ ! -d "$archive" ]] && { echo "no archive dir for $run_id at $archive" >&2; exit 1; }
  python3 - "$archive" "$run_id" <<'PYEOF'
import sys, os, csv, json, glob
archive, run_id = sys.argv[1], sys.argv[2]

def find_one(pattern):
    matches = sorted(glob.glob(os.path.join(archive, pattern)))
    return matches[0] if matches else None

stats_csv  = find_one("trade_stats_by_label_*.csv")
equity_csv = find_one("equity_*.csv")
entries    = find_one("trade_entries_*.csv")

summary = {
    "run_id": run_id,
    "files": {
        "stats_by_label": os.path.relpath(stats_csv,  archive) if stats_csv  else None,
        "equity":         os.path.relpath(equity_csv, archive) if equity_csv else None,
        "trade_entries":  os.path.relpath(entries,    archive) if entries    else None,
    },
    "by_tier":      {},
    "by_direction": {},
    "equity":       {},
    "match_pct":    None,
    "row_counts":   {},
}

# ── per-tier and per-direction aggregation from trade_stats_by_label
if stats_csv:
    by_tier = {}
    by_dir  = {}
    rows = 0
    with open(stats_csv, newline="") as f:
        for r in csv.DictReader(f):
            rows += 1
            tier = r.get("tier") or "(unknown)"
            d    = r.get("direction") or "(unknown)"
            try:
                tc = int(r["trade_count"]);  wc = int(r["win_count"])
                pnl = float(r["total_pnl_usd"])
            except Exception:
                continue
            for bucket, key in ((by_tier, tier), (by_dir, d)):
                b = bucket.setdefault(key, {"trades":0, "wins":0, "pnl_usd":0.0})
                b["trades"]  += tc
                b["wins"]    += wc
                b["pnl_usd"] += pnl
    # finalize win_rate
    for b in (by_tier, by_dir):
        for v in b.values():
            v["win_rate"] = (v["wins"]/v["trades"]) if v["trades"] else None
    summary["by_tier"]      = by_tier
    summary["by_direction"] = by_dir
    summary["row_counts"]["stats_by_label_rows"] = rows

# ── equity curve summary
if equity_csv:
    peak = None; max_dd_usd = 0.0; last = None; n = 0
    with open(equity_csv, newline="") as f:
        rd = csv.DictReader(f)
        for r in rd:
            try:
                pnl = float(r["cum_pnl_usd"])
            except Exception:
                continue
            n += 1
            last = pnl
            if peak is None or pnl > peak:
                peak = pnl
            dd = (peak - pnl) if peak is not None else 0.0
            if dd > max_dd_usd:
                max_dd_usd = dd
    summary["equity"] = {
        "rows": n,
        "final_pnl_usd": last,
        "peak_pnl_usd":  peak,
        "max_dd_usd_from_equity": max_dd_usd,
    }

# ── match rate from trade_entries (matched = non-empty label/trade_id reference column)
if entries:
    matched = 0; total = 0
    with open(entries, newline="") as f:
        rd = csv.reader(f)
        header = next(rd, None)
        # Heuristic: third column (index 2) is treated as the match
        # indicator in the bt.sh finalize step. Keep parity.
        for row in rd:
            if not row: continue
            total += 1
            if len(row) >= 3 and row[2].strip():
                matched += 1
    summary["match_pct"] = (100.0 * matched / total) if total else None
    summary["row_counts"]["trade_entries_rows"] = total

out = os.path.join(archive, "summary.json")
with open(out, "w") as f:
    json.dump(summary, f, indent=2)
print(f"[bt] summary → {out} (tiers={len(summary['by_tier'])}, dirs={len(summary['by_direction'])}, match_pct={summary['match_pct']})")
PYEOF
  ;;

status)
  python3 - <<PYEOF
import json, glob, os, datetime
rows = []
for path in sorted(glob.glob("$EXP_DIR/runs/run*.json")):
    j = json.load(open(path))
    s = j.get("stats", {})
    # Void and invalid are noted on the archived results.
    manifest = os.path.join("$EXP_DIR/exports", j["run_id"], "manifest.json")
    archived = json.load(open(manifest)) if os.path.exists(manifest) else {}
    rows.append((
        j["run_id"], j.get("strategy", "-"),
        j.get("strategy_version") or j["git_sha"][:7] + ("-dirty" if j.get("git_dirty") else ""),
        j.get("asset","-")[:20],
        archived.get("state") or j["state"], s.get("total_pnl_usd"), s.get("calmar"),
        s.get("max_dd_pct"), s.get("round_trips"),
        j.get("note","")[:40] or "-",
    ))
rows.sort(key=lambda r: r[0], reverse=True)
hdr = ("run_id","strategy","version","asset","state","pnl_usd","calmar","dd_pct","rt","note")
print("{:<10} {:<14} {:<25} {:<21} {:<8} {:>12} {:>8} {:>8} {:>8}  {}".format(*hdr))
print("-" * 140)
for run_id, strategy, version, asset, state, pnl, calmar, dd_pct, trips, note in rows:
    pnl = f"{pnl:,.0f}"        if isinstance(pnl,(int,float)) else "-"
    cal = f"{calmar:.2f}"      if isinstance(calmar,(int,float)) else "-"
    dd  = f"{dd_pct*100:.1f}%" if isinstance(dd_pct,(int,float)) else "-"
    rt  = f"{trips:,}"         if isinstance(trips,(int,float)) else "-"
    print(f"{run_id:<10} {strategy:<14} {version:<25} {asset:<21} {state:<8} {pnl:>12} {cal:>8} {dd:>8} {rt:>8}  {note}")
PYEOF
  ;;

*)
  cat <<USAGE
bt — backtest experiment runner
Subcommands:
  bt run <config> [--id ID] [--note "..."] [--allow-dirty]
      Allocate run_id, snapshot config, build, launch backtest in background.
  bt finalize <run_id>
      Call after backtest exits. Parses stats, archives CSVs, updates JSON
      and the results table in experiments/exports/README.md.
  bt archive <run_id>
      Archive a run that was started without bt.sh (adhoc-...).
  bt index
      Rewrite experiments/exports/README.md.
  bt status
      Table of all runs newest first.
  bt next-run-id
      Print the next available runNNN id (read-only).
  bt summarize <run_id>
      Pre-compute CSV summaries to experiments/exports/<run_id>/summary.json
      (per-tier, per-direction, equity drawdown, match_pct). Used by bt-analyst.
USAGE
  exit 1
  ;;
esac

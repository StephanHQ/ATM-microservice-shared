#!/usr/bin/env bash
# Prints CPU and RAM usage for all running Docker containers, including configured limits.
# Compatible with bash 3.x (macOS default). Used as a Claude Code Stop hook.
#
# Usage: ./docker-stats.sh [--watch [N]]
#   --watch [N]   loop every N seconds (default 30); Ctrl-C to stop.
#   (no flag)     one-shot output (original behaviour, used by Stop hook).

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

print_stats() {
  RUNNING=$(docker ps --format '{{.Names}}' 2>/dev/null)
  if [ -z "$RUNNING" ]; then
    return
  fi

  printf "\n\033[1;36m═══ Docker Resources · %s ═══\033[0m\n" "$(date '+%H:%M:%S')"
  printf "%-36s  %7s  %-24s  %5s  %8s  %8s\n" \
    "SERVICE" "CPU%" "MEMORY  used / limit" "MEM%" "CPU-LIM" "MEM-LIM"
  printf "%-36s  %7s  %-24s  %5s  %8s  %8s\n" \
    "------" "----" "--------------------" "----" "-------" "-------"

  # Collect configured limits into a temp file: "<name> <nano_cpus> <mem_bytes>"
  tmpfile=$(mktemp)

  while IFS= read -r cname; do
    inspect=$(docker inspect "$cname" \
      --format '{{.HostConfig.NanoCpus}} {{.HostConfig.Memory}}' 2>/dev/null)
    echo "$cname $inspect" >> "$tmpfile"
  done <<< "$RUNNING"

  # Print live stats row by row, joining with configured limits
  while IFS= read -r line; do
    name=$(echo "$line" | awk '{print $1}')
    cpu=$(echo  "$line" | awk '{print $2}')
    mem=$(echo  "$line" | awk '{print $3, $4, $5}')
    memp=$(echo "$line" | awk '{print $6}')

    row=$(grep "^${name} " "$tmpfile" 2>/dev/null | head -1)
    nano=$(echo "$row" | awk '{print $2}')
    membytes=$(echo "$row" | awk '{print $3}')

    if [ "${nano:-0}" -gt 0 ] 2>/dev/null; then
      cpus=$(echo "scale=0; $nano / 1000000000" | bc 2>/dev/null)
      cpu_lim="${cpus:-?} CPU"
    else
      cpu_lim="—"
    fi

    if [ "${membytes:-0}" -gt 0 ] 2>/dev/null; then
      mem_gb=$(echo "scale=1; $membytes / 1073741824" | bc 2>/dev/null)
      mem_lim="${mem_gb:-?} GiB"
    else
      mem_lim="—"
    fi

    printf "%-36s  %7s  %-24s  %5s  %8s  %8s\n" \
      "$name" "$cpu" "$mem" "$memp" "$cpu_lim" "$mem_lim"

  done < <(docker stats --no-stream \
    --format '{{.Name}} {{.CPUPerc}} {{.MemUsage}} {{.MemPerc}}' \
    2>/dev/null)

  rm -f "$tmpfile"

  # Docker engine total RAM
  total=$(docker info --format '{{.MemTotal}}' 2>/dev/null)
  if [ -n "$total" ] && [ "$total" -gt 0 ] 2>/dev/null; then
    total_gb=$(echo "scale=1; $total / 1073741824" | bc 2>/dev/null)
    printf "\n\033[90m  Docker engine total RAM available: %s GiB\033[0m\n" "$total_gb"
  fi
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

#!/usr/bin/env bash
# Runs all tests at the same time and shows the output of those that fail.
#
#   scripts/test.sh                  everything
#   scripts/test.sh research links   only these: rules, engine, research, links
#
# rules     trading rules, indicators and levels (shared/, Rust)
# engine    orders, fees and funding in the real engine (services/nautilus_service, Rust)
# research  the quick check of trading ideas (research/, Python)
# links     links between the documents

set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

parts=("$@")
[ $# -eq 0 ] && parts=(rules engine research links)

free_gb=$(df -Pk . | awk 'NR == 2 { print int($4 / 1048576) }')
if [ "$free_gb" -lt 5 ]; then
  echo "Only $free_gb GB free. The Rust tests may need several GB, so nothing was started." >&2
  exit 1
fi

run_part() {
  case "$1" in
    rules)    cargo test ;;
    engine)   cd services/nautilus_service && cargo test ;;
    research) python3 -m pytest -q research ;;
    links)    python3 scripts/check_links.py ;;
    *)        echo "There is no part \"$1\"."; return 1 ;;
  esac
}

logs=$(mktemp -d)
for part in "${parts[@]}"; do
  ( start=$SECONDS
    run_part "$part" > "$logs/$part" 2>&1 && result=passed || result=FAILED
    echo "$result $((SECONDS - start))" > "$logs/$part.result" ) &
done
wait

failed=0
for part in "${parts[@]}"; do
  read -r result seconds < "$logs/$part.result"
  passed=$(awk '/^test result: ok/ { sum += $4 } / passed/ && !/^test/ { sum += $1 } END { if (sum) print sum " tests" }' "$logs/$part")
  printf '%-9s %s in %s s%s\n' "$part" "$result" "$seconds" "${passed:+, $passed}"
  if [ "$result" = FAILED ]; then
    failed=1
    tail -40 "$logs/$part"
  fi
done
rm -r "$logs"
exit $failed

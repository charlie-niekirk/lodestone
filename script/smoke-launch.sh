#!/usr/bin/env bash
# Real launch smoke test on this machine (needs a GPU; CI can't run it).
# Creates an instance in a temp data dir, launches it with the dev-offline profile,
# waits for the render-ready log line, then quits.
#
# Usage: script/smoke-launch.sh [version ...]     default: 1.21.1
# Downloads are cached in .lodestone-dev/cache (deleted by clean-phase.sh).
set -euo pipefail
cd "$(dirname "$0")/.."

VERSIONS=("$@")
[[ ${#VERSIONS[@]} -eq 0 ]] && VERSIONS=(1.21.1)
TIMEOUT=${SMOKE_TIMEOUT:-300}

cargo build -p lodestone --quiet
BIN=target/debug/lodestone

# Shared download cache: versions/, libraries/, assets/, java/ survive between runs.
CACHE=$(pwd)/.lodestone-dev/cache
mkdir -p "$CACHE"

status=0
for v in "${VERSIONS[@]}"; do
  data=$(mktemp -d)
  for d in versions libraries assets java; do
    mkdir -p "$CACHE/$d"
    ln -s "$CACHE/$d" "$data/$d"
  done
  export LODESTONE_DATA_DIR=$data
  echo "==> $v (data: $data)"
  id=$("$BIN" create --name "smoke-$v" --version "$v")
  if "$BIN" launch "$id" --dev-offline Smoke --quit-after-render --timeout "$TIMEOUT"; then
    echo "    PASS $v"
  else
    echo "    FAIL $v" >&2
    status=1
  fi
  rm -rf "$data"
done
exit $status

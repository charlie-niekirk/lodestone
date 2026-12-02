#!/usr/bin/env bash
# Real launch smoke test on this machine (needs a GPU and a display; CI can't run it).
# For each version: creates an instance in a temp data dir, launches it with the dev-offline
# profile, waits for the render-ready log line (see `lodestone_launch::RENDER_READY_PATTERNS`:
# "Sound engine started", or a texture-atlas "Created: ... atlas" line), then kills the game.
#
# Usage: script/smoke-launch.sh [version ...]     default: 1.21.1
#        versions may be written `vanilla:<id>`; other loaders (`fabric:<id>`) arrive in Phase 2.
# Env:   SMOKE_TIMEOUT (seconds per launch, default 300), SMOKE_KEEP=1 keeps every data dir.
# Downloads are cached in .lodestone-dev/cache (deleted by clean-phase.sh); the temp data dir
# links versions/, libraries/, assets/ and java/ to it. Real launcher data is never touched.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSIONS=("$@")
[[ ${#VERSIONS[@]} -eq 0 ]] && VERSIONS=(1.21.1)
TIMEOUT=${SMOKE_TIMEOUT:-300}

cargo build -p lodestone --quiet
BIN=$(pwd)/target/debug/lodestone

# Shared download cache: versions/, libraries/, assets/, java/ survive between runs.
CACHE=$(pwd)/.lodestone-dev/cache
mkdir -p "$CACHE"

# On Ctrl-C (the CLI stops the game first) remove the data dir of the launch in progress.
data=
cleanup() { if [[ -n $data && ${SMOKE_KEEP:-0} != 1 ]]; then rm -rf "$data"; fi; }
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

status=0
for spec in "${VERSIONS[@]}"; do
  loader=vanilla
  v=$spec
  if [[ $spec == *:* ]]; then
    loader=${spec%%:*}
    v=${spec#*:}
  fi
  if [[ $loader != vanilla ]]; then
    echo "    FAIL $spec: loader '$loader' is not supported yet" >&2
    status=1
    continue
  fi

  data=$(mktemp -d)
  for d in versions libraries assets java; do
    mkdir -p "$CACHE/$d"
    ln -s "$CACHE/$d" "$data/$d"
  done
  export LODESTONE_DATA_DIR=$data
  echo "==> $spec (data: $data)"
  if id=$("$BIN" create --name "smoke-$v" --version "$v") &&
    "$BIN" launch "$id" --dev-offline Smoke --quit-after-render --timeout "$TIMEOUT"; then
    echo "    PASS $spec"
    cleanup
  else
    echo "    FAIL $spec (data kept for inspection: $data)" >&2
    status=1
  fi
  data=
done
exit $status

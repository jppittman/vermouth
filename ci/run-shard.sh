#!/bin/bash
# ci/run-shard.sh TREE SCRATCH K/N
# Runs shard K of N of the Wine suite on TREE with no retries and no ignore
# list, leaving one record per test file in SCRATCH/records. Test failures do
# not fail this script (the gate judges them); a runner that did not produce
# a record for every test file in its shard does.
set -Eeuo pipefail
tree=$1 scratch=$2 part=$3
cd "$(dirname "$0")/winetest-runner"
export WINETEST_TREE="$tree" WINETEST_SCRATCH="$scratch" WINETEST_KNOWN_FAILURES=/dev/null
export WINETEST_DISPLAY="${WINETEST_DISPLAY:-:0}"
[ -z "${XAUTHORITY:-}" ] || export WINETEST_ENV_XAUTHORITY="$XAUTHORITY"
export WINETEST_ENV_PULSE_SERVER="unix:${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/pulse/native"
mkdir -p "$scratch"
cargo nextest list --test wine --partition "hash:$part" --message-format oneline > "$scratch/list.txt"
expected=$(grep -c 'winetest-runner::wine ' "$scratch/list.txt" || true)
echo "shard $part: $expected test files"
start=$(date +%s)
cargo nextest run --profile gate --test wine --partition "hash:$part" --no-fail-fast \
  2>&1 | grep -E '^ +(FAIL|TIMEOUT|SIGSEGV|SIGABRT|SIGKILL|Summary)' || true
echo "shard $part: $(( $(date +%s) - start ))s"
# A digest of what went wrong, readable in the job log without artifacts.
echo "::group::shard $part: test files that did not pass"
for rec in "$scratch"/records/*.json; do
  state=$(jq -r .state "$rec")
  [ "$state" = pass ] && continue
  trial=$(jq -r .trial "$rec")
  echo "$trial: $state, $(jq -r .failures "$rec") failures, $(jq -r .executed "$rec") executed"
  log="$scratch/logs/${trial//::/-}.log"
  { grep -m8 -E ': Test failed: |unhandled exception|^wine: |^err:|in child process' "$log"; echo "    ... last lines:"; tail -n 30 "$log"; } 2>/dev/null | cut -c1-240 | sed 's/^/    /' || true
done
echo "::endgroup::"
got=$(find "$scratch/records" -name '*.json' 2>/dev/null | wc -l)
if [ "$expected" -eq 0 ] || [ "$got" -ne "$expected" ]; then
  echo "::error::shard $part produced $got records for $expected test files"
  exit 1
fi

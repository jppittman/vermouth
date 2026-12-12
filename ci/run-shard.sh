#!/bin/bash
# ci/run-shard.sh TREE SCRATCH K
# Runs shard K of the Wine suite on TREE (the suite is split into as many
# shards as ci/SHARDS says) with no retries and no ignore list, leaving one
# record per test file in SCRATCH/records. Test failures do not fail this
# script (the gate judges them); a runner that did not produce a record for
# every test file in its shard does.
#
# The shard's test files run one at a time, in name order, in one prefix,
# on a machine doing nothing else: what Wine's tests are written for, and
# how winetest.exe and Wine's own CI run them. They are never run side by
# side. More shards on more machines is the only way this goes faster.
set -Eeuo pipefail
tree=$1 scratch=$2 shard=$3
cd "$(dirname "$0")/winetest-runner"
part="$shard/$(cat ../SHARDS)"
export WINETEST_TREE="$tree" WINETEST_SCRATCH="$scratch" WINETEST_KNOWN_FAILURES=/dev/null
. ../wine-env.sh
mkdir -p "$scratch"
cargo nextest list --test wine --partition "hash:$part" --message-format oneline > "$scratch/list.txt"
expected=$(grep -c 'winetest-runner::wine ' "$scratch/list.txt" || true)
echo "shard $part: $expected test files"
start=$(date +%s)
cargo nextest run --profile gate --test wine --partition "hash:$part" --no-fail-fast \
  2>&1 | grep -E '^ +(FAIL|TIMEOUT|SIGSEGV|SIGABRT|SIGKILL|Summary)' || true
echo "shard $part: $(( $(date +%s) - start ))s, of which test files $(jq -s 'map(.duration_ms) | add / 1000 | floor' "$scratch"/records/*.json)s"
# A digest of what went wrong, readable in the job log without artifacts.
echo "::group::shard $part: test files that did not pass"
for rec in "$scratch"/records/*.json; do
  state=$(jq -r .state "$rec")
  [ "$state" = pass ] && continue
  trial=$(jq -r .trial "$rec")
  echo "$trial: $state, $(jq -r .failures "$rec") failures, $(jq -r .executed "$rec") executed"
  log="$scratch/logs/${trial//::/-}.log"
  { grep -m8 -E ': Test failed: |unhandled exception|^wine: |err:|in child process' "$log"; echo "    ... last lines:"; tail -n 30 "$log"; } 2>/dev/null | cut -c1-240 | sed 's/^/    /' || true
done
echo "::endgroup::"
got=$(find "$scratch/records" -name '*.json' 2>/dev/null | wc -l)
if [ "$expected" -eq 0 ] || [ "$got" -ne "$expected" ]; then
  echo "::error::shard $part produced $got records for $expected test files"
  exit 1
fi

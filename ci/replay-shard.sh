#!/bin/bash
# ci/replay-shard.sh PR_TREE BASE_TREE OUT K/N PAIRS ID [OFFSET]
# Replays shard K of N PAIRS times on each build, one build after the other,
# leaving OUT/ID-p<i>/{pr,base}/ with one record per test file. The gate
# settles its candidates with these (wtgate check --replays).
#
# A replay is the suite's own run of the shard, by the same script, at the
# same scratch path, in a fresh prefix: a candidate was seen next to the
# other test files of its shard, sharing their prefix and the machine, and
# it has to be looked for there. Both builds run on this machine in turn,
# and which goes first alternates (OFFSET shifts that), so neither gets the
# quieter half.
set -Eeuo pipefail
pr=$1 base=$2 out=$3 part=$4 pairs=$5 id=$6 offset=${7:-0}
here=$(cd "$(dirname "$0")" && pwd)
scratch="${RUNNER_TEMP:-/tmp}/wt"

run_one() {
  local side=$1 tree=$2 dest=$3
  rm -rf "$scratch"
  echo "::group::replay $id: $side build"
  "$here/run-shard.sh" "$tree" "$scratch" "$part"
  echo "::endgroup::"
  mkdir -p "$dest"
  cp "$scratch"/records/*.json "$dest/"
  # Nothing of this run may be alive when the next one starts.
  WINEPREFIX="$scratch/prefix" "$tree/server/wineserver" -k 2>/dev/null || true
  for _ in $(seq 40); do pgrep -x wineserver >/dev/null || break; sleep 0.25; done
  pkill -9 -x wineserver 2>/dev/null || true
  rm -rf "$scratch"
}

for i in $(seq "$pairs"); do
  dest="$out/$id-p$i"
  if (( (i + offset) % 2 )); then
    run_one pr "$pr" "$dest/pr"; run_one base "$base" "$dest/base"
  else
    run_one base "$base" "$dest/base"; run_one pr "$pr" "$dest/pr"
  fi
done

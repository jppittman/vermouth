#!/bin/bash
# ci/gate-check.sh BASELINE RECORDS BASE_SRC PR_SRC REPLAYS [PLAN]
# The gate's verdict, from records alone: the PR's first run (RECORDS, one
# directory per shard) against main's baseline, and each candidate against
# the replays of its shard on both builds (REPLAYS, from
# ci/replay-shard.sh). BASE_SRC and PR_SRC are checkouts, read for test
# sources only.
#
# With PLAN, candidates not settled yet are written there as the shards to
# replay and the replays each still needs, and are not a failure. Without
# it this is the final verdict, and anything unsettled blocks.
#
# pr.yml runs the base commit's copy of this script for a product PR, so
# the rules come from main.
set -Eeuo pipefail
baseline=$1 records=$2 base_src=$3 pr_src=$4 replays=$5 plan=${6:-}
cd "$(dirname "$0")/winetest-runner"
cargo run -q --locked --release --bin wtgate -- check \
  --baseline "$baseline" --records "$records" \
  --base-tree "$base_src" --pr-tree "$pr_src" \
  --replays "$replays" ${plan:+--plan "$plan"}

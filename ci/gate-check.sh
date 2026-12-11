#!/bin/bash
# ci/gate-check.sh BASELINE RECORDS BASE_TREE PR_TREE SCRATCH
# The gate's verdict: compare the PR's records with main's baseline and
# re-run suspects on both builds. pr.yml runs the base commit's copy of this
# script, so the workflow stays a thin caller and the rules come from main.
set -Eeuo pipefail
baseline=$1 records=$2 base_tree=$3 pr_tree=$4 scratch=$5
cd "$(dirname "$0")/winetest-runner"
export WINETEST_TREE="$pr_tree" WINETEST_DISPLAY=:0 WTGATE_BASE_DISPLAY=:1
. ../wine-env.sh
cargo run -q --locked --release --bin wtgate -- check \
  --baseline "$baseline" --records "$records" \
  --base-tree "$base_tree" --pr-tree "$pr_tree" \
  --budget-secs 2700 --scratch "$scratch"

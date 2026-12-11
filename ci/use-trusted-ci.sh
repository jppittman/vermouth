#!/bin/bash
# ci/use-trusted-ci.sh REF
# Replaces ci/ and rust-toolchain.toml in the checkout with REF's copies,
# when REF has the gate (otherwise REF predates it and the checkout's own
# copy is all there is). Run from the repository root.
set -Eeuo pipefail
ref=$1
git fetch -q --depth=1 origin "$ref"
if git cat-file -e FETCH_HEAD:ci/winetest-runner/src/gate.rs 2>/dev/null; then
  rm -rf ci
  git checkout FETCH_HEAD -- ci rust-toolchain.toml
  echo "using ci/ from $ref"
else
  echo "::notice::$ref predates the gate; using this checkout's ci/"
fi

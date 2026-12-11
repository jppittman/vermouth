#!/bin/bash
# Lints and unit-tests every Rust crate in the repository: rustfmt, clippy
# with warnings as errors, and the crate's own tests, all with --locked.
# Crates are found, not listed, so a new crate is covered the day it lands.
# Needs a configured tree (include/config.h) for crates that bind to Wine.
set -Eeuo pipefail
cd "$(dirname "$0")/.."
status=0
while IFS= read -r manifest; do
  dir=$(dirname "$manifest")
  echo "::group::$dir"
  # Each command on its own: `set -e` does not apply inside ( ... ) || ...
  for cmd in "cargo fmt --check" "cargo clippy --locked --all-targets -- -D warnings" "cargo test --locked"; do
    (cd "$dir" && $cmd) || { echo "::error::$dir: $cmd failed"; status=1; }
  done
  echo "::endgroup::"
done < <(git ls-files '*Cargo.toml' | sort)
exit $status

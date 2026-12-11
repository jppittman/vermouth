#!/bin/bash
# Packs the built tree minus objects and archives: what Wine and the test
# runner need to run tests, plus test sources (the gate maps failing lines).
set -Eeuo pipefail
cd "$(dirname "$0")/../.."
tar --exclude='*.o' --exclude='*.a' --exclude=./.git --exclude='*/target' -cf - . | zstd -q -T0 -3 -o "$1"
ls -lh "$1"

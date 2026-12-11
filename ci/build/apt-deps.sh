#!/bin/bash
# ci/build/apt-deps.sh [PACKAGE...]
# Installs PACKAGEs, or by default everything in deps-linux.txt, from
# Ubuntu's own archive only. The runner image also lists third-party apt
# sources (Microsoft, etc.); when one of those breaks, apt-get update fails
# and takes every job with it, so they are dropped first.
set -Eeuo pipefail
cd "$(dirname "$0")"
sudo find /etc/apt/sources.list.d -type f ! -name 'ubuntu.sources' -delete
if [ $# -eq 0 ]; then set -- $(cat deps-linux.txt); fi
sudo apt-get update -q
sudo DEBIAN_FRONTEND=noninteractive apt-get install -yq --no-install-recommends "$@"

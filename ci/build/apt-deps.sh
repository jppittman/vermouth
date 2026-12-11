#!/bin/bash
set -Eeuo pipefail
cd "$(dirname "$0")"
sudo apt-get update -q
sudo DEBIAN_FRONTEND=noninteractive apt-get install -yq --no-install-recommends $(cat deps-linux.txt)

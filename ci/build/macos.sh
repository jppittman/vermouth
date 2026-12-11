#!/bin/bash
# Configure and build vermouth in-tree for x86_64 macOS (native on an Intel
# runner). Same rule as linux.sh: features CI relies on are explicit.
set -Eeuo pipefail
cd "$(dirname "$0")/../.."
# Install the pinned toolchain once, up front. Otherwise each crate's cargo,
# started in parallel by make, has rustup install it, and they race.
rustup toolchain install
cargo --version
brew_prefix="$(brew --prefix)"
export PATH="$brew_prefix/opt/ccache/libexec:$brew_prefix/opt/bison/bin:$brew_prefix/opt/flex/bin:$PATH"
./configure -q --enable-win64 --enable-archs=x86_64 --with-mingw \
  --with-vermouth-font --with-freetype --with-gnutls \
  BISON="$brew_prefix/opt/bison/bin/bison"
make -s -j"$(sysctl -n hw.activecpu)"
grep -q '^#define HAVE_VERMOUTH_FONT 1' include/config.h

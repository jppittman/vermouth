#!/bin/bash
# Configure and build vermouth in-tree for x86_64 Linux (PE side via mingw).
# Every feature CI relies on is requested explicitly with --with-*, so a
# missing dependency is a configure error instead of a silently weaker build.
set -Eeuo pipefail
cd "$(dirname "$0")/../.."
# Install the pinned toolchain once, up front. Otherwise each crate's cargo,
# started in parallel by make, has rustup install it, and they race.
rustup toolchain install
cargo --version
export CC="ccache gcc" x86_64_CC="ccache x86_64-w64-mingw32-gcc"
./configure -q --enable-win64 --enable-archs=x86_64 --with-mingw \
  --with-vermouth-font --with-freetype --with-fontconfig --with-x \
  --with-gnutls --with-pulse --with-vulkan \
  --with-xrandr --with-xinput2 --with-xcursor --with-xrender --with-xinerama --with-xcomposite --with-xfixes
make -s -j"$(nproc)"
grep -q '^#define HAVE_VERMOUTH_FONT 1' include/config.h

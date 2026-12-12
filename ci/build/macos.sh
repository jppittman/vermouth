#!/bin/bash
# Configure and build vermouth for x86_64 macOS on an Apple Silicon runner,
# the way vermouth ships: an x86_64 binary run under Rosetta. Same rule as
# linux.sh: features CI relies on are explicit.
#
# Only build tools come from Homebrew (arm64 bottles: bison, mingw-w64,
# ccache). Homebrew no longer has bottles for Intel, so an x86_64 Homebrew
# means source builds; and vermouth needs no x86_64 libraries from it:
# fonts and crypto are the Rust backends (FreeType and GnuTLS are off, which
# also skips the bitmap .fon fonts that sfnt2fon builds with FreeType).
set -Eeuo pipefail
cd "$(dirname "$0")/../.."
brew_prefix="$(brew --prefix)"
export PATH="$brew_prefix/opt/bison/bin:$brew_prefix/bin:$PATH"
# ccache and the compilers are arm64 binaries; an explicit -arch keeps the
# unix side x86_64 whatever the calling process runs as.
export CC="ccache clang -arch x86_64" OBJC="ccache clang -arch x86_64" x86_64_CC="ccache x86_64-w64-mingw32-gcc"
export SDKROOT="$(xcrun --show-sdk-path)"
rustup toolchain install
rustup target add x86_64-apple-darwin
cargo --version
arch -x86_64 ./configure -q --enable-win64 --enable-archs=x86_64 --with-mingw \
  --with-vermouth-font --without-freetype --without-gnutls \
  RUST_TARGET=x86_64-apple-darwin BISON="$brew_prefix/opt/bison/bin/bison"
arch -x86_64 make -s -j"$(sysctl -n hw.activecpu)"
grep -q '^#define HAVE_VERMOUTH_FONT 1' include/config.h
file loader/wine* server/wineserver 2>/dev/null | head -3

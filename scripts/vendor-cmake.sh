#!/usr/bin/env bash
# Regenerate vendor/cmake: the exact crates.io cmake 0.1.58 source plus
# patches/cmake-build-tools.patch.
#
# Usage: scripts/vendor-cmake.sh [cmake-0.1.58.crate]
# Without an argument the crate is downloaded from crates.io. Either way its
# SHA-256 must match the checksum Cargo.lock recorded before vendoring.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
name=cmake-0.1.58
sha256=c0f78a02292a74a88ac736019ab962ece0bc380e3f977bf72e376c5d78ff0678
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

crate=${1:-$work/$name.crate}
if [ $# -eq 0 ]; then
  curl --fail --location --silent --show-error --output "$crate" \
    "https://static.crates.io/crates/cmake/$name.crate"
fi
if command -v sha256sum >/dev/null; then
  actual=$(sha256sum "$crate" | cut -d' ' -f1)
else
  actual=$(shasum -a 256 "$crate" | cut -d' ' -f1)
fi
if [ "$actual" != "$sha256" ]; then
  echo "Unexpected $name.crate SHA-256: $actual" >&2
  exit 1
fi

tar -xzf "$crate" -C "$work"
source="$work/$name"
# Heya's Cargo.lock governs the build; upstream CI workflows are not needed.
rm -rf "$source/.cargo-ok" "$source/Cargo.lock" "$source/.github"
rm -rf "$root/vendor/cmake"
cp -R "$source" "$root/vendor/cmake"
cd "$root"
git apply --directory=vendor/cmake patches/cmake-build-tools.patch
echo "Regenerated vendor/cmake from $name with the Build Tools CMake patch."

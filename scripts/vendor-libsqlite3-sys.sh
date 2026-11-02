#!/usr/bin/env bash
# Regenerate vendor/libsqlite3-sys: the exact crates.io libsqlite3-sys 0.38.2
# source, without the plain-SQLite amalgamation Heya never compiles, plus
# patches/libsqlite3-sys-windows-cng.patch.
#
# Usage: scripts/vendor-libsqlite3-sys.sh [libsqlite3-sys-0.38.2.crate]
# Without an argument the crate is downloaded from crates.io. Either way its
# SHA-256 must match the checksum Cargo.lock recorded before vendoring.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
name=libsqlite3-sys-0.38.2
sha256=f1d20bef17f513b9b3004532233187769cd072d790971f4e4da0e346eb6401e8
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

crate=${1:-$work/$name.crate}
if [ $# -eq 0 ]; then
  curl --fail --location --silent --show-error --output "$crate" \
    "https://static.crates.io/crates/libsqlite3-sys/$name.crate"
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
# Heya always enables bundled-sqlcipher, which compiles sqlcipher/sqlite3.c.
# The plain SQLite amalgamation and the bindings for linked builds are omitted;
# sqlite3/wasm32-wasi-vfs.c stays because the build script tracks it.
rm -rf "$source/.cargo-ok" "$source/Cargo.lock" "$source/bindgen-bindings" \
  "$source/sqlite3/sqlite3.c" "$source/sqlite3/sqlite3.h" "$source/sqlite3/sqlite3ext.h" \
  "$source/sqlite3/bindgen_bundled_version.rs" "$source/sqlite3/bindgen_bundled_version_ext.rs"
rm -rf "$root/vendor/libsqlite3-sys"
cp -R "$source" "$root/vendor/libsqlite3-sys"
cd "$root"
git apply --directory=vendor/libsqlite3-sys patches/libsqlite3-sys-windows-cng.patch
echo "Regenerated vendor/libsqlite3-sys from $name with the Windows CNG patch."

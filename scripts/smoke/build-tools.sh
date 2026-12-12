#!/usr/bin/env bash
# Compile the smoke driver and fixture into target/smoke/, each only when its source is newer.
set -euo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$DIR/../.." && pwd)"
OUT="$ROOT/target/smoke"
mkdir -p "$OUT"
for t in driver fixture; do
  if [ ! -x "$OUT/$t" ] || [ "$DIR/$t.swift" -nt "$OUT/$t" ]; then
    swiftc -O "$DIR/$t.swift" -o "$OUT/$t"
  fi
done
echo "$OUT/driver"

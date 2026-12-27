#!/bin/sh
# Build the C ABI cdylib and run the C smoke test against include/dxd.h.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

cargo build -p dxd-ffi
cc -std=c11 -Wall -Wextra -Werror -I"$ROOT/include" \
  "$ROOT/crates/dxd-ffi/tests/c_abi.c" \
  -L"$ROOT/target/debug" -ldxd \
  -Wl,-rpath,"$ROOT/target/debug" \
  -o "$ROOT/target/debug/dxd-c-abi-test"
exec "$ROOT/target/debug/dxd-c-abi-test"

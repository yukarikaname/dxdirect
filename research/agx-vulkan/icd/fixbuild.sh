#!/bin/bash
# Build the waypipe baseline in the dev container.
# The wrap-* crates hardcode `bindgen` on PATH (wrap-lz4/build.rs:61 and
# wrap-gbm/build.rs:112-115 spawn it directly). A cargo-installed bindgen
# lives in ~/.cargo/bin, which distrobox NON-INTERACTIVE shells do not put
# on PATH - export it here. (2026-12-24: first two build attempts died on
# exactly this ENOENT.)
set -x
export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v bindgen >/dev/null 2>&1; then
    (dnf install -y bindgen-cli 2>&1 | tail -1) || true
fi
if ! command -v bindgen >/dev/null 2>&1; then
    cargo install bindgen-cli --locked 2>&1 | tail -2
fi
command -v bindgen && bindgen --version
cd /volumes/lenovo/developer/waypipe || exit 1
cargo build --release --no-default-features \
    --features lz4,zstd,dmabuf,gbmfallback 2>&1 | tail -5
ls -la target/release/waypipe

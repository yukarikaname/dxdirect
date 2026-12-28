#!/bin/bash
# Build the patched waypipe in the dev container (wp_presentation synthesis).
# Run: ssh <test-host> 'distrobox enter dev -- bash /volumes/lenovo/developer/host-build-waypipe.sh'
set -x
export PATH="$HOME/.cargo/bin:$PATH"
cd /volumes/lenovo/developer/waypipe || exit 1
cargo build --release --no-default-features \
    --features lz4,zstd,dmabuf,gbmfallback 2>&1 | tail -6
ls -la target/release/waypipe
